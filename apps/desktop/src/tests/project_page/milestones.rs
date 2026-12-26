use lilia_contracts::{LocalDate, MilestoneId, ProductMilestone, ProductMilestoneStatus};
use lilia_product::{MilestoneChange, MilestonePatch, NewMilestone, NewMilestoneNote, note_basis};
use nana_ui::runtime::{
    DateChanged, DateCursorMoved, DatePicker, SegmentedOption, SegmentedOptionChosen,
};
use nana_ui_core::CivilDate;

use super::*;
use crate::messages::MilestoneMsg;
use crate::store::{
    MilestoneField, NewMilestoneDraftStoreFields, ProjectPageView, overview_of, today,
};

fn day(text: &str) -> LocalDate {
    text.parse().unwrap()
}

fn set_milestone_status(status: ProductMilestoneStatus) -> MilestoneChange {
    MilestoneChange::SetStatus {
        status,
        despite_unfinished: false,
    }
}

fn describe(text: &str) -> MilestoneChange {
    MilestoneChange::Edit(MilestonePatch {
        description: Some(Some(text.into())),
        ..MilestonePatch::default()
    })
}

impl Page {
    pub(super) fn milestone_command(
        &mut self,
        actor: Actor,
        command: ProductCommand,
    ) -> Option<ProductMilestone> {
        let service = self.service();
        let key = uuid::Uuid::new_v4().to_string();
        let mut meta =
            ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
        meta.actor = Some(actor);
        if let ProductCommand::ChangeMilestone { id, .. } = &command {
            meta.expected_revision = Some(self.milestone(id).revision.into());
        }
        let outcome = service.execute(&meta, &command).unwrap();
        outcome.milestone().cloned()
    }

    pub(super) fn add_milestone(
        &mut self,
        title: &str,
        edit: impl FnOnce(&mut NewMilestone),
    ) -> ProductMilestone {
        let mut new = NewMilestone::new(self.project.clone(), title);
        edit(&mut new);
        let command = ProductCommand::CreateMilestone(new);
        let milestone = self.milestone_command(Actor::User, command).unwrap();
        self.desk.send(ProjectPageMsg::Reload);
        milestone
    }

    /// A change of an agent, as the event log reports it to the window.
    pub(super) fn agent_changes(&mut self, id: &MilestoneId, change: MilestoneChange) {
        let session = AgentSessionRef::new("another").unwrap();
        let command = ProductCommand::ChangeMilestone {
            id: id.clone(),
            change,
        };
        self.milestone_command(Actor::Agent { session }, command);
        let changed = vec![(id.as_str().to_owned(), true)];
        self.desk.send(ProjectPageMsg::Changed(changed));
    }

    /// Writes a note from what is stored, as an agent does in a new conversation. Returns that.
    pub(super) fn note(&mut self, milestone: &ProductMilestone, text: &str) -> ConversationId {
        let service = self.service();
        let conversation = self.with_harness(|harness| {
            let created = harness.create_conversation(Some(&self.project), "看看进展");
            created.unwrap().id
        });
        let tasks = service.tasks_in_project(&self.project).unwrap();
        let session = AgentSessionRef::new("another").unwrap();
        let note = NewMilestoneNote {
            milestone_id: milestone.id.clone(),
            text: text.into(),
            basis: note_basis(&self.milestone(&milestone.id), &tasks),
            conversation: conversation.clone(),
        };
        self.milestone_command(
            Actor::Agent { session },
            ProductCommand::SaveMilestoneNote(note),
        );
        // The window learns of the conversation when it is opened.
        self.desk
            .app
            .select_conversation(
                WindowId::PRIMARY,
                self.desk.document.context_mut(),
                conversation.as_str(),
            )
            .unwrap();
        self.show();
        self.show_milestone(milestone);
        let changed = vec![(milestone.id.as_str().to_owned(), true)];
        self.desk.send(ProjectPageMsg::Changed(changed));
        self.handle_program_messages();
        conversation
    }

    pub(super) fn milestones(&self) -> Vec<ProductMilestone> {
        self.service().milestones_in_project(&self.project).unwrap()
    }

    pub(super) fn milestone(&self, id: &MilestoneId) -> ProductMilestone {
        let mut all = self.milestones().into_iter();
        all.find(|one| &one.id == id).unwrap()
    }

    pub(super) fn titles(&self) -> Vec<String> {
        self.milestones().into_iter().map(|one| one.title).collect()
    }

    pub(super) fn show_milestone(&mut self, milestone: &ProductMilestone) {
        self.desk
            .send(MilestoneMsg::Select(milestone.id.as_str().to_owned()));
        self.handle_program_messages();
    }

    pub(super) fn click(&mut self, target: &str) {
        self.desk.click(target);
        self.handle_program_messages();
    }

    pub(super) fn add_to(&mut self, title: &str, milestone: &ProductMilestone) -> ProductTask {
        self.add(title, |task| task.milestone_id = Some(milestone.id.clone()))
    }

    pub(super) fn overdue(&self, milestone: &ProductMilestone) -> Option<u32> {
        let store = self.desk.store();
        let shown = overview_of(store, milestone.id.as_str(), today(store)).unwrap();
        shown.overdue_days
    }
}

fn row(milestone: &ProductMilestone) -> String {
    target_ids::milestone_row_target_id(milestone.id.as_str())
}

#[test]
fn a_milestone_is_created_with_dates_and_opened() {
    let mut page = Page::open();
    page.desk
        .emit::<SegmentedOption, _>(target_ids::MILESTONES_TAB, SegmentedOptionChosen);
    page.handle_program_messages();
    page.click(target_ids::MILESTONES_NEW);
    page.type_into(target_ids::NEW_MILESTONE_TITLE, "阶段 2");
    page.click(target_ids::NEW_MILESTONE_DUE);
    assert!(!page.is_shown(target_ids::DATE_CLEAR));
    let date = CivilDate::new(2027, 3, 9).unwrap();
    page.desk
        .emit::<DatePicker, _>(target_ids::DATE_PICKER, DateChanged { date });
    page.handle_program_messages();
    assert!(!page.is_shown(target_ids::DATE_PICKER));
    assert!(page.is_focused(target_ids::NEW_MILESTONE_DUE));
    page.click(target_ids::NEW_MILESTONE_CREATE);
    let created = page.milestones().remove(0);
    assert_eq!(created.title, "阶段 2");
    assert_eq!(created.due_date, Some(day("2027-03-09")));
    let store = page.desk.store().project_page();
    assert_eq!(
        store.selected_milestone().get_untracked(),
        created.id.as_str()
    );
    assert!(!store.new_milestone_open().get_untracked());
    assert!(store.new_milestone().title().get_untracked().is_empty());
}

#[test]
fn a_day_of_another_month_is_the_one_that_was_clicked() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |new| {
        new.start_date = Some(day("2027-01-10"));
        new.due_date = Some(day("2027-01-31"));
    });
    page.show_milestone(&milestone);
    page.click(target_ids::MILESTONE_DUE);
    let moved = DateCursorMoved {
        year: 2027,
        month: 2,
    };
    page.desk
        .emit::<DatePicker, _>(target_ids::DATE_PICKER, moved);
    page.handle_program_messages();
    let day_button = |page: &Page, wanted: CivilDate| {
        let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let context = page.desk.document.context();
        let node = session
            .targets
            .mounted_node_id(context.world(), target_ids::DATE_PICKER)
            .unwrap();
        let picker = Entity::<DatePicker>::from_stable_id(node);
        context
            .read(picker, |picker| {
                let at = picker.grid().cells().position(|cell| cell.date == wanted);
                picker.slots().days[at.unwrap()]
            })
            .unwrap()
    };
    let wanted = CivilDate::new(2027, 2, 17).unwrap();
    let button = day_button(&page, wanted);
    let cx = page.desk.document.context_mut();
    cx.update_component(
        Entity::<nana_ui::runtime::Button>::from_stable_id(button),
        |_, cx| cx.emit(nana_ui::runtime::Activate),
    )
    .unwrap();
    page.handle_program_messages();
    let due = page.milestone(&milestone.id).due_date;
    assert_eq!(due, Some(day("2027-02-17")));
    assert!(page.is_focused(target_ids::MILESTONE_DUE));

    // The keyboard goes on from the chosen day.
    page.click(target_ids::MILESTONE_DUE);
    page.desk.layout();
    let focused = {
        let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let world = page.desk.document.context().world();
        world.focused(session.document)
    };
    assert_eq!(focused, Some(day_button(&page, wanted)));
    page.route("Escape", false);
    assert!(!page.is_shown(target_ids::DATE_PICKER));
    assert!(page.is_focused(target_ids::MILESTONE_DUE));
    page.click(target_ids::MILESTONE_DUE);
    page.click(target_ids::DATE_CLEAR);
    assert_eq!(page.milestone(&milestone.id).due_date, None);
}

#[test]
fn completing_asks_about_open_tasks_and_changes_none_of_them() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    let task = page.add_to("统一写入入口", &milestone);
    page.show_milestone(&milestone);
    let choose = |page: &mut Page| {
        page.click(target_ids::MILESTONE_STATUS);
        page.click(&target_ids::milestone_status_choice_target_id("Completed"));
    };
    let status_of = |page: &Page| page.milestone(&milestone.id).status;
    page.desk.send(MilestoneMsg::Change {
        id: milestone.id.as_str().to_owned(),
        change: set_milestone_status(ProductMilestoneStatus::Active),
    });
    choose(&mut page);
    page.click(target_ids::COMPLETE_EARLY_CANCEL);
    assert_eq!(status_of(&page), ProductMilestoneStatus::Active);
    choose(&mut page);
    page.click(target_ids::COMPLETE_EARLY_CONFIRM);
    assert_eq!(status_of(&page), ProductMilestoneStatus::Completed);
    assert_eq!(page.task(&task.id), task);
    // A closed milestone takes no tasks and is not split up.
    assert!(!page.is_shown(target_ids::MILESTONE_ADD_TASK));
    assert!(!page.is_shown(target_ids::MILESTONE_SPLIT));
}

#[test]
fn a_task_opened_meanwhile_is_asked_about_as_well() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    let task = page.add_to("统一写入入口", &milestone);
    page.change(&task.id, status(ProductTaskStatus::InProgress));
    page.change(&task.id, status(ProductTaskStatus::Done));
    page.show_milestone(&milestone);
    assert!(page.is_shown(target_ids::MILESTONE_COMPLETE));
    // The window has not heard of this task yet.
    let mut late = NewTask::new(page.project.clone(), "晚到的任务");
    late.milestone_id = Some(milestone.id.clone());
    run(
        &page.service(),
        Actor::User,
        None,
        ProductCommand::CreateTask(late),
    );
    page.click(target_ids::MILESTONE_COMPLETE);
    let asked = page.desk.store().project_page().complete_early();
    assert_eq!(
        asked.get_untracked().as_deref(),
        Some(milestone.id.as_str())
    );
    assert_eq!(page.milestone(&milestone.id).status, milestone.status);
}

#[test]
fn the_order_changes_by_keyboard_and_stays_after_a_restart() {
    let mut page = Page::open();
    let first = page.add_milestone("甲", |_| {});
    page.add_milestone("乙", |_| {});
    let third = page.add_milestone("丙", |_| {});
    page.show_milestone(&first);
    assert_eq!(page.titles(), ["甲", "乙", "丙"]);
    let focus = |page: &mut Page, milestone: &ProductMilestone| {
        page.desk.layout();
        let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let (document, world) = (session.document, page.desk.document.context().world());
        let node = session
            .targets
            .mounted_node_id(world, &row(milestone))
            .unwrap();
        page.desk
            .document
            .context_mut()
            .focus_node(document, node)
            .unwrap();
    };
    focus(&mut page, &first);
    page.route("ArrowDown", true);
    assert_eq!(page.titles(), ["乙", "甲", "丙"]);
    assert!(page.is_focused(&row(&first)));
    page.route("ArrowDown", true);
    assert_eq!(page.titles(), ["乙", "丙", "甲"]);
    focus(&mut page, &third);
    page.route("ArrowUp", true);
    assert_eq!(page.titles(), ["丙", "乙", "甲"]);
    assert_eq!(page.restart().titles(), ["丙", "乙", "甲"]);
}

#[test]
fn text_of_a_milestone_is_kept_until_the_user_decides() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    page.show_milestone(&milestone);
    page.type_into(target_ids::MILESTONE_TITLE, "阶段二");
    page.leave_field();
    assert_eq!(page.milestone(&milestone.id).title, "阶段二");

    page.type_into(target_ids::MILESTONE_DESCRIPTION, "我的说明");
    page.agent_changes(&milestone.id, describe("代理的说明"));
    page.leave_field();
    let saved = |page: &Page| page.milestone(&milestone.id).description;
    assert_eq!(saved(&page).as_deref(), Some("代理的说明"));
    page.click(target_ids::TASK_KEEP_EDITS);
    assert_eq!(saved(&page).as_deref(), Some("我的说明"));

    page.type_into(target_ids::MILESTONE_DESCRIPTION, "没存的说明");
    page.agent_changes(&milestone.id, MilestoneChange::Delete);
    let store = page.desk.store().project_page();
    let kept = store.milestone_drafts().with(|drafts| {
        let draft = drafts.get(milestone.id.as_str());
        draft.and_then(|draft| draft.text(MilestoneField::Description).cloned())
    });
    assert_eq!(kept.as_deref(), Some("没存的说明"));
    page.click(target_ids::TASK_DROP_EDITS);
    assert!(store.selected_milestone().get_untracked().is_empty());
}

#[test]
fn text_is_saved_when_another_milestone_is_opened() {
    let mut page = Page::open();
    let first = page.add_milestone("甲", |_| {});
    let second = page.add_milestone("乙", |_| {});
    page.show_milestone(&first);
    page.type_into(target_ids::MILESTONE_DESCRIPTION, "说明");
    page.show_milestone(&second);
    let saved = page.milestone(&first.id).description;
    assert_eq!(saved.as_deref(), Some("说明"));
}

#[test]
fn tasks_join_and_leave_from_both_sides() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    let other = page.add_milestone("阶段 3", |_| {});
    let task = page.add_to("统一写入入口", &other);
    let loose = page.add("固定字段名", |_| {});
    let of = |page: &Page, task: &ProductTask| page.task(&task.id).milestone_id;
    page.show_milestone(&milestone);
    page.click(target_ids::MILESTONE_ADD_TASK);
    let choice = target_ids::task_dependency_choice_target_id(task.id.as_str());
    assert!(page.name(&choice).contains("阶段 3"));
    page.click(&choice);
    assert_eq!(of(&page, &task), Some(milestone.id.clone()));
    assert!(page.is_focused(target_ids::MILESTONE_ADD_TASK));
    page.click(&target_ids::milestone_task_remove_target_id(
        task.id.as_str(),
    ));
    assert_eq!(of(&page, &task), None);

    page.select(&loose);
    page.show_tab(ProjectPageView::Tasks);
    page.click(target_ids::TASK_MILESTONE);
    page.click(&target_ids::task_milestone_choice_target_id(
        milestone.id.as_str(),
    ));
    assert_eq!(of(&page, &loose), Some(milestone.id.clone()));

    let shown = |page: &Page, task: &ProductTask| {
        page.is_shown(&target_ids::task_row_target_id(task.id.as_str()))
    };
    page.click(target_ids::TASKS_MILESTONE_FILTER);
    page.click(&target_ids::tasks_milestone_filter_choice_target_id(
        milestone.id.as_str(),
    ));
    assert!(shown(&page, &loose) && !shown(&page, &task));

    // From the milestone a task opens on the page of tasks.
    page.show_milestone(&milestone);
    page.click(&target_ids::task_related_target_id(loose.id.as_str()));
    assert_eq!(page.tab(), ProjectPageView::Tasks);
}

#[test]
fn every_one_of_many_milestones_can_be_filtered_by_and_given_to_a_task() {
    let mut page = Page::open();
    let closed = page.add_milestone("已经结束的", |_| {});
    for next in [
        ProductMilestoneStatus::Active,
        ProductMilestoneStatus::Completed,
    ] {
        page.desk.send(MilestoneMsg::Change {
            id: closed.id.as_str().to_owned(),
            change: set_milestone_status(next),
        });
    }
    let open: Vec<_> = (1..60)
        .map(|index| page.add_milestone(&format!("第 {index} 步"), |_| {}))
        .collect();
    let last = &open[58];
    let task = page.add_to("统一写入入口", last);
    let filter = |one: &ProductMilestone| {
        target_ids::tasks_milestone_filter_choice_target_id(one.id.as_str())
    };
    let chosen = |page: &Page| {
        let filter = page.desk.store().project_page().milestone_filter();
        filter.get_untracked()
    };

    page.click(target_ids::TASKS_MILESTONE_FILTER);
    assert!(page.is_in_view(&filter(&open[0])));
    assert!(!page.is_in_view(&filter(&closed)));
    // Everything, then the open ones, then the closed one.
    for _ in 0..60 {
        page.press("ArrowDown");
        page.desk.layout();
    }
    assert!(page.is_in_view(&filter(&closed)));
    page.press("ArrowUp");
    page.desk.layout();
    assert!(page.is_in_view(&filter(last)));
    page.press("Enter");
    assert_eq!(chosen(&page).as_deref(), Some(last.id.as_str()));
    assert!(page.is_focused(target_ids::TASKS_MILESTONE_FILTER));

    // It opens at the chosen one, and what it is opened for is not lost by accident.
    page.click(target_ids::TASKS_MILESTONE_FILTER);
    assert!(page.is_in_view(&filter(last)));
    page.press("Enter");
    assert_eq!(chosen(&page).as_deref(), Some(last.id.as_str()));
    page.click(target_ids::TASKS_MILESTONE_FILTER);
    page.type_text("结束");
    page.press("Enter");
    assert_eq!(chosen(&page).as_deref(), Some(closed.id.as_str()));
    page.click(target_ids::TASKS_MILESTONE_FILTER);
    page.click(&target_ids::tasks_milestone_filter_choice_target_id("none"));
    assert_eq!(chosen(&page), None);

    page.select(&task);
    let given = |one: &str| target_ids::task_milestone_choice_target_id(one);
    page.click(target_ids::TASK_MILESTONE);
    assert!(page.is_in_view(&given(last.id.as_str())));
    assert!(!page.is_shown(&given(closed.id.as_str())));
    page.type_text("第 42");
    page.press("Enter");
    let own = |page: &Page| page.task(&task.id).milestone_id;
    assert_eq!(own(&page), Some(open[41].id.clone()));
    assert!(page.is_focused(target_ids::TASK_MILESTONE));
    // Its own one stays the choice after it ended.
    page.desk.send(MilestoneMsg::Change {
        id: open[41].id.as_str().to_owned(),
        change: set_milestone_status(ProductMilestoneStatus::Cancelled),
    });
    page.click(target_ids::TASK_MILESTONE);
    page.press("Enter");
    assert_eq!(own(&page), Some(open[41].id.clone()));
    page.click(target_ids::TASK_MILESTONE);
    page.click(&given("none"));
    assert_eq!(own(&page), None);
}

#[test]
fn a_new_order_does_not_stand_against_what_is_typed() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    let other = page.add_milestone("阶段 3", |_| {});
    let behind = |after: &ProductMilestone| MilestoneChange::Reorder {
        after: Some(after.id.clone()),
    };
    page.show_milestone(&milestone);
    page.type_into(target_ids::MILESTONE_DESCRIPTION, "我的说明");
    page.agent_changes(&milestone.id, behind(&other));
    assert!(!page.is_shown(target_ids::TASK_KEEP_EDITS));
    page.leave_field();
    let saved = |page: &Page| page.milestone(&milestone.id).description;
    assert_eq!(saved(&page).as_deref(), Some("我的说明"));

    // The window has not heard of the new order yet.
    page.type_into(target_ids::MILESTONE_DESCRIPTION, "新的说明");
    let session = AgentSessionRef::new("another").unwrap();
    page.milestone_command(
        Actor::Agent { session },
        ProductCommand::ChangeMilestone {
            id: milestone.id.clone(),
            change: MilestoneChange::Reorder { after: None },
        },
    );
    page.leave_field();
    assert_eq!(saved(&page).as_deref(), Some("新的说明"));
    assert!(!page.is_shown(target_ids::TASK_KEEP_EDITS));
}

#[test]
fn the_dates_of_a_deleted_milestone_open_no_calendar() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |new| new.due_date = Some(day("2027-03-09")));
    page.show_milestone(&milestone);
    page.type_into(target_ids::MILESTONE_DESCRIPTION, "没存的说明");
    page.click(target_ids::MILESTONE_DUE);
    assert!(page.is_shown(target_ids::DATE_PICKER));
    page.agent_changes(&milestone.id, MilestoneChange::Delete);
    page.handle_program_messages();
    assert!(!page.is_shown(target_ids::DATE_PICKER));
    assert!(!page.is_shown(target_ids::MILESTONE_DUE));
    assert!(!page.is_shown(target_ids::MILESTONE_START));
}

#[test]
fn the_calendar_opens_where_a_day_can_be_chosen() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |new| new.due_date = Some(day("2020-02-05")));
    page.show_milestone(&milestone);
    page.click(target_ids::MILESTONE_START);
    let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
    let context = page.desk.document.context();
    let node = session
        .targets
        .mounted_node_id(context.world(), target_ids::DATE_PICKER)
        .unwrap();
    let picker = Entity::<DatePicker>::from_stable_id(node);
    let offers = context
        .read(picker, |picker| {
            picker
                .grid()
                .cells()
                .any(|cell| picker.selectable(cell.date))
        })
        .unwrap();
    assert!(offers);
}

#[test]
fn deleting_tells_of_text_that_goes_with_the_milestone() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    page.show_milestone(&milestone);
    let asked = |page: &mut Page| {
        let id = milestone.id.as_str().to_owned();
        page.desk.send(MilestoneMsg::Delete(id));
        let message = page.desk.store().shell().confirm_message().get_untracked();
        page.click(target_ids::CONFIRM_DIALOG_CANCEL);
        message
    };
    assert!(!asked(&mut page).contains("没保存"));
    page.type_into(target_ids::MILESTONE_DESCRIPTION, "我的说明");
    page.agent_changes(&milestone.id, describe("代理的说明"));
    page.leave_field();
    let message = asked(&mut page);
    assert!(message.contains("说明") && !message.contains("标题"));
}

#[test]
fn a_change_that_arrives_while_the_deletion_is_asked_for_stays() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    page.show_milestone(&milestone);
    let id = milestone.id.as_str().to_owned();
    page.desk.send(MilestoneMsg::Delete(id));
    page.agent_changes(&milestone.id, describe("代理的说明"));
    page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    let kept = page.milestones();
    assert_eq!(kept[0].description.as_deref(), Some("代理的说明"));
}

#[test]
fn deleting_a_milestone_keeps_its_tasks_and_what_is_typed_for_them() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    let task = page.add_to("统一写入入口", &milestone);
    page.select(&task);
    page.type_into(target_ids::TASK_DESCRIPTION, "写到一半");
    page.desk
        .send(MilestoneMsg::Delete(milestone.id.as_str().to_owned()));
    assert!(page.asks());
    page.desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    page.handle_program_messages();
    assert!(page.milestones().is_empty());
    assert_eq!(page.task(&task.id).milestone_id, None);
    // The deletion was the user's own, so nothing is left to decide.
    page.leave_field();
    let saved = page.task(&task.id).description;
    assert_eq!(saved.as_deref(), Some("写到一半"));
}

#[test]
fn splitting_opens_a_conversation_and_sends_nothing() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    page.add_to("统一写入入口", &milestone);
    page.show_milestone(&milestone);
    page.type_into(target_ids::MILESTONE_DESCRIPTION, "写入只经过一个入口");
    page.click(target_ids::MILESTONE_SPLIT);
    let composer = page.desk.store().conversation().composer();
    let prompt = composer.draft_prompt().get_untracked();
    assert!(prompt.contains("写入只经过一个入口") && prompt.contains("统一写入入口"));
    let conversation = ConversationId::new(page.desk.active()).unwrap();
    let messages =
        page.with_harness(|harness| harness.conversation_messages(&conversation).unwrap());
    assert!(messages.is_empty());
}

#[test]
fn a_note_says_what_it_rests_on_and_when_it_no_longer_fits() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    page.show_milestone(&milestone);
    // There is nothing to explain yet.
    assert!(!page.is_shown(target_ids::MILESTONE_NOTE_ASK));
    let task = page.add_to("统一写入入口", &milestone);
    let gone = page.add_to("旧的调用", &milestone);
    page.handle_program_messages();
    assert!(page.is_shown(target_ids::MILESTONE_NOTE_ASK));
    assert!(!page.is_shown(target_ids::MILESTONE_NOTE_BASIS));

    let source = page.note(&milestone, "还差两项。");
    assert!(!page.is_shown(target_ids::MILESTONE_NOTE_ASK));
    page.click(target_ids::MILESTONE_NOTE_BASIS);
    let noted = |task: &ProductTask| target_ids::milestone_note_task_target_id(task.id.as_str());
    assert!(page.is_shown(&noted(&task)) && page.is_shown(&noted(&gone)));

    page.agent(&gone.id, TaskChange::Delete);
    page.handle_program_messages();
    assert!(page.is_shown(target_ids::MILESTONE_NOTE_ASK));
    assert_eq!(page.name(&noted(&gone)), "旧的调用，已删除");

    page.click(target_ids::MILESTONE_NOTE_SOURCE);
    assert_eq!(page.desk.active(), source.as_str());
    page.show();
    page.show_milestone(&milestone);
    page.click(target_ids::MILESTONE_NOTE_BASIS);
    page.click(&noted(&task));
    assert_eq!(page.tab(), ProjectPageView::Tasks);
    let selected = page.desk.store().project_page().selected();
    assert_eq!(selected.get_untracked(), task.id.as_str());
}

#[test]
fn asking_for_a_note_opens_a_conversation_and_sends_nothing() {
    let mut page = Page::open();
    let milestone = page.add_milestone("阶段 2", |_| {});
    page.add_to("统一写入入口", &milestone);
    page.show_milestone(&milestone);
    page.click(target_ids::MILESTONE_NOTE_ASK);
    let composer = page.desk.store().conversation().composer();
    let prompt = composer.draft_prompt().get_untracked();
    assert!(prompt.contains("阶段 2") && prompt.contains("进展"));
    let conversation = ConversationId::new(page.desk.active()).unwrap();
    let messages =
        page.with_harness(|harness| harness.conversation_messages(&conversation).unwrap());
    assert!(messages.is_empty());
    assert!(
        page.service()
            .milestone_notes(&page.project)
            .unwrap()
            .is_empty()
    );
}

/// Set `LILIA_PROJECT_PAGE_SNAPSHOT_DIR` to keep the images.
#[test]
fn notes_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open();
    let milestone = page.add_milestone("统一写入", |new| {
        new.description = Some("界面、代理和自动化都从同一个入口修改任务。".into());
    });
    let long = "让每一个仍在直接写入数据库的旧调用方都改用新的统一写入入口并补上测试";
    let tasks =
        ["修复主干测试", "桌面与服务互斥", long].map(|title| page.add_to(title, &milestone));
    page.show_milestone(&milestone);
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let mut shot = |page: &mut Page, step: &str| {
        for (theme_name, theme) in [
            ("dark", ThemeAppearance::Dark),
            ("light", ThemeAppearance::Light),
        ] {
            page.desk
                .document
                .context_mut()
                .set_theme_tokens(builtin_theme_arc(theme))
                .unwrap();
            for width in [1280, 560] {
                page.desk.viewport = Size::new(width, 800);
                page.handle_program_messages();
                page.desk.layout();
                snapshot(
                    &mut page.desk,
                    &mut snapshots,
                    "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                    &format!("note-{step}-{theme_name}-{width}"),
                );
            }
        }
    };
    shot(&mut page, "none");
    page.note(
        &milestone,
        "写入入口已经合并，剩下的工作都在等“桌面与服务互斥”。\n\n它解决之后，另外两项可以同时进行。",
    );
    page.click(target_ids::MILESTONE_NOTE_BASIS);
    shot(&mut page, "current");
    page.agent(&tasks[0].id, TaskChange::Delete);
    page.handle_program_messages();
    if !page.is_shown(target_ids::MILESTONE_NOTE_SOURCE) {
        page.click(target_ids::MILESTONE_NOTE_BASIS);
    }
    shot(&mut page, "outdated");
}

#[test]
fn a_milestone_becomes_overdue_when_the_day_ends() {
    let mut page = Page::open();
    let now = page.desk.store().shell().now_unix_ms();
    let start = now.get_untracked();
    let due = today(page.desk.store());
    let milestone = page.add_milestone("阶段 2", |new| new.due_date = Some(due));
    page.show_milestone(&milestone);
    assert_eq!(page.overdue(&milestone), None);
    assert!(!page.name(&row(&milestone)).contains("超期"));
    now.set(start + 24 * 60 * 60 * 1000);
    assert!(page.name(&row(&milestone)).contains("已超期 1 天"));
}

#[test]
fn milestones_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open();
    let now = page.desk.store().shell().now_unix_ms();
    now.set(1_790_000_000_000); // 2026-09-21
    let main = page.add_milestone("阶段 2：统一任务写入", |new| {
        new.description = Some("所有修改走同一个入口，旧的直接写入全部移除。".into());
        new.start_date = Some(day("2026-09-01"));
        new.due_date = Some(day("2026-09-18"));
    });
    let long = "让每一个仍在直接写入数据库的旧调用方都改用新的统一写入入口并补上测试";
    let ready = page.add_milestone(long, |new| new.due_date = Some(day("2027-12-31")));
    let planned = page.add_milestone("阶段 4：自动化", |_| {});
    let done = page.add_milestone("阶段 1：任务与会话拆分", |new| {
        new.due_date = Some(day("2026-08-15"))
    });
    page.add_milestone("多账号", |_| {});
    let first = page.add_to("后台任务统一入口", &main);
    let blocked = page.add_to("桌面与服务互斥", &main);
    let waiting = page.add("旧调用方改用新入口", |task| {
        task.milestone_id = Some(main.id.clone());
        task.depends_on = vec![blocked.id.clone()];
    });
    page.add_to(long, &main);
    let last = page.add_to("修复主干测试", &ready);
    let old = page.add_to("拆分任务与会话", &done);
    page.add("固定字段名", |_| {});
    for task in [&first, &last, &old] {
        page.change(&task.id, status(ProductTaskStatus::InProgress));
        page.change(&task.id, status(ProductTaskStatus::Done));
    }
    page.change(&blocked.id, status(ProductTaskStatus::Blocked));
    let mut set = |id: &MilestoneId, status| {
        page.desk.send(MilestoneMsg::Change {
            id: id.as_str().to_owned(),
            change: set_milestone_status(status),
        })
    };
    set(&main.id, ProductMilestoneStatus::Active);
    set(&ready.id, ProductMilestoneStatus::Active);
    set(&done.id, ProductMilestoneStatus::Active);
    set(&done.id, ProductMilestoneStatus::Completed);
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        page.desk
            .document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        let mut shot = |page: &mut Page, step: &str| {
            page.handle_program_messages();
            page.desk.layout();
            snapshot(
                &mut page.desk,
                &mut snapshots,
                "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                &format!("milestone-{step}-{name}"),
            );
        };
        page.desk.viewport = Size::new(1280, 800);
        page.desk.send(MilestoneMsg::Select(String::new()));
        shot(&mut page, "list");
        page.show_milestone(&main);
        shot(&mut page, "detail");
        page.desk.click(target_ids::MILESTONE_ADD_TASK);
        shot(&mut page, "add-task");
        page.desk.click(target_ids::MILESTONE_ADD_TASK);
        page.desk.click(target_ids::MILESTONE_DUE);
        shot(&mut page, "date");
        page.desk.click(target_ids::MILESTONE_DUE);
        page.desk
            .send(MilestoneMsg::Complete(main.id.as_str().to_owned()));
        shot(&mut page, "early");
        page.desk.click(target_ids::COMPLETE_EARLY_CANCEL);
        page.show_milestone(&ready);
        shot(&mut page, "ready");
        page.show_milestone(&planned);
        shot(&mut page, "empty");
        page.type_into(target_ids::MILESTONE_DESCRIPTION, "我的说明");
        page.agent_changes(&planned.id, describe(name));
        shot(&mut page, "conflict");
        page.desk.click(target_ids::TASK_DROP_EDITS);
        page.desk
            .send(MilestoneMsg::Delete(main.id.as_str().to_owned()));
        shot(&mut page, "delete");
        page.desk.click(target_ids::CONFIRM_DIALOG_CANCEL);
        page.desk.click(target_ids::MILESTONES_NEW);
        shot(&mut page, "new");
        page.desk.click(target_ids::NEW_MILESTONE_CANCEL);
        page.desk.viewport = Size::new(860, 700);
        page.show_milestone(&ready);
        shot(&mut page, "narrow-detail");
        page.desk.send(MilestoneMsg::Select(String::new()));
        shot(&mut page, "narrow-list");
        page.desk.viewport = Size::new(1280, 800);
        page.desk
            .send(ProjectPageMsg::Select(waiting.id.as_str().to_owned()));
        page.show_tab(ProjectPageView::Tasks);
        shot(&mut page, "task");
        page.desk.click(target_ids::TASK_MILESTONE);
        shot(&mut page, "task-menu");
        page.desk.click(target_ids::TASK_MILESTONE);
        page.desk.click(target_ids::TASKS_MILESTONE_FILTER);
        shot(&mut page, "filter-menu");
        page.desk.click(target_ids::TASKS_MILESTONE_FILTER);
    }
}

#[test]
fn many_milestones_fit_in_the_filter_and_the_rows() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open();
    let now = page.desk.store().shell().now_unix_ms();
    now.set(1_790_000_000_000); // 2026-09-21
    let long = "让每一个仍在直接写入数据库的旧调用方都改用新的统一写入入口并补上测试";
    let shown: Vec<_> = [long, "统一任务写入的旧入口", "短的"]
        .into_iter()
        .map(|title| page.add_milestone(title, |new| new.due_date = Some(day("2026-09-18"))))
        .collect();
    for milestone in &shown {
        let blocked = page.add_to("桌面与服务互斥", milestone);
        page.add("旧调用方改用新入口", |task| {
            task.milestone_id = Some(milestone.id.clone());
            task.depends_on = vec![blocked.id.clone()];
        });
        page.change(&blocked.id, status(ProductTaskStatus::Blocked));
    }
    let last = (4..61)
        .map(|index| page.add_milestone(&format!("第 {index} 步"), |_| {}))
        .last()
        .unwrap();
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        page.desk
            .document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        let mut shot = |page: &mut Page, step: &str| {
            page.handle_program_messages();
            page.desk.layout();
            snapshot(
                &mut page.desk,
                &mut snapshots,
                "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                &format!("many-milestones-{step}-{name}"),
            );
        };
        page.desk.send(MilestoneMsg::Select(String::new()));
        for width in [1280, 860, 700] {
            page.desk.viewport = Size::new(width, 700);
            shot(&mut page, &format!("rows-{width}"));
        }
        page.desk.viewport = Size::new(1280, 800);
        page.show_tab(ProjectPageView::Tasks);
        shot(&mut page, "tasks");
        page.click(target_ids::TASKS_MILESTONE_FILTER);
        shot(&mut page, "filter");
        page.click(&target_ids::tasks_milestone_filter_choice_target_id(
            last.id.as_str(),
        ));
        page.click(target_ids::TASKS_MILESTONE_FILTER);
        shot(&mut page, "filter-chosen");
        page.type_text("第 5");
        shot(&mut page, "filter-search");
        page.route("Escape", false);
        let store = page.desk.store().project_page();
        store.milestone_filter().set(None);
    }
}
