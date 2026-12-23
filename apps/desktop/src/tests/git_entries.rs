use nana_ui::runtime::view::StorePath;

use super::desk::{Desk, git, repository};
use super::support::{ScriptedAdapter, text};
use crate::messages::CodingMsg;
use crate::store::{
    ChangeView, GitStoreStoreFields, ToolsStoreStoreFields, WorkbenchStoreStoreFields,
};
use crate::target_ids;

#[test]
fn risky_git_entries_ask_first_and_say_why_they_fail() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let root = workspace.path();
    let base = git(root, &["branch", "--show-current"]).trim().to_owned();
    std::fs::write(root.join("src/b.rs"), "put away\n").unwrap();
    git(root, &["stash", "push", "-qm", "kept"]);
    git(root, &["branch", "merged"]);
    git(root, &["checkout", "-qb", "side"]);
    std::fs::write(root.join("src/a.rs"), "side\n").unwrap();
    git(root, &["commit", "-qam", "side"]);
    git(root, &["checkout", "-q", &base]);
    std::fs::write(root.join("src/a.rs"), "base\n").unwrap();
    git(root, &["commit", "-qam", "base again"]);
    let merge = std::process::Command::new("git")
        .args(["merge", "side"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!merge.status.success());

    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut desk = Desk::open(home.path(), root, &adapter);
    desk.conversation(&adapter, "git", &[]);
    desk.send(CodingMsg::SetChangeView(ChangeView::Repository));
    let merging = || root.join(".git/MERGE_HEAD").exists();
    desk.press(target_ids::DIFF_MERGE_ABORT);
    desk.send(CodingMsg::CancelGitInlineConfirm);
    assert!(merging());
    desk.press(target_ids::DIFF_MERGE_ABORT);
    desk.send(CodingMsg::ConfirmGitInlineAction);
    assert!(!merging());
    let store = desk.store().tools().git();
    assert!(store.git_conflicts().get_untracked().is_empty());

    desk.send(CodingMsg::SetDiffSubtab("branches"));
    let branches = || git(root, &["branch", "--format=%(refname:short)"]);
    let delete = |name: &str| format!("{}{name}", target_ids::DIFF_BRANCH_DELETE_PREFIX);
    desk.press(&delete("merged"));
    desk.send(CodingMsg::CancelGitInlineConfirm);
    assert!(branches().contains("merged"));
    desk.press(&delete("merged"));
    desk.send(CodingMsg::ConfirmGitInlineAction);
    assert!(!branches().contains("merged"));
    desk.press(&delete("side"));
    let refusal = desk
        .try_send(CodingMsg::ConfirmGitInlineAction)
        .expect_err("not merged");
    assert!(refusal.to_string().contains("side"), "{refusal}");
    assert!(branches().contains("side"));

    desk.send(CodingMsg::SetDiffSubtab("stashes"));
    let drop_first = format!("{}0", target_ids::DIFF_STASH_DROP_PREFIX);
    let stashes = || git(root, &["stash", "list"]).lines().count();
    desk.press(&drop_first);
    desk.send(CodingMsg::CancelGitInlineConfirm);
    assert_eq!(stashes(), 1);
    desk.press(&drop_first);
    desk.send(CodingMsg::ConfirmGitInlineAction);
    assert_eq!(stashes(), 0);
    assert!(store.git_stashes().get_untracked().is_empty());
}
