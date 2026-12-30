use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use lilia_contracts::{Actor, ConversationId, ProductConversation};
use lilia_harness::{
    ConversationRunState, LiliaPermissionMode, LiliaProviderProfile, PermissionDecisionKind,
    SaveAutomationInput, SubagentApprovalBroker, plan_mode_active_reminder,
};
use lilia_product::{NewTask, ProductCommand, TaskChange};
use mutsuki_agent_contracts::{ProtocolError, ProtocolErrorClass};
use nana_ui::RuntimeProgramUpdate;
use nana_ui::runtime::ActionId;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::settings::AppearanceEvent;
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{
    InputModifiers, InputPayload, KeyInput, KeyState, LogicalKey, PhysicalKey, SystemAppearance,
    WindowEvent, WindowId,
};
use serde_json::json;

use super::desk::{open_app, repository};
use super::found_messages::Running;
use super::support::{Reply, ScriptedAdapter, text, tool_call};
use crate::actions::ACTION_TOGGLE_THEME;
use crate::messages::{
    AutomationMsg, CodingMsg, ConversationMsg, DesktopMessage, OutputsMsg, ParallelChoice,
    ProjectPageMsg, SettingsMsg, ShellMsg, SubagentApprovalChoice, TerminalBrowserMsg,
    WorkplaceMsg,
};
use crate::pictures::Image;
use crate::store::{
    AutomationsStoreStoreFields, BrowserStoreStoreFields, ComposerStoreStoreFields,
    ConversationStoreStoreFields, FilesStoreStoreFields, GitStoreStoreFields,
    LiveStreamStoreStoreFields, ProjectPageStoreStoreFields, SessionStoreStoreFields,
    SettingsSection, SettingsStoreStoreFields, ShellStoreStoreFields, TerminalStoreStoreFields,
    TimelineStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab, WorkplaceStoreStoreFields, cents_text,
};
use crate::target_ids;

const MAIN: WindowId = WindowId::PRIMARY;

/// The model answers only once this is open.
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn open(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }

    fn holds_back(&self, adapter: &ScriptedAdapter, reply: fn() -> Reply) {
        let gate = self.clone();
        adapter.set_script(move |_| {
            let limit = Duration::from_secs(60);
            let open = gate.0.0.lock().unwrap();
            drop(gate.0.1.wait_timeout_while(open, limit, |open| !*open));
            reply()
        });
    }
}

/// Two windows that show conversations of different projects.
struct TwoWindows {
    running: Running,
    adapter: Arc<ScriptedAdapter>,
    other: WindowId,
    main_conversation: String,
    other_conversation: String,
    main_root: std::path::PathBuf,
    other_root: std::path::PathBuf,
}

impl TwoWindows {
    fn open() -> Self {
        let home = tempfile::tempdir().unwrap();
        let roots = [repository(), repository()];
        let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
        let app = open_app(home.path(), roots[0].path(), &adapter, |_| {});
        let [main_conversation, other_conversation] = {
            let harness = app.harness_arc();
            let harness = harness.read().unwrap();
            let first = harness.list_projects().unwrap()[0].id.clone();
            let root = roots[1].path().display().to_string();
            let second = harness.create_project("second", Some(&root)).unwrap().id;
            [first, second].map(|project| {
                let made = harness.create_conversation(Some(&project), "会话").unwrap();
                made.id.as_str().to_owned()
            })
        };
        let [main_root, other_root] = roots.each_ref().map(|root| root.path().to_path_buf());
        let mut running = Running::with(app, [home].into_iter().chain(roots).collect());
        running.select(&main_conversation);
        let other = running.open_window(&other_conversation);
        let mut windows = Self {
            running,
            adapter,
            other,
            main_conversation,
            other_conversation,
            main_root,
            other_root,
        };
        windows
            .running
            .turn_until("the second window shows its conversation", |running| {
                let shell = running.store(other).shell();
                !shell.active_conversation_id().get_untracked().is_empty()
            });
        windows.running.turn_for(Duration::from_millis(300));
        windows
    }

    fn dispatch(&self, window: WindowId, message: impl Into<DesktopMessage>) {
        let host = &self.running.host;
        host.context_for(window).dispatch(message.into());
    }

    fn active(&self, window: WindowId) -> String {
        let shell = self.running.store(window).shell();
        shell.active_conversation_id().get_untracked()
    }

    fn submit(&self, window: WindowId, prompt: &str) {
        self.dispatch(window, ConversationMsg::DraftPromptChanged(prompt.into()));
        self.dispatch(window, ConversationMsg::SubmitPrompt);
    }

    fn runs(&self, window: WindowId) -> Vec<String> {
        let live = self.running.store(window).conversation().live();
        live.generating_conversation_ids().get_untracked()
    }

    fn says(&self, window: WindowId, text: &str) -> bool {
        let timeline = self.running.store(window).conversation().timeline();
        let rows = timeline.timeline_entries().get_untracked();
        rows.iter().any(|row| row.markdown.contains(text))
    }

    fn lists(&self, window: WindowId, path: &str) -> bool {
        let tree = self.running.store(window).tools().files().workspace_tree();
        tree.with(|tree| {
            let mut entries = tree.dir_children.values().flat_map(|rows| rows.iter());
            entries.any(|entry| entry.path == path)
        })
    }

    fn close(&mut self, window: WindowId) {
        let close = RuntimeProgramUpdate {
            window_commands: vec![WindowCommand::Close(window)],
            ..Default::default()
        };
        self.running.host.apply_update(close);
        self.running.turn_until("the window closes", |running| {
            running.host.windows().count() == 1
        });
    }

    fn show(&mut self, window: WindowId, conversation: &str) {
        let select = ShellMsg::SelectConversation(conversation.to_owned());
        self.dispatch(window, select);
        self.running.turn_until("the window shows it", |running| {
            let shell = running.store(window).shell();
            shell.active_conversation_id().get_untracked() == conversation
        });
    }

    fn turn_until_idle(&mut self) {
        let windows: Vec<_> = self.running.host.windows().map(|(id, _)| id).collect();
        self.running.turn_until("the turns end", |running| {
            windows.iter().all(|window| {
                let live = running.store(*window).conversation().live();
                live.generating_conversation_ids()
                    .get_untracked()
                    .is_empty()
            })
        });
        self.running.turn_for(Duration::from_millis(500));
    }
}

#[test]
fn opening_a_conversation_in_one_window_leaves_the_other_alone() {
    let mut windows = TwoWindows::open();
    let (main, other) = (
        windows.main_conversation.clone(),
        windows.other_conversation.clone(),
    );
    assert_eq!(
        (windows.active(MAIN), windows.active(windows.other)),
        (main.clone(), other)
    );
    windows.dispatch(windows.other, ShellMsg::SelectConversation(main.clone()));
    let id = windows.other;
    windows
        .running
        .turn_until("the second window shows it", |running| {
            let shell = running.store(id).shell();
            shell.active_conversation_id().get_untracked() == main
        });
    let other = windows.other_conversation.clone();
    windows.dispatch(windows.other, ShellMsg::SelectConversation(other.clone()));
    windows.running.turn_until("and goes back", |running| {
        let shell = running.store(id).shell();
        shell.active_conversation_id().get_untracked() == other
    });
    assert_eq!(windows.active(MAIN), main);
}

#[test]
fn the_settings_of_one_window_show_agents_and_the_limit_saved_in_the_other() {
    let mut windows = TwoWindows::open();
    let stores = [MAIN, windows.other].map(|window| windows.running.store(window));
    let [here, there] = stores.map(|store| store.settings());
    windows
        .running
        .turn_until("both show the limit of a new home", |_| {
            let limits = [here, there].map(|one| one.draft_flow_cost_limit().get_untracked());
            limits.iter().all(|limit| *limit == cents_text(1_000))
        });
    here.draft_flow_cost_limit().set("2.50".into());
    windows.dispatch(MAIN, SettingsMsg::SaveFlowCostLimit);
    windows.running.turn_until("both show the limit", |_| {
        there.draft_flow_cost_limit().get_untracked() == "2.50"
    });
    there.draft_flow_cost_limit().set("3".into());
    here.draft_profile_name().set("reviewer".into());
    windows.dispatch(MAIN, SettingsMsg::SaveCustomProfile);
    let agents = stores[1].conversation().composer().custom_profiles();
    windows.running.turn_until("both list the agent", |_| {
        agents.with(|agents| agents.iter().any(|one| one.name == "reviewer"))
    });
    assert_eq!(there.draft_flow_cost_limit().get_untracked(), "3");
}

#[test]
fn what_the_user_types_in_the_settings_stays_until_it_is_saved() {
    let mut windows = TwoWindows::open();
    let settings = windows.running.store(MAIN).settings();
    let typed = || {
        [
            settings.draft_flow_cost_limit().get_untracked(),
            settings.draft_isolation_writable_paths().get_untracked(),
            settings.draft_remote_pc_name().get_untracked(),
            settings.draft_remote_port().get_untracked(),
        ]
    };
    let own = ["3", "/srv/cache ", "", ""].map(String::from);
    settings.draft_flow_cost_limit().set(own[0].clone());
    settings
        .draft_isolation_writable_paths()
        .set(own[1].clone());
    settings.draft_remote_pc_name().set(own[2].clone());
    settings.draft_remote_port().set(own[3].clone());

    let shown = windows.main_conversation.clone();
    windows.dispatch(MAIN, ShellMsg::ForkConversation(shown.clone()));
    windows.running.turn_until("the copy is shown", |running| {
        let active = running.store(MAIN).shell().active_conversation_id();
        active.get_untracked() != shown
    });
    assert_eq!(typed(), own);
    let is_allowed = settings.isolation_network_allowed().get_untracked();
    windows.dispatch(
        MAIN,
        SettingsMsg::ToggleCommandIsolationNetwork(!is_allowed),
    );
    windows.running.turn_until("the switch is changed", |_| {
        settings.isolation_network_allowed().get_untracked() != is_allowed
    });
    assert_eq!(typed(), own);

    windows.dispatch(MAIN, SettingsMsg::SaveFlowCostLimit);
    windows.dispatch(MAIN, SettingsMsg::SaveCommandIsolationPaths);
    windows
        .running
        .turn_until("the fields show what is saved", |_| {
            let [limit, paths, ..] = typed();
            limit == "3.00" && paths == "/srv/cache"
        });
    let there = windows.running.store(windows.other).settings();
    windows
        .running
        .turn_until("the other window shows it", |_| {
            there.draft_flow_cost_limit().get_untracked() == "3.00"
        });
}

#[test]
fn a_saved_host_name_and_port_are_shown_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let root = repository();
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let app = open_app(home.path(), root.path(), &adapter, |_| {});
    {
        let harness = app.harness_arc();
        let harness = harness.read().unwrap();
        harness.remote_set_pc_name("工作站").unwrap();
        harness.remote_set_configured_port(50_123).unwrap();
    }
    let mut running = Running::with(app, vec![home, root]);
    let settings = running.store(MAIN).settings();
    let shown = || {
        let name = settings.draft_remote_pc_name().get_untracked();
        (name, settings.draft_remote_port().get_untracked())
    };
    running.turn();
    assert_eq!(shown(), ("工作站".into(), "50123".into()));
}

#[test]
fn saved_settings_are_tidy_and_reach_the_other_window() {
    let mut windows = TwoWindows::open();
    let stores = [MAIN, windows.other].map(|window| windows.running.store(window));
    let [here, there] = stores.map(|store| store.settings());
    here.draft_isolation_writable_paths()
        .set(" /srv/cache\n".into());
    here.draft_remote_pc_name().set(" 工作站 ".into());
    here.draft_remote_port().set("08080".into());
    windows.dispatch(MAIN, SettingsMsg::SaveCommandIsolationPaths);
    windows.dispatch(MAIN, SettingsMsg::SaveRemotePcName);
    windows.dispatch(MAIN, SettingsMsg::SaveRemotePort);
    windows
        .running
        .turn_until("both windows show what is saved", |running| {
            [MAIN, windows.other].into_iter().all(|window| {
                let settings = running.store(window).settings();
                settings.draft_isolation_writable_paths().get_untracked() == "/srv/cache"
                    && settings.draft_remote_pc_name().get_untracked() == "工作站"
                    && settings.draft_remote_port().get_untracked() == "8080"
            })
        });

    there.draft_remote_port().set("9".into());
    here.draft_remote_port().set("8081".into());
    windows.dispatch(MAIN, SettingsMsg::SaveRemotePort);
    windows
        .running
        .turn_until("the other window knows the port", |_| {
            there.remote_configured_port().get_untracked() == 8081
        });
    assert_eq!(there.draft_remote_port().get_untracked(), "9");
}

#[test]
fn reading_the_model_services_leaves_the_web_search_form_alone() {
    let mut windows = TwoWindows::open();
    let stores = [MAIN, windows.other].map(|window| windows.running.store(window));
    let here = stores[0].settings();
    let form = |window: Store<WorkbenchStore>| {
        let settings = window.settings();
        [
            settings.web_search_provider().get_untracked(),
            settings.web_search_endpoint().get_untracked(),
            settings.web_search_max_results().get_untracked(),
            settings.web_search_api_key().get_untracked(),
        ]
    };
    let harness = windows.running.host.program().state.inner.harness_arc();
    let other = windows.other;
    let read_again = |windows: &mut TwoWindows, window, id: &str| {
        let profile = LiliaProviderProfile {
            id: id.into(),
            label: id.into(),
            endpoint: "https://models.example/v1".into(),
            model: "model".into(),
            protocol_family: "openai.chat-completions".into(),
            ..Default::default()
        };
        let saved = harness.read().unwrap().save_provider_profile(profile);
        saved.unwrap();
        let section = SettingsSection::Providers;
        windows.dispatch(window, SettingsMsg::SelectSettingsSection(section));
        let rows = windows.running.store(window).settings().providers();
        windows.running.turn_until("the services are read", |_| {
            rows.with(|rows| rows.iter().any(|row| row.id == id))
        });
    };

    windows.dispatch(MAIN, SettingsMsg::SelectWebSearchProvider("tavily".into()));
    windows.running.turn_until("the provider is chosen", |_| {
        here.web_search_provider().get_untracked() == "tavily"
    });
    here.web_search_endpoint()
        .set("https://search.example ".into());
    here.web_search_max_results().set("7".into());
    here.web_search_api_key().set("key".into());
    let typed = form(stores[0]);
    read_again(&mut windows, MAIN, "first");
    assert_eq!(form(stores[0]), typed);

    windows.dispatch(MAIN, SettingsMsg::SaveWebSearchConfig);
    windows.running.turn_until("the key is saved", |_| {
        here.web_search_has_key().get_untracked() == Some(true)
    });
    let saved = ["tavily", "https://search.example", "7", ""].map(String::from);
    assert_eq!(form(stores[0]), saved);
    read_again(&mut windows, other, "second");
    assert_eq!(form(stores[1]), saved);

    here.web_search_max_results().set("9".into());
    windows.dispatch(MAIN, SettingsMsg::ClearWebSearchApiKey);
    windows.running.turn_until("the key is gone", |_| {
        here.web_search_has_key().get_untracked() == Some(false)
    });
    assert_eq!(form(stores[0])[2], "9");
}

#[test]
fn the_web_search_form_keeps_what_is_typed_while_it_is_being_saved() {
    let mut windows = TwoWindows::open();
    let stores = [MAIN, windows.other].map(|window| windows.running.store(window));
    let [here, there] = stores.map(|store| store.settings());
    let choose = |windows: &mut TwoWindows, provider: &'static str| {
        windows.dispatch(MAIN, SettingsMsg::SelectWebSearchProvider(provider.into()));
        windows.running.turn_until("the provider is chosen", |_| {
            here.web_search_provider().get_untracked() == provider
        });
    };
    // Handled before this returns, but the answer waits for the next turn.
    let press = |windows: &mut TwoWindows, message: SettingsMsg| {
        windows.running.host.update(message.into());
    };
    choose(&mut windows, "exa");
    here.web_search_api_key().set("first".into());
    press(&mut windows, SettingsMsg::SaveWebSearchConfig);
    here.web_search_max_results().set("9".into());
    here.web_search_api_key().set("second".into());
    windows
        .running
        .turn_until("both windows know the key", |_| {
            [here, there].iter().all(|one| {
                one.saved_web_search().get_untracked().provider == "exa"
                    && one.web_search_has_key().get_untracked() == Some(true)
            })
        });
    assert_eq!(here.web_search_max_results().get_untracked(), "9");
    assert_eq!(here.web_search_api_key().get_untracked(), "second");

    press(&mut windows, SettingsMsg::SaveWebSearchConfig);
    windows.running.turn_until("the other window has it", |_| {
        there.web_search_max_results().get_untracked() == "9"
    });
    choose(&mut windows, "brave");
    here.web_search_api_key().set("another".into());
    press(&mut windows, SettingsMsg::SaveWebSearchConfig);
    windows
        .running
        .turn_until("the other provider is saved", |_| {
            there.web_search_provider().get_untracked() == "brave"
        });

    // Back at what was saved before, while something else is being saved.
    press(
        &mut windows,
        SettingsMsg::SetWebSearchMaxResults("5".into()),
    );
    press(&mut windows, SettingsMsg::SaveWebSearchConfig);
    press(
        &mut windows,
        SettingsMsg::SetWebSearchMaxResults("9".into()),
    );
    windows.running.turn_until("the number is saved", |_| {
        there.web_search_max_results().get_untracked() == "5"
    });
    assert_eq!(here.web_search_max_results().get_untracked(), "9");

    choose(&mut windows, "exa");
    press(&mut windows, SettingsMsg::ClearWebSearchApiKey);
    choose(&mut windows, "brave");
    let told = stores[0].shell().toast_message();
    windows.running.turn_until("the key is deleted", |_| {
        told.get_untracked().contains("已清除")
    });
    let has_key = |running: &Running| {
        let settings = running.store(MAIN).settings();
        settings.web_search_has_key().get_untracked()
    };
    windows
        .running
        .turn_until("the other key is still there", |running| {
            has_key(running) == Some(true)
        });
    choose(&mut windows, "exa");
    windows
        .running
        .turn_until("the key is known to be gone", |running| {
            has_key(running) == Some(false)
        });
}

#[test]
fn saves_of_the_web_search_run_in_the_order_they_were_pressed() {
    let mut windows = TwoWindows::open();
    let there = windows.running.store(windows.other).settings();
    for number in 1..=20 {
        windows.dispatch(
            MAIN,
            SettingsMsg::SetWebSearchMaxResults(number.to_string()),
        );
        windows.dispatch(MAIN, SettingsMsg::SaveWebSearchConfig);
    }
    windows.dispatch(MAIN, SettingsMsg::SetWebSearchMaxResults("7".into()));
    windows.dispatch(MAIN, SettingsMsg::SaveWebSearchConfig);
    windows.running.turn_until("the last one is saved", |_| {
        there.web_search_max_results().get_untracked() == "7"
    });
    windows.running.turn_for(Duration::from_millis(300));
    let harness = windows.running.host.program().state.inner.harness_arc();
    let saved = harness.read().unwrap().load_web_search_config().unwrap();
    assert_eq!(saved.max_results, 7);
    assert_eq!(there.web_search_max_results().get_untracked(), "7");
}

#[test]
fn a_remote_control_setting_reaches_all_windows_and_outlives_its_own() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let stores = [MAIN, other].map(|window| windows.running.store(window));
    let keep_awake = |on: bool| {
        move |_: &Running| {
            let shown = stores.map(|store| store.shell().remote_keep_awake().get_untracked());
            shown == [on, on]
        }
    };
    windows.dispatch(MAIN, ShellMsg::RemoteToggleKeepAwake);
    let running = &mut windows.running;
    running.turn_until("both windows show it", keep_awake(true));
    let app = &mut running.host.program_mut().state.inner;
    let toggle = crate::app::tray::TrayEvent::ToggleKeepAwake;
    app.handle_tray_event(MAIN, &mut nana_ui::runtime::AppContext::new(), toggle)
        .unwrap();
    running.turn_until("the tray reaches both windows", keep_awake(false));

    let hmac = stores[0].settings().remote_require_hmac();
    let before = hmac.get_untracked();
    windows.dispatch(other, SettingsMsg::RemoteToggleRequireHmac);
    windows.running.turn();
    windows.close(other);
    windows.running.turn_until("the main window shows it", |_| {
        hmac.get_untracked() != before
    });
}

#[test]
fn web_search_settings_reach_the_other_window_after_theirs_closed() {
    let mut windows = TwoWindows::open();
    let here = windows.running.store(MAIN).settings();
    assert_ne!(here.web_search_max_results().get_untracked(), "7");
    for message in [
        SettingsMsg::SetWebSearchMaxResults("7".into()),
        SettingsMsg::SaveWebSearchConfig,
    ] {
        windows.dispatch(windows.other, message);
    }
    windows.running.turn();
    windows.close(windows.other);
    windows.running.turn_until("the main window shows it", |_| {
        here.web_search_max_results().get_untracked() == "7"
    });
}

#[test]
fn each_window_lists_filters_and_compares_the_files_of_its_project() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let add = |root: &Path, name: &str| std::fs::write(root.join(name), "new\n").unwrap();
    add(&windows.main_root, "main_only.txt");
    add(&windows.other_root, "other_only.txt");
    for _ in 0..2000 {
        if windows.lists(MAIN, "main_only.txt") && windows.lists(other, "other_only.txt") {
            break;
        }
        windows.running.turn();
    }
    assert!(windows.lists(MAIN, "main_only.txt"));
    assert!(windows.lists(other, "other_only.txt"));
    assert!(!windows.lists(MAIN, "other_only.txt"));
    assert!(!windows.lists(other, "main_only.txt"));

    windows.dispatch(MAIN, CodingMsg::SetFilesTreeFilter("main".into()));
    windows.dispatch(other, CodingMsg::SetFilesTreeFilter("other".into()));
    windows
        .running
        .turn_until("both filters answer", |running| {
            [(MAIN, "main_only.txt"), (other, "other_only.txt")]
                .into_iter()
                .all(|(window, path)| {
                    let tree = running.store(window).tools().files().workspace_tree();
                    tree.with(|tree| {
                        !tree.filter_loading
                            && tree.filter_entries.iter().any(|row| row.path == path)
                    })
                })
        });

    std::fs::write(windows.other_root.join("src/a.rs"), "changed\n").unwrap();
    windows.dispatch(other, CodingMsg::RefreshDiff);
    let changed = |running: &Running, window| {
        let files = running.store(window).tools().git().diff_files();
        files.with(|files| files.iter().any(|file| file.path == "src/a.rs"))
    };
    windows
        .running
        .turn_until("the second window shows the change", |running| {
            changed(running, other)
        });
    assert!(!changed(&windows.running, MAIN));
}

#[test]
fn diagnostics_are_listed_where_their_project_is_shown() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    for window in [MAIN, other] {
        windows.dispatch(window, CodingMsg::SetCodeHints(true));
    }
    for root in [&windows.main_root, &windows.other_root] {
        let path = root.display().to_string().replace('\\', "/");
        let diagnostics = serde_json::from_value(json!({
            "uri": format!("file:///{}/src/a.rs", path.trim_start_matches('/')),
            "path": null,
            "diagnostics": [{
                "range": {
                    "start": { "line": 0, "character": 0 },
                    "end": { "line": 0, "character": 3 },
                },
                "message": root.display().to_string(),
            }],
        }));
        // The server of either project reports to the main window.
        windows.dispatch(
            MAIN,
            CodingMsg::LspDiagnosticsPublished(diagnostics.unwrap()),
        );
    }
    windows.running.turn();
    for (window, root) in [(MAIN, &windows.main_root), (other, &windows.other_root)] {
        let shown = windows.running.store(window).tools().files();
        let shown = shown.lsp_diagnostics().get_untracked();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].path, "src/a.rs");
        assert_eq!(shown[0].message, root.display().to_string());
    }
}

#[test]
fn settings_answer_in_the_window_that_asked() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let says = |running: &Running, window| {
        let toast = running.store(window).shell().toast_message();
        toast.get_untracked().contains("已刷新运行环境")
    };
    windows.dispatch(other, SettingsMsg::RefreshRuntime);
    windows
        .running
        .turn_until("the settings are read", |running| says(running, other));
    assert!(!says(&windows.running, MAIN));
}

#[test]
fn turns_of_two_windows_run_side_by_side() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let gate = Gate::default();
    gate.holds_back(&windows.adapter, || text("写好了。"));
    windows.submit(other, "第二个窗口的问题");
    windows.submit(MAIN, "主窗口的问题");
    let ids = [
        (MAIN, windows.main_conversation.clone()),
        (other, windows.other_conversation.clone()),
    ];
    windows.running.turn_until("both turns run", |running| {
        ids.iter().all(|(window, id)| {
            let live = running.store(*window).conversation().live();
            live.generating_conversation_ids().get_untracked() == [id.clone()]
        })
    });
    for part in ["甲", "乙"] {
        for (window, id) in &ids {
            let delta = ConversationMsg::StreamTextDelta {
                conversation_id: id.clone(),
                delta: format!("{part}{}", window.0),
            };
            windows.dispatch(*window, delta);
        }
    }
    windows
        .running
        .turn_until("both show what is written", |running| {
            ids.iter().all(|(window, id)| {
                let streams = running.store(*window).conversation().live().live_streams();
                let written = format!("甲{0}乙{0}", window.0);
                streams.with(|streams| {
                    streams.len() == 1 && streams.get(id).is_some_and(|s| s.reply_text == written)
                })
            })
        });
    gate.open();
    for _ in 0..2000 {
        if [MAIN, other].iter().all(|id| windows.runs(*id).is_empty()) {
            break;
        }
        windows.running.turn();
    }
    windows.running.turn_for(Duration::from_millis(500));
    assert!(windows.says(MAIN, "主窗口的问题") && windows.says(MAIN, "写好了。"));
    assert!(windows.says(other, "第二个窗口的问题") && windows.says(other, "写好了。"));
    assert!(!windows.says(MAIN, "第二个窗口的问题"));
    assert!(!windows.says(other, "主窗口的问题"));
}

#[test]
fn a_turn_that_fails_after_its_window_closed_gives_the_prompt_back() {
    let mut windows = TwoWindows::open();
    let gate = Gate::default();
    gate.holds_back(&windows.adapter, || {
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::NonRetryable,
            message: "http 400 bad request".into(),
            retry_after_ms: None,
        })
    });
    windows.submit(windows.other, "别丢了这句话");
    let id = windows.other;
    windows.running.turn_until("the turn runs", |running| {
        let live = running.store(id).conversation().live();
        !live
            .generating_conversation_ids()
            .get_untracked()
            .is_empty()
    });
    windows.close(windows.other);
    gate.open();
    windows.running.turn_for(Duration::from_secs(2));
    let conversation = windows.other_conversation.clone();
    windows.running.select(&conversation);
    windows.running.turn_until("the prompt is back", |running| {
        let composer = running.store(MAIN).conversation().composer();
        composer.draft_prompt().get_untracked() == "别丢了这句话"
    });
}

#[test]
fn news_of_the_runs_reaches_every_window_once() {
    let mut windows = TwoWindows::open();
    let conversation = windows.main_conversation.clone();
    windows.dispatch(
        windows.other,
        ShellMsg::SelectConversation(conversation.clone()),
    );
    windows.running.turn_for(Duration::from_millis(500));
    let gate = Gate::default();
    gate.holds_back(&windows.adapter, || text("写好了。"));
    windows.submit(MAIN, "主窗口的问题");
    let state = |running: &Running, window| {
        let rows = running
            .store(window)
            .shell()
            .conversations()
            .get_untracked();
        let row = rows.into_iter().find(|row| row.id == conversation);
        row.unwrap().run_state
    };
    let other = windows.other;
    windows
        .running
        .turn_until("both windows see it run", |running| {
            [MAIN, other]
                .iter()
                .all(|id| state(running, *id) == lilia_harness::ConversationRunState::Running)
        });
    gate.open();
    windows
        .running
        .turn_until("both windows see it end", |running| {
            [MAIN, other]
                .iter()
                .all(|id| state(running, *id) == lilia_harness::ConversationRunState::Idle)
        });
    for _ in 0..1000 {
        if windows.says(other, "写好了。") {
            break;
        }
        windows.running.turn();
    }
    assert!(windows.says(other, "写好了。"));

    windows.running.turn_for(Duration::from_secs(1));
    windows.running.host.take_report();
    windows.dispatch(MAIN, ShellMsg::RunStatesChanged);
    windows.running.turn_for(Duration::from_secs(1));
    let updates = windows.running.host.take_report().redraw_requests;
    assert!(updates < 20, "{updates} updates");
}

#[cfg(unix)]
#[test]
fn input_that_a_terminal_cannot_take_is_refused_with_a_reason() {
    let mut windows = TwoWindows::open();
    windows.dispatch(
        MAIN,
        TerminalBrowserMsg::PtySpawnTabWithShell(Some("sh".into())),
    );
    windows.running.turn();
    let store = windows.running.store(MAIN);
    let session_id = store.tools().terminal().active_pty_id().get_untracked();
    windows.dispatch(
        MAIN,
        TerminalBrowserMsg::PtySendInput {
            session_id,
            bytes: vec![b'a'; 64 * 1024 * 1024],
        },
    );
    windows.running.turn();
    assert_eq!(
        store.shell().toast_message().get_untracked(),
        "终端中等待处理的内容太多，这次没有发送"
    );
}

#[cfg(unix)]
#[test]
fn a_terminal_goes_on_whichever_window_shows_it() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    windows.dispatch(
        MAIN,
        TerminalBrowserMsg::PtySpawnTabWithShell(Some("sh".into())),
    );
    windows.running.turn();
    let session = |running: &Running, window| {
        let terminal = running.store(window).tools().terminal();
        terminal.active_pty_id().get_untracked()
    };
    let first = session(&windows.running, MAIN);
    windows.dispatch(
        other,
        TerminalBrowserMsg::PtySpawnTabWithShell(Some("sh".into())),
    );
    windows.running.turn();
    let second = session(&windows.running, other);
    assert!(!first.is_empty() && !second.is_empty() && first != second);
    let shows = |running: &Running, window, text: &str| {
        let screen = running.store(window).tools().terminal().pty_screen();
        let screen = screen.get_untracked();
        let shown: String = screen.cells.iter().map(|cell| cell.text.as_str()).collect();
        shown.contains(text)
    };
    let print = |session_id: &str, sum: &str| TerminalBrowserMsg::PtySendInput {
        session_id: session_id.to_owned(),
        bytes: format!("echo x$(({sum}))\n").into_bytes(),
    };
    windows.dispatch(MAIN, print(&first, "40000+2"));
    windows.dispatch(other, print(&second, "50000+3"));
    windows
        .running
        .turn_until("each window shows its terminal", |running| {
            shows(running, MAIN, "x40002") && shows(running, other, "x50003")
        });

    windows.dispatch(other, TerminalBrowserMsg::PtySelectTab(first.clone()));
    windows.running.turn();
    windows.dispatch(other, print(&first, "60000+4"));
    windows
        .running
        .turn_until("both windows show the same terminal", |running| {
            shows(running, MAIN, "x60004") && shows(running, other, "x60004")
        });

    windows.dispatch(
        other,
        TerminalBrowserMsg::PtySendInput {
            session_id: first.clone(),
            bytes: b"exit 3\n".to_vec(),
        },
    );
    windows
        .running
        .turn_until("both windows know how it ended", |running| {
            [MAIN, other].into_iter().all(|window| {
                let tabs = running.store(window).tools().terminal().pty_tabs();
                tabs.get_untracked()
                    .iter()
                    .any(|tab| tab.session_id == first && tab.exit_code == Some(3))
            })
        });
}

#[test]
fn a_waiting_subagent_is_shown_in_every_window_and_in_one_that_opens() {
    let mut windows = TwoWindows::open();
    let conversation = ConversationId::new(&windows.main_conversation).unwrap();
    windows.submit(MAIN, "先开始");
    windows
        .running
        .turn_until("the answer is shown", |running| {
            let timeline = running.store(MAIN).conversation().timeline();
            timeline.timeline_entries().with(|rows| rows.len() > 1)
        });
    windows.turn_until_idle();
    let app = &windows.running.host.program().state.inner;
    let queue = app.subagent_approval_queue();
    let harness = app.harness_arc();
    let session = harness
        .read()
        .unwrap()
        .conversation_trajectory(&conversation)
        .unwrap()
        .session_id;
    let waiting = {
        let queue = Arc::clone(&queue);
        std::thread::spawn(move || {
            let request = super::sample_permission_request();
            let input = json!({ "path": "README.md" });
            queue.request_approval(&session, "child", &request, &input, &|| false)
        })
    };
    let asked = |running: &Running, window| {
        let session = running.store(window).conversation().session();
        session.subagent_approvals().get_untracked()
    };
    windows
        .running
        .turn_until("the subagent asks", |_| !queue.pending().is_empty());
    windows.close(windows.other);
    assert!(asked(&windows.running, MAIN).is_empty());
    let shown = windows.main_conversation.clone();
    let opened = windows.running.open_window(&shown);
    let rows = asked(&windows.running, opened);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].conversation_id, shown);

    // Reported by the window that started the turn, which has closed.
    let started = windows.running.host.context_for(opened).clone();
    windows.close(opened);
    started.dispatch(ConversationMsg::SubagentApprovalsSynced(rows.clone()).into());
    windows.running.turn();
    assert_eq!(asked(&windows.running, MAIN), rows);
    let decide = ConversationMsg::DecideSubagentApproval {
        id: rows[0].id,
        choice: SubagentApprovalChoice::AllowOnce,
    };
    windows.dispatch(MAIN, decide);
    windows.running.turn();
    assert_eq!(
        waiting.join().unwrap(),
        Some(PermissionDecisionKind::Approved)
    );
}

#[test]
fn a_turn_that_ends_leaves_the_settings_open() {
    let mut windows = TwoWindows::open();
    let shown = windows.main_conversation.clone();
    windows.show(windows.other, &shown);
    let gate = Gate::default();
    gate.holds_back(&windows.adapter, || text("写好了。"));
    windows.submit(MAIN, "主窗口的问题");
    windows.running.turn_for(Duration::from_millis(300));
    for window in [MAIN, windows.other] {
        windows.dispatch(window, ShellMsg::SelectTab(WorkbenchTab::Settings));
    }
    windows.running.turn();
    gate.open();
    windows.turn_until_idle();
    for window in [MAIN, windows.other] {
        assert!(windows.says(window, "写好了。"));
        let tab = windows.running.store(window).shell().active_tab();
        assert_eq!(tab.get_untracked(), WorkbenchTab::Settings);
    }
    let other = windows.other_conversation.clone();
    windows.show(MAIN, &other);
    let tab = windows.running.store(MAIN).shell().active_tab();
    assert_eq!(tab.get_untracked(), WorkbenchTab::Conversation);
}

/// One window waits for the directory that the other one works in.
fn queue_behind_the_other(windows: &mut TwoWindows, waits: WindowId, works: WindowId) -> Gate {
    let second = {
        let harness = windows.running.host.program().state.inner.harness_arc();
        let harness = harness.read().unwrap();
        let conversations = harness.list_conversations().unwrap();
        let shown = |row: &&ProductConversation| row.id.as_str() == windows.main_conversation;
        let project = conversations.iter().find(shown).unwrap().project_id.clone();
        let made = harness.create_conversation(Some(&project), "第二个");
        made.unwrap().id.as_str().to_owned()
    };
    let busy = windows.main_conversation.clone();
    windows.show(works, &busy);
    windows.show(waits, &second);
    let gate = Gate::default();
    gate.holds_back(&windows.adapter, || text("写好了。"));
    windows.submit(works, "先来的问题");
    windows
        .running
        .turn_until("the waiting window sees it run", |running| {
            runs_somewhere(running, waits, &busy)
        });
    windows.submit(waits, "排队的问题");
    windows.running.turn_until("it asks", |running| {
        let place = running.store(waits).conversation().workplace();
        place.parallel().get_untracked().is_some()
    });
    windows.dispatch(waits, WorkplaceMsg::Parallel(ParallelChoice::Wait));
    windows.running.turn_for(Duration::from_millis(300));
    assert!(windows.runs(waits).is_empty() && !windows.says(waits, "排队的问题"));
    gate
}

fn runs_somewhere(running: &Running, window: WindowId, conversation: &str) -> bool {
    let rows = running.store(window).shell().conversations();
    rows.with(|rows| {
        rows.iter()
            .any(|row| row.id == conversation && row.run_state == ConversationRunState::Running)
    })
}

#[test]
fn a_prompt_queued_in_the_second_window_is_sent_from_there() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let gate = queue_behind_the_other(&mut windows, other, MAIN);
    gate.open();
    for _ in 0..2000 {
        if windows.says(other, "写好了。") {
            break;
        }
        windows.running.turn();
    }
    assert!(windows.says(other, "排队的问题") && windows.says(other, "写好了。"));
    assert!(!windows.says(MAIN, "排队的问题"));
}

#[test]
fn a_prompt_queued_in_the_main_window_is_sent_after_it_closed() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let gate = queue_behind_the_other(&mut windows, MAIN, other);
    let waiting = windows.active(MAIN);
    windows.close(MAIN);
    gate.open();
    windows.running.turn_for(Duration::from_secs(1));
    windows.show(other, &waiting);
    windows
        .running
        .turn_until("the queued prompt is answered", |running| {
            let timeline = running.store(other).conversation().timeline();
            timeline.timeline_entries().with(|rows| {
                rows.iter().any(|row| row.markdown.contains("排队的问题"))
                    && rows.iter().any(|row| row.markdown.contains("写好了。"))
            })
        });
}

#[test]
fn a_message_queued_in_plan_mode_runs_in_plan_mode() {
    let mut windows = TwoWindows::open();
    let gate = Gate::default();
    gate.holds_back(&windows.adapter, || text("好的。"));
    windows.submit(MAIN, "先来的问题");
    let conversation = windows.main_conversation.clone();
    windows.running.turn_until("the reply runs", |running| {
        runs_somewhere(running, MAIN, &conversation)
    });
    windows.dispatch(MAIN, ConversationMsg::TogglePlanMode);
    windows.submit(MAIN, "排队的问题");
    windows.running.turn_for(Duration::from_millis(300));
    gate.open();
    let adapter = Arc::clone(&windows.adapter);
    let queued = move || {
        let mut requests = adapter.requests().into_iter();
        requests.find_map(|request| {
            let request = serde_json::to_string(&request).unwrap();
            request.contains("排队的问题").then_some(request)
        })
    };
    windows
        .running
        .turn_until("the queued message is sent", |_| queued().is_some());
    let reminder = serde_json::to_string(plan_mode_active_reminder()).unwrap();
    assert!(queued().unwrap().contains(reminder.trim_matches('"')));
    let harness = windows.running.host.program().state.inner.harness_arc();
    let conversation = ConversationId::new(conversation).unwrap();
    let harness = harness.read().unwrap();
    assert!(harness.is_conversation_plan_mode(&conversation));
}

#[test]
fn a_message_that_is_refused_changes_no_mode() {
    let mut windows = TwoWindows::open();
    let shown = ConversationMsg::SetConversationPermissionMode("ask".into());
    windows.dispatch(MAIN, shown);
    windows.running.turn_for(Duration::from_millis(100));
    let conversation = ConversationId::new(&windows.main_conversation).unwrap();
    let harness = windows.running.host.program().state.inner.harness_arc();
    let raised = LiliaPermissionMode::Bypass;
    let modes = harness.read().unwrap();
    modes
        .set_conversation_lilia_permission_mode(&conversation, raised)
        .unwrap();
    drop(modes);
    let live = windows.running.store(MAIN).conversation().live();
    live.generating_conversation_ids()
        .set([windows.main_conversation.clone()].into());
    windows.dispatch(MAIN, ConversationMsg::SubmitPrompt);
    windows.running.turn_for(Duration::from_millis(100));
    let modes = harness.read().unwrap();
    let kept = modes.conversation_lilia_permission_mode(&conversation);
    assert_eq!(kept, raised);
}

#[cfg(unix)]
#[test]
fn a_process_started_in_a_window_that_closed_is_seen_to_end() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let shown = windows.main_conversation.clone();
    windows.show(other, &shown);
    let bypass = ConversationMsg::SetConversationPermissionMode("bypass".into());
    windows.dispatch(other, bypass);
    let asked = AtomicBool::new(false);
    windows.adapter.set_script(move |_| {
        if asked.swap(true, Ordering::SeqCst) {
            return text("已启动。");
        }
        let sleep = json!({ "program": "sleep", "args": ["5"], "wait_ms": 0 });
        tool_call("start", "terminal.start", sleep)
    });
    windows.submit(other, "启动它");
    let running_now = |running: &Running, window| {
        let session = running.store(window).conversation().session();
        let rows = session.processes().get_untracked();
        rows.first().map(|row| row.running)
    };
    windows
        .running
        .turn_until("both windows list it", |running| {
            [MAIN, other]
                .iter()
                .all(|id| running_now(running, *id) == Some(true))
        });
    windows.turn_until_idle();
    windows.close(other);
    assert_eq!(running_now(&windows.running, MAIN), Some(true));
    windows.running.turn_until("it ends", |running| {
        running_now(running, MAIN) == Some(false)
    });
}

fn is_stopped_from_another_window(stop: impl FnOnce(&mut TwoWindows)) {
    let mut windows = TwoWindows::open();
    let shown = windows.main_conversation.clone();
    windows.show(windows.other, &shown);
    let gate = Gate::default();
    gate.holds_back(&windows.adapter, || text("写好了。"));
    windows.submit(windows.other, "别写了");
    windows
        .running
        .turn_until("the main window sees it run", |running| {
            runs_somewhere(running, MAIN, &shown)
        });
    windows.close(windows.other);
    windows.running.turn();
    let app = &windows.running.host.program().state.inner;
    let targets = &app.window_session(MAIN).unwrap().targets;
    let stop_button = windows.running.host.with_document(MAIN, |document| {
        let world = document.context().world();
        targets.mounted_node_id(world, target_ids::COMPOSER_STOP)
    });
    assert!(stop_button.unwrap().unwrap().is_some());
    stop(&mut windows);
    windows.running.turn();
    gate.open();
    windows
        .running
        .turn_until("it ends", |running| !runs_somewhere(running, MAIN, &shown));
    windows.running.turn_for(Duration::from_millis(500));
    assert!(!windows.says(MAIN, "写好了。"));
}

#[test]
fn a_run_is_stopped_from_another_window() {
    is_stopped_from_another_window(|windows| {
        windows.dispatch(MAIN, ConversationMsg::StopGeneration);
    });
}

#[test]
fn escape_stops_a_run_of_another_window() {
    is_stopped_from_another_window(|windows| {
        let escape = KeyInput {
            physical: PhysicalKey("Escape".into()),
            logical: LogicalKey("Escape".into()),
            modifiers: InputModifiers::default(),
            state: KeyState::Pressed,
            repeat: false,
        };
        let host = &mut windows.running.host;
        host.input(MAIN, InputPayload::Key(escape), None).unwrap();
    });
}

#[test]
fn the_app_is_in_front_while_one_of_its_windows_is() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let host = &mut windows.running.host;
    let in_front = |running: &Running| running.host.program().state.inner.is_in_front();
    let focus = |id, focused| WindowEvent::FocusChanged { id, focused };
    host.window_event(focus(MAIN, false));
    host.window_event(focus(other, true));
    assert!(in_front(&windows.running));
    let hide = |hidden| WindowEvent::VisibilityChanged { id: other, hidden };
    windows.running.host.window_event(hide(true));
    assert!(!in_front(&windows.running));
    windows.running.host.window_event(hide(false));
    assert!(in_front(&windows.running));
    windows.close(other);
    assert!(!in_front(&windows.running));
    windows.running.host.window_event(focus(MAIN, true));
    assert!(in_front(&windows.running));
}

#[test]
fn every_window_follows_the_appearance_of_the_system() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let theme = |running: &Running, window| {
        let shell = running.store(window).shell();
        shell.theme_name().get_untracked()
    };
    windows.dispatch(MAIN, ShellMsg::SetThemePreference("system".into()));
    windows.running.turn();
    let changed = |id, appearance| WindowEvent::AppearanceChanged { id, appearance };
    for (appearance, name) in [
        (SystemAppearance::Dark, "dark"),
        (SystemAppearance::Light, "light"),
    ] {
        for id in [MAIN, other] {
            windows.running.host.window_event(changed(id, appearance));
        }
        windows.running.turn();
        assert_eq!(theme(&windows.running, MAIN), name);
        assert_eq!(theme(&windows.running, other), name);
    }
    windows.close(MAIN);
    let dark = changed(other, SystemAppearance::Dark);
    windows.running.host.window_event(dark);
    windows.running.turn();
    assert_eq!(theme(&windows.running, other), "dark");
}

#[test]
fn every_window_follows_the_appearance_chosen_in_one() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let shown = |running: &Running| {
        [MAIN, other].map(|window| {
            let shell = running.store(window).shell();
            let corners = shell.appearance_settings().get_untracked();
            (
                shell.theme_name().get_untracked(),
                shell.theme_preference().get_untracked(),
                corners.workspace_corners_enabled(),
            )
        })
    };
    let looks = |theme: &str, corners| [(); 2].map(|()| (theme.into(), theme.into(), corners));
    let corners = |on| ShellMsg::ApplyAppearanceEvent(AppearanceEvent::WorkspaceCorners(on));
    windows.dispatch(other, ShellMsg::SetThemePreference("light".into()));
    windows.dispatch(other, corners(true));
    windows.running.turn();
    windows.running.turn();
    assert_eq!(shown(&windows.running), looks("light", true));
    let toggle = || ShellMsg::DispatchAction(ActionId::new(ACTION_TOGGLE_THEME));
    windows.dispatch(MAIN, toggle());
    windows.dispatch(MAIN, corners(false));
    windows.running.turn();
    windows.running.turn();
    assert_eq!(shown(&windows.running), looks("dark", false));
}

#[test]
fn a_browser_goes_on_in_the_window_that_shows_it() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    windows.dispatch(other, ShellMsg::SelectTab(WorkbenchTab::Browser));
    windows.running.turn();
    let browser = windows.running.store(other).tools().browser();
    browser.active_browser_tab_key().set("a:b:c".into());
    windows.dispatch(other, ShellMsg::RunStatesChanged);
    windows.running.turn();
    windows.dispatch(MAIN, ShellMsg::RunStatesChanged);
    windows.dispatch(MAIN, SettingsMsg::RefreshRuntime);
    windows.running.turn_for(Duration::from_millis(500));
    let app = &windows.running.host.program().state.inner;
    assert!(app.browser_poll_deadline().is_some());

    let frame = TerminalBrowserMsg::BrowserScreencastFrameDecoded {
        tab_key: "a:b:c".into(),
        image: Image {
            size: [1, 1],
            rgba: vec![0; 4].into(),
        },
    };
    windows.dispatch(MAIN, frame);
    windows.running.turn();
    windows.running.turn();
    assert!(browser.browser_viewport().get_untracked().is_some());
}

#[test]
fn a_project_opened_by_a_window_that_closed_still_gets_its_prompt() {
    let mut windows = TwoWindows::open();
    let project = {
        let harness = windows.running.host.program().state.inner.harness_arc();
        let harness = harness.read().unwrap();
        harness.list_projects().unwrap()[0].id.as_str().to_owned()
    };
    let sender = windows.running.host.context_for(windows.other).clone();
    windows.close(windows.other);
    let opened = ShellMsg::ProjectFolderOpened {
        result: Ok(project),
        pending_new_conversation_title: None,
        pending_prompt: Some("启动时的问题".into()),
    };
    sender.dispatch(opened.into());
    for _ in 0..2000 {
        if windows.says(MAIN, "启动时的问题") {
            break;
        }
        windows.running.turn();
    }
    assert!(windows.says(MAIN, "启动时的问题"));
}

#[test]
fn an_automation_saved_by_a_window_that_closed_is_scheduled() {
    let mut windows = TwoWindows::open();
    let app = |running: &Running| {
        running
            .host
            .program()
            .state
            .inner
            .automation_tick_deadline()
    };
    assert_eq!(app(&windows.running), None);
    let harness = windows.running.host.program().state.inner.harness_arc();
    let saved = harness
        .read()
        .unwrap()
        .save_automation(SaveAutomationInput {
            id: None,
            name: "每年检查".into(),
            prompt: "检查".into(),
            interval_secs: 3600,
            cron_expr: Some("0 0 1 1 *".into()),
            permission_mode: None,
            cost_limit_cents: None,
            project_id: None,
            conversation_id: None,
            enabled: true,
            ..Default::default()
        });
    saved.unwrap();
    let sender = windows.running.host.context_for(windows.other).clone();
    windows.close(windows.other);
    sender.dispatch(AutomationMsg::Changed.into());
    windows
        .running
        .turn_until("the automation is shown", |running| {
            let shown = running.store(MAIN).project_page().automations();
            shown.all().get_untracked().len() == 1
        });
    assert!(app(&windows.running).is_some());
}

#[test]
fn a_conversation_compacted_by_a_window_that_closed_is_loaded_again() {
    let mut windows = TwoWindows::open();
    windows.submit(MAIN, "主窗口的问题");
    windows.running.turn_for(Duration::from_millis(300));
    windows.turn_until_idle();
    assert!(windows.says(MAIN, "主窗口的问题"));
    let timeline = windows.running.store(MAIN).conversation().timeline();
    timeline.timeline_entries().set(Vec::new());
    let sender = windows.running.host.context_for(windows.other).clone();
    windows.close(windows.other);
    let report = json!({
        "task_id": windows.main_conversation,
        "source_session_id": "", "compacted_session_id": "", "compacted": true,
        "summarized_turns": 1, "preserved_turns": 1,
        "original_message_count": 4, "compacted_message_count": 2,
        "original_estimated_tokens": 2, "compacted_estimated_tokens": 1,
        "summary": "",
    });
    let compacted = ConversationMsg::CompactSessionCompleted {
        conversation_id: windows.main_conversation.clone(),
        result: Ok(Some(serde_json::from_value(report).unwrap())),
    };
    sender.dispatch(compacted.into());
    windows.running.turn_for(Duration::from_millis(300));
    assert!(windows.says(MAIN, "主窗口的问题"));
}

#[test]
fn another_window_asks_about_the_commands_once_the_first_shows_another_project() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let shown = windows.main_conversation.clone();
    windows.show(other, &shown);
    let config = json!({ "mcpServers": { "tools": { "command": "sh", "args": ["-c", "true"] } } });
    std::fs::write(windows.main_root.join(".mcp.json"), config.to_string()).unwrap();
    windows.dispatch(MAIN, ShellMsg::RefreshProjectCommands);
    windows.dispatch(other, ShellMsg::RefreshProjectCommands);
    // The watchers have reported the new file as well by then.
    windows.running.turn_for(Duration::from_secs(1));
    let asks = |running: &Running, window| {
        let prompt = running.store(window).shell().project_commands();
        prompt.get_untracked().is_some()
    };
    let [first, second] = if asks(&windows.running, MAIN) {
        [MAIN, other]
    } else {
        [other, MAIN]
    };
    assert!(asks(&windows.running, first) && !asks(&windows.running, second));
    let elsewhere = windows.other_conversation.clone();
    windows.show(first, &elsewhere);
    windows.running.turn_until("the other one asks", |running| {
        !asks(running, first) && asks(running, second)
    });
}

#[cfg(unix)]
#[test]
fn a_terminal_outlives_the_main_window() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    let spawn = TerminalBrowserMsg::PtySpawnTabWithShell(Some("sh".into()));
    windows.dispatch(other, spawn);
    windows.running.turn();
    let terminal = windows.running.store(other).tools().terminal();
    let session_id = terminal.active_pty_id().get_untracked();
    windows.close(MAIN);
    let print = TerminalBrowserMsg::PtySendInput {
        session_id,
        bytes: b"echo x$((70000+5))\n".to_vec(),
    };
    windows.dispatch(other, print);
    windows
        .running
        .turn_until("the terminal goes on", |running| {
            let screen = running.store(other).tools().terminal().pty_screen();
            let screen = screen.get_untracked();
            let shown: String = screen.cells.iter().map(|cell| cell.text.as_str()).collect();
            shown.contains("x70005")
        });
}

#[test]
fn a_window_closes_with_the_outputs_of_a_task_open() {
    for closes_main in [false, true] {
        let mut windows = TwoWindows::open();
        let (window, conversation) = if closes_main {
            (MAIN, windows.main_conversation.clone())
        } else {
            (windows.other, windows.other_conversation.clone())
        };
        let harness = windows.running.host.program().state.inner.harness_arc();
        let (project, task) = {
            let harness = harness.read().unwrap();
            let id = ConversationId::new(conversation).unwrap();
            let conversation = harness.product_store().get_conversation(&id).unwrap();
            let service = harness.product_service();
            let execute = |command| super::project_page::run(service, Actor::User, None, command);
            let project = conversation.project_id;
            let new = NewTask::new(project.clone(), "统一写入入口");
            let task = execute(ProductCommand::CreateTask(new)).unwrap().id;
            execute(ProductCommand::ChangeTask {
                id: task.clone(),
                change: TaskChange::LinkConversation(id),
            });
            (project.as_str().to_owned(), task.as_str().to_owned())
        };
        windows.dispatch(window, ProjectPageMsg::Open(project));
        windows.running.turn_until("the task is read", |running| {
            let tasks = running.store(window).project_page().tasks();
            tasks.with(|tasks| !tasks.is_empty())
        });
        windows.dispatch(window, ProjectPageMsg::OpenTask(task.clone()));
        windows.running.turn_until("the task is shown", |running| {
            running.is_mounted(window, target_ids::TASK_OUTPUTS)
        });
        windows.dispatch(window, OutputsMsg::OpenInTask(task));
        windows
            .running
            .turn_until("its outputs are shown", |running| {
                running.is_mounted(window, target_ids::OUTPUTS_TITLE)
            });
        windows.close(window);
    }
}

#[test]
fn each_conversation_shows_the_picture_of_its_own_project() {
    let mut windows = TwoWindows::open();
    let other = windows.other;
    for (root, width) in [(&windows.main_root, 2), (&windows.other_root, 3)] {
        let pixels = vec![200; width as usize * 4];
        super::write_sample_png(&root.join("pic.png"), width, 1, &pixels);
    }
    windows.adapter.set_script(|_| text("![图](pic.png)"));
    let width = |running: &Running, window| {
        let timeline = running.store(window).conversation().timeline();
        let images = timeline.inline_markdown_images().get_untracked();
        let picture = images.get("pic.png")?.picture.clone()?;
        Some(picture.size()[0])
    };
    for (window, expected) in [(MAIN, 2), (other, 3)] {
        windows.submit(window, "画图");
        windows
            .running
            .turn_until("the picture is shown", |running| {
                width(running, window).is_some()
            });
        assert_eq!(width(&windows.running, window), Some(expected));
    }
    windows.turn_until_idle();
    assert_eq!(width(&windows.running, MAIN), Some(2));

    let there = windows.other_conversation.clone();
    windows.show(MAIN, &there);
    windows
        .running
        .turn_until("the picture is shown", |running| {
            width(running, MAIN).is_some()
        });
    assert_eq!(width(&windows.running, MAIN), Some(3));
}

#[test]
fn a_rewritten_picture_is_shown_anew() {
    let mut windows = TwoWindows::open();
    let picture = |running: &Running| {
        let timeline = running.store(MAIN).conversation().timeline();
        let images = timeline.inline_markdown_images().get_untracked();
        images.get("pic.png")?.picture.clone()
    };
    windows.adapter.set_script(|_| text("![图](pic.png)"));
    let place = windows.main_root.join("pic.png");
    for width in [2, 3] {
        super::write_sample_png(&place, width, 1, &vec![200; width as usize * 4]);
        let had_one = picture(&windows.running).is_some();
        windows.submit(MAIN, "画图");
        windows.running.turn_until("it is shown", |running| {
            let shown = picture(running);
            assert!(shown.is_some() || !had_one);
            shown.is_some_and(|picture| picture.size() == [width, 1])
        });
        windows.turn_until_idle();
    }
}

#[test]
fn image_tabs_of_a_project_that_is_not_shown_keep_no_picture() {
    let mut windows = TwoWindows::open();
    let place = windows.main_root.join("pic.png");
    super::write_sample_png(&place, 2, 1, &[200; 8]);
    let shown = |running: &Running| {
        let files = running.store(MAIN).tools().files();
        Some(files.selected_file_image().get_untracked()?.size())
    };
    windows.dispatch(MAIN, CodingMsg::SelectWorkspaceFile("pic.png".into()));
    windows
        .running
        .turn_until("the picture is shown", |running| {
            shown(running) == Some([2, 1])
        });
    let here = windows.main_conversation.clone();
    let there = windows.other_conversation.clone();
    let leave = |windows: &mut TwoWindows| {
        windows.show(MAIN, &there);
        windows.running.turn_until("the tab waits", |running| {
            let files = running.store(MAIN).tools().files();
            let stashed = files.stashed_open_files().get_untracked();
            assert!(
                stashed
                    .iter()
                    .flat_map(|it| &it.tabs)
                    .all(|tab| tab.image.is_none())
            );
            !stashed.is_empty() && shown(running).is_none()
        });
    };
    leave(&mut windows);
    windows.show(MAIN, &here);
    windows
        .running
        .turn_until("the picture is shown again", |running| {
            shown(running) == Some([2, 1])
        });
    leave(&mut windows);
    std::fs::remove_file(place).unwrap();
    windows.show(MAIN, &here);
    windows
        .running
        .turn_until("the tab closes with its file gone", |running| {
            let files = running.store(MAIN).tools().files();
            files.stashed_open_files().get_untracked().is_empty()
                && files.open_files().get_untracked().is_empty()
        });
}
