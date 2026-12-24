use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{ActionMenu, DiffEvent, DiffView, Entity, ListItem, ScrollView};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
use nana_ui_platform::WindowId;

use super::desk::{Desk, git, repository, snapshot};
use super::support::{ScriptedAdapter, text};
use crate::messages::{CodingMsg, ShellMsg};
use crate::store::{
    ChangeView, ChangesStoreStoreFields, GitConflictEntryRow, GitStashEntryRow,
    GitStoreStoreFields, ReviewComment, ShellStoreStoreFields, ToolsStoreStoreFields,
    WorkbenchStoreStoreFields, WorkbenchTab,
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

    fn tooltip(&self, target: &str) -> String {
        let world = self.document.context().world();
        let session = self.app.window_session(WindowId::PRIMARY).unwrap();
        let node = session.targets.mounted_node_id(world, target).unwrap();
        let item = Entity::<ListItem>::from_stable_id(node);
        let context = self.document.context();
        let read = context.read(item, |item| {
            item.tooltip.as_ref().map(|tip| tip.label.to_string())
        });
        read.unwrap().expect("a tooltip")
    }

    /// Gives the panel at the right this width.
    fn set_panel_width(&mut self, width: u32) {
        self.app
            .resize_inspector(WindowId::PRIMARY, self.document.context_mut(), width as f32)
            .unwrap();
        self.layout();
    }

    /// How far the control ends before the row that holds it does.
    fn space_after(&self, target: &str) -> f32 {
        let world = self.document.context().world();
        let targets = &self.app.window_session(WindowId::PRIMARY).unwrap().targets;
        let node = targets.mounted_node_id(world, target).unwrap();
        let end = |node| {
            let at = world.layout_box(node).unwrap();
            at.x + at.width
        };
        let mut above = std::iter::successors(world.parent_id(node), |n| world.parent_id(*n));
        let row = above.find(|node| world.layout_box(*node).unwrap().width > 200.0);
        end(row.unwrap()) - end(node)
    }

    /// The controls of the panel that are cut off, or lie outside of what holds them.
    fn cut_off(&self) -> Vec<String> {
        let context = self.document.context();
        let world = context.world();
        let targets = &self.app.window_session(WindowId::PRIMARY).unwrap().targets;
        let width = self.store().shell().inspector_width_px().get_untracked() as f32;
        let parents = |node| std::iter::successors(world.parent_id(node), |n| world.parent_id(*n));
        let refresh = targets
            .mounted_node_id(world, target_ids::DIFF_REFRESH)
            .unwrap();
        let in_panel = |node: &_| {
            let at = world.layout_box(*node);
            at.is_none_or(|at| at.width <= width + 1.0)
        };
        let panel = parents(refresh).take_while(in_panel).last().unwrap();
        assert!(world.layout_box(panel).unwrap().width > width - 24.0);
        let mut found = Vec::new();
        for (target, node, _) in targets.mounted_target_entries(world) {
            let Some(at) = world.layout_box(node) else {
                continue;
            };
            let above: Vec<_> = parents(node).take_while(|node| *node != panel).collect();
            let is_inside = parents(node).any(|node| node == panel);
            let holders: Vec<_> = above.into_iter().chain([panel]).collect();
            // An open menu lies over the panel, and only the window holds it.
            let in_menu = |node: &_| {
                let menu = Entity::<ActionMenu>::from_stable_id(*node);
                context.read(menu, |_| ()).is_ok()
            };
            if holders.iter().any(in_menu) {
                let window = self.viewport;
                let fits = at.x >= 0.0
                    && at.y >= 0.0
                    && at.x + at.width <= window.width as f32
                    && at.y + at.height <= window.height as f32;
                if !fits {
                    found.push(format!("{target} {at:?}"));
                }
                continue;
            }
            if !is_inside || holders.iter().any(|node| world.layout_box(*node).is_none()) {
                continue;
            }
            let mut is_cut = at.width <= 0.0 || at.height <= 0.0;
            let mut scrolls = false;
            for holder in &holders {
                let holds = world.layout_box(*holder).unwrap();
                is_cut |= at.x < holds.x - 0.5 || at.x + at.width > holds.x + holds.width + 0.5;
                if !scrolls && *holder == panel {
                    is_cut |=
                        at.y < holds.y - 0.5 || at.y + at.height > holds.y + holds.height + 0.5;
                }
                let view = Entity::<ScrollView>::from_stable_id(*holder);
                scrolls |= context.read(view, |_| ()).is_ok();
            }
            if is_cut {
                found.push(format!("{target} {at:?}"));
            }
        }
        found
    }
}

const LONG_PATH: &str = "crates/a-crate-with-a-long-name/src/storage/migrations/versions/a_module_whose_name_is_long_as_well/product_store_migration.rs";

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

/// Set `LILIA_REVIEW_SNAPSHOT_DIR` to keep the images.
#[test]
fn nothing_in_the_review_panel_is_cut_off_when_it_is_narrow_or_split() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let root = workspace.path();
    let branch = "feature/a-branch-with-a-name-that-does-not-fit-in-a-narrow-panel";
    git(root, &["checkout", "-qb", branch]);
    let nested = root.join(LONG_PATH);
    std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
    let before: String = (0..60).map(|line| format!("line {line}\n")).collect();
    std::fs::write(&nested, &before).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "a store"]);

    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);
    let after = before
        .replace(
            "line 3\n",
            "a line that is much longer than the panel is wide, so that it has to end somewhere\n",
        )
        .replace("line 40\n", "");
    let many: Vec<String> = (0..40)
        .map(|index| format!("apps/desktop/src/panels/generated/entries/entry_{index:02}.rs"))
        .collect();
    let mut files = vec![(LONG_PATH, after.as_str())];
    files.extend(many.iter().map(|path| (path.as_str(), "new\n")));
    let conversation = desk.conversation(&adapter, "统一写入入口", &files);
    let again = format!("{after}more\n");
    desk.conversation(&adapter, "另一个", &[(LONG_PATH, again.as_str())]);
    desk.show(&conversation);
    let place = format!("{}{LONG_PATH}", target_ids::DIFF_CHANGE_PREFIX);
    desk.send(ShellMsg::OpenActivityDetail {
        tab: WorkbenchTab::Diff,
        focus_id: Some(LONG_PATH.to_owned()),
    });
    desk.comment(
        0,
        2,
        "把当前版本号一起返回，界面要用它提示用户，并在过期时拒绝写入。",
    );
    desk.comment(0, 5, "一个很长而且没有空格的名字：a_name_without_any_space_that_is_longer_than_the_panel_is_wide");
    // The other window of the list: staged, changed and untracked files.
    git(root, &["add", &many[0]]);

    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let mut cut = Vec::new();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        desk.document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        for (width, is_split) in [(300, false), (300, true), (580, true)] {
            let window = Size::new(width + 620, 760);
            desk.viewport = window;
            desk.send(ShellMsg::ViewportResized {
                width: window.width as f32,
                height: window.height as f32,
            });
            if desk.store().shell().diff_split_layout().get_untracked() != is_split {
                desk.send(ShellMsg::ToggleDiffLayout);
            }
            desk.set_panel_width(width);
            let layout = if is_split { "split" } else { "unified" };
            let mut check = |desk: &mut Desk, step: &str| {
                snapshot(
                    desk,
                    &mut snapshots,
                    "LILIA_REVIEW_SNAPSHOT_DIR",
                    &format!("panel-{width}-{layout}-{step}-{name}"),
                );
                let found = desk.cut_off().into_iter();
                cut.extend(found.map(|what| format!("{width} {layout} {step}: {what}")));
            };
            desk.send(CodingMsg::SetChangeView(ChangeView::Conversation));
            check(&mut desk, "comments");
            assert_eq!(desk.tooltip(&place), LONG_PATH);
            desk.emit::<DiffView, _>(
                target_ids::DIFF_VIEW,
                DiffEvent::LineAccepted { hunk: 0, line: 0 },
            );
            check(&mut desk, "editor");
            desk.send(CodingMsg::CancelReviewComment);
            desk.send(CodingMsg::ToggleConversationCommit);
            check(&mut desk, "commit");
            desk.send(CodingMsg::ToggleConversationCommit);
            desk.click(target_ids::DIFF_REMOTE_MENU);
            check(&mut desk, "git-menu");
            desk.click(target_ids::DIFF_REMOTE_MENU);
            desk.send(CodingMsg::SetChangeView(ChangeView::Repository));
            check(&mut desk, "repository");
            desk.send(CodingMsg::ToggleNewBranchForm);
            desk.send(CodingMsg::ToggleDiffCommitExpanded);
            check(&mut desk, "forms");
            desk.send(CodingMsg::ToggleNewBranchForm);
            desk.send(CodingMsg::ToggleDiffCommitExpanded);
            let conflicts = desk.store().tools().git().git_conflicts();
            conflicts.set(vec![GitConflictEntryRow {
                path: LONG_PATH.into(),
                status: "UU".into(),
            }]);
            check(&mut desk, "conflict");
            conflicts.set(Vec::new());
            for tab in ["branches", "log", "stashes", "worktrees"] {
                desk.send(CodingMsg::SetDiffSubtab(tab));
                if tab == "stashes" {
                    let row = GitStashEntryRow {
                        index: 0,
                        commit: "c0ffee0".into(),
                        reference: "stash@{0}".into(),
                        branch: branch.into(),
                        message: format!("On {branch}: 界面改到一半"),
                    };
                    desk.store().tools().git().git_stashes().set(vec![row]);
                }
                check(&mut desk, tab);
                let last = match tab {
                    "stashes" => format!("{}0", target_ids::DIFF_STASH_DROP_PREFIX),
                    "worktrees" => String::from(target_ids::DIFF_WORKTREE_ADD),
                    _ => continue,
                };
                let space = desk.space_after(&last);
                assert!(space.abs() < 1.0, "{width} {last} ends {space} early");
            }
            desk.send(CodingMsg::SetDiffSubtab("changes"));
        }
    }
    assert!(cut.is_empty(), "{}", cut.join("\n"));
}
