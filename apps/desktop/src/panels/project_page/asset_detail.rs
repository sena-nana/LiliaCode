//! A design principle or diagram as it is now, or its versions in place of that.

use std::sync::Arc;

use lilia_contracts::{
    Actor, AssetContent, AssetKind, AssetUsage, AssetVersion, LocalDate, ProjectAsset,
};
use lilia_product::{AssetField, asset_changes};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, Store, StorePath, button, computed, dynamic, node_ref, text_area,
    text_input, untrack, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, LengthSpec, MenuItemMark, PopoverAlignment,
    PopoverPlacement, Stack, Text, TextChanged,
};

use super::date_field::moment_label;
use super::diagram_detail::build_diagram;
use super::new_task::field;
use super::parts::{
    column, conflict_note, deleted_note, detail_frame, detail_top, focus_on_mount, footer, hint,
    lost_note, name, row, select_chip, unsaved_note, with_footer,
};
use super::send;
use super::version_history::{FieldChange, History, Kind, build_history};
use crate::messages::{AssetMsg, ProjectPageMsg};
use crate::store::{
    AssetDraft, AssetsStoreStoreFields, PRINCIPLE_USAGES, ProjectPageStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, asset_field_name, asset_kind_name, asset_text,
    edit_asset, find_asset, project_of_new, set_asset_text, this_asset, today, usage_label,
    written_at,
};
use crate::target_ids::{self, bind_target};

const FIELD_GAP_PX: f32 = 14.0;

/// One mounted detail always shows the same asset.
#[derive(Clone)]
pub(super) struct Shown {
    pub store: Store<WorkbenchStore>,
    pub key: Arc<str>,
    pub kind: AssetKind,
    /// As it is stored.
    pub asset: Computed<Option<ProjectAsset>>,
    draft: Computed<Option<AssetDraft>>,
    is_new: bool,
}

impl Shown {
    /// Runs `read` on what the fields show.
    pub fn read<T: Default>(&self, read: impl Fn(&AssetContent, AssetUsage) -> T) -> T {
        self.draft.with(|draft| match draft {
            Some(draft) => read(&draft.content, draft.usage),
            None => self.asset.with(|asset| {
                let asset = asset.as_ref();
                asset
                    .map(|asset| read(&asset.current.content, asset.usage))
                    .unwrap_or_default()
            }),
        })
    }

    pub fn can_edit(&self) -> bool {
        if self.is_new {
            let is_sent = |draft: &AssetDraft| draft.sent.is_some();
            return !self.draft.with(|draft| draft.as_ref().is_some_and(is_sent));
        }
        self.asset.with(Option::is_some)
    }

    pub fn edit(&self, edit: impl FnOnce(&mut AssetDraft)) {
        edit_asset(self.store, &self.key, edit);
    }
}

pub(super) fn build_asset(store: Store<WorkbenchStore>, key: &str) -> impl IntoView + use<> {
    let key: Arc<str> = Arc::from(key);
    let assets = store.project_page().assets();
    let asset = {
        let key = Arc::clone(&key);
        computed(move || find_asset(store, &key))
    };
    let draft = {
        let key = Arc::clone(&key);
        computed(move || assets.drafts().with(|drafts| drafts.get(&*key).cloned()))
    };
    let is_new = project_of_new(&key).is_some();
    let kind = untrack(|| {
        let draft = draft.with(|draft| draft.as_ref().map(|draft| draft.content.kind()));
        draft.or_else(|| asset.with(|asset| Some(asset.as_ref()?.current.content.kind())))
    });
    let shown = Shown {
        store,
        key,
        kind: kind.unwrap_or(AssetKind::Principle),
        asset,
        draft,
        is_new,
    };
    dynamic(
        move || assets.history().with(Option::is_some),
        move |history| {
            if *history {
                build_versions(&shown).into_any()
            } else {
                build_current(&shown).into_any()
            }
        },
    )
}

/// Who wrote a version, and when.
fn written(version: &AssetVersion, when: &str) -> String {
    let author = match version.author {
        Actor::User | Actor::Remote { .. } => "你",
        Actor::Agent { .. } => "代理",
        Actor::Workflow { .. } => "自动化",
    };
    format!("{author} · {when}")
}

fn build_top<L: IntoView>(shown: &Shown, leading: L) -> impl IntoView + use<L> {
    let asset = shown.asset;
    let key = Arc::clone(&shown.key);
    let menu = when(
        move || asset.with(Option::is_some),
        move || {
            let id = key.to_string();
            bind_target(
                widget(
                    ActionMenu::new()
                        .trigger_icon(tabler::DOTS, "更多操作")
                        .trigger_kind(ButtonKind::Ghost)
                        .compact_trigger(true)
                        .placement(PopoverPlacement::Bottom)
                        .alignment(PopoverAlignment::End),
                )
                .with(move |menu| {
                    menu.add(bind_target(
                        widget(
                            ActionMenuItem::new("删除")
                                .leading(tabler::TRASH)
                                .danger(true),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, AssetMsg::Delete(id.clone()));
                        }),
                        target_ids::ASSET_DELETE,
                    ));
                }),
                target_ids::ASSET_MENU,
            )
        },
    );
    detail_top(leading, menu, |cx| send(cx, AssetMsg::Close))
}

fn build_versions(shown: &Shown) -> impl IntoView + use<> {
    let (store, asset) = (shown.store, shown.asset);
    let history = History {
        shown: store.project_page().assets().history(),
        kind: Kind {
            this: this_asset(shown.kind),
            written,
            changes: |current, chosen| {
                let changes = asset_changes(&current.content, &chosen.content).into_iter();
                let named = changes.map(|change| FieldChange {
                    field: asset_field_name(change.field),
                    before: change.before,
                    after: change.after,
                });
                named.collect()
            },
            read: || AssetMsg::ReadVersions.into(),
            close: || AssetMsg::CloseHistory.into(),
            restore: |id| AssetMsg::Restore(id).into(),
        },
        current: computed(move || asset.with(|asset| Some(asset.as_ref()?.current.clone()))),
        today: computed(move || today(store)),
    };
    let title = move || {
        let title = asset.with(|asset| asset.as_ref().map(|asset| asset.title().to_owned()));
        title.unwrap_or_default()
    };
    build_history(
        history,
        build_top(shown, widget(hint()).value("版本历史")),
        title,
    )
}

fn build_current(shown: &Shown) -> impl IntoView + use<> {
    let (store, asset) = (shown.store, shown.asset);
    let today: Computed<LocalDate> = computed(move || today(store));
    let version = move || {
        asset.with(|asset| {
            let version = &asset.as_ref()?.current;
            let when = moment_label(version.created_at, today.get());
            Some(format!(
                "版本 {} · {}",
                version.number,
                written(version, &when)
            ))
        })
    };
    let draft = shown.draft;
    let (is_new, kind) = (shown.is_new, shown.kind);
    let title = move || {
        if is_new {
            return format!("新建{}", asset_kind_name(kind));
        }
        let stored = asset.with(|asset| asset.as_ref().map(|asset| asset.title().to_owned()));
        let kept = || {
            draft.with(|draft| {
                let base = draft.as_ref().and_then(|draft| draft.base.as_ref());
                base.map(|base| base.title().to_owned())
            })
        };
        stored.or_else(kept).unwrap_or_default()
    };
    let commit = move || {
        asset.with(|asset| {
            let content = &asset.as_ref()?.current.content;
            content.as_diagram()?.commit.as_deref().map(written_at)
        })
    };
    let fields = match kind {
        AssetKind::Principle => build_principle_fields(shown).into_any(),
        AssetKind::Diagram => build_diagram(shown).into_any(),
    };
    let (label, leading) = (
        format!("{}详情", asset_kind_name(kind)),
        widget(
            Stack::row(12.0)
                .align(AlignSpec::Center)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(hint()).value(move || version().unwrap_or_default()),
            when(
                move || commit().is_some(),
                move || {
                    widget(hint().truncating())
                        .min_width(LengthSpec::Px(0.0))
                        .value(move || commit().unwrap_or_default())
                },
            ),
        )),
    );
    with_footer(
        detail_frame(
            label,
            build_top(shown, leading),
            (name(title), build_notes(shown), fields),
        ),
        build_footer(shown),
    )
}

fn build_principle_fields(shown: &Shown) -> impl IntoView + use<> {
    let area = |name, target, rows| text_field(shown, name, target, Some(rows));
    widget(column(FIELD_GAP_PX)).children((
        text_field(shown, AssetField::Title, target_ids::ASSET_TITLE, None),
        area(AssetField::Text, target_ids::PRINCIPLE_TEXT, 3),
        text_field(shown, AssetField::Scope, target_ids::PRINCIPLE_SCOPE, None),
        area(AssetField::Examples, target_ids::PRINCIPLE_EXAMPLES, 2),
        area(
            AssetField::Counterexamples,
            target_ids::PRINCIPLE_COUNTEREXAMPLES,
            2,
        ),
        field("使用方式", build_usage(shown)),
    ))
}

/// `rows` for a text of several lines.
pub(super) fn text_field(
    shown: &Shown,
    which: AssetField,
    target: &'static str,
    rows: Option<usize>,
) -> impl IntoView + use<> {
    let label = asset_field_name(which);
    let (read, state, typed) = (shown.clone(), shown.clone(), shown.clone());
    let value = move || read.read(|content, _| asset_text(content, which).to_owned());
    let change = move |text: &TextChanged| {
        let text = text.value.to_string();
        typed.edit(|draft| set_asset_text(&mut draft.content, which, text));
    };
    let is_optional = shown.is_new && !matches!(which, AssetField::Title | AssetField::Text);
    let placeholder = if is_optional { "可选" } else { "" };
    let input = match rows {
        Some(rows) => bind_target(
            text_area()
                .label(label)
                .placeholder(placeholder)
                .value(value)
                .bind(move |area| {
                    area.auto_grow = Some((rows, 12));
                    area.read_only = !state.can_edit();
                })
                .on(change),
            target,
        )
        .into_any(),
        None => {
            let node = node_ref();
            if shown.is_new && which == AssetField::Title {
                focus_on_mount(node);
            }
            bind_target(
                text_input()
                    .label(label)
                    .placeholder(placeholder)
                    .value(value)
                    .bind(move |input| input.read_only = !state.can_edit())
                    .on(change),
                target,
            )
            .node_ref(node)
            .into_any()
        }
    };
    field(label, input)
}

fn build_usage(shown: &Shown) -> impl IntoView + use<> {
    let shown = shown.clone();
    let read = shown.clone();
    dynamic(
        move || (read.read(|_, usage| Some(usage)), read.can_edit()),
        move |&(usage, editable)| {
            let Some(usage) = usage else {
                return ().into_any();
            };
            let label = usage_label(usage);
            if !editable {
                return widget(Text::new(label)).into_any();
            }
            let shown = shown.clone();
            bind_target(
                widget(
                    ActionMenu::new()
                        .trigger(label)
                        .accessible_name(format!("使用方式：{label}"))
                        .trigger_kind(ButtonKind::Subtle)
                        .compact_trigger(true),
                )
                .trigger(select_chip((), label))
                .with(move |menu| {
                    for next in PRINCIPLE_USAGES {
                        let shown = shown.clone();
                        menu.add(bind_target(
                            widget(ActionMenuItem::new(usage_label(next)))
                                .bind(move |item| item.mark = MenuItemMark::Radio(next == usage))
                                .on(move |_: &Activate| shown.edit(|draft| draft.usage = next)),
                            target_ids::principle_usage_choice_target_id(&format!("{next:?}")),
                        ));
                    }
                }),
                target_ids::PRINCIPLE_USAGE,
            )
            .into_any()
        },
    )
}

/// What the user has to know or decide about the asset before its content.
fn build_notes(shown: &Shown) -> impl IntoView + use<> {
    #[derive(Clone, PartialEq)]
    enum Note {
        None,
        Conflict { title: String, text: String },
        Unsaved(String),
        Lost(String),
        Deleted,
    }
    let page = shown.store.project_page();
    let (asset, draft, is_new) = (shown.asset, shown.draft, shown.is_new);
    let this = this_asset(shown.kind);
    let note = move || {
        let Some(draft) = draft.get() else {
            return Note::None;
        };
        let current = asset.get();
        match (current, &draft.failed) {
            (None, _) if !is_new => Note::Deleted,
            (Some(current), _) if draft.conflicts_with(&current) => {
                let known = draft.base.as_ref().map(|base| base.current.number);
                let by_agent = if known == Some(current.current.number) {
                    // Only how it is used changed, which no version tells.
                    page.changed_by_agent()
                        .with(|ids| ids.contains(current.id.as_str()))
                } else {
                    matches!(current.current.author, Actor::Agent { .. })
                };
                Note::Conflict {
                    title: if by_agent {
                        format!("{this}刚被代理修改")
                    } else {
                        format!("{this}刚在别处被修改")
                    },
                    text: draft.conflict_text(&current),
                }
            }
            (_, Some(reason)) => Note::Unsaved(format!("{reason}。{}", draft.unsaved_text())),
            _ => draft.lost_text().map_or(Note::None, Note::Lost),
        }
    };
    let key = Arc::clone(&shown.key);
    dynamic(note, move |note| {
        let (first, second) = (key.to_string(), key.to_string());
        let drop = move || ProjectPageMsg::Asset(AssetMsg::DropEdits(second.clone()));
        match note {
            Note::None => ().into_any(),
            Note::Conflict { title, text } => conflict_note(
                title,
                text.clone(),
                move || ProjectPageMsg::Asset(AssetMsg::KeepEdits(first.clone())),
                drop,
            )
            .into_any(),
            Note::Unsaved(text) => unsaved_note(
                text.clone(),
                move || ProjectPageMsg::Asset(AssetMsg::Save(first.clone())),
                drop,
            )
            .into_any(),
            Note::Lost(text) => lost_note(
                text.clone(),
                move || ProjectPageMsg::Asset(AssetMsg::LostSeen(first.clone())),
                drop,
            )
            .into_any(),
            Note::Deleted => deleted_note(&format!("{this}已被删除"), drop).into_any(),
        }
    })
}

fn build_footer(shown: &Shown) -> impl IntoView + use<> {
    let (asset, draft, is_new) = (shown.asset, shown.draft, shown.is_new);
    let takes_focus = shown.store.project_page().assets();
    let takes_focus = takes_focus.history_button_takes_focus();
    let state = move || {
        let text = draft.with(|draft| {
            let draft = draft.as_ref()?;
            if draft.sent.is_some() {
                return Some(String::from("正在保存…"));
            }
            let conflicts = asset.with(|asset| {
                let current = asset.as_ref();
                current.is_some_and(|current| draft.conflicts_with(current))
            });
            // The note about it may be out of view.
            let problem = conflicts
                .then(|| String::from("有新的修改"))
                .or_else(|| draft.problem());
            problem.or_else(|| draft.is_edited().then(|| String::from("未保存")))
        });
        text.unwrap_or_default()
    };
    let can_save = computed(move || {
        asset.with(|asset| {
            let can_save = |draft: &AssetDraft| draft.can_save(asset.as_ref());
            draft.with(|draft| draft.as_ref().is_some_and(can_save))
        })
    });
    let is_sent = computed(move || {
        draft.with(|draft| draft.as_ref().is_some_and(|draft| draft.sent.is_some()))
    });
    let key = Arc::clone(&shown.key);
    let (starting, kind) = (shown.store.project_page().starting(), shown.kind);
    when(
        move || is_new || asset.with(Option::is_some),
        move || {
            let (first, second) = (key.to_string(), key.to_string());
            let other = if is_new {
                bind_target(
                    button("取消")
                        .kind(ButtonKind::Ghost)
                        .disabled(move || is_sent.get())
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, AssetMsg::CancelNew(first.clone()));
                        }),
                    target_ids::ASSET_CANCEL,
                )
            } else {
                let node = node_ref();
                if takes_focus.get_untracked() {
                    takes_focus.set(false);
                    focus_on_mount(node);
                }
                bind_target(
                    button("版本历史")
                        .kind(ButtonKind::Ghost)
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, AssetMsg::OpenHistory(first.clone()));
                        }),
                    target_ids::ASSET_HISTORY,
                )
                .node_ref(node)
            };
            let (own, updated) = (Arc::clone(&key), key.to_string());
            let let_agent = (kind == AssetKind::Diagram && !is_new).then(move || {
                bind_target(
                    button("让代理更新")
                        .kind(ButtonKind::Subtle)
                        .icon(tabler::MESSAGE)
                        .disabled(move || starting.with(|ids| ids.contains(&*own)))
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, AssetMsg::LetAgentDraw(Some(updated.clone())));
                        }),
                    target_ids::DIAGRAM_LET_AGENT,
                )
            });
            let line = move || {
                widget(hint().truncating())
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .value(state)
            };
            // Beside three buttons there is no room for it.
            let is_above = let_agent.is_some();
            let above = is_above.then(|| when(move || !state().is_empty(), line));
            let buttons = widget(row(8.0)).children((
                (!is_above).then(line),
                widget(Stack::spacer()),
                other,
                let_agent,
                bind_target(
                    button(if is_new { "创建" } else { "保存" })
                        .kind(ButtonKind::Primary)
                        .disabled(move || !can_save.get())
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, AssetMsg::Save(second.clone()));
                        }),
                    target_ids::ASSET_SAVE,
                ),
            ));
            widget(footer(Stack::column(6.0))).children((above, buttons))
        },
    )
}
