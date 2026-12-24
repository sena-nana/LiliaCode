use std::sync::Arc;

use lilia_contracts::{ConversationId, ProductTask, ProductTaskStatus};
use lilia_product::{TaskChange, TaskPatch, allowed_statuses, readiness};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, El, IntoView, Signal, Store, StorePath, button, callout, chip, computed, dynamic,
    each, inline_edit_field, node_ref, on_cleanup, on_mount, signal, status_badge, untrack,
    use_context, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Checkbox, ChipDismissed, ControlSize, Entity,
    FlexWrap, FocusWithinChanged, IconButton, IconGlyph, LengthSpec, LineHeightSpec, ListItem,
    ListItemRole, MenuItemMark, PointerHoverChanged, PopoverAlignment, PopoverPlacement,
    ScrollAxes, ScrollView, SemanticColorRole, Stack, StatusTone, Text, TextArea, TextChanged,
    TextSubmitted, ToggleChanged, TrailingAlign,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, TextWeight, ThemeToken, TypeRole};

use super::dependencies::build_dependencies;
use super::{
    DETAIL_WIDTH_PX, attention_of, conversations_of, relative_time, send, status_glyph, status_icon,
};
use crate::messages::{ProjectPageMsg, ShellMsg};
use crate::panels::truncating_text;
use crate::store::{
    ConversationAttention, ConversationRow, PRIORITIES, ProjectPageStoreStoreFields, TaskField,
    WorkbenchStore, WorkbenchStoreStoreFields, can_offer_completion, checked_criteria, edit_draft,
    priority_label, saved_text, shown_task, status_label,
};
use crate::target_ids::{self, bind_target};
use crate::view::DesktopDispatcher;

const INSET_PX: f32 = 18.0;
const SECTION_GAP_PX: f32 = 20.0;
const LABEL_WIDTH_PX: f32 = 64.0;
const FIELD_HEIGHT_PX: f32 = 32.0;
const CHIP_HEIGHT_PX: f32 = 28.0;
const CHEVRON_PX: f32 = 12.0;
const TAG_INPUT_WIDTH_PX: f32 = 112.0;
const NOTE_ICON_PX: f32 = 16.0;
const CHECK_PX: f32 = 15.0;
const DONE_OPACITY: f32 = 0.6;
const TEXT_LINE_PX: f32 = 21.0;
/// The box of a small checkbox; the first line of the text beside it is centered on it.
const CRITERION_HEIGHT_PX: f32 = 28.0;

/// One mounted detail always shows the same task.
#[derive(Clone)]
pub(super) struct Shown {
    pub store: Store<WorkbenchStore>,
    pub id: Arc<str>,
    pub task: Computed<Option<ProductTask>>,
    /// The task is in the store and may be edited.
    pub editable: Computed<bool>,
}

impl Shown {
    pub fn change(&self, change: TaskChange) -> ProjectPageMsg {
        ProjectPageMsg::Change {
            task_id: self.id.to_string(),
            change,
        }
    }

    pub fn read<T, F>(&self, read: F) -> impl Fn() -> T + 'static + use<T, F>
    where
        T: Default + 'static,
        F: Fn(&ProductTask) -> T + 'static,
    {
        let task = self.task;
        move || {
            task.with(|task| task.as_ref().map(&read))
                .unwrap_or_default()
        }
    }
}

pub(super) fn build_detail(store: Store<WorkbenchStore>, narrow: Signal<bool>) -> impl IntoView {
    let page = store.project_page();
    bind_target(
        widget(
            Stack::column(0.0)
                .border(SemanticColorRole::BorderSoft, 0.0)
                .with_layout(|layout| {
                    layout.height = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(0.0));
                    layout.border_sides.left_width = Some(HAIRLINE);
                }),
        ),
        target_ids::TASK_DETAIL,
    )
    .bind(move |aside| {
        let layout = aside.layout_mut();
        let narrow = narrow.get();
        layout.width = Some(if narrow {
            LengthSpec::Fill
        } else {
            LengthSpec::Px(DETAIL_WIDTH_PX)
        });
        layout.flex_shrink = Some(if narrow { 1.0 } else { 0.0 });
    })
    .children(dynamic(
        move || page.selected().get(),
        move |id| build_task(store, id).into_any(),
    ))
}

fn build_task(store: Store<WorkbenchStore>, id: &str) -> impl IntoView + use<> {
    let id: Arc<str> = Arc::from(id);
    let shown_id = Arc::clone(&id);
    let task = computed(move || shown_task(store, &shown_id));
    let editable_id = Arc::clone(&id);
    let editable = computed(move || {
        store.project_page().tasks().with(|tasks| {
            tasks
                .iter()
                .any(|task| task.id.as_str() == &*editable_id && !task.archived)
        })
    });
    let shown = Shown {
        store,
        id,
        task,
        editable,
    };
    // A field that goes away with the detail does not report that it lost the focus.
    if let Some(dispatcher) = use_context::<DesktopDispatcher>() {
        let (opened, left) = (shown.id.to_string(), shown.id.to_string());
        dispatcher.dispatch(ProjectPageMsg::Opened(opened).into());
        on_cleanup(move || dispatcher.dispatch(ProjectPageMsg::LeaveTask(left).into()));
    }
    widget(Stack::column(0.0).with_layout(|layout| {
        layout.width = Some(LengthSpec::Fill);
        layout.height = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.min_height = Some(LengthSpec::Px(0.0));
    }))
    .children((
        build_top(&shown),
        widget(
            ScrollView::new(ScrollAxes::Vertical)
                .label("任务详情")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(0.0));
                    layout.flex_grow = Some(1.0);
                    layout.flex_shrink = Some(1.0);
                }),
        )
        .children(
            widget(
                Stack::column(SECTION_GAP_PX)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.padding_top = Some(LengthSpec::Px(4.0));
                        layout.padding_right = Some(LengthSpec::Px(INSET_PX));
                        layout.padding_bottom = Some(LengthSpec::Px(INSET_PX));
                        layout.padding_left = Some(LengthSpec::Px(INSET_PX));
                    }),
            )
            .children((
                edit_field(
                    &shown,
                    TaskField::Title,
                    || String::from("标题"),
                    "标题",
                    target_ids::TASK_TITLE.to_owned(),
                    None,
                ),
                build_notes(&shown),
                build_conversations(&shown),
                build_fields(&shown),
                build_description(&shown),
                build_dependencies(&shown),
                build_criteria(&shown),
            )),
        ),
    ))
}

fn build_top(shown: &Shown) -> impl IntoView + use<> {
    let page = shown.store.project_page();
    let updated = shown.read(|task| format!("{}更新", with_ago(relative_time(task.updated_at))));
    let menu = {
        let shown = shown.clone();
        let task = shown.task;
        dynamic(
            move || {
                let id =
                    task.with(|task| task.as_ref().map(|task| (task.id.clone(), task.archived)));
                id.filter(|(id, _)| page.tasks().with(|tasks| tasks.iter().any(|t| &t.id == id)))
                    .map(|(_, archived)| archived)
            },
            move |archived| {
                let Some(archived) = *archived else {
                    return ().into_any();
                };
                let (archive_id, delete_id) = (shown.id.to_string(), shown.id.to_string());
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
                        let (label, icon) = if archived {
                            ("取消归档", tabler::ARCHIVE_OFF)
                        } else {
                            ("归档", tabler::ARCHIVE)
                        };
                        menu.add(bind_target(
                            widget(ActionMenuItem::new(label).leading(icon)).on_cx(
                                move |_, _: &Activate, cx| {
                                    send(cx, ProjectPageMsg::Archive(archive_id.clone()));
                                },
                            ),
                            target_ids::TASK_ARCHIVE,
                        ));
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new("删除")
                                    .leading(tabler::TRASH)
                                    .danger(true),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                send(cx, ProjectPageMsg::Delete(delete_id.clone()));
                            }),
                            target_ids::TASK_DELETE,
                        ));
                    }),
                    target_ids::TASK_MENU,
                )
                .into_any()
            },
        )
    };
    widget(
        Stack::row(0.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .shrink(0.0)
            .with_layout(|layout| {
                layout.padding_top = Some(LengthSpec::Px(10.0));
                layout.padding_right = Some(LengthSpec::Px(10.0));
                layout.padding_left = Some(LengthSpec::Px(INSET_PX));
            }),
    )
    .children((
        widget(hint()).value(updated),
        widget(Stack::spacer()),
        menu,
        bind_target(
            widget(IconButton::tool(tabler::X, "关闭详情"))
                .on(move |_: &Activate| page.selected().set(String::new())),
            target_ids::TASK_CLOSE,
        ),
    ))
}

pub(super) fn hint() -> Text {
    Text::new("")
        .role(TypeRole::Hint)
        .color(SemanticColorRole::Muted)
        .nowrap(true)
}

/// "刚刚" and "昨天" already say when; amounts of time need the "前".
fn with_ago(time: String) -> String {
    if time.starts_with(|first: char| first.is_ascii_digit()) {
        format!("{time}前")
    } else {
        time
    }
}

pub(super) fn section_heading(text: impl Fn() -> String + Send + 'static) -> impl IntoView {
    widget(hint().weight(TextWeight::Medium)).value(text)
}

/// Text that looks like text and is edited in place. What is typed goes to the draft at once and
/// is saved when the user leaves the field.
fn edit_field<L: Fn() -> String + Send + 'static>(
    shown: &Shown,
    field: TaskField,
    label: L,
    placeholder: &'static str,
    target: String,
    adding: Option<Signal<bool>>,
) -> impl IntoView + use<L> {
    let store = shown.store;
    let drafts = store.project_page().drafts();
    let input = node_ref();
    let single_line = field != TaskField::Description;
    let done_field = field.clone();
    let mut area = TextArea::new("")
        .bare(true)
        .auto_grow(1, if single_line { 4 } else { 24 })
        .submit_on_enter(single_line);
    {
        let layout = area.style.layout_mut();
        layout.line_height = Some(LineHeightSpec::Absolute(TEXT_LINE_PX));
        layout.theme.line_height = None;
        if field == TaskField::Title {
            layout.theme.font_size = Some(ThemeToken::Type(TypeRole::Section).into());
            layout.theme.font_weight = Some(ThemeToken::Weight(TextWeight::Semibold).into());
        }
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
    }
    let value = {
        let (id, field, task) = (Arc::clone(&shown.id), field.clone(), shown.task);
        move || {
            let typed = drafts.with(|drafts| {
                drafts
                    .get(&*id)
                    .and_then(|draft| draft.text(&field).cloned())
            });
            typed.unwrap_or_else(|| {
                task.with(|task| task.as_ref().map(|task| saved_text(task, &field)))
                    .unwrap_or_default()
            })
        }
    };
    let (cancel_id, cancel_field) = (Arc::clone(&shown.id), field.clone());
    on_mount(move |cx| {
        let Some(node) = input.get_untracked() else {
            return;
        };
        let entity = Entity::<TextArea>::from_stable_id(node);
        if adding.is_some()
            && let Some(document) = cx.world().document_of(node)
        {
            let _ = cx.focus_node(document, node);
        }
        let _ = cx.on_key(entity, move |key| {
            if key.state != nana_ui::KeyState::Pressed || key.logical.0.as_ref() != "Escape" {
                return false;
            }
            let typed = drafts.with(|drafts| {
                let draft = drafts.get(&*cancel_id);
                draft.is_some_and(|draft| draft.text(&cancel_field).is_some())
            });
            if typed {
                edit_draft(store, &cancel_id, |draft| {
                    draft.set_text(&cancel_field, None)
                });
            }
            if let Some(adding) = adding {
                adding.set(false);
            }
            typed || adding.is_some()
        });
    });
    let (typed_id, typed_field) = (Arc::clone(&shown.id), field.clone());
    let save = {
        let (id, field) = (Arc::clone(&shown.id), field);
        move || {
            let typed = drafts.with(|drafts| {
                let draft = drafts.get(&*id);
                draft.is_some_and(|draft| draft.text(&field).is_some())
            });
            typed.then(|| ProjectPageMsg::Save {
                task_id: id.to_string(),
                field: field.clone(),
            })
        }
    };
    let submit = save.clone();
    let done = {
        let field = TaskField::clone(&done_field);
        shown.read(move |task| match &field {
            TaskField::Criterion(id) => {
                let criterion = task.completion_criteria.iter().find(|c| &c.id == id);
                criterion.is_some_and(|c| c.checked_at.is_some())
            }
            _ => false,
        })
    };
    let editable = shown.editable;
    bind_target(
        widget(area)
            .label(move || Some(Arc::from(label())))
            .placeholder(placeholder)
            .value(value)
            .bind(move |area| {
                area.read_only = !editable.get();
                area.style.layout_mut().opacity = done().then_some(DONE_OPACITY);
            })
            .on(move |changed: &TextChanged| {
                let text = changed.value.to_string();
                edit_draft(store, &typed_id, |draft| {
                    draft.set_text(&typed_field, Some(text));
                });
            })
            .on_cx(move |_, _: &TextSubmitted, cx| {
                if let Some(message) = submit() {
                    send(cx, message);
                }
            })
            .on_cx(move |_, focus: &FocusWithinChanged, cx| {
                if !focus.focused
                    && let Some(message) = save()
                {
                    send(cx, message);
                }
            }),
        target,
    )
    .node_ref(input)
}

/// What the user has to know or decide about the task before its content.
fn build_notes(shown: &Shown) -> impl IntoView + use<> {
    let page = shown.store.project_page();
    #[derive(Clone, PartialEq)]
    enum Note {
        None,
        Conflict { title: &'static str, text: String },
        Unsaved(String),
        Deleted,
        Complete,
    }
    let id = Arc::clone(&shown.id);
    let note = move || {
        let current = page
            .tasks()
            .with(|tasks| tasks.iter().find(|task| task.id.as_str() == &*id).cloned());
        let Some(current) = current else {
            return if page.drafts().with(|drafts| drafts.contains_key(&*id)) {
                Note::Deleted
            } else {
                Note::None
            };
        };
        let conflict = page.drafts().with(|drafts| {
            let draft = drafts
                .get(&*id)
                .filter(|draft| draft.conflicts_with(&current));
            draft.map(|draft| draft.conflict_text(&current))
        });
        let unsaved = page.drafts().with(|drafts| {
            let draft = drafts.get(&*id).filter(|draft| draft.unsaved);
            draft.map(crate::store::TaskDraft::unsaved_text)
        });
        match conflict {
            Some(text) => Note::Conflict {
                title: if page.changed_by_agent().with(|ids| ids.contains(&*id)) {
                    "这个任务刚被代理修改"
                } else {
                    "这个任务刚在别处被修改"
                },
                text,
            },
            None if unsaved.is_some() => Note::Unsaved(unsaved.unwrap_or_default()),
            None if can_offer_completion(&current) => Note::Complete,
            None => Note::None,
        }
    };
    let shown = shown.clone();
    dynamic(note, move |note| match note {
        Note::None => ().into_any(),
        Note::Conflict { title, text } => {
            let (keep_id, drop_id) = (shown.id.to_string(), shown.id.to_string());
            note_box(
                title,
                text.clone(),
                (
                    bind_target(
                        button("在新版本上保留我的修改")
                            .kind(ButtonKind::Subtle)
                            .on_cx(move |_, _: &Activate, cx| {
                                send(cx, ProjectPageMsg::KeepEdits(keep_id.clone()));
                            }),
                        target_ids::TASK_KEEP_EDITS,
                    ),
                    bind_target(
                        button("放弃我的修改").kind(ButtonKind::Ghost).on_cx(
                            move |_, _: &Activate, cx| {
                                send(cx, ProjectPageMsg::DropEdits(drop_id.clone()));
                            },
                        ),
                        target_ids::TASK_DROP_EDITS,
                    ),
                ),
            )
            .into_any()
        }
        Note::Unsaved(text) => {
            let (save_id, drop_id) = (shown.id.to_string(), shown.id.to_string());
            note_box(
                "没有保存成功",
                text.clone(),
                (
                    bind_target(
                        button("再试一次").kind(ButtonKind::Subtle).on_cx(
                            move |_, _: &Activate, cx| {
                                send(cx, ProjectPageMsg::SaveEdits(save_id.clone()));
                            },
                        ),
                        target_ids::TASK_SAVE_EDITS,
                    ),
                    bind_target(
                        button("放弃我的修改").kind(ButtonKind::Ghost).on_cx(
                            move |_, _: &Activate, cx| {
                                send(cx, ProjectPageMsg::DropEdits(drop_id.clone()));
                            },
                        ),
                        target_ids::TASK_DROP_EDITS,
                    ),
                ),
            )
            .into_any()
        }
        Note::Deleted => {
            let id = shown.id.to_string();
            note_box(
                "这个任务已被删除",
                String::from("你没保存的内容还在下面，需要时可以先复制。"),
                bind_target(
                    button("放弃我的修改").kind(ButtonKind::Subtle).on_cx(
                        move |_, _: &Activate, cx| {
                            send(cx, ProjectPageMsg::DropEdits(id.clone()));
                        },
                    ),
                    target_ids::TASK_DROP_EDITS,
                ),
            )
            .into_any()
        }
        Note::Complete => {
            let shown = shown.clone();
            callout(
                tabler::CIRCLE_CHECK,
                StatusTone::Success,
                "完成条件已全部满足。",
            )
            .trailing(bind_target(
                button("标为已完成")
                    .kind(ButtonKind::Subtle)
                    .on_cx(move |_, _: &Activate, cx| {
                        send(
                            cx,
                            shown.change(TaskChange::SetStatus {
                                status: ProductTaskStatus::Done,
                                blocked_reason: None,
                            }),
                        );
                    }),
                target_ids::TASK_COMPLETE,
            ))
            .into_any()
        }
    })
}

fn note_box(title: &'static str, text: String, actions: impl IntoView) -> impl IntoView {
    widget(
        Stack::column(10.0)
            .surface(SemanticColorRole::WarningSoft)
            .radius(RadiusTier::Lg)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .padding(12.0),
    )
    .children((
        widget(
            Stack::row(8.0)
                .align(AlignSpec::Start)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                IconGlyph::new(tabler::ALERT_TRIANGLE)
                    .size(NOTE_ICON_PX)
                    .role(SemanticColorRole::Warning)
                    .decorative(),
            ),
            widget(
                Stack::column(2.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(Text::new(title).weight(TextWeight::Medium)),
                widget(Text::new(text).color(SemanticColorRole::Muted)),
            )),
        )),
        widget(
            Stack::row(8.0)
                .align(AlignSpec::Center)
                .with_layout(|layout| {
                    layout.padding_left = Some(LengthSpec::Px(NOTE_ICON_PX + 8.0));
                }),
        )
        .children(actions),
    ))
}

fn build_conversations(shown: &Shown) -> impl IntoView + use<> {
    let store = shown.store;
    let id = Arc::clone(&shown.id);
    let rows = computed(move || conversations_of(store, &id));
    let starting = store.project_page().starting();
    let start = {
        let (id, editable, task) = (Arc::clone(&shown.id), shown.editable, shown.task);
        let became_ready = move || {
            let tasks = store.project_page().tasks();
            task.with(|task| {
                let task = task.as_ref().filter(|task| !task.depends_on.is_empty());
                task.is_some_and(|task| tasks.with(|tasks| readiness(task, tasks).can_start))
            })
        };
        dynamic(
            move || (editable.get(), became_ready()),
            move |&(editable, became_ready)| {
                if !editable {
                    return ().into_any();
                }
                let id = id.to_string();
                bind_target(
                    button("开始会话")
                        .disabled({
                            let id = id.clone();
                            move || starting.with(|tasks| tasks.contains(&id))
                        })
                        .kind(if became_ready {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Subtle
                        })
                        .icon(tabler::PLUS)
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, ProjectPageMsg::StartConversation(id.clone()));
                        }),
                    target_ids::TASK_START_CONVERSATION,
                )
                .into_any()
            },
        )
    };
    let shown = shown.clone();
    widget(
        Stack::column(8.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::row(0.0)
                .align(AlignSpec::Center)
                .width(LengthSpec::Fill),
        )
        .children((
            section_heading(move || match rows.with(Vec::len) {
                0 => String::from("会话"),
                count => format!("会话 · {count}"),
            }),
            widget(Stack::spacer()),
            start,
        )),
        each(
            rows,
            |row| (row.id.clone(), row.title.clone(), row.updated_at_ms),
            move |row| build_conversation(&shown, row),
        ),
    ))
}

fn build_conversation(shown: &Shown, row: ConversationRow) -> impl IntoView + use<> {
    let store = shown.store;
    let (open_id, unlink_id) = (row.id.clone(), row.id.clone());
    let target = target_ids::task_conversation_target_id(&row.id);
    let time = relative_time(row.updated_at_ms);
    let title = row.title.clone();
    let badge = dynamic(
        move || attention_of(store, &row),
        |attention| {
            let (label, tone) = match attention {
                ConversationAttention::NeedsYou => ("等你处理", StatusTone::Warning),
                ConversationAttention::Running => ("进行中", StatusTone::Info),
                ConversationAttention::Unread => ("有新回复", StatusTone::Info),
                ConversationAttention::Stalled => ("已中断", StatusTone::Warning),
                ConversationAttention::Idle => ("空闲", StatusTone::Neutral),
            };
            status_badge(label).tone(tone).compact(true)
        },
    );
    let shown = shown.clone();
    let unlink = bind_target(
        widget(IconButton::tool(tabler::UNLINK, "取消关联").with_tooltip("取消关联")).on_cx(
            move |_, _: &Activate, cx| {
                if let Ok(conversation) = ConversationId::new(&unlink_id) {
                    send(
                        cx,
                        shown.change(TaskChange::UnlinkConversation(conversation)),
                    );
                }
            },
        ),
        target_ids::task_unlink_target_id(&open_id),
    );
    let mut item = ListItem::new(title.clone()).role(ListItemRole::Button);
    item.style = item
        .style
        .clone()
        .surface(SemanticColorRole::Surface)
        .border(SemanticColorRole::BorderSoft, HAIRLINE)
        .radius(RadiusTier::Lg);
    item.auto_height = true;
    item.trailing_align = Some(TrailingAlign::Center);
    item.gap = 10.0;
    item.style.control_padding_x = None;
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.padding_top = Some(LengthSpec::Px(10.0));
    layout.padding_bottom = Some(LengthSpec::Px(10.0));
    layout.padding_left = Some(LengthSpec::Px(12.0));
    layout.padding_right = Some(LengthSpec::Px(12.0));
    bind_target(
        widget(item)
            .leading(widget(
                IconGlyph::new(tabler::MESSAGE)
                    .size(NOTE_ICON_PX)
                    .role(SemanticColorRole::Text)
                    .decorative(),
            ))
            .content(
                widget(
                    Stack::row(8.0)
                        .align(AlignSpec::Center)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::column(0.0)
                            .grow(1.0)
                            .shrink(1.0)
                            .width(LengthSpec::Px(0.0))
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((truncating_text(title), widget(hint()).value(time))),
                    badge,
                )),
            )
            .tools(unlink)
            .on_cx(move |_, _: &Activate, cx| {
                send(cx, ShellMsg::SelectConversation(open_id.clone()));
            }),
        target,
    )
}

fn field_row(label: &'static str, content: impl IntoView) -> impl IntoView {
    widget(
        Stack::row(8.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| layout.min_height = Some(LengthSpec::Px(FIELD_HEIGHT_PX))),
    )
    .children((
        widget(
            Stack::row(0.0)
                .shrink(0.0)
                .width(LengthSpec::Px(LABEL_WIDTH_PX)),
        )
        .children(widget(
            Text::new(label)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        )),
        content,
    ))
}

fn build_fields(shown: &Shown) -> impl IntoView + use<> {
    let reason_visible = {
        let blocked = shown.read(|task| task.status == ProductTaskStatus::Blocked);
        let (drafts, id) = (shown.store.project_page().drafts(), Arc::clone(&shown.id));
        move || {
            blocked()
                || drafts.with(|drafts| {
                    let draft = drafts.get(&*id);
                    draft.is_some_and(|draft| draft.blocked_reason.is_some())
                })
        }
    };
    let reason = {
        let shown = shown.clone();
        when(reason_visible, move || {
            field_row(
                "受阻原因",
                edit_field(
                    &shown,
                    TaskField::BlockedReason,
                    || String::from("受阻原因"),
                    "写下在等什么",
                    target_ids::TASK_BLOCKED_REASON.to_owned(),
                    None,
                ),
            )
        })
    };
    widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        field_row("状态", build_status(shown)),
        reason,
        field_row("优先级", build_priority(shown)),
        field_row("标签", build_tags(shown)),
    ))
}

pub(super) fn select_chip(status: Option<ProductTaskStatus>, label: &'static str) -> impl IntoView {
    widget(
        Stack::row(6.0)
            .align(AlignSpec::Center)
            .height(LengthSpec::Px(CHIP_HEIGHT_PX))
            .padding_xy(8.0, 0.0),
    )
    .children((
        status.map(status_glyph),
        widget(Text::new(label).nowrap(true)),
        widget(
            IconGlyph::new(tabler::CHEVRON_DOWN)
                .size(CHEVRON_PX)
                .role(SemanticColorRole::Muted)
                .decorative(),
        ),
    ))
}

fn build_status(shown: &Shown) -> impl IntoView + use<> {
    let shown = shown.clone();
    let editable = shown.editable;
    dynamic(
        {
            let status = shown.read(|task| Some(task.status));
            move || (status(), editable.get())
        },
        move |&(status, editable)| {
            let Some(status) = status else {
                return ().into_any();
            };
            if !editable {
                return widget(Stack::row(6.0).align(AlignSpec::Center))
                    .children((
                        status_glyph(status),
                        widget(Text::new(status_label(status))),
                    ))
                    .into_any();
            }
            let shown = shown.clone();
            bind_target(
                widget(
                    ActionMenu::new()
                        .trigger(status_label(status))
                        .accessible_name(format!("状态：{}", status_label(status)))
                        .trigger_kind(ButtonKind::Subtle)
                        .compact_trigger(true),
                )
                .trigger(select_chip(Some(status), status_label(status)))
                .with(move |menu| {
                    for &next in allowed_statuses(status) {
                        let shown = shown.clone();
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new(status_label(next))
                                    .leading(status_icon(next).0),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                send(
                                    cx,
                                    shown.change(TaskChange::SetStatus {
                                        status: next,
                                        blocked_reason: None,
                                    }),
                                );
                            }),
                            target_ids::task_status_choice_target_id(&format!("{next:?}")),
                        ));
                    }
                }),
                target_ids::TASK_STATUS,
            )
            .into_any()
        },
    )
}

fn build_priority(shown: &Shown) -> impl IntoView + use<> {
    let shown = shown.clone();
    let editable = shown.editable;
    dynamic(
        {
            let priority = shown.read(|task| Some(task.priority));
            move || (priority(), editable.get())
        },
        move |&(priority, editable)| {
            let Some(priority) = priority else {
                return ().into_any();
            };
            if !editable {
                return widget(Text::new(priority_label(priority))).into_any();
            }
            let shown = shown.clone();
            bind_target(
                widget(
                    ActionMenu::new()
                        .trigger(priority_label(priority))
                        .accessible_name(format!("优先级：{}", priority_label(priority)))
                        .trigger_kind(ButtonKind::Subtle)
                        .compact_trigger(true),
                )
                .trigger(select_chip(None, priority_label(priority)))
                .with(move |menu| {
                    for next in PRIORITIES {
                        let shown = shown.clone();
                        menu.add(bind_target(
                            widget(ActionMenuItem::new(priority_label(next)))
                                .bind(move |item| {
                                    item.mark = MenuItemMark::Radio(next == priority);
                                })
                                .on_cx(move |_, _: &Activate, cx| {
                                    if next != priority {
                                        send(
                                            cx,
                                            shown.change(TaskChange::Edit(TaskPatch {
                                                priority: Some(next),
                                                ..TaskPatch::default()
                                            })),
                                        );
                                    }
                                }),
                            target_ids::task_priority_choice_target_id(&format!("{next:?}")),
                        ));
                    }
                }),
                target_ids::TASK_PRIORITY,
            )
            .into_any()
        },
    )
}

fn build_tags(shown: &Shown) -> impl IntoView + use<> {
    let adding = signal(false);
    let editable = shown.editable;
    let tags = computed(shown.read(|task| task.tags.clone()));
    let chips = {
        let shown = shown.clone();
        each(tags, Clone::clone, move |tag| {
            let (shown, removed) = (shown.clone(), tag.clone());
            chip(Arc::<str>::from(tag))
                .bind(move |chip| {
                    chip.dismissible = editable.get();
                    chip.close_label = Some(Arc::from("移除标签"));
                })
                .on_cx(move |_, _: &ChipDismissed, cx| {
                    send(
                        cx,
                        ProjectPageMsg::RemoveTag {
                            task_id: shown.id.to_string(),
                            tag: removed.clone(),
                        },
                    );
                })
        })
    };
    let dispatcher = use_context::<DesktopDispatcher>();
    let store = shown.store;
    let shown = shown.clone();
    let input = when(
        move || adding.get() && editable.get(),
        move || {
            let (id, dispatcher) = (Arc::clone(&shown.id), dispatcher.clone());
            let (typed_id, cancel_id) = (Arc::clone(&id), Arc::clone(&id));
            bind_target(
                widget(Stack::row(0.0).width(LengthSpec::Px(TAG_INPUT_WIDTH_PX))),
                target_ids::TASK_NEW_TAG,
            )
            .children(
                inline_edit_field(untrack(|| {
                    let drafts = store.project_page().drafts();
                    let typed = drafts.with(|drafts| drafts.get(&*id)?.new_tag.clone());
                    typed.unwrap_or_default()
                }))
                .placeholder("新标签")
                .accessible_name("新标签")
                .on_change(move |tag| {
                    edit_draft(store, &typed_id, |draft| draft.new_tag = Some(tag));
                })
                .on_commit(move |_| {
                    adding.set(false);
                    if let Some(dispatcher) = &dispatcher {
                        let save = ProjectPageMsg::Save {
                            task_id: id.to_string(),
                            field: TaskField::NewTag,
                        };
                        dispatcher.dispatch(save.into());
                    }
                })
                .on_cancel(move || {
                    adding.set(false);
                    edit_draft(store, &cancel_id, |draft| draft.new_tag = None);
                }),
            )
        },
    )
    .otherwise(move || {
        when(
            move || editable.get(),
            move || {
                bind_target(
                    widget(IconButton::tool(tabler::PLUS, "添加标签"))
                        .on(move |_: &Activate| adding.set(true)),
                    target_ids::TASK_ADD_TAG,
                )
            },
        )
    });
    widget(
        Stack::row(5.0)
            .align(AlignSpec::Center)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Px(0.0))
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| layout.flex_wrap = FlexWrap::Wrap),
    )
    .children((chips, input))
}

fn build_description(shown: &Shown) -> impl IntoView + use<> {
    widget(
        Stack::column(4.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading(|| String::from("说明")),
        edit_field(
            shown,
            TaskField::Description,
            || String::from("说明"),
            "添加说明",
            target_ids::TASK_DESCRIPTION.to_owned(),
            None,
        ),
    ))
}

fn build_criteria(shown: &Shown) -> impl IntoView + use<> {
    let counts = shown.read(|task| (checked_criteria(task), task.completion_criteria.len()));
    let ids = computed(shown.read(|task| {
        let ids = task.completion_criteria.iter().map(|c| c.id.clone());
        ids.collect::<Vec<_>>()
    }));
    let rows = {
        let shown = shown.clone();
        each(ids, Clone::clone, move |id| build_criterion(&shown, id))
    };
    let adding = signal(false);
    let editable = shown.editable;
    let typed = {
        let (drafts, id) = (shown.store.project_page().drafts(), Arc::clone(&shown.id));
        move || {
            drafts.with(|drafts| {
                let draft = drafts.get(&*id);
                draft.is_some_and(|draft| draft.new_criterion.is_some())
            })
        }
    };
    let shown = shown.clone();
    let add = when(
        move || typed() || (adding.get() && editable.get()),
        move || {
            criterion_line(
                widget(
                    IconGlyph::new(tabler::PLUS)
                        .size(CHECK_PX)
                        .role(SemanticColorRole::Muted)
                        .decorative(),
                ),
                widget(
                    Stack::row(0.0)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .on(move |focus: &FocusWithinChanged| {
                    if !focus.focused {
                        adding.set(false);
                    }
                })
                .children(edit_field(
                    &shown,
                    TaskField::NewCriterion,
                    || String::from("新的完成条件"),
                    "写下怎样算完成",
                    target_ids::TASK_NEW_CRITERION.to_owned(),
                    Some(adding),
                )),
                (),
            )
        },
    )
    .otherwise(move || {
        when(
            move || editable.get(),
            move || {
                let mut row = ListItem::new("添加条件").role(ListItemRole::Button);
                row.gap = 9.0;
                row.style.control_padding_x = None;
                row.style.foreground = Some(SemanticColorRole::Muted);
                let layout = row.style.layout_mut();
                layout.width = Some(LengthSpec::Fill);
                layout.min_height = Some(LengthSpec::Px(CRITERION_HEIGHT_PX));
                layout.padding_left = Some(LengthSpec::Px(0.0));
                bind_target(
                    widget(row)
                        .leading(widget(
                            IconGlyph::new(tabler::PLUS)
                                .size(CHECK_PX)
                                .role(SemanticColorRole::Muted)
                                .decorative(),
                        ))
                        .on(move |_: &Activate| adding.set(true)),
                    target_ids::TASK_ADD_CRITERION,
                )
            },
        )
    });
    widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        section_heading(move || match counts() {
            (_, 0) => String::from("完成条件"),
            (checked, all) => format!("完成条件 · {checked} / {all}"),
        }),
        rows,
        add,
    ))
}

fn criterion_line(
    mark: impl IntoView,
    text: impl IntoView,
    tool: impl IntoView,
) -> El<Stack, impl IntoView> {
    widget(
        Stack::row(9.0)
            .align(AlignSpec::Start)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::row(0.0)
                .shrink(0.0)
                .align(AlignSpec::Center)
                .height(LengthSpec::Px(CRITERION_HEIGHT_PX)),
        )
        .children(mark),
        widget(
            Stack::column(0.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0))
                .padding_xy(0.0, (CRITERION_HEIGHT_PX - TEXT_LINE_PX) / 2.0),
        )
        .children(text),
        tool,
    ))
}

fn build_criterion(shown: &Shown, id: String) -> impl IntoView + use<> {
    let checked = {
        let id = id.clone();
        computed(shown.read(move |task| {
            let criterion = task.completion_criteria.iter().find(|c| c.id == id);
            criterion.is_some_and(|c| c.checked_at.is_some())
        }))
    };
    let text = {
        let id = id.clone();
        shown.read(move |task| saved_text(task, &TaskField::Criterion(id.clone())))
    };
    let position = {
        let id = id.clone();
        shown.read(move |task| {
            let position = task.completion_criteria.iter().position(|c| c.id == id);
            position.map_or(0, |position| position + 1)
        })
    };
    let refusals = shown.store.project_page().refusals();
    let editable = shown.editable;
    let hovered = signal(false);
    let focused = signal(false);
    let check = {
        let (shown, id) = (shown.clone(), id.clone());
        let check_target = target_ids::task_criterion_target_id(&id);
        // The text beside the box can be edited, so it cannot be the painted label of the box.
        let name = node_ref();
        let mut hidden = Text::new("").decorative();
        hidden.style.layout_mut().hidden = true;
        let check = bind_target(
            widget(Checkbox::new("", false).size(ControlSize::Small))
                .labelled_by(name)
                .bind(move |check| {
                    refusals.get();
                    check.checked = checked.get();
                })
                .disabled(move || !editable.get())
                .on_cx(move |_, event: &ToggleChanged, cx| {
                    send(
                        cx,
                        shown.change(TaskChange::SetCriterionChecked {
                            id: id.clone(),
                            checked: event.checked,
                        }),
                    );
                }),
            check_target,
        );
        (check, widget(hidden).value(text).node_ref(name))
    };
    let remove = {
        let (shown, id) = (shown.clone(), id.clone());
        let remove_target = target_ids::task_criterion_remove_target_id(&id);
        when(
            move || editable.get() && (hovered.get() || focused.get()),
            move || {
                let (shown, id) = (shown.clone(), id.clone());
                bind_target(
                    widget(IconButton::tool(tabler::X, "移除条件")).on_cx(
                        move |_, _: &Activate, cx| {
                            send(
                                cx,
                                shown.change(TaskChange::RemoveCriterion { id: id.clone() }),
                            );
                        },
                    ),
                    remove_target.clone(),
                )
            },
        )
    };
    let text_target = target_ids::task_criterion_text_target_id(&id);
    criterion_line(
        check,
        edit_field(
            shown,
            TaskField::Criterion(id),
            move || format!("完成条件 {}", position()),
            "",
            text_target,
            None,
        ),
        remove,
    )
    .on(move |hover: &PointerHoverChanged| hovered.set(hover.hovered))
    .on(move |focus: &FocusWithinChanged| focused.set(focus.focused))
}
