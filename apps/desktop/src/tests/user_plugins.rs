#![cfg(unix)]

use nana_ui::runtime::view::StorePath;
use nana_ui_devtools::offscreen::{OffscreenSnapshots, gpu_probe};
use serde_json::json;

use super::desk::{Desk, repository, snapshot};
use super::project_commands::texts;
use super::support::{ScriptedAdapter, text};
use crate::messages::{SettingsMsg, ShellMsg};
use crate::store::{
    SettingsSection, SettingsStoreStoreFields, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids;

/// Set `LILIA_USER_PLUGINS_SNAPSHOT_DIR` to keep the images.
#[test]
fn a_plugin_shows_what_it_starts_and_runs_once_it_is_allowed() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let mut shot = |desk: &mut Desk, name: &str| {
        let variable = "LILIA_USER_PLUGINS_SNAPSHOT_DIR";
        snapshot(desk, &mut snapshots, variable, name);
    };
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let dir = home.path().join("plugins/tracker");
    std::fs::create_dir_all(&dir).unwrap();
    let script = r#"touch started
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  answer() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
  case "$line" in
    *plugin/handshake*) answer '{"plugin_id":"tracker","version":"1"}' ;;
    *tools/list*) answer '{"tools":[{"name":"tracker.list"}]}' ;;
    *) answer '{"output":"ok"}' ;;
  esac
done
"#;
    std::fs::write(dir.join("run.sh"), script).unwrap();
    let manifest = |argument: &str| {
        let manifest = json!({
            "plugin_id": "tracker", "name": "Tracker", "version": "1", "description": "d",
            "kind": "process", "protocol_id": "lilia.user.test/execute@1",
            "tools": ["tracker.list"],
            "tool_specs": [{ "name": "tracker.list", "requires_approval": false }],
            "entrypoint": { "command": "sh", "args": ["./run.sh", argument] }
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    };
    manifest("--all\u{202e}");

    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), repository.path(), &adapter);
    desk.press(target_ids::PLUGIN_OFFER_DECLINE);
    desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));
    let advanced = SettingsMsg::SelectSettingsSection(SettingsSection::Advanced);
    desk.send(advanced);
    let subtab = desk.store().settings().advanced_subtab();
    subtab.set("extensions".into());
    desk.layout();
    let shown = texts(&desk);
    for part in ["未允许", r"--all\u{202e}", "tracker.list", "允许运行"] {
        assert!(shown.contains(part), "{part} is missing in {shown}");
    }
    assert!(!shown.contains("热重载") && !shown.contains("停用"));
    assert!(!dir.join("started").exists());
    shot(&mut desk, "new");

    let target = |prefix: &str| format!("{prefix}tracker");
    desk.press(&target(target_ids::PLUGINS_ALLOW_PREFIX));
    assert!(dir.join("started").exists());
    let shown = texts(&desk);
    assert!(shown.contains("已就绪") && !shown.contains("未允许"));

    desk.press(&target(target_ids::PLUGINS_UNLOAD_PREFIX));
    let shown = texts(&desk);
    assert!(shown.contains("已停用") && shown.contains("启用"));
    shot(&mut desk, "stopped");
    desk.press(&target(target_ids::PLUGINS_RELOAD_PREFIX));
    assert!(texts(&desk).contains("已就绪"));

    manifest(&"x".repeat(400));
    desk.send(SettingsMsg::RefreshRuntime);
    let shown = texts(&desk);
    assert!(shown.contains("需要重新允许") && shown.contains("停用"));
    shot(&mut desk, "changed");
}
