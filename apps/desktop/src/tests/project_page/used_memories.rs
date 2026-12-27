use std::collections::HashSet;

use lilia_contracts::{MemoryFeedback, MemoryState, ProductMemory, TimelineRecalledMemory};
use lilia_product::{MemoryChange, MemoryPatch, MemoryPlace};
use nana_ui::runtime::Chip;

use super::memories::{becomes, content, new, row};
use super::*;
use crate::messages::{ChangeResult, MemoryMsg};
use crate::store::{
    MemoriesStoreStoreFields, MemoryTab, MemoryUse, SettingsSection, SettingsStoreStoreFields,
    TimelineStoreStoreFields, place_name,
};
use crate::tests::project_commands::texts;
use crate::timeline::{TimelineEntryRow, TimelineRole, timeline_entries_from_projection_events};
use target_ids::{MEMORY_DETAIL, used_memories_target_id, used_memories_view_target_id};

/// The page of a conversation whose last answer was given `memories`.
struct Answer {
    page: Page,
    turn: String,
}

impl Answer {
    fn given(memories: &[(MemoryPlace, &str, &str)]) -> (Self, Vec<ProductMemory>) {
        let page = Page::open();
        Self::on(page, memories)
    }

    fn on(mut page: Page, memories: &[(MemoryPlace, &str, &str)]) -> (Self, Vec<ProductMemory>) {
        let memories = memories.iter();
        let memories = memories
            .map(|(place, title, text)| page.remember(new(place.clone(), title, text)))
            .collect();
        let conversation = page.with_harness(|harness| {
            let conversation = harness.create_conversation(Some(&page.project), "记忆");
            let id = conversation.unwrap().id;
            harness.run_conversation_prompt(&id, "改短标题").unwrap();
            id
        });
        page.desk
            .send(ShellMsg::SelectConversation(conversation.to_string()));
        page.handle_program_messages();
        let turn = Self::replies(&page).pop().unwrap().turn_id.unwrap();
        (Self { page, turn }, memories)
    }

    fn replies(page: &Page) -> Vec<TimelineEntryRow> {
        let timeline = page.desk.store().conversation().timeline();
        let mut rows = timeline.timeline_entries().get_untracked();
        rows.retain(|row| row.role == TimelineRole::Reply);
        rows
    }

    fn line(&self) -> String {
        used_memories_target_id(&self.turn)
    }

    fn place(&self, memory: &ProductMemory) -> MemoryUse {
        MemoryUse {
            turn: self.turn.clone(),
            id: memory.id.as_str().to_owned(),
        }
    }

    fn at(&self, memory: &ProductMemory, action: &str) -> String {
        target_ids::memory_use_target_id(action, &self.place(memory))
    }

    fn press(&mut self, memory: &ProductMemory, action: &str) {
        let target = self.at(memory, action);
        self.page.press_enter_at(&target);
    }

    fn choose(&mut self, memory: &ProductMemory, action: &str) {
        self.press(memory, "menu");
        self.press(memory, action);
    }

    fn shows(&self, memory: &ProductMemory, action: &str) -> bool {
        self.page.is_shown(&self.at(memory, action))
    }

    fn is_chosen(&self, memory: &ProductMemory, action: &str) -> bool {
        let desk = &self.page.desk;
        let session = desk.app.window_session(WindowId::PRIMARY).unwrap();
        let context = desk.document.context();
        let target = self.at(memory, action);
        let node = session.targets.mounted_node_id(context.world(), &target);
        let chip = Entity::<Chip>::from_stable_id(node.unwrap());
        context.read(chip, |chip| chip.selected).unwrap()
    }
}

const LANGUAGE: (MemoryPlace, &str, &str) = (MemoryPlace::Global, "回答语言", "都用中文回答");

#[test]
fn an_answer_lists_its_memories_when_asked_and_takes_what_the_user_thinks_of_them() {
    let (mut answer, memories) = Answer::given(&[LANGUAGE]);
    let memory = &memories[0];
    assert!(!answer.shows(memory, "useful"));
    let line = answer.line();
    answer.page.press_enter_at(&line);

    let feedback = |answer: &Answer| answer.page.memory(memory).feedback;
    answer.press(memory, "useful");
    assert_eq!(feedback(&answer), MemoryFeedback::Useful);
    assert!(answer.is_chosen(memory, "useful"));
    answer.press(memory, "useless");
    assert_eq!(feedback(&answer), MemoryFeedback::Useless);
    assert!(!answer.is_chosen(memory, "useful"));
    // It is about the memory, whatever that says now.
    let text = content("回答语言", "一律用中文");
    answer.page.changes_elsewhere(memory, becomes(text));
    answer.press(memory, "useless");
    assert_eq!(feedback(&answer), MemoryFeedback::None);
    assert!(answer.page.is_focused(&answer.at(memory, "useless")));
    assert_eq!(answer.page.memory(memory).version, 2);

    answer.page.press_enter_at(&line);
    assert!(!answer.shows(memory, "useful"));
}

#[test]
fn a_memory_is_paused_below_the_answer_and_taken_back() {
    let (mut answer, memories) = Answer::given(&[LANGUAGE]);
    let memory = &memories[0];
    let line = answer.line();
    answer.page.press_enter_at(&line);
    answer.choose(memory, "disable");
    assert_eq!(answer.page.memory(memory).state, MemoryState::Disabled);
    assert!(!answer.shows(memory, "useful"));
    assert!(answer.page.is_focused(&answer.at(memory, "undo")));
    answer.press(memory, "undo");
    assert_eq!(answer.page.memory(memory).state, MemoryState::Active);
    assert!(answer.page.is_focused(&answer.at(memory, "menu")));
}

#[test]
fn feedback_from_the_conversation_leaves_a_draft_in_the_settings_alone() {
    let (mut answer, memories) = Answer::given(&[LANGUAGE]);
    let memory = &memories[0];
    answer.page.show_memories();
    answer.page.click(&row(memory));
    answer.page.type_into(target_ids::MEMORY_TEXT, "我的内容");
    let id = memory.id.as_str().to_owned();
    let useful = MemoryChange::Edit(lilia_product::MemoryPatch {
        feedback: Some(MemoryFeedback::Useful),
        ..Default::default()
    });
    let place = answer.place(memory);
    answer.page.desk.send(MemoryMsg::ChangeUsed(place, useful));
    answer.page.handle_program_messages();
    let draft = answer.page.memory_draft(&id).unwrap();
    assert_eq!(draft.form.content.text, "我的内容");
    answer.page.click(target_ids::MEMORY_SAVE);
    let saved = answer.page.memory(memory);
    assert_eq!(saved.content.text, "我的内容");
    assert_eq!(saved.feedback, MemoryFeedback::Useful);
}

#[test]
fn what_could_not_be_saved_is_tried_again() {
    let (mut answer, memories) = Answer::given(&[LANGUAGE]);
    let memory = &memories[0];
    let line = answer.line();
    answer.page.press_enter_at(&line);
    let failed = MemoryMsg::UsedChanged {
        place: answer.place(memory),
        change: MemoryChange::SetState(MemoryState::Disabled),
        result: ChangeResult::Refused("没有保存成功".into()),
    };
    answer.page.desk.send(failed);
    answer.press(memory, "again");
    assert_eq!(answer.page.memory(memory).state, MemoryState::Disabled);
    assert!(!answer.shows(memory, "again"));
    assert!(answer.page.is_focused(&answer.at(memory, "undo")));
}

#[test]
fn a_failure_is_forgotten_once_it_does_not_matter() {
    let settled = [
        MemoryChange::Delete,
        MemoryChange::SetState(MemoryState::Disabled),
    ];
    for settled in settled {
        let (mut answer, memories) = Answer::given(&[LANGUAGE]);
        let memory = &memories[0];
        let line = answer.line();
        answer.page.press_enter_at(&line);
        let failed = MemoryMsg::UsedChanged {
            place: answer.place(memory),
            change: MemoryChange::SetState(MemoryState::Disabled),
            result: ChangeResult::Refused("没有保存成功".into()),
        };
        answer.page.desk.send(failed);
        answer.page.handle_program_messages();
        assert!(answer.shows(memory, "again"));
        answer.page.changes_elsewhere(memory, settled);
        answer.page.hear_of_memories();
        assert!(!answer.shows(memory, "again"));
    }
}

#[test]
fn a_memory_keeps_the_project_that_provided_it() {
    let page = Page::open();
    let project = MemoryPlace::Project(page.project.clone());
    let given = (project.clone(), "写入锁", "不要删除锁文件。");
    let (mut answer, memories) = Answer::on(page, &[given]);
    let memory = &memories[0];
    let line = answer.line();
    answer.page.press_enter_at(&line);
    let name = place_name(answer.page.desk.store(), Some(&project));
    let provided_by = format!("{name} ·");
    assert!(texts(&answer.page.desk).contains(&provided_by));
    let moved = MemoryChange::Edit(MemoryPatch {
        place: Some(MemoryPlace::Global),
        ..MemoryPatch::default()
    });
    for change in [moved, MemoryChange::Delete] {
        answer.page.changes_elsewhere(memory, change);
        answer.page.hear_of_memories();
        assert!(texts(&answer.page.desk).contains(&provided_by));
    }
}

#[test]
fn a_used_memory_is_opened_in_the_settings_where_it_is_listed() {
    let (mut answer, memories) = Answer::given(&[LANGUAGE]);
    let memory = &memories[0];
    let line = answer.line();
    answer.page.press_enter_at(&line);
    answer.choose(memory, "disable");
    let store = answer.page.desk.store();
    store.memories().search().set("别的".into());
    answer.choose(memory, "view");
    let section = store.settings().active_settings_section().get_untracked();
    assert_eq!(section, SettingsSection::Memory);
    assert_eq!(store.memories().tab().get_untracked(), MemoryTab::Disabled);
    assert!(answer.page.is_shown(MEMORY_DETAIL));
    assert_eq!(answer.page.open_memory(), memory.id.as_str());
    assert!(answer.page.is_shown(&row(memory)));
}

#[test]
fn the_text_of_that_time_can_be_seen_once_the_memory_says_something_else_or_is_gone() {
    let (mut answer, memories) = Answer::given(&[LANGUAGE]);
    let memory = &memories[0];
    let line = answer.line();
    answer.page.press_enter_at(&line);
    answer.press(memory, "menu");
    assert!(!answer.shows(memory, "text"));
    answer.press(memory, "menu");

    let text = content("回答语言", "一律用中文");
    answer.page.changes_elsewhere(memory, becomes(text));
    answer.page.hear_of_memories();
    answer.choose(memory, "text");
    let shown = answer.page.desk.store().memories().shown_texts();
    assert!(shown.get_untracked().contains(&answer.place(memory)));

    answer.page.changes_elsewhere(memory, MemoryChange::Delete);
    answer.page.hear_of_memories();
    for action in ["menu", "useful", "undo"] {
        assert!(!answer.shows(memory, action), "{action}");
    }
    answer.press(memory, "text");
    assert!(!shown.get_untracked().contains(&answer.place(memory)));
}

#[test]
fn an_older_answer_only_leads_to_the_memories() {
    let mut page = Page::open();
    page.remember(new(MemoryPlace::Global, "回答语言", "都用中文回答"));
    let (mut answer, _) = Answer::on(page, &[]);
    let entries = answer.page.desk.store().conversation().timeline();
    entries.timeline_entries().update(|rows| {
        let reply = rows.iter_mut().rfind(|row| row.role == TimelineRole::Reply);
        reply.unwrap().recalled_memories = vec![TimelineRecalledMemory {
            scope: "global".into(),
            title: "回答语言".into(),
            provided: None,
        }];
    });
    answer.page.desk.layout();
    let line = answer.line();
    answer.page.press_enter_at(&line);
    let view = used_memories_view_target_id(&answer.turn);
    answer.page.press_enter_at(&view);
    let settings = answer.page.desk.store().settings();
    let section = settings.active_settings_section().get_untracked();
    assert_eq!(section, SettingsSection::Memory);
    assert!(answer.page.open_memory().is_empty());
}

#[test]
fn only_the_last_reply_of_a_turn_shows_its_memories() {
    use lilia_contracts::{ProjectionEventId, TimelineProjectionEvent};

    let reply = |sequence, turn: &str| TimelineProjectionEvent {
        id: ProjectionEventId::from_session_sequence("session", sequence),
        conversation_id: ConversationId::new("conversation").unwrap(),
        agent_session: AgentSessionRef::new("session").unwrap(),
        sequence,
        turn_id: Some(turn.into()),
        kind: "assistant_message".into(),
        status: "completed".into(),
        title: String::new(),
        summary: None,
        projected: true,
        payload: serde_json::json!({
            "role": "reply",
            "markdown": "完成",
            "recalledMemories": [{ "scope": "global", "title": "回答语言" }],
        }),
    };
    let events = [reply(1, "a"), reply(2, "a"), reply(3, "b")];
    let rows = timeline_entries_from_projection_events(&events, &HashSet::new());
    let shown: Vec<_> = rows.iter().map(|row| row.recalled_memories.len()).collect();
    assert_eq!(shown, [0, 1, 1]);
}

#[test]
fn a_turn_without_memories_says_nothing_of_them() {
    let (answer, _) = Answer::given(&[]);
    assert!(!answer.page.is_shown(&answer.line()));
}

#[test]
fn used_memories_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let page = Page::open();
    let project = MemoryPlace::Project(page.project.clone());
    let long = "存储测试使用临时目录，不要读取用户目录中的真实数据库，也不要在测试里打开别的窗口";
    let (mut answer, memories) = Answer::on(
        page,
        &[
            LANGUAGE,
            (project.clone(), long, "不要读取用户目录中的真实数据库。"),
            (project.clone(), "写入锁由操作系统释放", "不要删除锁文件。"),
            (project, "版本号只在发布时修改", "平时的提交不改版本号。"),
            (MemoryPlace::Global, "先说结论", "细节放在后面。"),
        ],
    );
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let mut shots = |answer: &mut Answer, step: &str, menu: Option<&ProductMemory>| {
        for (name, theme) in [
            ("dark", ThemeAppearance::Dark),
            ("light", ThemeAppearance::Light),
        ] {
            let cx = answer.page.desk.document.context_mut();
            cx.set_theme_tokens(builtin_theme_arc(theme)).unwrap();
            for width in [1280, 560] {
                answer.page.desk.viewport = Size::new(width, 800);
                answer.page.desk.layout();
                if let Some(memory) = menu {
                    // A menu that was open at another width opens where it was then.
                    let line = answer.line();
                    answer.page.press_enter_at(&line);
                    answer.page.press_enter_at(&line);
                    answer.press(memory, "menu");
                }
                snapshot(
                    &mut answer.page.desk,
                    &mut snapshots,
                    "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                    &format!("used-memories-{step}-{width}-{name}"),
                );
                if let Some(memory) = menu {
                    answer.press(memory, "menu");
                }
            }
        }
    };
    shots(&mut answer, "line", None);
    let line = answer.line();
    answer.page.press_enter_at(&line);
    answer.press(&memories[0], "useful");
    answer.choose(&memories[2], "disable");
    let changed = becomes(content("版本号只在发布时修改", "发布前统一更新。"));
    answer.page.changes_elsewhere(&memories[3], changed);
    answer
        .page
        .changes_elsewhere(&memories[4], MemoryChange::Delete);
    answer.page.hear_of_memories();
    answer.press(&memories[4], "text");
    answer.page.desk.send(MemoryMsg::UsedChanged {
        place: answer.place(&memories[1]),
        change: MemoryChange::SetState(MemoryState::Disabled),
        result: ChangeResult::Refused("没有保存成功".into()),
    });
    answer.page.leave_field();
    shots(&mut answer, "list", None);
    shots(&mut answer, "menu", Some(&memories[3]));
}
