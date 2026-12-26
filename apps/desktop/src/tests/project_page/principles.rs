use lilia_contracts::{
    AssetContent, AssetKind, AssetUsage, DesignPrinciple, ProjectArchiveState, ProjectAsset,
    ProjectAssetId,
};
use lilia_product::{AssetChange, AssetPatch, NewAsset};
use nana_ui::runtime::{SegmentedOption, SegmentedOptionChosen};
use nana_ui_platform::WindowEvent;

use super::*;
use crate::messages::{AssetMsg, TasksLoaded};
use crate::store::{AssetDraft, AssetsStoreStoreFields, new_asset_key, task_untracked};
use crate::tests::replace_answers::Conversation;
use target_ids::{
    ASSET_CANCEL, ASSET_DELETE, ASSET_HISTORY, ASSET_HISTORY_BACK, ASSET_HISTORY_OLDER, ASSET_MENU,
    ASSET_RESTORE, ASSET_SAVE, ASSET_TITLE, PRINCIPLE_EXAMPLES, PRINCIPLE_SCOPE, PRINCIPLE_TEXT,
    PRINCIPLE_USAGE, PRINCIPLES_NEW, TASK_DROP_EDITS, TASK_KEEP_EDITS, TASK_PRINCIPLES,
    TASK_SAVE_EDITS,
};

pub(super) fn content(title: &str, text: &str, scope: &str) -> DesignPrinciple {
    DesignPrinciple {
        title: title.into(),
        text: text.into(),
        scope: scope.into(),
        ..DesignPrinciple::default()
    }
}

fn becomes(content: DesignPrinciple) -> AssetChange {
    AssetChange::Edit(AssetPatch {
        content: Some(AssetContent::DesignPrinciple(content)),
        usage: None,
    })
}

fn used(usage: AssetUsage) -> AssetChange {
    AssetChange::Edit(AssetPatch {
        content: None,
        usage: Some(usage),
    })
}

fn text_of(asset: &ProjectAsset) -> &DesignPrinciple {
    asset.current.content.as_principle().unwrap()
}

pub(super) fn row(asset: &ProjectAsset) -> String {
    target_ids::asset_row_target_id(asset.id.as_str())
}

pub(super) fn version(number: u32) -> String {
    target_ids::asset_version_target_id(number)
}

impl Page {
    pub(super) fn open_design() -> Self {
        let mut page = Self::open();
        page.show_tab(ProjectPageView::Design);
        page
    }

    pub(super) fn run_on_asset(
        &self,
        actor: Actor,
        command: ProductCommand,
    ) -> Option<ProjectAsset> {
        let key = uuid::Uuid::new_v4().to_string();
        let mut meta =
            ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
        meta.actor = Some(actor);
        if let ProductCommand::ChangeAsset { id, .. } = &command {
            meta.expected_revision = Some(self.asset(id).revision.into());
        }
        let outcome = self.service().execute(&meta, &command).unwrap();
        outcome.asset().cloned()
    }

    pub(super) fn add_principle(
        &mut self,
        usage: AssetUsage,
        content: DesignPrinciple,
    ) -> ProjectAsset {
        let command = ProductCommand::CreateAsset(NewAsset {
            project_id: self.project.clone(),
            content: AssetContent::DesignPrinciple(content),
            usage,
        });
        let asset = self.run_on_asset(Actor::User, command).unwrap();
        self.desk.send(ProjectPageMsg::Reload);
        self.handle_program_messages();
        asset
    }

    /// A change of an agent the window has not heard of.
    pub(super) fn agent_writes(&self, asset: &ProjectAsset, change: AssetChange) {
        let session = AgentSessionRef::new("another").unwrap();
        let id = asset.id.clone();
        let command = ProductCommand::ChangeAsset { id, change };
        self.run_on_asset(Actor::Agent { session }, command);
    }

    /// The event log tells the window of a change of an agent.
    pub(super) fn hear_of(&mut self, asset: &ProjectAsset) {
        let changed = vec![(asset.id.as_str().to_owned(), true)];
        self.desk.send(ProjectPageMsg::Changed(changed));
        self.handle_program_messages();
    }

    pub(super) fn assets(&self) -> Vec<ProjectAsset> {
        self.service().assets_in_project(&self.project).unwrap()
    }

    pub(super) fn asset(&self, id: &ProjectAssetId) -> ProjectAsset {
        self.service().asset(id).unwrap()
    }

    pub(super) fn versions(&self, asset: &ProjectAsset) -> usize {
        let versions = self.service().asset_versions(&asset.id, None, 100);
        versions.unwrap().items.len()
    }

    fn delete_project(&mut self) {
        let cx = self.desk.document.context_mut();
        let app = &mut self.desk.app;
        app.delete_project(WindowId::PRIMARY, cx, self.project.as_str())
            .unwrap();
        self.handle_program_messages();
    }

    /// Shows the principles of the default workspace.
    fn show_default_workspace(&mut self) {
        self.project = lilia_contracts::default_workspace_project_id();
        self.show();
        self.show_tab(ProjectPageView::Design);
    }

    pub(super) fn draft_of(&self, key: &str) -> Option<AssetDraft> {
        let drafts = self.desk.store().project_page().assets().drafts();
        drafts.with(|drafts| drafts.get(key).cloned())
    }

    pub(super) fn selected_asset(&self) -> String {
        let principles = self.desk.store().project_page().assets();
        principles.selected().get_untracked()
    }

    pub(super) fn press_enter_at(&mut self, target: &str) {
        self.desk.layout();
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let world = self.desk.document.context().world();
        let node = session.targets.mounted_node_id(world, target).unwrap();
        let document = session.document;
        let cx = self.desk.document.context_mut();
        cx.focus_node(document, node).unwrap();
        self.route("Enter", false);
    }

    pub(super) fn is_disabled(&self, target: &str) -> bool {
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let context = self.desk.document.context();
        let node = session.targets.mounted_node_id(context.world(), target);
        let button = Entity::<nana_ui::runtime::Button>::from_stable_id(node.unwrap());
        context.read(button, |button| button.disabled).unwrap()
    }

    pub(super) fn open_new(&mut self, kind: &str) {
        self.click(target_ids::DESIGN_NEW);
        self.click(kind);
    }

    /// The tabs and the button beside them stand side by side in view.
    fn header_fits(&mut self, width: f32) -> bool {
        self.desk.layout();
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let world = self.desk.document.context().world();
        let place = |target| {
            let node = session.targets.mounted_node_id(world, target).unwrap();
            let place = world.layout_box(node).unwrap();
            (place.x, place.x + place.width)
        };
        let (tab, create) = (place(target_ids::DESIGN_TAB), place(target_ids::DESIGN_NEW));
        let end = if self.is_shown(target_ids::TASK_DETAIL) {
            place(target_ids::TASK_DETAIL).0
        } else {
            width
        };
        tab.1 <= create.0 && create.1 <= end
    }

    fn write_new(&mut self, title: &str, text: &str) {
        self.open_new(PRINCIPLES_NEW);
        self.type_into(ASSET_TITLE, title);
        self.type_into(PRINCIPLE_TEXT, text);
    }

    fn set_archived(&self, archived: bool) {
        self.with_harness(|harness| {
            let products = harness.product_store();
            let mut project = products.get_project(&self.project).unwrap();
            project.archive = if archived {
                ProjectArchiveState::Archived
            } else {
                ProjectArchiveState::Active
            };
            project.revision = project.revision.next();
            products.upsert_project(&project).unwrap();
        });
    }
}

#[test]
fn a_principle_is_written_and_created_once() {
    let mut page = Page::open();
    page.desk
        .emit::<SegmentedOption, _>(target_ids::DESIGN_TAB, SegmentedOptionChosen);
    page.handle_program_messages();
    page.open_new(PRINCIPLES_NEW);
    assert!(page.is_focused(ASSET_TITLE));
    page.type_text("修改只经过一个入口");
    assert!(page.is_disabled(ASSET_SAVE));
    page.type_into(PRINCIPLE_TEXT, "都使用同一个写入入口。");
    page.click(PRINCIPLE_USAGE);
    page.click(&target_ids::principle_usage_choice_target_id("WithTask"));

    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    page.click(ASSET_SAVE);
    let key = new_asset_key(AssetKind::Principle, page.project.as_str());
    page.desk.send(AssetMsg::Save(key.clone()));
    drop(release);
    page.settle(&inbox);
    let created = page.assets();
    assert_eq!(created.len(), 1);
    assert_eq!(text_of(&created[0]).text, "都使用同一个写入入口。");
    assert_eq!(created[0].usage, AssetUsage::WithTask);
    assert_eq!(page.selected_asset(), created[0].id.as_str());
    assert_eq!(page.draft_of(&key), None);
    assert_eq!(page.name(ASSET_TITLE), "标题");
    assert_eq!(
        page.name(&row(&created[0])),
        "修改只经过一个入口，任务选中时提供"
    );
}

#[test]
fn what_is_being_written_belongs_to_its_project() {
    let mut page = Page::open_design();
    page.write_new("第一条", "先写在这里");
    let first = page.project.clone();
    let other = page.with_harness(|harness| harness.create_project("另一个", None).unwrap().id);
    page.project = other;
    page.show();
    page.show_tab(ProjectPageView::Design);
    assert!(!page.is_shown(ASSET_TITLE));
    page.write_new("第二条", "写在另一个项目");
    page.click(ASSET_SAVE);
    assert_eq!(page.assets().len(), 1);

    page.project = first;
    page.show();
    page.show_tab(ProjectPageView::Tasks);
    page.show_tab(ProjectPageView::Design);
    page.open_new(PRINCIPLES_NEW);
    page.click(ASSET_SAVE);
    let created = page.assets();
    assert_eq!(text_of(&created[0]).title, "第一条");
    assert_eq!(text_of(&created[0]).text, "先写在这里");
}

#[test]
fn a_principle_that_is_created_while_the_user_is_elsewhere_does_not_open() {
    let mut page = Page::open_design();
    let old = page.add_principle(AssetUsage::Always, content("旧的", "内容", ""));
    page.write_new("新的", "内容");
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    page.click(ASSET_SAVE);
    page.click(&row(&old));
    drop(release);
    page.settle(&inbox);
    assert_eq!(page.assets().len(), 2);
    assert_eq!(page.selected_asset(), old.id.as_str());
    assert!(page.toast().contains("新的"));
}

#[test]
fn a_refused_creation_can_be_tried_again() {
    let mut page = Page::open_design();
    page.write_new("第一条", "内容");
    page.set_archived(true);
    page.click(ASSET_SAVE);
    assert!(page.assets().is_empty());
    page.set_archived(false);
    page.click(TASK_SAVE_EDITS);
    assert_eq!(page.assets().len(), 1);
    assert!(!page.is_shown(TASK_SAVE_EDITS));
}

#[test]
fn edits_wait_for_the_user_and_are_saved_once() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("一", "旧的", ""));
    let other = page.add_principle(AssetUsage::Always, content("二", "另一条", ""));
    page.click(&row(&asset));
    page.type_into(PRINCIPLE_TEXT, "新的");
    page.click(&row(&other));
    page.show_tab(ProjectPageView::Tasks);
    page.show_tab(ProjectPageView::Design);
    assert_eq!(page.asset(&asset.id), asset);
    assert_eq!(page.request_close(), []);
    assert!(page.asks());
    page.click(target_ids::CONFIRM_DIALOG_CANCEL);

    page.click(&row(&asset));
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    page.click(ASSET_SAVE);
    page.desk.send(AssetMsg::Save(asset.id.as_str().to_owned()));
    // The user goes on while it is being saved.
    page.type_into(PRINCIPLE_SCOPE, "所有代码");
    drop(release);
    page.settle(&inbox);
    assert_eq!(page.versions(&asset), 2);
    let saved = page.asset(&asset.id);
    assert_eq!(text_of(&saved).text, "新的");
    assert_eq!(text_of(&saved).scope, "");
    page.click(ASSET_SAVE);
    page.settle(&inbox);
    let saved = page.asset(&asset.id);
    assert_eq!(text_of(&saved).scope, "所有代码");
    assert_eq!(text_of(&saved).text, "新的");
    assert_eq!(page.draft_of(asset.id.as_str()), None);
    assert_eq!(page.asset(&other.id), other);
}

#[test]
fn text_that_is_too_long_is_not_sent() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("一", "旧的", ""));
    page.click(&row(&asset));
    let long = "长".repeat(lilia_product::PRINCIPLE_MAX_CHARS + 1);
    page.type_into(PRINCIPLE_EXAMPLES, &long);
    assert!(page.is_disabled(ASSET_SAVE));
    page.type_into(PRINCIPLE_EXAMPLES, "短");
    assert!(!page.is_disabled(ASSET_SAVE));
}

#[test]
fn a_change_by_an_agent_is_decided_on_before_saving() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", "范围"));
    page.click(&row(&asset));
    page.type_into(PRINCIPLE_TEXT, "我的内容");
    page.agent_writes(&asset, becomes(content("标题", "内容", "代理的范围")));
    page.hear_of(&asset);
    assert!(page.is_disabled(ASSET_SAVE));
    page.click(TASK_KEEP_EDITS);
    // Keeping saves nothing yet, and what the agent wrote elsewhere stays.
    assert_eq!(text_of(&page.asset(&asset.id)).text, "内容");
    page.click(ASSET_SAVE);
    let saved = page.asset(&asset.id);
    let expected = content("标题", "我的内容", "代理的范围");
    assert_eq!(text_of(&saved), &expected);

    page.type_into(PRINCIPLE_TEXT, "又一次修改");
    page.agent_writes(&asset, used(AssetUsage::WithTask));
    page.hear_of(&asset);
    page.click(TASK_DROP_EDITS);
    assert_eq!(page.draft_of(asset.id.as_str()), None);
    assert_eq!(text_of(&page.asset(&asset.id)), &expected);
}

#[test]
fn the_event_log_tells_the_window_of_a_change() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    let inbox = page.desk.app.run_in_background();
    page.desk.app.follow_event_log();
    page.agent_writes(&asset, becomes(content("代理的标题", "内容", "")));
    while page.name(&row(&asset)) != "代理的标题，始终提供" {
        let message = inbox.recv_timeout(Duration::from_secs(60)).unwrap();
        page.desk.send(message);
        page.settle(&inbox);
    }
}

#[test]
fn a_save_that_comes_too_late_overwrites_nothing() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    page.click(&row(&asset));
    page.type_into(PRINCIPLE_TEXT, "我的内容");
    page.agent_writes(&asset, becomes(content("标题", "代理的内容", "")));
    page.click(ASSET_SAVE);
    assert_eq!(text_of(&page.asset(&asset.id)).text, "代理的内容");
    assert!(page.is_shown(TASK_KEEP_EDITS));
    let draft = page.draft_of(asset.id.as_str()).unwrap();
    let kept = draft.content.as_principle().unwrap();
    assert_eq!(kept.text, "我的内容");
}

#[test]
fn a_new_place_in_the_list_does_not_stand_against_an_edit() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    page.click(&row(&asset));
    page.type_into(PRINCIPLE_TEXT, "我的内容");
    let first = page.add_principle(AssetUsage::Always, content("一", "内容", ""));
    let last = page.add_principle(AssetUsage::Always, content("二", "内容", ""));
    let below = |one: &ProjectAsset| AssetChange::Reorder {
        after: Some(one.id.clone()),
    };
    page.agent_writes(&asset, below(&first));
    page.hear_of(&asset);
    assert!(!page.is_shown(TASK_KEEP_EDITS));
    // The window does not know of this one.
    page.agent_writes(&asset, below(&last));
    page.click(ASSET_SAVE);
    let saved = page.asset(&asset.id);
    assert_eq!(text_of(&saved).text, "我的内容");
    assert_eq!(page.assets().last(), Some(&saved));
}

#[test]
fn text_for_a_deleted_principle_can_still_be_found() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    page.click(&row(&asset));
    page.type_into(PRINCIPLE_TEXT, "没存的内容");
    page.agent_writes(&asset, AssetChange::Delete);
    page.hear_of(&asset);
    page.click(target_ids::TASK_CLOSE);
    page.click(&row(&asset));
    assert!(!page.is_shown(ASSET_SAVE));
    page.click(TASK_DROP_EDITS);
    assert!(!page.is_shown(&row(&asset)));
    assert_eq!(page.selected_asset(), "");
}

#[test]
fn a_change_that_arrives_while_the_deletion_is_asked_for_is_not_deleted() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    page.click(&row(&asset));
    page.click(ASSET_MENU);
    page.click(ASSET_DELETE);
    page.agent_writes(&asset, becomes(content("标题", "代理的内容", "")));
    page.hear_of(&asset);
    page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert_eq!(text_of(&page.asset(&asset.id)).text, "代理的内容");
    assert_eq!(page.toast(), "这条原则刚有新的修改，请再看一次");
}

#[test]
fn deleting_asks_first_and_takes_nothing_the_user_has_not_seen() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    page.click(&row(&asset));
    let delete = |page: &mut Page| {
        page.click(ASSET_MENU);
        page.click(ASSET_DELETE);
        assert!(page.asks());
    };
    delete(&mut page);
    page.agent_writes(&asset, becomes(content("标题", "代理的内容", "")));
    page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert_eq!(page.assets().len(), 1);
    assert_eq!(page.toast(), "这条原则刚有新的修改，请再看一次");
    delete(&mut page);
    page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert!(page.assets().is_empty());
    assert!(!page.is_shown(ASSET_TITLE));
}

#[test]
fn an_old_version_is_compared_and_restored_as_a_new_one() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "第一版", ""));
    page.agent_writes(&asset, becomes(content("标题", "第二版", "")));
    page.hear_of(&asset);
    page.click(&row(&asset));
    page.press_enter_at(ASSET_HISTORY);
    assert!(page.is_focused(&version(2)));
    assert!(page.name(&version(2)).ends_with("，当前"));
    page.click(&version(2));
    assert!(page.is_disabled(ASSET_RESTORE));
    page.click(&version(1));

    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    page.press_enter_at(ASSET_RESTORE);
    let id = asset.id.as_str().to_owned();
    page.desk.send(AssetMsg::Restore(id));
    drop(release);
    page.settle(&inbox);
    let restored = page.asset(&asset.id);
    assert_eq!(text_of(&restored).text, "第一版");
    assert_eq!(restored.current.number, 3);
    assert_eq!(restored.current.restored_from, Some(1));
    assert!(page.is_focused(&version(3)));
    assert!(page.name(&version(3)).contains("恢复自版本 1"));
    page.press_enter_at(ASSET_HISTORY_BACK);
    assert!(page.is_focused(ASSET_HISTORY));
}

#[test]
fn a_version_is_not_restored_over_a_change_the_user_has_not_seen() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "第一版", ""));
    page.agent_writes(&asset, becomes(content("标题", "第二版", "")));
    page.hear_of(&asset);
    page.click(&row(&asset));
    page.click(ASSET_HISTORY);
    page.click(&version(1));
    page.agent_writes(&asset, becomes(content("标题", "第三版", "")));
    page.click(ASSET_RESTORE);
    // The second press of a double click.
    page.click(ASSET_RESTORE);
    assert_eq!(page.asset(&asset.id).current.number, 3);
    assert!(page.is_shown(&version(3)));
    page.click(&version(1));
    page.click(ASSET_RESTORE);
    assert_eq!(text_of(&page.asset(&asset.id)).text, "第一版");
}

#[test]
fn edits_stay_when_an_old_version_is_restored() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "第一版", ""));
    page.agent_writes(&asset, becomes(content("标题", "第二版", "")));
    page.hear_of(&asset);
    page.click(&row(&asset));
    page.type_into(PRINCIPLE_SCOPE, "我的范围");
    page.click(ASSET_HISTORY);
    page.click(&version(1));
    page.click(ASSET_RESTORE);
    page.click(ASSET_HISTORY_BACK);
    page.click(ASSET_SAVE);
    let saved = page.asset(&asset.id);
    assert_eq!(text_of(&saved), &content("标题", "第一版", "我的范围"));
}

#[test]
fn old_versions_are_read_in_parts_and_only_for_their_principle() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "1", ""));
    for number in 2..=25 {
        page.agent_writes(&asset, becomes(content("标题", &number.to_string(), "")));
    }
    let other = page.add_principle(AssetUsage::Always, content("另一条", "内容", ""));
    page.click(&row(&asset));
    page.click(ASSET_HISTORY);
    assert!(page.is_shown(&version(6)) && !page.is_shown(&version(5)));
    page.click(ASSET_HISTORY_OLDER);
    assert!(page.is_shown(&version(1)));
    assert!(!page.is_shown(ASSET_HISTORY_OLDER));
    // What was read stays when a new version comes.
    page.agent_writes(&asset, becomes(content("标题", "26", "")));
    page.hear_of(&asset);
    assert!(page.is_shown(&version(26)) && page.is_shown(&version(1)));

    let read = page.service().asset_versions(&asset.id, None, 20).unwrap();
    page.click(&row(&other));
    page.click(ASSET_HISTORY);
    page.desk.send(AssetMsg::VersionsRead {
        id: asset.id.as_str().to_owned(),
        before: None,
        read: Some(read),
    });
    assert!(page.is_shown(&version(1)) && !page.is_shown(&version(26)));
}

#[test]
fn versions_that_could_not_be_read_are_read_again() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    page.click(&row(&asset));
    let inbox = page.desk.app.run_in_background();
    page.click(ASSET_HISTORY);
    page.settle(&inbox);
    page.desk.send(AssetMsg::VersionsRead {
        id: asset.id.as_str().to_owned(),
        before: None,
        read: None,
    });
    page.click(target_ids::ASSET_HISTORY_RETRY);
    page.settle(&inbox);
    assert!(!page.is_shown(target_ids::ASSET_HISTORY_RETRY));
    assert!(page.is_shown(&version(1)));
}

#[test]
fn principles_that_could_not_be_read_are_read_again() {
    let mut page = Page::open_design();
    let command = ProductCommand::CreateAsset(NewAsset {
        project_id: page.project.clone(),
        content: AssetContent::DesignPrinciple(content("标题", "内容", "")),
        usage: AssetUsage::Always,
    });
    let asset = page.run_on_asset(Actor::User, command).unwrap();
    let project = page.project.as_str().to_owned();
    page.desk.send(ProjectPageMsg::Loaded(Box::new(TasksLoaded {
        projects: [project.clone()].into(),
        failed_assets: [project].into(),
        ..TasksLoaded::default()
    })));
    page.handle_program_messages();
    page.click(target_ids::ASSETS_RETRY);
    assert!(page.is_shown(&row(&asset)));
}

#[test]
fn an_open_principle_outlives_a_failed_read_of_the_tasks() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    page.click(&row(&asset));
    page.type_into(PRINCIPLE_TEXT, "没存的内容");
    let database = page._home.path().join("db").join("product.db");
    let database = rusqlite::Connection::open(database).unwrap();
    let rename = |from: &str, to: &str| {
        let command = format!("ALTER TABLE {from} RENAME TO {to}");
        database.execute_batch(&command).unwrap();
    };
    for table in ["product_entities", "project_assets"] {
        rename(table, "away");
        page.desk.send(ProjectPageMsg::Reload);
        page.handle_program_messages();
        rename("away", table);
        let principles = page.desk.store().project_page().assets();
        let failed = principles.failed_projects().get_untracked();
        assert_eq!(failed.is_empty(), table == "product_entities");
        assert!(page.is_shown(ASSET_SAVE) && !page.is_shown(TASK_DROP_EDITS));
    }
    page.click(ASSET_SAVE);
    assert_eq!(text_of(&page.asset(&asset.id)).text, "没存的内容");
}

#[test]
fn a_principle_that_is_deleted_elsewhere_is_named_in_the_conflict_of_a_task() {
    let mut page = Page::open();
    let asset = page.add_principle(AssetUsage::WithTask, content("第一条", "内容", ""));
    let task = page.add("旧调用方改用新入口", |_| {});
    page.change(&task.id, TaskChange::SetPrinciples(vec![asset.id.clone()]));
    page.select(&task);
    page.type_into(target_ids::TASK_DESCRIPTION, "写到一半");
    page.agent_writes(&asset, AssetChange::Delete);
    page.hear_of(&asset);
    page.leave_field();
    let store = page.desk.store();
    let current = task_untracked(store, task.id.as_str()).unwrap();
    assert!(current.principle_ids.is_empty());
    let drafts = store.project_page().drafts();
    let draft = drafts.with(|drafts| drafts[task.id.as_str()].clone());
    assert!(draft.conflict_text(&current).contains("设计原则"));
}

#[test]
fn a_task_takes_principles_and_gives_them_back() {
    let mut page = Page::open();
    let task = page.add("旧调用方改用新入口", |_| {});
    page.select(&task);
    assert!(!page.is_shown(TASK_PRINCIPLES));
    page.add_principle(AssetUsage::Always, content("总是", "内容", ""));
    assert!(!page.is_shown(TASK_PRINCIPLES));
    let first = page.add_principle(AssetUsage::WithTask, content("第一条", "内容", ""));
    let second = page.add_principle(AssetUsage::WithTask, content("第二条", "内容", ""));

    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    page.click(TASK_PRINCIPLES);
    let choice =
        |asset: &ProjectAsset| target_ids::task_principle_choice_target_id(asset.id.as_str());
    let remove =
        |asset: &ProjectAsset| target_ids::task_principle_remove_target_id(asset.id.as_str());
    page.click(&choice(&first));
    page.click(&choice(&second));
    drop(release);
    page.settle(&inbox);
    let chosen = |page: &Page| page.task(&task.id).principle_ids;
    assert_eq!(chosen(&page), [first.id.clone(), second.id.clone()]);
    assert!(page.is_shown(&choice(&first)));
    page.click(&choice(&first));
    page.settle(&inbox);
    assert_eq!(chosen(&page), std::slice::from_ref(&second.id));
    page.click(TASK_PRINCIPLES);

    // It can go although it is not used any more.
    page.agent_writes(&second, used(AssetUsage::Disabled));
    page.hear_of(&second);
    page.settle(&inbox);
    assert_eq!(page.name(&remove(&second)), "移除原则：第二条");
    page.click(&remove(&second));
    page.settle(&inbox);
    assert!(chosen(&page).is_empty());
}

#[test]
fn a_principle_that_was_disabled_meanwhile_is_not_taken() {
    let mut page = Page::open();
    let task = page.add("旧调用方改用新入口", |_| {});
    let asset = page.add_principle(AssetUsage::WithTask, content("第一条", "内容", ""));
    page.select(&task);
    page.agent_writes(&asset, used(AssetUsage::Disabled));
    page.click(TASK_PRINCIPLES);
    page.click(&target_ids::task_principle_choice_target_id(
        asset.id.as_str(),
    ));
    assert!(page.task(&task.id).principle_ids.is_empty());
    assert_eq!(page.toast(), "这条原则已停用，请先启用");
}

#[test]
fn what_is_written_for_a_deleted_project_goes_where_its_principles_go() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    page.write_new("还没创建", "内容");
    let key = new_asset_key(AssetKind::Principle, page.project.as_str());
    page.delete_project();
    let moved = page.asset(&asset.id);
    let shown = page.desk.store().project_page().assets().all();
    assert_eq!(shown.get_untracked(), [moved]);
    page.show_default_workspace();
    page.write_new("另一条", "内容");
    let other = new_asset_key(AssetKind::Principle, page.project.as_str());
    for key in [&key, &other] {
        page.click(&target_ids::asset_row_target_id(key));
        page.click(ASSET_SAVE);
    }
    let principles = page.assets();
    let titles: Vec<_> = principles.iter().map(|one| one.title()).collect();
    assert_eq!(titles, ["标题", "还没创建", "另一条"]);
    let usages = principles.iter().map(|one| one.usage);
    assert_eq!(
        usages.collect::<Vec<_>>(),
        [
            AssetUsage::Disabled,
            AssetUsage::Disabled,
            AssetUsage::Always
        ]
    );
}

#[test]
fn a_new_principle_whose_project_was_deleted_can_still_be_provided() {
    let mut page = Page::open_design();
    page.write_new("新的", "内容");
    let key = new_asset_key(AssetKind::Principle, page.project.as_str());
    page.delete_project();
    page.show_default_workspace();
    page.click(&target_ids::asset_row_target_id(&key));
    assert_eq!(page.name(PRINCIPLE_USAGE), "使用方式：已停用");
    page.click(PRINCIPLE_USAGE);
    page.click(&target_ids::principle_usage_choice_target_id("Always"));
    page.desk.send(ProjectPageMsg::Reload);
    page.handle_program_messages();
    page.click(ASSET_SAVE);
    assert_eq!(page.assets()[0].usage, AssetUsage::Always);
}

#[test]
fn an_edit_stored_before_its_project_was_deleted_is_not_reported_as_failed() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "第一版", ""));
    page.click(&row(&asset));
    page.type_into(PRINCIPLE_TEXT, "第二版");
    let inbox = page.desk.app.run_in_background();
    page.click(ASSET_SAVE);
    while page.asset(&asset.id).current.number == 1 {
        std::thread::sleep(Duration::from_millis(5));
    }
    page.delete_project();
    page.settle(&inbox);
    assert_eq!(page.draft_of(asset.id.as_str()), None);
    page.show_default_workspace();
    page.settle(&inbox);
    page.click(&row(&asset));
    assert!(!page.is_shown(TASK_KEEP_EDITS));
    assert_eq!(text_of(&page.asset(&asset.id)).text, "第二版");
}

#[test]
fn an_edit_that_its_deleted_project_dropped_stays_with_the_user() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "第一版", ""));
    page.click(&row(&asset));
    page.type_into(PRINCIPLE_TEXT, "第二版");
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    page.click(ASSET_SAVE);
    page.delete_project();
    drop(release);
    page.settle(&inbox);
    let draft = page.draft_of(asset.id.as_str()).unwrap();
    assert!(draft.sent.is_none() && draft.failed.is_some());
    assert_eq!(draft.content.as_principle().unwrap().text, "第二版");
    assert_eq!(text_of(&page.asset(&asset.id)).text, "第一版");
}

#[test]
fn a_creation_that_waits_when_its_project_is_deleted_can_be_tried_again() {
    let mut page = Page::open_design();
    page.write_new("新的", "内容");
    let key = new_asset_key(AssetKind::Principle, page.project.as_str());
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    page.click(ASSET_SAVE);
    page.delete_project();
    drop(release);
    page.settle(&inbox);
    page.show_default_workspace();
    page.settle(&inbox);
    page.click(&target_ids::asset_row_target_id(&key));
    page.click(TASK_SAVE_EDITS);
    page.settle(&inbox);
    assert_eq!(page.assets().len(), 1);
    assert_eq!(page.draft_of(&key), None);
}

#[test]
fn a_principle_stored_before_its_project_was_deleted_is_not_written_twice() {
    let mut page = Page::open_design();
    page.write_new("新的", "内容");
    let key = new_asset_key(AssetKind::Principle, page.project.as_str());
    let inbox = page.desk.app.run_in_background();
    page.click(ASSET_SAVE);
    while page.assets().is_empty() {
        std::thread::sleep(Duration::from_millis(5));
    }
    page.delete_project();
    page.settle(&inbox);
    assert_eq!(page.draft_of(&key), None);
    page.show_default_workspace();
    page.settle(&inbox);
    assert_eq!(page.assets().len(), 1);
    let created = page.assets().remove(0);
    assert!(page.is_shown(&row(&created)));
}

#[test]
fn a_new_principle_with_text_is_given_up_only_after_asking() {
    let mut page = Page::open_design();
    page.open_new(PRINCIPLES_NEW);
    page.click(ASSET_CANCEL);
    assert!(!page.asks() && !page.is_shown(ASSET_TITLE));
    page.write_new("新的", "内容");
    let key = new_asset_key(AssetKind::Principle, page.project.as_str());
    page.click(ASSET_CANCEL);
    page.click(target_ids::CONFIRM_DIALOG_CANCEL);
    let kept = page.draft_of(&key).unwrap().content;
    assert_eq!(kept.as_principle().unwrap().text, "内容");
    page.click(ASSET_CANCEL);
    page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert_eq!(page.draft_of(&key), None);
    assert!(!page.is_shown(ASSET_TITLE));
}

#[test]
fn the_focus_goes_on_from_what_is_gone() {
    let mut page = Page::open_design();
    page.write_new("新的", "内容");
    page.press_enter_at(ASSET_CANCEL);
    page.press_enter_at(target_ids::CONFIRM_DIALOG_CONFIRM);
    page.desk.layout();
    assert!(page.is_focused(target_ids::DESIGN_NEW));

    page.write_new("新的", "内容");
    page.press_enter_at(ASSET_SAVE);
    page.desk.layout();
    let asset = page.assets().remove(0);
    assert_eq!(page.selected_asset(), asset.id.as_str());
    assert!(page.is_focused(ASSET_TITLE));

    page.type_into(PRINCIPLE_TEXT, "我的内容");
    page.press_enter_at(ASSET_SAVE);
    page.desk.layout();
    assert!(page.is_focused(ASSET_TITLE));

    page.type_into(PRINCIPLE_TEXT, "又一次修改");
    page.agent_writes(&asset, becomes(content("新的", "代理的内容", "")));
    page.hear_of(&asset);
    page.press_enter_at(TASK_KEEP_EDITS);
    page.desk.layout();
    assert!(page.is_focused(ASSET_TITLE));

    page.press_enter_at(target_ids::TASK_CLOSE);
    page.desk.layout();
    assert!(page.is_focused(&row(&asset)));
}

#[test]
fn the_focus_stays_where_the_user_went_while_a_principle_is_created() {
    let mut page = Page::open_design();
    let old = page.add_principle(AssetUsage::Always, content("旧的", "内容", ""));
    page.write_new("新的", "内容");
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    page.press_enter_at(ASSET_SAVE);
    let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
    let cx = page.desk.document.context_mut();
    let node = session.targets.mounted_node_id(cx.world(), &row(&old));
    cx.focus_node(session.document, node.unwrap()).unwrap();
    drop(release);
    page.settle(&inbox);
    assert_eq!(page.assets().len(), 2);
    assert!(page.is_focused(&row(&old)));
}

#[test]
fn a_restore_that_failed_is_told_after_the_versions_were_left() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "第一版", ""));
    page.agent_writes(&asset, becomes(content("标题", "第二版", "")));
    page.hear_of(&asset);
    page.click(&row(&asset));
    page.click(ASSET_HISTORY);
    page.click(&version(1));
    let inbox = page.desk.app.run_in_background();
    let release = page.hold();
    page.click(ASSET_RESTORE);
    page.click(ASSET_HISTORY_BACK);
    page.agent_writes(&asset, becomes(content("标题", "第三版", "")));
    drop(release);
    page.settle(&inbox);
    assert_eq!(text_of(&page.asset(&asset.id)).text, "第三版");
    assert!(page.toast().contains("没有恢复"));
}

#[test]
fn a_restore_that_its_deleted_project_dropped_is_told() {
    for leaves in [false, true] {
        let mut page = Page::open_design();
        let asset = page.add_principle(AssetUsage::Always, content("标题", "第一版", ""));
        page.agent_writes(&asset, becomes(content("标题", "第二版", "")));
        page.hear_of(&asset);
        page.click(&row(&asset));
        page.click(ASSET_HISTORY);
        page.click(&version(1));
        let inbox = page.desk.app.run_in_background();
        let release = page.hold();
        page.click(ASSET_RESTORE);
        if leaves {
            page.click(ASSET_HISTORY_BACK);
        }
        page.delete_project();
        drop(release);
        page.settle(&inbox);
        assert_eq!(text_of(&page.asset(&asset.id)).text, "第二版");
        assert!(page.toast().contains("没有恢复成功"));
    }
}

fn focus(window: &mut Conversation, target: &str) {
    let node = window.running.node(WindowId::PRIMARY, target).unwrap();
    let host = &mut window.running.host;
    let focused = host.with_document_mut(WindowId::PRIMARY, |document| {
        let id = document.document();
        document.context_mut().focus_node(id, node)
    });
    focused.unwrap().unwrap().unwrap();
}

fn hold_enter(window: &mut Conversation) {
    for _ in 0..5 {
        window.press("Enter", true);
        window.running.turn_for(Duration::from_millis(20));
    }
}

#[test]
fn a_held_enter_presses_only_once() {
    let mut window = Conversation::open(Vec::new());
    let harness = window.running.host.program().state.inner.harness_arc();
    let service = Arc::clone(harness.read().unwrap().product_service());
    let project = harness.read().unwrap().list_projects().unwrap()[0]
        .id
        .clone();
    let run = |seen: Option<&ProjectAsset>, command| {
        let key = uuid::Uuid::new_v4().to_string();
        let mut meta =
            ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
        meta.actor = Some(Actor::User);
        meta.expected_revision = seen.map(|seen| seen.revision.into());
        service.execute(&meta, &command).unwrap()
    };
    let new = NewAsset {
        project_id: project.clone(),
        content: AssetContent::DesignPrinciple(content("标题", "第一版", "")),
        usage: AssetUsage::WithTask,
    };
    let first = run(None, ProductCommand::CreateAsset(new));
    let first = first.asset().unwrap().clone();
    let change = becomes(content("标题", "第二版", ""));
    let id = first.id.clone();
    run(Some(&first), ProductCommand::ChangeAsset { id, change });
    let new = NewTask::new(project.clone(), "任务");
    let task = run(None, ProductCommand::CreateTask(new));
    let task = task.task().unwrap().id.clone();
    let store = window.running.store(WindowId::PRIMARY);
    let principles = store.project_page().assets();
    let host = &window.running.host;
    host.context_for(WindowId::PRIMARY)
        .dispatch(ProjectPageMsg::Open(project.as_str().to_owned()).into());
    window.running.turn_for(Duration::from_millis(100));
    show_project_view(store, ProjectPageView::Design);
    principles.selected().set(first.id.as_str().to_owned());
    window.running.turn_for(Duration::from_millis(100));

    focus(&mut window, ASSET_HISTORY);
    window.press("Enter", false);
    window
        .running
        .turn_until("the versions are read", |running| {
            running.node(WindowId::PRIMARY, &version(1)).is_some()
        });
    focus(&mut window, &version(1));
    window.press("Enter", false);
    window.running.turn_for(Duration::from_millis(50));
    focus(&mut window, ASSET_RESTORE);
    hold_enter(&mut window);
    assert_eq!(service.asset(&first.id).unwrap().current.number, 2);
    focus(&mut window, ASSET_HISTORY_BACK);
    window.press("Enter", false);
    hold_enter(&mut window);
    assert!(principles.history().with(Option::is_none));

    show_project_view(store, ProjectPageView::Tasks);
    let selected = store.project_page().selected();
    selected.set(task.as_str().to_owned());
    window.running.turn_for(Duration::from_millis(100));
    focus(&mut window, TASK_PRINCIPLES);
    window.press("Enter", false);
    window.running.turn_for(Duration::from_millis(50));
    let choice = target_ids::task_principle_choice_target_id(first.id.as_str());
    focus(&mut window, &choice);
    hold_enter(&mut window);
    assert!(service.task(&task).unwrap().principle_ids.is_empty());
    window.press("Enter", false);
    hold_enter(&mut window);
    window.running.turn_for(Duration::from_millis(100));
    assert_eq!(service.task(&task).unwrap().principle_ids, [first.id]);
}

/// Presses the key, unless it is down already, and keeps it down for five repeats.
fn hold(window: &mut Conversation, name: &'static str, is_down: bool) {
    let text = (name == " ").then_some(" ");
    for repeat in std::iter::repeat_n(false, usize::from(!is_down)).chain([true; 5]) {
        let key = KeyInput {
            repeat,
            ..key(name, false)
        };
        let host = &mut window.running.host;
        host.input(WindowId::PRIMARY, InputPayload::Key(key), text)
            .unwrap();
        window.running.turn_for(Duration::from_millis(20));
    }
}

fn open_principles() -> (Conversation, ProjectId) {
    let mut window = Conversation::open(Vec::new());
    let harness = window.running.host.program().state.inner.harness_arc();
    let project = harness.read().unwrap().list_projects().unwrap().remove(0);
    let open = ProjectPageMsg::Open(project.id.as_str().to_owned());
    window.running.send(WindowId::PRIMARY, open);
    let store = window.running.store(WindowId::PRIMARY);
    window.running.turn_until("the page is read", |_| {
        store.project_page().loaded().get_untracked()
    });
    show_project_view(store, ProjectPageView::Design);
    window
        .running
        .turn_until("the principles are shown", |running| {
            running.is_mounted(WindowId::PRIMARY, target_ids::DESIGN_NEW)
        });
    (window, project.id)
}

#[test]
fn a_held_key_does_not_act_where_the_focus_went() {
    for name in ["Enter", " "] {
        let (mut window, project) = open_principles();
        let harness = window.running.host.program().state.inner.harness_arc();
        let service = Arc::clone(harness.read().unwrap().product_service());
        let store = window.running.store(WindowId::PRIMARY);
        let key = new_asset_key(AssetKind::Principle, project.as_str());
        let draft_of = |key: &str| {
            let drafts = store.project_page().assets().drafts();
            drafts.with(|drafts| drafts.get(key).cloned())
        };

        focus(&mut window, target_ids::DESIGN_NEW);
        hold(&mut window, name, false);
        assert_eq!(draft_of(&key), None);
        focus(&mut window, PRINCIPLES_NEW);
        hold(&mut window, name, false);
        assert_eq!(
            draft_of(&key),
            Some(AssetDraft::blank(AssetKind::Principle))
        );
        focus(&mut window, PRINCIPLE_TEXT);
        hold(&mut window, " ", false);
        let typed = draft_of(&key).unwrap().content;
        assert_eq!(typed.as_principle().unwrap().text, " ".repeat(6));

        crate::store::edit_asset(store, &key, |draft| {
            draft.content = AssetContent::DesignPrinciple(content("标题", "内容", ""));
        });
        window.running.turn_for(Duration::from_millis(50));
        focus(&mut window, ASSET_SAVE);
        hold(&mut window, name, false);
        window.running.turn_until("it is created", |_| {
            !service.assets_in_project(&project).unwrap().is_empty()
        });
        window
            .running
            .turn_until("its draft is over", |_| draft_of(&key).is_none());
        let created = service.assets_in_project(&project).unwrap().remove(0);
        assert_eq!(draft_of(created.id.as_str()), None);

        crate::store::edit_asset(store, created.id.as_str(), |draft| {
            draft.content = AssetContent::DesignPrinciple(content("标题", "新的内容", ""));
        });
        window.running.turn_for(Duration::from_millis(50));
        focus(&mut window, ASSET_SAVE);
        hold(&mut window, name, false);
        window
            .running
            .turn_until("it is saved", |_| draft_of(created.id.as_str()).is_none());
        let saved = service.asset(&created.id).unwrap();
        assert_eq!(saved.current.number, 2);
    }
}

#[test]
fn a_key_that_was_pressed_elsewhere_does_not_act_in_the_window() {
    let (mut window, project) = open_principles();
    let store = window.running.store(WindowId::PRIMARY);
    let typed = || {
        let key = new_asset_key(AssetKind::Principle, project.as_str());
        let drafts = store.project_page().assets().drafts();
        drafts.with(|drafts| drafts[&key].content.as_principle().unwrap().text.len())
    };
    window
        .running
        .send(WindowId::PRIMARY, AssetMsg::OpenNew(AssetKind::Principle));
    window.running.turn_until("it can be written", |running| {
        running.is_mounted(WindowId::PRIMARY, PRINCIPLE_TEXT)
    });
    focus(&mut window, PRINCIPLE_TEXT);
    hold(&mut window, " ", false);
    assert_eq!(typed(), 6);
    for focused in [false, true] {
        let id = WindowId::PRIMARY;
        let changed = WindowEvent::FocusChanged { id, focused };
        window.running.host.window_event(changed);
    }
    hold(&mut window, " ", true);
    assert_eq!(typed(), 6);
    hold(&mut window, " ", false);
    assert_eq!(typed(), 12);
}

#[test]
fn all_tabs_fit_beside_the_button() {
    let mut page = Page::open_design();
    let asset = page.add_principle(AssetUsage::Always, content("标题", "内容", ""));
    for number in 0..12 {
        page.add(&format!("任务 {number}"), |_| {});
        page.add_milestone(&format!("里程碑 {number}"), |_| {});
    }
    let check = |page: &mut Page, narrowest: u32| {
        for width in (narrowest..=1280).step_by(10) {
            page.desk.viewport = Size::new(width, 800);
            // The page learns its width from the first pass and settles in the next ones.
            page.desk.layout();
            page.desk.layout();
            assert!(page.header_fits(width as f32), "at {width}");
        }
    };
    check(&mut page, 560);
    page.click(&row(&asset));
    check(&mut page, 1010);
}

/// Set `LILIA_PROJECT_PAGE_SNAPSHOT_DIR` to keep the images.
#[test]
fn principles_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open_design();
    let main = page.add_principle(
        AssetUsage::Always,
        DesignPrinciple {
            title: "修改只经过一个入口".into(),
            text: "界面和代理修改任务时，都使用同一个写入入口。".into(),
            scope: "所有写入任务和里程碑的代码".into(),
            examples: "新增一种修改时，先在入口里加一个命令。".into(),
            counterexamples: String::new(),
        },
    );
    let mut next = text_of(&main).clone();
    next.text = "界面、代理和自动化修改任务时，都使用同一个写入入口，不直接写数据。".into();
    page.agent_writes(&main, becomes(next.clone()));
    page.agent_writes(&main, AssetChange::Restore { version: 1 });
    next.counterexamples = "在界面代码里直接更新任务状态。".into();
    page.agent_writes(&main, becomes(next));
    page.add_principle(
        AssetUsage::Always,
        content("界面不显示技术说明", "内容", "所有界面文字"),
    );
    let long = "后台工作可以取消，取消以后不留下写了一半的文件，也不影响已经排队的其他工作";
    let chosen = page.add_principle(AssetUsage::WithTask, content(long, "内容", long));
    page.add_principle(AssetUsage::WithTask, content("迁移前先备份", "内容", ""));
    let old = page.add_principle(
        AssetUsage::WithTask,
        content("一个窗口只显示一个会话", "内容", "桌面端布局"),
    );
    let task = page.add("旧调用方改用新入口", |_| {});
    let both = vec![chosen.id.clone(), old.id.clone()];
    page.change(&task.id, TaskChange::SetPrinciples(both));
    for number in 0..12 {
        page.add(&format!("任务 {number}"), |_| {});
    }
    page.agent_writes(&old, used(AssetUsage::Disabled));
    page.hear_of(&old);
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
        for width in [1280, 1010, 560] {
            let mut shot = |page: &mut Page, step: &str| {
                page.handle_program_messages();
                page.desk.layout();
                snapshot(
                    &mut page.desk,
                    &mut snapshots,
                    "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                    &format!("principle-{step}-{width}-{name}"),
                );
            };
            page.desk.viewport = Size::new(width, 800);
            page.show_tab(ProjectPageView::Design);
            page.desk.layout();
            assert!(page.header_fits(width as f32));
            shot(&mut page, "list");
            page.click(&row(&main));
            assert!(width < 1010 || page.header_fits(width as f32));
            shot(&mut page, "detail");
            page.click(PRINCIPLE_USAGE);
            shot(&mut page, "usage");
            page.click(PRINCIPLE_USAGE);
            page.click(ASSET_HISTORY);
            shot(&mut page, "versions");
            page.click(&version(1));
            shot(&mut page, "changes");
            page.click(ASSET_HISTORY_BACK);
            page.type_into(PRINCIPLE_SCOPE, "我的范围");
            shot(&mut page, "unsaved");
            let scope = format!("代理在 {width} 写的 {name}");
            let mut changed = text_of(&page.asset(&main.id)).clone();
            changed.scope = scope;
            page.agent_writes(&main, becomes(changed));
            page.hear_of(&main);
            shot(&mut page, "conflict");
            page.click(TASK_DROP_EDITS);
            page.click(target_ids::TASK_CLOSE);
            page.open_new(PRINCIPLES_NEW);
            shot(&mut page, "new");
            page.click(ASSET_CANCEL);
            page.show_tab(ProjectPageView::Tasks);
            page.select(&task);
            shot(&mut page, "task");
            page.click(TASK_PRINCIPLES);
            shot(&mut page, "choose");
            page.click(TASK_PRINCIPLES);
            page.click(target_ids::TASK_CLOSE);
        }
    }
}
