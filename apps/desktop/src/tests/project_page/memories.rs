use lilia_contracts::{MemoryContent, MemoryState, ProductMemory};
use lilia_product::{MEMORY_MAX_CHARS, MemoryChange, MemoryPatch, MemoryPlace, NewMemory};
use nana_ui::runtime::{SegmentedOption, SegmentedOptionChosen, Switch};
use nana_ui_platform::{PointerInput, PointerPhase};

use super::*;
use crate::messages::MemoryMsg;
use crate::store::{
    MemoriesStoreStoreFields, MemoryDraft, MemoryFilter, NEW_MEMORY, SettingsSection,
};
use target_ids::{
    MEMORIES_EMPTY_CLEAR, MEMORIES_EMPTY_NEW, MEMORIES_FILTER, MEMORIES_FILTER_CLEAR,
    MEMORIES_MORE, MEMORIES_NEW, MEMORY_ADD_TAG, MEMORY_ALWAYS, MEMORY_ARCHIVE, MEMORY_CANCEL,
    MEMORY_DELETE, MEMORY_DETAIL, MEMORY_HISTORY, MEMORY_MENU, MEMORY_MERGE_CANCEL,
    MEMORY_MERGE_CONFIRM, MEMORY_MERGE_TEXT, MEMORY_PLACE, MEMORY_SAVE, MEMORY_SOURCE,
    MEMORY_STATE, MEMORY_TEXT, MEMORY_TITLE, MEMORY_UNDO_MERGE, TASK_CLOSE, TASK_DROP_EDITS,
    TASK_KEEP_EDITS, TASK_SAVE_EDITS, VERSIONS_BACK, VERSIONS_RESTORE,
};

pub(super) fn content(title: &str, text: &str) -> MemoryContent {
    MemoryContent {
        title: title.into(),
        text: text.into(),
        tags: Vec::new(),
    }
}

pub(super) fn new(place: MemoryPlace, title: &str, text: &str) -> NewMemory {
    NewMemory {
        place,
        content: content(title, text),
        always: true,
        source: None,
        is_extracted: false,
    }
}

pub(super) fn becomes(content: MemoryContent) -> MemoryChange {
    MemoryChange::Edit(MemoryPatch {
        content: Some(content),
        ..MemoryPatch::default()
    })
}

pub(super) fn row(memory: &ProductMemory) -> String {
    target_ids::memory_row_target_id(memory.id.as_str())
}

fn tidy([a, b]: [&ProductMemory; 2], decision: &str) -> String {
    let key = format!("{}.{}", a.id.as_str(), b.id.as_str());
    target_ids::tidy_target_id(&key, decision)
}

fn unused(memory: &ProductMemory, decision: &str) -> String {
    target_ids::tidy_target_id(memory.id.as_str(), decision)
}

fn filter(name: &str) -> String {
    target_ids::memory_filter_target_id(name)
}

fn version(number: u32) -> String {
    target_ids::version_target_id(number)
}

impl Page {
    fn open_memories() -> Self {
        // The window knows the project from the beginning.
        let mut page = Self::open().restart();
        page.show_memories();
        page
    }

    pub(super) fn show_memories(&mut self) {
        let cx = self.desk.document.context_mut();
        let app = &mut self.desk.app;
        app.select_settings_section(WindowId::PRIMARY, cx, SettingsSection::Memory)
            .unwrap();
        self.handle_program_messages();
    }

    fn run_on_memory(&self, actor: Actor, command: ProductCommand) -> Option<ProductMemory> {
        let key = uuid::Uuid::new_v4().to_string();
        let mut meta =
            ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
        meta.actor = Some(actor);
        if let ProductCommand::ChangeMemory { id, .. } = &command {
            meta.expected_revision = Some(self.service().memory(id).unwrap().revision.into());
        }
        let outcome = self.service().execute(&meta, &command).unwrap();
        outcome.memory().cloned()
    }

    pub(super) fn remember(&mut self, new: NewMemory) -> ProductMemory {
        let command = ProductCommand::CreateMemory(new);
        let memory = self.run_on_memory(Actor::User, command).unwrap();
        self.hear_of_memories();
        memory
    }

    /// Another window changes it, and this one has not heard of that.
    pub(super) fn changes_elsewhere(&self, memory: &ProductMemory, change: MemoryChange) {
        let id = memory.id.clone();
        self.run_on_memory(Actor::User, ProductCommand::ChangeMemory { id, change });
    }

    pub(super) fn hear_of_memories(&mut self) {
        self.desk.send(MemoryMsg::Changed);
        self.handle_program_messages();
    }

    pub(super) fn memory(&self, memory: &ProductMemory) -> ProductMemory {
        self.service().memory(&memory.id).unwrap()
    }

    fn memories(&self) -> Vec<ProductMemory> {
        self.service().memories().unwrap()
    }

    pub(super) fn memory_draft(&self, key: &str) -> Option<MemoryDraft> {
        let drafts = self.desk.store().memories().drafts();
        drafts.with(|drafts| drafts.get(key).cloned())
    }

    pub(super) fn open_memory(&self) -> String {
        self.desk.store().memories().selected().get_untracked()
    }

    fn show_state(&mut self, tab: &str) {
        let target = target_ids::memory_tab_target_id(tab);
        self.desk
            .emit::<SegmentedOption, _>(&target, SegmentedOptionChosen);
        self.handle_program_messages();
    }

    /// Down and up again in the middle of the control at `target`.
    fn press_pointer_at(&mut self, target: &str) {
        self.desk.layout();
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let world = self.desk.document.context().world();
        let node = session.targets.mounted_node_id(world, target).unwrap();
        let at = world.layout_box(node).unwrap();
        let document = session.document;
        let (x, y) = (at.x + at.width / 2.0, at.y + at.height / 2.0);
        let cx = self.desk.document.context_mut();
        let mut input = HeadlessInput::bind(cx, document);
        for (phase, buttons) in [(PointerPhase::Down, 1), (PointerPhase::Up, 0)] {
            let pointer = PointerInput {
                buttons,
                ..PointerInput::mouse(phase, x, y)
            };
            input.route(cx, InputPayload::Pointer(pointer)).unwrap();
        }
        self.handle_program_messages();
    }

    /// The first of `pair` was written after the second.
    fn decide(&mut self, pair: [&ProductMemory; 2], decision: &str) {
        self.press_enter_at(&tidy(pair, decision));
        // What the user presses twice by mistake is decided once.
        std::thread::sleep(Duration::from_millis(600));
    }

    fn is_merging(&self) -> bool {
        let memories = self.desk.store().memories();
        memories.merging_open().get_untracked()
    }

    fn write_memory(&mut self, title: &str, text: &str) {
        self.click(MEMORIES_NEW);
        self.type_into(MEMORY_TITLE, title);
        self.type_into(MEMORY_TEXT, text);
    }
}

#[test]
fn a_memory_is_written_and_created_once() {
    let mut page = Page::open_memories();
    page.click(MEMORIES_EMPTY_NEW);
    assert!(page.is_focused(MEMORY_TITLE));
    page.type_text("回答使用中文");
    assert!(page.is_disabled(MEMORY_SAVE));
    page.type_into(MEMORY_TEXT, "代码注释除外。");
    let place = format!("project:{}", page.project.as_str());
    page.choose(MEMORY_PLACE, &place);
    page.click(MEMORY_ADD_TAG);
    page.type_text("  语言 ");
    page.leave_field();

    let inbox = page.desk.app.run_in_background();
    let release = page.desk.app.hold_memory_changes();
    page.click(MEMORY_SAVE);
    page.desk.send(MemoryMsg::Save(NEW_MEMORY.into()));
    drop(release);
    page.settle(&inbox);
    let created = page.memories();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].content.text, "代码注释除外。");
    assert_eq!(created[0].content.tags, ["语言"]);
    assert_eq!(created[0].project_id.as_ref(), Some(&page.project));
    assert_eq!(page.open_memory(), created[0].id.as_str());
    assert_eq!(page.memory_draft(NEW_MEMORY), None);
}

#[test]
fn a_new_memory_with_text_is_given_up_only_after_asking() {
    let mut page = Page::open_memories();
    page.click(MEMORIES_NEW);
    page.click(MEMORY_CANCEL);
    assert!(!page.asks() && !page.is_shown(MEMORY_TITLE));
    page.write_memory("新的", "内容");
    page.click(MEMORY_CANCEL);
    page.click(target_ids::CONFIRM_DIALOG_CANCEL);
    let kept = page.memory_draft(NEW_MEMORY).unwrap();
    assert_eq!(kept.form.content.text, "内容");
    assert_eq!(page.request_close(), []);
    assert!(page.asks());
    page.click(target_ids::CONFIRM_DIALOG_CANCEL);
    page.press_enter_at(MEMORY_CANCEL);
    page.press_enter_at(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert_eq!(page.memory_draft(NEW_MEMORY), None);
    page.desk.layout();
    assert!(page.is_focused(MEMORIES_NEW));
}

#[test]
fn a_memory_for_a_project_that_is_gone_can_be_saved_elsewhere() {
    let mut page = Page::open_memories();
    let other = page.with_harness(|harness| harness.create_project("另一个", None).unwrap().id);
    page.desk.send(MemoryMsg::Load);
    page.write_memory("标题", "内容");
    let place = MemoryPlace::Project(other.clone());
    page.desk.store().memories().drafts().update(|drafts| {
        drafts.get_mut(NEW_MEMORY).unwrap().form.place = Some(place);
    });
    page.with_harness(|harness| harness.delete_project(&other).unwrap());
    page.click(MEMORY_SAVE);
    assert!(page.memories().is_empty());
    let refused = page.memory_draft(NEW_MEMORY).unwrap().failed.unwrap();
    assert!(refused.contains("项目"), "{refused}");
    page.choose(MEMORY_PLACE, "global");
    page.click(TASK_SAVE_EDITS);
    assert_eq!(page.memories().len(), 1);
}

#[test]
fn edits_of_a_memory_wait_for_the_user_and_leave_its_place() {
    let mut page = Page::open_memories();
    let place = MemoryPlace::Project(page.project.clone());
    let memory = page.remember(new(place, "缩进", "使用制表符"));
    let other = page.remember(new(MemoryPlace::Global, "另一条", "内容"));
    page.click(&row(&memory));
    page.type_into(MEMORY_TEXT, "使用空格");
    page.click(&row(&other));
    page.show();
    page.show_memories();
    assert_eq!(page.memory(&memory), memory);
    page.click(&row(&memory));
    let inbox = page.desk.app.run_in_background();
    let release = page.desk.app.hold_memory_changes();
    page.click(MEMORY_SAVE);
    page.type_into(MEMORY_TITLE, "缩进方式");
    drop(release);
    page.settle(&inbox);
    let saved = page.memory(&memory);
    assert_eq!(saved.content, content("缩进", "使用空格"));
    assert_eq!((saved.version, &saved.project_id), (2, &memory.project_id));
    page.click(MEMORY_SAVE);
    page.settle(&inbox);
    assert_eq!(page.memory(&memory).content.title, "缩进方式");
    assert_eq!(page.memory_draft(memory.id.as_str()), None);

    let long = "长".repeat(MEMORY_MAX_CHARS + 1);
    page.type_into(MEMORY_TEXT, &long);
    assert!(page.is_disabled(MEMORY_SAVE));
}

#[test]
fn a_change_elsewhere_is_decided_on_before_a_memory_is_saved() {
    let mut page = Page::open_memories();
    let memory = page.remember(new(MemoryPlace::Global, "标题", "内容"));
    page.click(&row(&memory));
    page.type_into(MEMORY_TEXT, "我的内容");
    // Too late: the window does not know yet.
    page.changes_elsewhere(&memory, becomes(content("别处的标题", "内容")));
    page.click(MEMORY_SAVE);
    assert_eq!(page.memory(&memory).content.text, "内容");
    page.click(TASK_KEEP_EDITS);
    assert_eq!(page.memory(&memory).content.text, "内容");
    page.click(MEMORY_SAVE);
    let expected = content("别处的标题", "我的内容");
    assert_eq!(page.memory(&memory).content, expected);

    page.type_into(MEMORY_TEXT, "又一次修改");
    page.changes_elsewhere(&memory, becomes(content("标题", "内容")));
    page.hear_of_memories();
    page.click(TASK_DROP_EDITS);
    assert_eq!(page.memory_draft(memory.id.as_str()), None);
    assert_eq!(page.memory(&memory).content, content("标题", "内容"));
}

#[test]
fn a_state_set_elsewhere_does_not_stand_against_an_edit() {
    let mut page = Page::open_memories();
    let memory = page.remember(new(MemoryPlace::Global, "标题", "内容"));
    page.click(&row(&memory));
    page.type_into(MEMORY_TEXT, "我的内容");
    page.changes_elsewhere(&memory, MemoryChange::SetState(MemoryState::Disabled));
    page.click(MEMORY_SAVE);
    let saved = page.memory(&memory);
    assert_eq!(saved.content.text, "我的内容");
    assert_eq!(saved.state, MemoryState::Disabled);
}

#[test]
fn a_memory_is_paused_put_away_and_taken_back() {
    let mut page = Page::open_memories();
    let memory = page.remember(new(MemoryPlace::Global, "标题", "内容"));
    page.click(&row(&memory));
    page.click(MEMORY_STATE);
    assert_eq!(page.memory(&memory).state, MemoryState::Disabled);
    assert!(!page.is_shown(&row(&memory)));
    assert_eq!(page.open_memory(), memory.id.as_str());
    page.show_state("Disabled");
    assert!(page.is_shown(&row(&memory)));
    page.click(MEMORY_STATE);
    assert_eq!(page.memory(&memory).state, MemoryState::Active);
    page.click(MEMORY_MENU);
    page.click(MEMORY_ARCHIVE);
    assert_eq!(page.memory(&memory).state, MemoryState::Archived);
    page.show_state("Archived");
    assert!(page.is_shown(&row(&memory)));
    page.click(MEMORY_STATE);
    let back = page.memory(&memory);
    assert_eq!((back.state, back.version), (MemoryState::Active, 1));
}

#[test]
fn deleting_a_memory_asks_first_and_takes_nothing_unseen() {
    let mut page = Page::open_memories();
    let memory = page.remember(new(MemoryPlace::Global, "标题", "内容"));
    page.click(&row(&memory));
    let delete = |page: &mut Page| {
        page.click(MEMORY_MENU);
        page.click(MEMORY_DELETE);
        assert!(page.asks());
    };
    delete(&mut page);
    page.changes_elsewhere(&memory, becomes(content("标题", "别处的内容")));
    page.hear_of_memories();
    page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert_eq!(page.memory(&memory).content.text, "别处的内容");
    delete(&mut page);
    page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert!(page.memories().is_empty());
    assert!(!page.is_shown(MEMORY_DETAIL));
}

#[test]
fn text_for_a_memory_deleted_elsewhere_can_still_be_found() {
    let mut page = Page::open_memories();
    let memory = page.remember(new(MemoryPlace::Global, "标题", "内容"));
    page.click(&row(&memory));
    page.type_into(MEMORY_TEXT, "没存的内容");
    page.changes_elsewhere(&memory, MemoryChange::Delete);
    page.hear_of_memories();
    page.click(TASK_CLOSE);
    page.click(&row(&memory));
    assert!(!page.is_shown(MEMORY_SAVE));
    page.click(TASK_DROP_EDITS);
    assert!(!page.is_shown(&row(&memory)));
    assert_eq!(page.open_memory(), "");
}

#[test]
fn an_old_version_of_a_memory_is_restored_as_a_new_one() {
    let mut page = Page::open_memories();
    let memory = page.remember(new(MemoryPlace::Global, "标题", "第一版"));
    page.click(&row(&memory));
    page.type_into(MEMORY_TEXT, "第二版");
    page.click(MEMORY_SAVE);
    page.press_enter_at(MEMORY_HISTORY);
    page.click(&version(1));
    // What the user presses twice by mistake restores once.
    std::thread::sleep(Duration::from_millis(600));
    page.click(VERSIONS_RESTORE);
    let restored = page.memory(&memory);
    assert_eq!((restored.version, &*restored.content.text), (3, "第一版"));
    assert!(page.is_shown(&version(3)));
    page.press_enter_at(VERSIONS_BACK);
    page.desk.layout();
    assert!(page.is_focused(MEMORY_HISTORY));
}

#[test]
fn the_list_shows_what_was_searched_and_filtered_for() {
    let mut page = Page::open_memories();
    let project = MemoryPlace::Project(page.project.clone());
    let own = page.remember(new(project, "发布说明", "先写用户能看到的变化"));
    let global = page.remember(new(MemoryPlace::Global, "回答", "使用 Rust 的说法"));
    let search = page.desk.store().memories().search();
    let shown = |page: &mut Page| {
        page.handle_program_messages();
        [page.is_shown(&row(&own)), page.is_shown(&row(&global))]
    };
    search.set(" rust ".into());
    assert_eq!(shown(&mut page), [false, true]);
    search.set("没有这样的".into());
    assert_eq!(shown(&mut page), [false, false]);
    search.set(String::new());

    page.click(MEMORIES_FILTER);
    let place = format!("project:{}", page.project.as_str());
    page.choose(&filter("范围"), &place);
    assert_eq!(shown(&mut page), [true, false]);
    page.choose(&filter("来源"), "Imported");
    assert_eq!(shown(&mut page), [false, false]);
    page.click(MEMORIES_FILTER_CLEAR);
    assert_eq!(shown(&mut page), [true, true]);
    page.choose(&filter("使用"), "true");
    assert_eq!(shown(&mut page), [false, false]);
    page.click(MEMORIES_EMPTY_CLEAR);
    assert_eq!(shown(&mut page), [true, true]);
}

#[test]
fn a_filter_is_chosen_without_closing_the_others() {
    let mut page = Page::open_memories();
    page.remember(new(MemoryPlace::Global, "标题", "内容"));
    page.press_pointer_at(MEMORIES_FILTER);
    page.press_pointer_at(&filter("范围"));
    assert!(page.is_shown(&filter("范围")));
    page.route("ArrowDown", false);
    page.route("Enter", false);
    let set = page.desk.store().memories().filter().get_untracked();
    assert_ne!(set, MemoryFilter::default());
    assert!(page.is_shown(&filter("来源")));
}

#[test]
fn a_long_list_is_shown_in_parts() {
    let mut page = Page::open_memories();
    let command = |number: usize| {
        let title = format!("记忆 {number}");
        ProductCommand::CreateMemory(new(MemoryPlace::Global, &title, "内容"))
    };
    let oldest = page.run_on_memory(Actor::User, command(0)).unwrap();
    std::thread::sleep(Duration::from_millis(2));
    for number in 1..=50 {
        page.run_on_memory(Actor::User, command(number));
    }
    page.hear_of_memories();
    assert!(!page.is_shown(&row(&oldest)));
    page.click(MEMORIES_MORE);
    assert!(page.is_shown(&row(&oldest)) && !page.is_shown(MEMORIES_MORE));
}

#[test]
fn a_memory_leads_to_the_conversation_it_came_from() {
    let mut page = Page::open_memories();
    let conversation = page.with_harness(|harness| {
        let conversation = harness.create_conversation(Some(&page.project), "来源");
        conversation.unwrap().id
    });
    let mut from = new(MemoryPlace::Global, "标题", "内容");
    from.source = Some(conversation.clone());
    let memory = page.remember(from);
    page.click(&row(&memory));
    let lists = |page: &Page| {
        let shell = page.desk.store().shell();
        let rows = shell.conversations();
        rows.with(|rows| rows.iter().any(|row| row.id == conversation.as_str()))
    };
    assert_eq!(page.is_shown(MEMORY_SOURCE), lists(&page));
    page.show();
    page.show_memories();
    page.desk
        .send(ShellMsg::SelectConversation(conversation.to_string()));
    page.show_memories();
    assert!(lists(&page));
    page.click(MEMORY_SOURCE);
    let shell = page.desk.store().shell();
    let open = shell.active_conversation_id().get_untracked();
    assert_eq!(open, conversation.as_str());
    assert_ne!(shell.active_tab().get_untracked(), WorkbenchTab::Settings);
}

#[test]
fn the_event_log_tells_the_window_of_a_memory() {
    let mut page = Page::open_memories();
    let memory = page.remember(new(MemoryPlace::Global, "标题", "内容"));
    let inbox = page.desk.app.run_in_background();
    page.desk.app.follow_event_log();
    page.changes_elsewhere(&memory, MemoryChange::SetState(MemoryState::Archived));
    while page.is_shown(&row(&memory)) {
        let message = inbox.recv_timeout(Duration::from_secs(60)).unwrap();
        page.desk.send(message);
        page.settle(&inbox);
    }
}

#[test]
fn always_provided_is_a_choice_of_the_user() {
    let mut page = Page::open_memories();
    let memory = page.remember(new(MemoryPlace::Global, "标题", "内容"));
    page.click(&row(&memory));
    let checked = false;
    page.desk
        .emit::<Switch, _>(MEMORY_ALWAYS, ToggleChanged { checked });
    page.handle_program_messages();
    assert!(page.memory(&memory).always);
    page.click(MEMORY_SAVE);
    let saved = page.memory(&memory);
    assert_eq!((saved.always, saved.version), (false, 1));
}

/// Two that say the same and one that says the opposite, the latest first.
fn alike(page: &mut Page) -> [ProductMemory; 3] {
    let texts = [
        "测试新接口使用临时目录",
        "测试新的接口使用临时目录",
        "测试新的接口不要使用临时目录",
    ];
    let texts = texts.map(|text| {
        std::thread::sleep(Duration::from_millis(2));
        page.remember(new(MemoryPlace::Global, text, text))
    });
    let [first, second, opposite] = texts;
    [opposite, second, first]
}

#[test]
fn memories_that_are_alike_are_decided_on_one_after_the_other() {
    let mut page = Page::open_memories();
    let [opposite, second, first] = alike(&mut page);
    page.show_state("Tidy");
    assert!(page.is_shown(&tidy([&second, &first], "merge")));
    assert!(!page.is_shown(&tidy([&opposite, &first], "merge")));
    page.decide([&second, &first], "keep");
    assert!(!page.is_shown(&tidy([&second, &first], "keep")));
    page.desk.layout();
    assert!(page.is_focused(&tidy([&opposite, &second], "keep")));
    page.decide([&opposite, &second], "archive-first");
    assert_eq!(page.memory(&opposite).state, MemoryState::Archived);
    assert_eq!(page.memory(&second).state, MemoryState::Active);
    assert!(!page.is_shown(&tidy([&opposite, &first], "keep")));
    page.desk.layout();
    assert!(page.is_focused(&target_ids::memory_tab_target_id("Tidy")));
    // What was kept stays so when they are looked at again.
    page.hear_of_memories();
    assert!(!page.is_shown(&tidy([&second, &first], "keep")));
}

#[test]
fn many_that_are_alike_are_offered_without_all_their_pairs() {
    let mut page = Page::open_memories();
    let [third, second, first] = [1, 2, 3]
        .map(|_| {
            std::thread::sleep(Duration::from_millis(2));
            page.remember(new(MemoryPlace::Global, "测试目录", "测试使用临时目录"))
        })
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    page.show_state("Tidy");
    let shown = |page: &Page| {
        [[&third, &second], [&third, &first], [&second, &first]]
            .map(|pair| page.is_shown(&tidy(pair, "keep")))
    };
    assert_eq!(shown(&page), [true, true, false]);
    page.click(&tidy([&third, &first], "archive-first"));
    assert_eq!(shown(&page), [false, false, true]);
}

#[test]
fn a_press_meant_for_one_pair_does_not_decide_on_the_next() {
    let mut page = Page::open_memories();
    let [opposite, second, first] = alike(&mut page);
    page.show_state("Tidy");
    page.click(&tidy([&opposite, &second], "archive-second"));
    page.click(&tidy([&opposite, &first], "archive-second"));
    let states = [&opposite, &second, &first].map(|one| page.memory(one).state);
    let active = MemoryState::Active;
    assert_eq!(states, [active, MemoryState::Archived, active]);
}

#[test]
fn a_memory_that_was_not_used_for_long_is_kept_or_put_away() {
    let mut page = Page::open_memories();
    let mut write = |title: &str| {
        let mut new = new(MemoryPlace::Global, title, "内容");
        new.always = false;
        page.remember(new)
    };
    let [one, other] = ["使用制表符", "先说结论"].map(&mut write);
    page.show_state("Tidy");
    assert!(!page.is_shown(&unused(&one, "keep")));
    let later = one.counted_since + 91 * 86_400_000;
    let clock = page.desk.store().shell().now_unix_ms();
    clock.set(later);
    page.handle_program_messages();
    assert!(page.is_shown(&unused(&one, "keep")) && page.is_shown(&unused(&other, "keep")));
    page.press_enter_at(&unused(&other, "archive"));
    assert_eq!(page.memory(&other).state, MemoryState::Archived);
    std::thread::sleep(Duration::from_millis(600));
    page.click(&unused(&one, "keep"));
    let kept = page.memory(&one);
    assert!(kept.kept_at.is_some());
    assert_eq!((kept.version, kept.updated_at), (1, one.updated_at));
}

#[test]
fn two_memories_are_merged_into_the_one_that_is_kept_and_taken_apart_again() {
    let mut page = Page::open_memories();
    let [_, second, first] = alike(&mut page);
    page.show_state("Tidy");
    page.click(&tidy([&second, &first], "merge"));
    let text = |page: &Page| {
        let merging = page.desk.store().memories().merging().get_untracked();
        merging.unwrap().text
    };
    assert_eq!(text(&page), second.content.text);
    page.click(&target_ids::merge_choice_target_id(1));
    assert_eq!(text(&page), first.content.text);
    page.type_into(MEMORY_MERGE_TEXT, "提交前运行测试");
    page.click(&target_ids::merge_choice_target_id(0));
    assert_eq!(text(&page), "提交前运行测试");
    page.click(&target_ids::merge_choice_target_id(1));

    let inbox = page.desk.app.run_in_background();
    let release = page.desk.app.hold_memory_changes();
    page.press_enter_at(MEMORY_MERGE_CONFIRM);
    page.desk.send(MemoryMsg::Merge);
    drop(release);
    page.settle(&inbox);
    let kept = page.memory(&first);
    assert_eq!((kept.version, &*kept.content.text), (2, "提交前运行测试"));
    assert_eq!(kept.content.title, first.content.title);
    let gone = page.memory(&second);
    assert_eq!(
        (gone.state, &gone.merged_into),
        (MemoryState::Archived, &Some(first.id.clone()))
    );
    page.desk.layout();
    assert!(page.is_focused(MEMORY_UNDO_MERGE));

    page.press_enter_at(MEMORY_UNDO_MERGE);
    page.settle(&inbox);
    assert_eq!(page.memory(&first).content, first.content);
    assert_eq!(page.memory(&second).state, MemoryState::Active);
    assert!(!page.is_shown(MEMORY_UNDO_MERGE));
    // The one that got its old text back changed last.
    assert!(page.is_shown(&tidy([&first, &second], "merge")));
}

#[test]
fn a_change_elsewhere_is_seen_before_memories_are_merged() {
    let mut page = Page::open_memories();
    let [_, second, first] = alike(&mut page);
    page.show_state("Tidy");
    page.click(&tidy([&second, &first], "merge"));
    page.type_into(MEMORY_MERGE_TEXT, "提交前运行测试");
    // Too late: the window does not know yet.
    page.changes_elsewhere(&first, becomes(content("标题", "提交代码前先跑测试")));
    page.click(MEMORY_MERGE_CONFIRM);
    assert_eq!(page.memory(&second).state, MemoryState::Active);
    let merging = page.desk.store().memories().merging();
    let seen = merging.get_untracked().unwrap();
    assert_eq!(seen.pair[1].content.text, "提交代码前先跑测试");
    assert!(seen.notice.is_some() && seen.text == "提交前运行测试");
    // The second press of a double click is not meant for what just appeared.
    page.click(MEMORY_MERGE_CONFIRM);
    assert_eq!(page.memory(&second).version, 1);
    std::thread::sleep(Duration::from_millis(600));
    page.click(MEMORY_MERGE_CONFIRM);
    assert_eq!(page.memory(&second).content.text, "提交前运行测试");
    assert_eq!(page.memory(&first).state, MemoryState::Archived);
}

#[test]
fn memories_of_which_one_is_gone_are_not_merged() {
    let mut page = Page::open_memories();
    let [_, second, first] = alike(&mut page);
    page.show_state("Tidy");
    page.click(&tidy([&second, &first], "merge"));
    page.changes_elsewhere(&first, MemoryChange::Delete);
    page.click(MEMORY_MERGE_CONFIRM);
    assert!(!page.is_merging());
    assert_eq!(page.memory(&second), second);
}

#[test]
fn the_text_of_a_merge_is_kept_until_it_is_given_up() {
    let mut page = Page::open_memories();
    let [_, second, first] = alike(&mut page);
    page.show_state("Tidy");
    let merge = tidy([&second, &first], "merge");
    page.click(&merge);
    page.type_into(MEMORY_MERGE_TEXT, "提交前运行测试");
    page.route("Escape", false);
    assert!(!page.is_merging());
    assert_eq!(page.request_close(), []);
    assert!(page.asks());
    page.click(target_ids::CONFIRM_DIALOG_CANCEL);
    page.click(&merge);
    let merging = page.desk.store().memories().merging();
    assert_eq!(merging.get_untracked().unwrap().text, "提交前运行测试");
    page.click(MEMORY_MERGE_CANCEL);
    page.click(&merge);
    assert_eq!(merging.get_untracked().unwrap().text, second.content.text);
}

fn merge_text(page: &Page) -> Option<String> {
    let merging = page.desk.store().memories().merging();
    merging.get_untracked().map(|merging| merging.text)
}

#[test]
fn the_text_of_a_merge_outlives_the_two_memories() {
    let mut page = Page::open_memories();
    let [_, second, first] = alike(&mut page);
    page.show_state("Tidy");
    let merge = tidy([&second, &first], "merge");
    let gone = [
        MemoryChange::SetState(MemoryState::Archived),
        MemoryChange::Delete,
    ];
    for change in gone {
        page.click(&merge);
        page.type_into(MEMORY_MERGE_TEXT, "提交前运行测试");
        page.changes_elsewhere(&first, change);
        page.hear_of_memories();
        assert!(page.is_merging() && page.is_disabled(MEMORY_MERGE_CONFIRM));
        page.route("Escape", false);
        // The pair is not among those to tidy any more, but what was written can be found.
        page.click(&merge);
        assert_eq!(merge_text(&page).as_deref(), Some("提交前运行测试"));
        page.click(MEMORY_MERGE_CANCEL);
        assert!(!page.is_shown(&merge));
        let is_archived = |one: &ProductMemory| one.state == MemoryState::Archived;
        if page.memories().iter().any(is_archived) {
            page.changes_elsewhere(&first, MemoryChange::SetState(MemoryState::Active));
            page.hear_of_memories();
        }
    }
    assert_eq!(page.memory(&second), second);
}

#[test]
fn the_text_of_a_merge_can_be_found_once_the_two_contradict_each_other() {
    let mut page = Page::open_memories();
    let [_, second, first] = alike(&mut page);
    page.show_state("Tidy");
    let merge = tidy([&second, &first], "merge");
    page.click(&merge);
    page.type_into(MEMORY_MERGE_TEXT, "接口的测试使用临时目录");
    page.route("Escape", false);
    let opposite = "测试新接口不要使用临时目录";
    page.changes_elsewhere(&first, becomes(content(opposite, opposite)));
    page.hear_of_memories();
    page.click(&merge);
    let text = merge_text(&page);
    assert_eq!(text.as_deref(), Some("接口的测试使用临时目录"));
}

/// Two pairs that say the same each, both with the latest first.
fn two_pairs(page: &mut Page) -> [[ProductMemory; 2]; 2] {
    let texts = [
        "测试新接口使用临时目录",
        "测试新的接口使用临时目录",
        "界面新文字使用简体中文",
        "界面新的文字使用简体中文",
    ];
    let [b, a, d, c] = texts.map(|text| {
        std::thread::sleep(Duration::from_millis(2));
        page.remember(new(MemoryPlace::Global, text, text))
    });
    page.show_state("Tidy");
    [[a, b], [c, d]]
}

#[test]
fn each_pair_keeps_the_text_of_its_merge() {
    let mut page = Page::open_memories();
    let [one, other] = two_pairs(&mut page);
    let [one, other] = [one, other].map(|[a, b]| tidy([&a, &b], "merge"));
    for (merge, text) in [(&one, "提交前运行测试"), (&other, "界面用中文")] {
        page.click(merge);
        page.type_into(MEMORY_MERGE_TEXT, text);
        page.route("Escape", false);
    }
    for (merge, text) in [(&one, "提交前运行测试"), (&other, "界面用中文")] {
        page.click(merge);
        assert_eq!(merge_text(&page).as_deref(), Some(text));
        page.route("Escape", false);
    }
    assert!(page.request_close().is_empty() && page.asks());
}

#[test]
fn the_answer_of_a_hidden_merge_leaves_the_next_one_alone() {
    let mut page = Page::open_memories();
    let [[a, b], [c, d]] = two_pairs(&mut page);
    page.click(&tidy([&a, &b], "merge"));
    let inbox = page.desk.app.run_in_background();
    let release = page.desk.app.hold_memory_changes();
    page.press_enter_at(MEMORY_MERGE_CONFIRM);
    page.route("Escape", false);
    page.click(&tidy([&c, &d], "merge"));
    page.type_into(MEMORY_MERGE_TEXT, "界面用中文");
    drop(release);
    page.settle(&inbox);
    assert_eq!(page.memory(&b).state, MemoryState::Archived);
    assert!(page.is_merging());
    assert_eq!(merge_text(&page).as_deref(), Some("界面用中文"));
    let shown = page.desk.store().memories().all();
    let archived = |all: &Vec<ProductMemory>| {
        let archived = all.iter().filter(|one| one.state == MemoryState::Archived);
        archived.map(|one| one.id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(archived(&shown.get_untracked()), [b.id]);
    page.click(MEMORY_MERGE_CONFIRM);
    page.settle(&inbox);
    assert_eq!(page.memory(&c).content.text, "界面用中文");
    assert!(!page.is_merging());
}

#[test]
fn a_merge_undone_late_leaves_what_was_written_since() {
    let mut page = Page::open_memories();
    let [_, second, first] = alike(&mut page);
    page.show_state("Tidy");
    page.click(&tidy([&second, &first], "merge"));
    page.click(MEMORY_MERGE_CONFIRM);
    page.changes_elsewhere(&second, becomes(content("标题", "之后写的")));
    page.click(MEMORY_UNDO_MERGE);
    assert_eq!(page.memory(&second).content.text, "之后写的");
    assert_eq!(page.memory(&first).state, MemoryState::Active);
    assert!(!page.is_shown(MEMORY_UNDO_MERGE));
}

#[test]
fn tidying_memories_fits_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open_memories();
    let project = MemoryPlace::Project(page.project.clone());
    for (title, text) in [
        ("测试目录", "测试使用临时目录，不要写入用户目录。"),
        (
            "测试写在哪里",
            "测试使用临时目录，不要写入用户目录，用完就删除。",
        ),
        ("存储库", "测试使用真实的存储库。"),
        ("不用真实的存储库", "测试不要使用真实的存储库。"),
        (
            "先说结论，再说原因",
            "回答用中文，第一句给出结论，细节放在后面。",
        ),
    ] {
        std::thread::sleep(Duration::from_millis(2));
        let mut new = new(project.clone(), title, text);
        new.always = title.contains("测试");
        page.remember(new);
    }
    let all = page.memories();
    let find = |title: &str| all.iter().find(|one| one.content.title == title).unwrap();
    let pair = [find("测试写在哪里"), find("测试目录")];
    let store = page.desk.store();
    let clock = store.shell().now_unix_ms();
    let now = clock.get_untracked();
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
        for width in [1280, 560] {
            let mut shot = |page: &mut Page, step: &str| {
                page.handle_program_messages();
                page.desk.layout();
                snapshot(
                    &mut page.desk,
                    &mut snapshots,
                    "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                    &format!("memory-{step}-{width}-{name}"),
                );
            };
            page.desk.viewport = Size::new(width, 800);
            page.show_state("Tidy");
            shot(&mut page, "tidy");
            clock.set(now + 91 * 86_400_000);
            shot(&mut page, "tidy-unused");
            clock.set(now);
            page.click(&tidy(pair, "merge"));
            shot(&mut page, "merge");
            page.click(&target_ids::merge_choice_target_id(1));
            page.type_into(MEMORY_MERGE_TEXT, &"测试使用临时目录。".repeat(50));
            shot(&mut page, "merge-long");
            page.type_into(MEMORY_MERGE_TEXT, "测试使用临时目录，用完就删除。");
            page.changes_elsewhere(pair[1], MemoryChange::SetState(MemoryState::Archived));
            page.hear_of_memories();
            shot(&mut page, "merge-stranded");
            page.route("Escape", false);
            shot(&mut page, "merge-unlisted");
            page.changes_elsewhere(pair[1], MemoryChange::SetState(MemoryState::Active));
            page.hear_of_memories();
            page.click(&tidy(pair, "merge"));
            page.click(MEMORY_MERGE_CANCEL);
            page.click(&tidy(pair, "merge"));
            page.click(MEMORY_MERGE_CONFIRM);
            shot(&mut page, "merged");
            page.click(MEMORY_UNDO_MERGE);
        }
    }
}

/// Set `LILIA_PROJECT_PAGE_SNAPSHOT_DIR` to keep the images.
#[test]
fn memories_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open_memories();
    let project = MemoryPlace::Project(page.project.clone());
    let lock = page.remember(new(
        project.clone(),
        "写入锁由操作系统释放，进程崩溃后不会残留",
        "启动时提示被占用，说明另一个窗口或服务还在运行，不要删除锁文件。先看提示中写出的占用者，再决定关闭哪一个。",
    ));
    for (title, text) in [
        (
            "先说结论，再说原因",
            "回答用中文，第一句给出结论，细节放在后面。",
        ),
        (
            "版本号只在发布时修改",
            "平时的提交不改版本号，发布前统一更新。",
        ),
    ] {
        page.remember(new(MemoryPlace::Global, title, text));
    }
    for number in 0..12 {
        let title = format!("存储测试使用临时目录 {number}");
        let mut other = new(project.clone(), &title, "不要读取用户目录中的真实数据库。");
        other.always = false;
        page.remember(other);
    }
    page.click(&row(&lock));
    page.type_into(
        MEMORY_TEXT,
        "启动时提示被占用，说明另一个窗口或服务还在运行。",
    );
    page.click(MEMORY_SAVE);
    let now = page.desk.store().shell().now_unix_ms().get_untracked();
    let mut provided = page.memories();
    provided.reverse();
    for (number, memory) in provided.iter_mut().enumerate() {
        memory.content.tags = vec!["存储".into(), "启动".into()];
        if number % 3 != 0 {
            memory.provided_count = 12 * number as u64;
            memory.last_provided_at = Some(now - number as i64 * 30_000_000);
        }
    }
    page.desk.store().memories().all().set(provided);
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
        for width in [1280, 560] {
            let mut shot = |page: &mut Page, step: &str| {
                page.handle_program_messages();
                page.desk.layout();
                snapshot(
                    &mut page.desk,
                    &mut snapshots,
                    "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                    &format!("memory-{step}-{width}-{name}"),
                );
            };
            page.desk.viewport = Size::new(width, 800);
            page.click(TASK_CLOSE);
            shot(&mut page, "list");
            page.click(MEMORIES_FILTER);
            shot(&mut page, "filter");
            page.click(MEMORIES_FILTER);
            page.click(&row(&lock));
            shot(&mut page, "detail");
            page.click(MEMORY_HISTORY);
            shot(&mut page, "versions");
            page.click(&version(1));
            shot(&mut page, "changes");
            page.click(VERSIONS_BACK);
            page.type_into(MEMORY_TEXT, "我的内容");
            shot(&mut page, "unsaved");
            let elsewhere = format!("别处在 {width} 写的 {name}");
            let store = page.desk.store();
            store.memories().all().update(|all| {
                let memory = all.iter_mut().find(|one| one.id == lock.id).unwrap();
                memory.content.text = elsewhere;
            });
            shot(&mut page, "conflict");
            page.click(TASK_DROP_EDITS);
            page.click(TASK_CLOSE);
            page.click(MEMORIES_NEW);
            shot(&mut page, "new");
            page.click(MEMORY_CANCEL);
            page.click(&row(&lock));
        }
    }
}
