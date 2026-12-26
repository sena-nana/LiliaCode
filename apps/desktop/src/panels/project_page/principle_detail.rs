//! A design principle as it is now, or its versions in place of that.

use std::sync::Arc;

use lilia_contracts::{Actor, AssetUsage, AssetVersion, DesignPrinciple, LocalDate, ProjectAsset};
use lilia_product::AssetField;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, NodeRef, Store, StorePath, button, computed, dynamic, node_ref, on_mount,
    text_area, text_input, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, AppContext, LengthSpec, MenuItemMark,
    PopoverAlignment, PopoverPlacement, Stack, Text, TextChanged,
};
use nana_ui::theme::{TextWeight, TypeRole};

use super::date_field::moment_label;
use super::new_task::field;
use super::parts::{
    column, conflict_note, deleted_note, detail_frame, detail_top, footer, hint, select_chip,
    unsaved_note, with_footer,
};
use super::principle_history::build_history;
use super::send;
use crate::messages::{PrincipleMsg, ProjectPageMsg};
use crate::store::{
    PRINCIPLE_USAGES, PrincipleDraft, PrinciplesStoreStoreFields, ProjectPageStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, asset_field_name, edit_principle, find_principle,
    principle, principle_text, project_of_new, set_principle_text, today, usage_label,
};
use crate::target_ids::{self, bind_target};

const FIELD_GAP_PX: f32 = 14.0;

/// One mounted detail always shows the same principle.
#[derive(Clone)]
pub(super) struct Shown {
    pub store: Store<WorkbenchStore>,
    pub key: Arc<str>,
    /// As it is stored.
    pub asset: Computed<Option<ProjectAsset>>,
    draft: Computed<Option<PrincipleDraft>>,
    is_new: bool,
}

impl Shown {
    /// Runs `read` on what the fields show.
    fn read<T: Default>(&self, read: impl Fn(&DesignPrinciple, AssetUsage) -> T) -> T {
        self.draft.with(|draft| match draft {
            Some(draft) => read(&draft.content, draft.usage),
            None => self.asset.with(|asset| {
                let asset = asset.as_ref();
                asset
                    .map(|asset| read(principle(asset), asset.usage))
                    .unwrap_or_default()
            }),
        })
    }

    fn can_edit(&self) -> bool {
        if self.is_new {
            let is_sent = |draft: &PrincipleDraft| draft.sent.is_some();
            return !self.draft.with(|draft| draft.as_ref().is_some_and(is_sent));
        }
        self.asset.with(Option::is_some)
    }

    fn edit(&self, edit: impl FnOnce(&mut PrincipleDraft)) {
        edit_principle(self.store, &self.key, edit);
    }
}

pub(super) fn build_principle(store: Store<WorkbenchStore>, key: &str) -> impl IntoView + use<> {
    let key: Arc<str> = Arc::from(key);
    let principles = store.project_page().principles();
    let asset = {
        let key = Arc::clone(&key);
        computed(move || find_principle(store, &key))
    };
    let draft = {
        let key = Arc::clone(&key);
        computed(move || {
            principles
                .drafts()
                .with(|drafts| drafts.get(&*key).cloned())
        })
    };
    let is_new = project_of_new(&key).is_some();
    let shown = Shown {
        store,
        key,
        asset,
        draft,
        is_new,
    };
    dynamic(
        move || principles.history().with(Option::is_some),
        move |history| {
            if *history {
                build_history(&shown).into_any()
            } else {
                build_current(&shown).into_any()
            }
        },
    )
}

/// Gives `node` the focus once it is there.
pub(super) fn focus_on_mount(node: NodeRef) {
    on_mount(move |cx: &mut AppContext| {
        if let Some(node) = node.get_untracked()
            && let Some(document) = cx.world().document_of(node)
        {
            let _ = cx.focus_node(document, node);
        }
    });
}

pub(super) fn name(text: impl Fn() -> String + Send + 'static) -> impl IntoView {
    let text_view = Text::new("")
        .role(TypeRole::Section)
        .weight(TextWeight::Semibold);
    widget(text_view)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
        .value(text)
}

/// Who wrote a version, and when.
pub(super) fn written(version: &AssetVersion, when: &str) -> String {
    let author = match version.author {
        Actor::User | Actor::Remote { .. } => "你",
        Actor::Agent { .. } => "代理",
        Actor::Workflow { .. } => "自动化",
    };
    format!("{author} · {when}")
}

pub(super) fn build_top<L: IntoView>(shown: &Shown, leading: L) -> impl IntoView + use<L> {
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
                            send(cx, PrincipleMsg::Delete(id.clone()));
                        }),
                        target_ids::PRINCIPLE_DELETE,
                    ));
                }),
                target_ids::PRINCIPLE_MENU,
            )
        },
    );
    detail_top(leading, menu, |cx| send(cx, PrincipleMsg::Close))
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
    let is_new = shown.is_new;
    let title = move || {
        if is_new {
            return String::from("新建原则");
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
    let area = |name, target, rows| text_field(shown, name, target, Some(rows));
    let fields = widget(column(FIELD_GAP_PX)).children((
        text_field(shown, AssetField::Title, target_ids::PRINCIPLE_TITLE, None),
        area(AssetField::Text, target_ids::PRINCIPLE_TEXT, 3),
        text_field(shown, AssetField::Scope, target_ids::PRINCIPLE_SCOPE, None),
        area(AssetField::Examples, target_ids::PRINCIPLE_EXAMPLES, 2),
        area(
            AssetField::Counterexamples,
            target_ids::PRINCIPLE_COUNTEREXAMPLES,
            2,
        ),
        field("使用方式", build_usage(shown)),
    ));
    with_footer(
        detail_frame(
            "原则详情",
            build_top(
                shown,
                widget(hint()).value(move || version().unwrap_or_default()),
            ),
            (name(title), build_notes(shown), fields),
        ),
        build_footer(shown),
    )
}

/// `rows` for a text of several lines.
fn text_field(
    shown: &Shown,
    which: AssetField,
    target: &'static str,
    rows: Option<usize>,
) -> impl IntoView + use<> {
    let label = asset_field_name(which);
    let (read, state, typed) = (shown.clone(), shown.clone(), shown.clone());
    let value = move || read.read(|principle, _| principle_text(principle, which).to_owned());
    let change = move |text: &TextChanged| {
        let text = text.value.to_string();
        typed.edit(|draft| set_principle_text(&mut draft.content, which, text));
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

/// What the user has to know or decide about the principle before its content.
fn build_notes(shown: &Shown) -> impl IntoView + use<> {
    #[derive(Clone, PartialEq)]
    enum Note {
        None,
        Conflict { title: &'static str, text: String },
        Unsaved(String),
        Deleted,
    }
    let page = shown.store.project_page();
    let (asset, draft, is_new) = (shown.asset, shown.draft, shown.is_new);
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
                        "这条原则刚被代理修改"
                    } else {
                        "这条原则刚在别处被修改"
                    },
                    text: draft.conflict_text(&current),
                }
            }
            (_, Some(reason)) => Note::Unsaved(format!("{reason}。{}", draft.unsaved_text())),
            _ => Note::None,
        }
    };
    let key = Arc::clone(&shown.key);
    dynamic(note, move |note| {
        let (first, second) = (key.to_string(), key.to_string());
        let drop = move || ProjectPageMsg::Principle(PrincipleMsg::DropEdits(second.clone()));
        match note {
            Note::None => ().into_any(),
            Note::Conflict { title, text } => conflict_note(
                title,
                text.clone(),
                move || ProjectPageMsg::Principle(PrincipleMsg::KeepEdits(first.clone())),
                drop,
            )
            .into_any(),
            Note::Unsaved(text) => unsaved_note(
                text.clone(),
                move || ProjectPageMsg::Principle(PrincipleMsg::Save(first.clone())),
                drop,
            )
            .into_any(),
            Note::Deleted => deleted_note("这条原则已被删除", drop).into_any(),
        }
    })
}

fn build_footer(shown: &Shown) -> impl IntoView + use<> {
    let (asset, draft, is_new) = (shown.asset, shown.draft, shown.is_new);
    let takes_focus = shown.store.project_page().principles();
    let takes_focus = takes_focus.history_button_takes_focus();
    let state = move || {
        let text = draft.with(|draft| {
            let draft = draft.as_ref()?;
            if draft.sent.is_some() {
                return Some("正在保存…");
            }
            let problem = draft.problem();
            problem.or_else(|| draft.is_edited().then_some("未保存"))
        });
        text.map(String::from).unwrap_or_default()
    };
    let can_save = computed(move || {
        asset.with(|asset| {
            let can_save = |draft: &PrincipleDraft| draft.can_save(asset.as_ref());
            draft.with(|draft| draft.as_ref().is_some_and(can_save))
        })
    });
    let is_sent = computed(move || {
        draft.with(|draft| draft.as_ref().is_some_and(|draft| draft.sent.is_some()))
    });
    let key = Arc::clone(&shown.key);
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
                            send(cx, PrincipleMsg::CancelNew(first.clone()));
                        }),
                    target_ids::PRINCIPLE_CANCEL,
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
                            send(cx, PrincipleMsg::OpenHistory(first.clone()));
                        }),
                    target_ids::PRINCIPLE_HISTORY,
                )
                .node_ref(node)
            };
            widget(footer(Stack::row(8.0).align(AlignSpec::Center))).children((
                widget(hint()).value(state),
                widget(Stack::spacer()),
                other,
                bind_target(
                    button(if is_new { "创建" } else { "保存" })
                        .kind(ButtonKind::Primary)
                        .disabled(move || !can_save.get())
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, PrincipleMsg::Save(second.clone()));
                        }),
                    target_ids::PRINCIPLE_SAVE,
                ),
            ))
        },
    )
}
