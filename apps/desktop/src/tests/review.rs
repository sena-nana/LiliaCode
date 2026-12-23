use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{DiffEvent, DiffView};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, gpu_probe};

use super::desk::{Desk, git, repository, snapshot};
use super::support::{ScriptedAdapter, text};
use crate::messages::CodingMsg;
use crate::store::{
    ChangeView, ChangesStoreStoreFields, GitStoreStoreFields, ReviewComment, ToolsStoreStoreFields,
    WorkbenchStoreStoreFields,
};
use crate::target_ids;

impl Desk {
    fn files(&self) -> Vec<String> {
        let changes = self.store().tools().changes();
        let files = changes.files().get_untracked();
        files.iter().map(|file| file.diff.path.clone()).collect()
    }

    fn comments(&self) -> Vec<ReviewComment> {
        self.store().tools().changes().comments().get_untracked()
    }

    fn comment(&mut self, hunk: usize, line: usize, body: &str) {
        self.emit::<DiffView, _>(
            target_ids::DIFF_VIEW,
            DiffEvent::LineAccepted { hunk, line },
        );
        self.store()
            .tools()
            .changes()
            .draft_body()
            .set(body.to_owned());
        self.press(target_ids::DIFF_COMMENT_SAVE);
    }
}

#[test]
fn the_panel_follows_the_conversation_and_commits_only_the_chosen_files() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let root = workspace.path();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);

    let first = desk.conversation(
        &adapter,
        "first",
        &[
            ("src/a.rs", "ONE\ntwo\nthree\nfour\n"),
            ("src/new.rs", "new\n"),
        ],
    );
    assert_eq!(desk.files(), ["src/a.rs", "src/new.rs"]);
    desk.conversation(&adapter, "second", &[("src/b.rs", "B\n")]);
    assert_eq!(desk.files(), ["src/b.rs"]);
    desk.show(&first);
    assert_eq!(desk.files(), ["src/a.rs", "src/new.rs"]);

    desk.press(target_ids::DIFF_CHANGES_COMMIT_TOGGLE);
    desk.send(CodingMsg::ToggleCommitFile("src/new.rs".into()));
    let git_store = desk.store().tools().git();
    git_store.draft_commit_message().set("first work".into());
    desk.press(target_ids::DIFF_COMMIT_SUBMIT);
    assert_eq!(
        git(root, &["show", "--name-only", "--format=%s", "HEAD"]),
        "first work\n\nsrc/a.rs\n"
    );
    assert!(!desk.store().tools().changes().commit_open().get_untracked());
    let changes = desk.store().tools().changes().files().get_untracked();
    let uncommitted: Vec<bool> = changes.iter().map(|file| file.uncommitted).collect();
    assert_eq!(uncommitted, [false, true]);
}

#[test]
fn comments_survive_a_restart_and_reach_the_agent_with_their_place() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let root = workspace.path();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);
    let conversation = desk.conversation(
        &adapter,
        "comments",
        &[("src/a.rs", "one\nTWO\nthree\nFOUR\n")],
    );
    desk.comment(0, 2, "说明原因");
    desk.comment(0, 5, "拆成函数\n并补测试");
    let quotes: Vec<String> = desk.comments().into_iter().map(|c| c.quote).collect();
    assert_eq!(quotes, ["TWO", "FOUR"]);

    // A comment that is still being written waits for its conversation.
    desk.emit::<DiffView, _>(
        target_ids::DIFF_VIEW,
        DiffEvent::LineAccepted { hunk: 0, line: 0 },
    );
    let changes = desk.store().tools().changes();
    changes.draft_body().set("还没写完".into());
    let other = desk.conversation(&adapter, "other", &[("src/b.rs", "B\n")]);
    assert_ne!(other, conversation);
    assert_eq!(changes.editing().get_untracked(), None);
    desk.show(&conversation);
    assert!(changes.editing().get_untracked().is_some());
    assert_eq!(changes.draft_body().get_untracked(), "还没写完");
    drop(desk);

    // One line moves down, the other is gone.
    std::fs::write(root.join("src/a.rs"), "zero\none\nTWO\nthree\nfive\n").unwrap();
    let mut desk = Desk::open(home.path(), root, &adapter);
    desk.show(&conversation);
    let places: Vec<(u32, bool)> = desk.comments().iter().map(|c| (c.line, c.moved)).collect();
    assert_eq!(places, [(3, false), (4, true)]);

    adapter.set_script(|_| text("已处理"));
    desk.press(target_ids::DIFF_COMMENTS_SEND);
    assert!(desk.comments().is_empty());
    let request = adapter.requests().pop().expect("the agent was asked");
    let sent = serde_json::to_string(&request.request.messages).unwrap();
    for part in [
        "`src/a.rs` 第 3 行",
        "`TWO`",
        "说明原因",
        "`src/a.rs` 第 4 行，位置已变化",
        "`FOUR`",
        "拆成函数",
        "并补测试",
    ] {
        assert!(sent.contains(part), "missing {part} in {sent}");
    }
}

/// Set `LILIA_REVIEW_SNAPSHOT_DIR` to keep the images.
#[test]
fn the_review_panel_fits_in_both_themes() {
    if !gpu_probe().available {
        panic!("offscreen GPU adapter unavailable");
    }
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
    let conversation = desk.conversation(
        &adapter,
        "统一写入入口",
        &[
            ("src/a.rs", "one\nTWO\nthree\nFOUR\n"),
            (
                "src/deeply/nested/module/with/a/long/path/product_store.rs",
                "new\n",
            ),
        ],
    );
    let other = desk.conversation(
        &adapter,
        "other",
        &[("src/a.rs", "one\nTWO\nthree\nFOUR\n5\n")],
    );
    assert_ne!(conversation, other);
    desk.show(&conversation);
    desk.comment(0, 2, "把当前版本号一起返回，界面要用它提示用户。");
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        desk.document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        for step in ["review", "commit", "repository"] {
            match step {
                "review" => desk.send(CodingMsg::SetChangeView(ChangeView::Conversation)),
                "commit" => desk.send(CodingMsg::ToggleConversationCommit),
                _ => {
                    desk.send(CodingMsg::ToggleConversationCommit);
                    desk.send(CodingMsg::SetChangeView(ChangeView::Repository));
                }
            }
            desk.layout();
            snapshot(
                &mut desk,
                &mut snapshots,
                "LILIA_REVIEW_SNAPSHOT_DIR",
                &format!("{step}-{name}"),
            );
        }
    }
}
