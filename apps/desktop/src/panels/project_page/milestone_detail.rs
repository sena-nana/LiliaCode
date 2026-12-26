use std::sync::Arc;

use lilia_contracts::{LocalDate, ProductMilestone, ProductMilestoneStatus, TaskId};
use lilia_product::{
    MilestoneChange, MilestoneOverview, MilestonePatch, accepts_tasks, allowed_milestone_statuses,
};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, Store, StorePath, button, callout, computed, dynamic, each, on_cleanup,
    untrack, use_context, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, IconButton, LengthSpec, PopoverAlignment,
    PopoverPlacement, SemanticColorRole, Stack, StatusTone, Text,
};

use super::date_field::{DateField, build_date_field};
use super::dependencies::{RelatedTask, related_task};
use super::milestone_note::build_note;
use super::milestones::{
    COMPLETABLE, build_marks, count_text, has_marks, has_only_cancelled, marks, no_tasks_text,
    progress_bar,
};
use super::parts::{
    EditableText, TextKind, column, conflict_note, deleted_note, detail_frame, detail_top,
    editable_text, field_row, row, section_heading, select_chip, unsaved_note,
};
use super::picker::{TaskPicker, build_task_picker};
use super::send;
use crate::messages::{MilestoneMsg, ProjectPageMsg};
use crate::store::{
    MilestoneDraft, MilestoneField, ProjectPageStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, edit_milestone_draft, milestone_status_label, overview_of,
    saved_milestone_text, tasks_of, tasks_to_join, today,
};
use crate::target_ids::{self, bind_target};
use crate::view::DesktopDispatcher;

/// One mounted detail always shows the same milestone.
#[derive(Clone)]
pub(super) struct Shown {
    pub store: Store<WorkbenchStore>,
    pub id: Arc<str>,
    pub today: Computed<LocalDate>,
    pub overview: Computed<Option<MilestoneOverview>>,
    /// The milestone is in the store and may be edited.
    pub editable: Computed<bool>,
}

impl Shown {
    fn read<T, F>(&self, read: F) -> impl Fn() -> T + Copy + 'static + use<T, F>
    where
        T: Default + 'static,
        F: Fn(&ProductMilestone) -> T + Copy + 'static,
    {
        let overview = self.overview;
        move || {
            overview
                .with(|shown| shown.as_ref().map(|shown| read(&shown.milestone)))
                .unwrap_or_default()
        }
    }

    fn change(&self, change: MilestoneChange) -> MilestoneMsg {
        MilestoneMsg::Change {
            id: self.id.to_string(),
            change,
        }
    }
}

pub(super) fn build_milestone(store: Store<WorkbenchStore>, id: &str) -> impl IntoView + use<> {
    let id: Arc<str> = Arc::from(id);
    let today = computed(move || today(store));
    let overview = {
        let id = Arc::clone(&id);
        computed(move || overview_of(store, &id, today.get()))
    };
    let editable = {
        let id = Arc::clone(&id);
        let milestones = store.project_page().milestones();
        computed(move || milestones.with(|all| all.iter().any(|one| one.id.as_str() == &*id)))
    };
    let shown = Shown {
        store,
        id,
        today,
        overview,
        editable,
    };
    // A field that goes away with the detail does not report that it lost the focus.
    if let Some(dispatcher) = use_context::<DesktopDispatcher>() {
        let left = shown.id.to_string();
        on_cleanup(move || dispatcher.dispatch(MilestoneMsg::Leave(left).into()));
    }
    detail_frame(
        "里程碑详情",
        detail_top((), build_menu(&shown), move |_| {
            store.project_page().selected_milestone().set(String::new())
        }),
        (
            edit_field(&shown, MilestoneField::Title, target_ids::MILESTONE_TITLE),
            build_notes(&shown),
            build_progress(&shown),
            build_fields(&shown),
            build_note(&shown),
            widget(column(4.0)).children((
                section_heading(|| String::from("说明")),
                edit_field(
                    &shown,
                    MilestoneField::Description,
                    target_ids::MILESTONE_DESCRIPTION,
                ),
            )),
            build_tasks(&shown),
            build_split(&shown),
        ),
    )
}

fn build_menu(shown: &Shown) -> impl IntoView + use<> {
    let id = Arc::clone(&shown.id);
    let editable = shown.editable;
    when(
        move || editable.get(),
        move || {
            let id = id.to_string();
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
                            send(cx, MilestoneMsg::Delete(id.clone()));
                        }),
                        target_ids::MILESTONE_DELETE,
                    ));
                }),
                target_ids::MILESTONE_MENU,
            )
        },
    )
}

#[derive(Clone)]
struct MilestoneText {
    shown: Shown,
    field: MilestoneField,
}

impl EditableText for MilestoneText {
    fn typed(&self) -> Option<String> {
        let drafts = self.shown.store.project_page().milestone_drafts();
        drafts.with(|drafts| {
            let draft = drafts.get(&*self.shown.id);
            draft.and_then(|draft| draft.text(self.field).cloned())
        })
    }

    fn saved(&self) -> String {
        let field = self.field;
        self.shown
            .overview
            .with(|shown| {
                let shown = shown.as_ref();
                shown.map(|shown| saved_milestone_text(&shown.milestone, field))
            })
            .unwrap_or_default()
    }

    fn set_typed(&self, text: Option<String>) {
        edit_milestone_draft(self.shown.store, &self.shown.id, |draft| {
            draft.set_text(self.field, text);
        });
    }

    fn save(&self) -> ProjectPageMsg {
        ProjectPageMsg::Milestone(MilestoneMsg::Save {
            id: self.shown.id.to_string(),
            field: self.field,
        })
    }

    fn is_editable(&self) -> bool {
        self.shown.editable.get()
    }
}

fn edit_field(shown: &Shown, field: MilestoneField, target: &'static str) -> impl IntoView + use<> {
    let (kind, name, placeholder) = match field {
        MilestoneField::Title => (TextKind::Title, "标题", "标题"),
        MilestoneField::Description => (TextKind::Paragraphs, "说明", "添加说明"),
    };
    let text = MilestoneText {
        shown: shown.clone(),
        field,
    };
    editable_text(
        text,
        kind,
        move || String::from(name),
        placeholder,
        target.to_owned(),
        None,
    )
}

/// What the user has to know or decide about the milestone before its content.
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
    let overview = shown.overview;
    let note = move || {
        let current = page
            .milestones()
            .with(|all| all.iter().find(|one| one.id.as_str() == &*id).cloned());
        let draft: Option<MilestoneDraft> = page
            .milestone_drafts()
            .with(|drafts| drafts.get(&*id).cloned());
        match (current, draft) {
            (None, Some(_)) => Note::Deleted,
            (Some(current), Some(draft)) if draft.conflicts_with(&current) => Note::Conflict {
                title: if page.changed_by_agent().with(|ids| ids.contains(&*id)) {
                    "这个里程碑刚被代理修改"
                } else {
                    "这个里程碑刚在别处被修改"
                },
                text: draft.conflict_text(&current),
            },
            (Some(_), Some(draft)) if draft.unsaved => Note::Unsaved(draft.unsaved_text()),
            (Some(_), _)
                if overview.with(|shown| shown.as_ref().is_some_and(|one| one.can_complete)) =>
            {
                Note::Complete
            }
            _ => Note::None,
        }
    };
    let id = Arc::clone(&shown.id);
    dynamic(note, move |note| {
        let (first, second) = (id.to_string(), id.to_string());
        let drop = move || ProjectPageMsg::Milestone(MilestoneMsg::DropEdits(second.clone()));
        match note {
            Note::None => ().into_any(),
            Note::Conflict { title, text } => conflict_note(
                title,
                text.clone(),
                move || ProjectPageMsg::Milestone(MilestoneMsg::KeepEdits(first.clone())),
                drop,
            )
            .into_any(),
            Note::Unsaved(text) => unsaved_note(
                text.clone(),
                move || ProjectPageMsg::Milestone(MilestoneMsg::SaveEdits(first.clone())),
                drop,
            )
            .into_any(),
            Note::Deleted => deleted_note("这个里程碑已被删除", drop).into_any(),
            Note::Complete => callout(tabler::CIRCLE_CHECK, StatusTone::Info, COMPLETABLE)
                .trailing(bind_target(
                    button("完成里程碑").kind(ButtonKind::Primary).on_cx(
                        move |_, _: &Activate, cx| {
                            send(cx, MilestoneMsg::Complete(first.clone()));
                        },
                    ),
                    target_ids::MILESTONE_COMPLETE,
                ))
                .into_any(),
        }
    })
}

fn build_progress(shown: &Shown) -> impl IntoView + use<> {
    let overview = shown.overview;
    let all_cancelled = has_only_cancelled(shown.store, shown.id.to_string(), overview);
    let bar = dynamic(
        move || {
            let counts = overview.with(|shown| shown.as_ref().and_then(|one| one.progress.counts));
            (counts, all_cancelled.get())
        },
        |&(counts, all_cancelled)| match counts {
            Some(counts) => widget(row(10.0))
                .children((
                    widget(progress_bar(counts))
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                    widget(
                        Text::new(count_text(counts))
                            .nowrap(true)
                            .color(SemanticColorRole::Muted),
                    ),
                ))
                .into_any(),
            None => widget(Text::new(no_tasks_text(all_cancelled)).color(SemanticColorRole::Muted))
                .into_any(),
        },
    );
    widget(column(8.0)).children((
        bar,
        when(
            move || overview.with(|shown| shown.as_ref().is_some_and(has_marks)),
            move || widget(row(6.0)).children(build_marks(overview, marks)),
        ),
    ))
}

fn build_fields(shown: &Shown) -> impl IntoView + use<> {
    let (start, due) = (
        computed(shown.read(|one| one.start_date)),
        computed(shown.read(|one| one.due_date)),
    );
    let dispatcher = use_context::<DesktopDispatcher>();
    let edit = {
        let shown = shown.clone();
        move |patch: MilestonePatch| {
            if let Some(dispatcher) = &dispatcher {
                let change = MilestoneChange::Edit(patch);
                dispatcher.dispatch(shown.change(change).into());
            }
        }
    };
    let (edit_start, edit_due) = (edit.clone(), edit);
    let dates = widget(row(8.0)).children((
        build_date_field(DateField {
            name: "开始日期",
            target: target_ids::MILESTONE_START,
            value: start,
            range: move || (None, untrack(|| due.get())),
            today: shown.today,
            alignment: PopoverAlignment::Start,
            editable: shown.editable,
            choose: move |date| {
                edit_start(MilestonePatch {
                    start_date: Some(date),
                    ..MilestonePatch::default()
                })
            },
        }),
        widget(Text::new("至").color(SemanticColorRole::Muted)),
        build_date_field(DateField {
            name: "截止日期",
            target: target_ids::MILESTONE_DUE,
            value: due,
            range: move || (untrack(|| start.get()), None),
            today: shown.today,
            alignment: PopoverAlignment::End,
            editable: shown.editable,
            choose: move |date| {
                edit_due(MilestonePatch {
                    due_date: Some(date),
                    ..MilestonePatch::default()
                })
            },
        }),
    ));
    widget(column(0.0)).children((
        field_row("状态", build_status(shown)),
        field_row("日期", dates),
    ))
}

fn build_status(shown: &Shown) -> impl IntoView + use<> {
    let shown = shown.clone();
    let (status, editable) = (shown.read(|one| Some(one.status)), shown.editable);
    dynamic(
        move || (status(), editable.get()),
        move |&(status, editable)| {
            let Some(status) = status else {
                return ().into_any();
            };
            let label = milestone_status_label(status);
            if !editable {
                return widget(Text::new(label)).into_any();
            }
            let shown = shown.clone();
            bind_target(
                widget(
                    ActionMenu::new()
                        .trigger(label)
                        .accessible_name(format!("状态：{label}"))
                        .trigger_kind(ButtonKind::Subtle)
                        .compact_trigger(true),
                )
                .trigger(select_chip((), label))
                .with(move |menu| {
                    for &next in allowed_milestone_statuses(status) {
                        let shown = shown.clone();
                        menu.add(bind_target(
                            widget(ActionMenuItem::new(milestone_status_label(next))).on_cx(
                                move |_, _: &Activate, cx| {
                                    let message = if next == ProductMilestoneStatus::Completed {
                                        MilestoneMsg::Complete(shown.id.to_string())
                                    } else {
                                        shown.change(MilestoneChange::SetStatus {
                                            status: next,
                                            despite_unfinished: false,
                                        })
                                    };
                                    send(cx, message);
                                },
                            ),
                            target_ids::milestone_status_choice_target_id(&format!("{next:?}")),
                        ));
                    }
                }),
                target_ids::MILESTONE_STATUS,
            )
            .into_any()
        },
    )
}

fn build_tasks(shown: &Shown) -> impl IntoView + use<> {
    let store = shown.store;
    let tasks = store.project_page().tasks();
    let rows = {
        let id = Arc::clone(&shown.id);
        computed(move || {
            tasks.with(|tasks| {
                let mut own: Vec<_> = tasks_of(&id, tasks).collect();
                super::list::sort_as_listed(&mut own);
                let mut rows: Vec<RelatedTask> = own
                    .into_iter()
                    .map(|task| RelatedTask::with_waiting(task, tasks))
                    .collect();
                // What is finished comes first, as in the bar above.
                rows.sort_by_key(|row| !row.is_done());
                rows
            })
        })
    };
    let open = shown.read(accepts_tasks);
    let editable = shown.editable;
    let picker = {
        let id = Arc::clone(&shown.id);
        when(
            move || editable.get() && open(),
            move || {
                let (searched, joined) = (Arc::clone(&id), Arc::clone(&id));
                build_task_picker(TaskPicker {
                    label: "添加任务",
                    target: target_ids::MILESTONE_ADD_TASK,
                    choices: move |search: &str| tasks_to_join(store, &searched, search),
                    choose: move |task: TaskId| ProjectPageMsg::JoinMilestone {
                        task_id: task.as_str().to_owned(),
                        milestone: milestone_id(&joined),
                    },
                })
            },
        )
    };
    let id = Arc::clone(&shown.id);
    let list = each(rows, Clone::clone, move |task| {
        let (id, removed) = (Arc::clone(&id), task.id.clone());
        let label = format!("移出里程碑：{}", task.title);
        let target = target_ids::milestone_task_remove_target_id(&task.id);
        // An archived task takes no changes.
        let can_leave = !task.archived;
        let remove = when(
            move || editable.get() && can_leave,
            move || {
                let (id, removed) = (Arc::clone(&id), removed.clone());
                bind_target(
                    widget(IconButton::tool(tabler::X, label.clone())).on_cx(
                        move |_, _: &Activate, cx| {
                            send(
                                cx,
                                ProjectPageMsg::LeaveMilestone {
                                    task_id: removed.clone(),
                                    milestone: milestone_id(&id),
                                },
                            );
                        },
                    ),
                    target.clone(),
                )
            },
        );
        widget(row(4.0)).children((related_task(store, task), remove))
    });
    widget(column(0.0)).children((
        widget(row(0.0)).children((
            section_heading(move || match rows.with(Vec::len) {
                0 => String::from("任务"),
                count => format!("任务 · {count}"),
            }),
            widget(Stack::spacer()),
            picker,
        )),
        list,
    ))
}

fn milestone_id(id: &str) -> lilia_contracts::MilestoneId {
    lilia_contracts::MilestoneId::new(id).expect("a stored milestone has an id")
}

fn build_split(shown: &Shown) -> impl IntoView + use<> {
    let starting = shown.store.project_page().starting();
    let id = Arc::clone(&shown.id);
    let open = shown.read(accepts_tasks);
    let editable = shown.editable;
    when(
        move || editable.get() && open(),
        move || {
            let (own, opened) = (Arc::clone(&id), Arc::clone(&id));
            widget(Stack::row(0.0)).children(bind_target(
                button("让代理拆解任务")
                    .kind(ButtonKind::Subtle)
                    .icon(tabler::MESSAGE)
                    .disabled(move || starting.with(|ids| ids.contains(&*own)))
                    .on_cx(move |_, _: &Activate, cx| {
                        send(cx, MilestoneMsg::SplitIntoTasks(opened.to_string()));
                    }),
                target_ids::MILESTONE_SPLIT,
            ))
        },
    )
}
