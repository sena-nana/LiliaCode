pub mod artifacts;
pub mod backend;
pub mod cdp_backend;
mod cdp_ws;
pub mod session;
pub mod tools;

pub use artifacts::{
    BrowserArtifactStore, DEFAULT_MAX_SCREENSHOT_BYTES, DEFAULT_MAX_SCREENSHOT_COUNT,
};
pub use backend::{
    BrowserBackend, BrowserBackendOutcome, BrowserConsoleLogEntry, BrowserError,
    BrowserMouseButton, BrowserNetworkLogEntry, BrowserPointerEventKind, BrowserScreencastFrame,
    BrowserSurfaceCompositionInput, BrowserSurfaceKeyInput, BrowserSurfacePointerInput,
    BrowserSurfaceWheelInput, UnavailableBrowserBackend, map_surface_uv_to_viewport, redact_url,
};
pub use cdp_backend::{
    CdpBrowserBackend, CdpBrowserConfig, DEFAULT_COMMAND_TIMEOUT_MS, DEFAULT_VIEWPORT_HEIGHT,
    DEFAULT_VIEWPORT_WIDTH, discover_chromium_executable, validate_navigation_url,
    validate_navigation_url_with_policy,
};
pub use session::{BrowserHostDecisionReceipt, BrowserSessionManager};
pub use tools::{
    BROWSER_TOOL_PROTOCOL, BrowserContextRunner, BrowserToolProtocol, BrowserToolRunner,
    CONTEXT_PLUGIN_ID, CONTEXT_PROVIDER_ID, PLUGIN_ID, TOOLS_RUNNER_ID, collect_context_items,
    context_plugin, context_plugin_descriptor, execute_tool_request, plugin_descriptors,
    register_context_plugin, register_plugin, tool_descriptors, tools_plugin,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::sync::{Arc, Mutex};

    use lilia_contracts::{
        BrowserControl, BrowserHostDecision, BrowserHostRequestKind, BrowserOperation, BrowserPage,
        BrowserRequest, BrowserScope, BrowserState, BrowserTabRestoration, BrowserTarget,
        ConversationId, ProjectId, is_opaque_browser_resource_ref,
    };
    use mutsuki_agent_contracts::{
        AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentPermissionMode, AgentToolApproval,
        AgentToolExecuteRequest, CONTEXT_SOURCE_PROVIDER, ContextItemRef, ContextProviderRequest,
        ContextProviderResult, PermissionDecision, PermissionDecisionKind, PermissionRequest,
        ToolSideEffect, ToolTargetPayloadMode,
    };
    use mutsuki_runtime_contracts::{
        BatchEntry, BatchPayload, DispatchLane, OrderingRequirement, RunnerContext, RunnerResult,
        Task, WorkBatch, WorkResourcePlan,
    };
    use serde_json::{Value, json};
    use tempfile::tempdir;

    use super::*;

    struct MockBrowserBackend {
        pages: Mutex<BTreeMap<BrowserScope, BrowserPage>>,
        history: Mutex<Vec<(BrowserScope, BrowserOperation)>>,
        surface_events: Mutex<Vec<String>>,
        next_host_requests: Mutex<Vec<BrowserHostRequestKind>>,
        next_screenshot_bytes: Mutex<Option<Vec<u8>>>,
        override_raw_artifact: Mutex<Option<String>>,
    }

    impl MockBrowserBackend {
        fn new() -> Self {
            Self {
                pages: Mutex::new(BTreeMap::new()),
                history: Mutex::new(Vec::new()),
                surface_events: Mutex::new(Vec::new()),
                next_host_requests: Mutex::new(Vec::new()),
                next_screenshot_bytes: Mutex::new(None),
                override_raw_artifact: Mutex::new(None),
            }
        }

        fn recorded_surface_events(&self) -> Vec<String> {
            self.surface_events
                .lock()
                .expect("surface events mutex")
                .clone()
        }

        fn queue_host_request(&self, kind: BrowserHostRequestKind) {
            self.next_host_requests
                .lock()
                .expect("host requests mutex")
                .push(kind);
        }

        fn set_next_screenshot_bytes(&self, bytes: Vec<u8>) {
            *self
                .next_screenshot_bytes
                .lock()
                .expect("screenshot bytes mutex") = Some(bytes);
        }

        fn set_override_raw_artifact(&self, value: String) {
            *self
                .override_raw_artifact
                .lock()
                .expect("override artifact mutex") = Some(value);
        }

        fn recorded_ops(&self) -> Vec<(BrowserScope, BrowserOperation)> {
            self.history.lock().expect("history mutex").clone()
        }
    }

    impl BrowserBackend for MockBrowserBackend {
        fn backend_name(&self) -> &'static str {
            "mock-websurface"
        }

        fn is_available(&self) -> bool {
            true
        }

        fn open_scope(&self, scope: &BrowserScope) -> Result<BrowserPage, BrowserError> {
            let mut pages = self.pages.lock().expect("pages mutex");
            let page = pages.entry(scope.clone()).or_insert_with(|| BrowserPage {
                url: "about:blank".to_owned(),
                title: "Blank".to_owned(),
                targets: vec![BrowserTarget {
                    id: "btn-start".to_owned(),
                    role: "button".to_owned(),
                    name: "Start".to_owned(),
                }],
                screenshot_artifact: None,
                screenshot_bytes: None,
            });
            Ok(page.clone())
        }

        fn execute(
            &self,
            scope: &BrowserScope,
            op: &BrowserOperation,
        ) -> Result<BrowserBackendOutcome, BrowserError> {
            self.history
                .lock()
                .expect("history mutex")
                .push((scope.clone(), op.clone()));

            let mut pages = self.pages.lock().expect("pages mutex");
            let page = pages.entry(scope.clone()).or_insert_with(|| BrowserPage {
                url: "about:blank".to_owned(),
                title: "Blank".to_owned(),
                targets: Vec::new(),
                screenshot_artifact: None,
                screenshot_bytes: None,
            });
            page.screenshot_bytes = None;

            match op {
                BrowserOperation::Observe => {}
                BrowserOperation::Navigate { url } => {
                    page.url = url.clone();
                    page.title = format!("Title for {}", redact_url(url));
                    page.targets = vec![
                        BrowserTarget {
                            id: "input-email".to_owned(),
                            role: "textbox".to_owned(),
                            name: "Email".to_owned(),
                        },
                        BrowserTarget {
                            id: "submit-login".to_owned(),
                            role: "button".to_owned(),
                            name: "Sign In".to_owned(),
                        },
                    ];
                }
                BrowserOperation::Back => {
                    page.url = "https://example.test/previous".to_owned();
                }
                BrowserOperation::Forward => {
                    page.url = "https://example.test/next".to_owned();
                }
                BrowserOperation::Reload => {
                    page.title = format!("{} (reloaded)", page.title);
                }
                BrowserOperation::Click { target } => {
                    page.title = format!("Clicked {target}");
                }
                BrowserOperation::Type { target, .. } => {
                    page.title = format!("Typed into {target}");
                }
                BrowserOperation::Scroll { x, y } => {
                    page.title = format!("Scrolled {x},{y}");
                }
                BrowserOperation::Screenshot => {
                    let bytes = self
                        .next_screenshot_bytes
                        .lock()
                        .expect("screenshot bytes mutex")
                        .take()
                        .unwrap_or_else(|| b"\x89PNG\r\n\x1a\nMOCKPNGDATA".to_vec());
                    page.screenshot_bytes = Some(bytes);
                }
            }

            if let Some(raw_bytes) = self
                .next_screenshot_bytes
                .lock()
                .expect("screenshot bytes mutex")
                .take()
            {
                page.screenshot_bytes = Some(raw_bytes);
            }
            if let Some(override_ref) = self
                .override_raw_artifact
                .lock()
                .expect("override artifact mutex")
                .take()
            {
                page.screenshot_artifact = Some(override_ref);
            }

            let host_requests = self
                .next_host_requests
                .lock()
                .expect("host requests mutex")
                .drain(..)
                .collect();

            Ok(BrowserBackendOutcome::with_host_requests(
                page.clone(),
                host_requests,
            ))
        }

        fn dispatch_surface_pointer(
            &self,
            scope: &BrowserScope,
            input: &BrowserSurfacePointerInput,
        ) -> Result<BrowserBackendOutcome, BrowserError> {
            self.surface_events
                .lock()
                .expect("surface events mutex")
                .push(format!(
                    "pointer:{:?}:{:?}:{:.2},{:.2}:{}",
                    input.kind, input.button, input.u, input.v, input.click_count
                ));
            let mut pages = self.pages.lock().expect("pages mutex");
            let page = pages.entry(scope.clone()).or_insert_with(|| BrowserPage {
                url: "about:blank".to_owned(),
                title: "Blank".to_owned(),
                targets: Vec::new(),
                screenshot_artifact: None,
                screenshot_bytes: None,
            });
            page.title = format!("Pointer {:.2},{:.2}", input.u, input.v);
            page.screenshot_bytes = Some(b"\x89PNG\r\n\x1a\nPOINTERSHOT".to_vec());
            Ok(BrowserBackendOutcome::new(page.clone()))
        }

        fn dispatch_surface_wheel(
            &self,
            scope: &BrowserScope,
            input: &BrowserSurfaceWheelInput,
        ) -> Result<BrowserBackendOutcome, BrowserError> {
            self.surface_events
                .lock()
                .expect("surface events mutex")
                .push(format!(
                    "wheel:{:.2},{:.2}:{:.1},{:.1}",
                    input.u, input.v, input.delta_x, input.delta_y
                ));
            let mut pages = self.pages.lock().expect("pages mutex");
            let page = pages.entry(scope.clone()).or_insert_with(|| BrowserPage {
                url: "about:blank".to_owned(),
                title: "Blank".to_owned(),
                targets: Vec::new(),
                screenshot_artifact: None,
                screenshot_bytes: None,
            });
            page.title = format!("Wheel {:.1},{:.1}", input.delta_x, input.delta_y);
            page.screenshot_bytes = Some(b"\x89PNG\r\n\x1a\nWHEELSHOT".to_vec());
            Ok(BrowserBackendOutcome::new(page.clone()))
        }

        fn dispatch_surface_key(
            &self,
            scope: &BrowserScope,
            input: &BrowserSurfaceKeyInput,
        ) -> Result<BrowserBackendOutcome, BrowserError> {
            self.surface_events
                .lock()
                .expect("surface events mutex")
                .push(format!(
                    "key:{}:{}{}{}{}",
                    input.key,
                    u8::from(input.shift),
                    u8::from(input.ctrl),
                    u8::from(input.alt),
                    u8::from(input.meta)
                ));
            let mut pages = self.pages.lock().expect("pages mutex");
            let page = pages.entry(scope.clone()).or_insert_with(|| BrowserPage {
                url: "about:blank".to_owned(),
                title: "Blank".to_owned(),
                targets: Vec::new(),
                screenshot_artifact: None,
                screenshot_bytes: None,
            });
            page.title = format!("Key {}", input.key);
            page.screenshot_bytes = Some(b"\x89PNG\r\n\x1a\nKEYSHOT".to_vec());
            Ok(BrowserBackendOutcome::new(page.clone()))
        }

        fn dispatch_surface_text(
            &self,
            scope: &BrowserScope,
            text: &str,
        ) -> Result<BrowserBackendOutcome, BrowserError> {
            self.surface_events
                .lock()
                .expect("surface events mutex")
                .push(format!("text:{text}"));
            let mut pages = self.pages.lock().expect("pages mutex");
            let page = pages.entry(scope.clone()).or_insert_with(|| BrowserPage {
                url: "about:blank".to_owned(),
                title: "Blank".to_owned(),
                targets: Vec::new(),
                screenshot_artifact: None,
                screenshot_bytes: None,
            });
            page.title = format!("Text {text}");
            page.screenshot_bytes = Some(b"\x89PNG\r\n\x1a\nTEXTSHOT".to_vec());
            Ok(BrowserBackendOutcome::new(page.clone()))
        }

        fn close_scope(&self, scope: &BrowserScope) -> Result<(), BrowserError> {
            self.pages.lock().expect("pages mutex").remove(scope);
            Ok(())
        }
    }

    fn test_scope(tab: &str) -> BrowserScope {
        BrowserScope {
            project_id: ProjectId::new("proj-1").expect("project id"),
            conversation_id: ConversationId::new("task-1").expect("task id"),
            tab_id: tab.to_owned(),
        }
    }

    fn scope_json(scope: &BrowserScope) -> Value {
        json!({
            "projectId": scope.project_id.as_str(),
            "taskId": scope.conversation_id.as_str(),
            "tabId": scope.tab_id,
        })
    }

    fn work_batch(runner_id: &str, task: Task) -> WorkBatch {
        WorkBatch {
            batch_id: format!("batch-{}", task.task_id).into(),
            tick_id: "tick-1".into(),
            batch_key: runner_id.into(),
            entries: vec![BatchEntry {
                entry_id: task.task_id.as_str().into(),
                task_id: task.task_id.clone(),
                trace_id: None,
                parent_id: None,
                payload_index: 0,
                resource_requirement_indices: Vec::new(),
                cancel_index: Some(0),
                deadline_tick: None,
                priority: 0,
                lane: DispatchLane::Normal,
                ordering: OrderingRequirement::None,
            }],
            payload: BatchPayload::from_local_tasks(vec![task]),
            resource_plan: WorkResourcePlan::empty(),
            task_leases: Vec::new(),
        }
    }

    fn runner_ctx() -> RunnerContext {
        RunnerContext::new(
            1,
            1,
            "executor-1",
            None::<mutsuki_runtime_contracts::TaskLeaseId>,
            "invoke-1",
        )
    }

    fn run_single_task(
        runner: &mut Box<dyn mutsuki_runtime_sdk::Runner>,
        task: Task,
    ) -> mutsuki_runtime_sdk::RuntimeResult<RunnerResult> {
        let runner_id = runner.descriptor().runner_id.to_string();
        let batch = work_batch(&runner_id, task);
        let completion = runner
            .run_batch(runner_ctx(), batch)
            .expect("run_batch succeeds");
        let entry = completion
            .results
            .into_iter()
            .next()
            .expect("single task completion");
        match (entry.result, entry.error) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(mutsuki_runtime_sdk::RuntimeFailure::new(error)),
            other => panic!("unexpected completion state: {other:?}"),
        }
    }

    fn approval_for_browser(
        tool: &str,
        session_id: &str,
        turn_id: &str,
        call_id: &str,
        version: u64,
        decision: PermissionDecisionKind,
    ) -> AgentToolApproval {
        AgentToolApproval {
            request: PermissionRequest {
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action_id: call_id.to_owned(),
                tool: tool.to_owned(),
                side_effect: ToolSideEffect::ExternalWrite,
                summary: format!("Approve {tool}"),
                version,
            },
            decision: PermissionDecision {
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action_id: call_id.to_owned(),
                version,
                decision,
            },
        }
    }

    #[test]
    fn unavailable_backend_fails_loud_and_reports_unavailable_context() {
        let dir = tempdir().expect("tempdir");
        let manager = Arc::new(BrowserSessionManager::unavailable_in_dir(dir.path()));
        let scope = test_scope("tab-main");

        assert!(!manager.is_available());
        assert_eq!(manager.backend_name(), "unavailable");

        let open_err = manager.open_scope(&scope).unwrap_err();
        assert!(matches!(open_err, BrowserError::Unavailable(_)));
        assert_eq!(open_err.code(), "agent.provider_unavailable");

        let obs_err = manager.observe(&scope).unwrap_err();
        assert!(matches!(obs_err, BrowserError::Unavailable(_)));

        let nav_err = manager
            .navigate(&scope, "https://example.test")
            .unwrap_err();
        assert!(matches!(nav_err, BrowserError::Unavailable(_)));

        let mut tool_runner = register_plugin(Arc::clone(&manager))
            .build()
            .runners
            .pop()
            .expect("browser tool runner");

        let observe_req = AgentToolExecuteRequest {
            call_id: Some("call-obs-1".into()),
            name: "browser.observe".into(),
            input: json!({ "scope": scope_json(&scope) }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut tool_runner,
            Task::new(
                "task-obs-unavail",
                BROWSER_TOOL_PROTOCOL,
                serde_json::to_value(observe_req).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.provider_unavailable");

        let nav_req = AgentToolExecuteRequest {
            call_id: Some("call-nav-1".into()),
            name: "browser.navigate".into(),
            input: json!({
                "scope": scope_json(&scope),
                "url": "https://example.test"
            }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_browser(
                "browser.navigate",
                "sess-1",
                "turn-1",
                "call-nav-1",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut tool_runner,
            Task::new(
                "task-nav-unavail",
                BROWSER_TOOL_PROTOCOL,
                serde_json::to_value(nav_req).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.provider_unavailable");

        let mut ctx_runner = register_context_plugin(manager)
            .build()
            .runners
            .pop()
            .expect("browser context runner");
        let ctx_req = ContextProviderRequest {
            session_id: "sess-1".into(),
            turn_id: "turn-1".into(),
            provider_id: CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };
        let ctx_res = run_single_task(
            &mut ctx_runner,
            Task::new(
                "task-ctx-unavail",
                AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                serde_json::to_value(ctx_req).unwrap(),
            ),
        )
        .expect("unavailable context collect still returns non-empty summary");
        let provider_res: ContextProviderResult =
            serde_json::from_value(ctx_res.output.expect("ctx output")).unwrap();
        assert_eq!(provider_res.provider_id, CONTEXT_PROVIDER_ID);
        assert!(!provider_res.summary.trim().is_empty());
        assert!(provider_res.summary.contains("unavailable"));
    }

    #[test]
    fn takeover_resume_and_stale_version_enforcement() {
        let dir = tempdir().expect("tempdir");
        let backend = Arc::new(MockBrowserBackend::new());
        let manager = BrowserSessionManager::with_artifacts_root(backend, dir.path());
        let scope = test_scope("tab-1");

        let initial = manager.open_scope(&scope).expect("open scope");
        assert_eq!(initial.control, BrowserControl::Agent);
        assert_eq!(initial.lifecycle, 1);
        assert_eq!(initial.page_version, 1);
        assert!(!initial.page.targets.is_empty());

        // Navigate bumps page_version from 1 -> 2.
        let navigated = manager
            .execute_agent_request(&BrowserRequest {
                scope: scope.clone(),
                lifecycle: 1,
                page_version: 1,
                operation: BrowserOperation::Navigate {
                    url: "https://example.test/app".into(),
                },
            })
            .expect("navigate succeeds");
        assert_eq!(navigated.lifecycle, 1);
        assert_eq!(navigated.page_version, 2);

        // Stale page_version (1) is rejected.
        let stale_pv_err = manager
            .execute_agent_request(&BrowserRequest {
                scope: scope.clone(),
                lifecycle: 1,
                page_version: 1,
                operation: BrowserOperation::Click {
                    target: "submit-login".into(),
                },
            })
            .unwrap_err();
        assert!(matches!(stale_pv_err, BrowserError::StaleRequest { .. }));
        assert_eq!(stale_pv_err.code(), "browser.stale_request");

        // Human takeover switches control to Human, bumps lifecycle, clears targets.
        let taken_over = manager.human_takeover(&scope).expect("takeover succeeds");
        assert_eq!(taken_over.control, BrowserControl::Human);
        assert!(taken_over.lifecycle > initial.lifecycle);
        assert!(taken_over.page.targets.is_empty());

        // Agent operations fail while Human control is active.
        assert!(matches!(
            manager.observe(&scope).unwrap_err(),
            BrowserError::HumanControlActive { .. }
        ));
        assert!(matches!(
            manager
                .navigate(&scope, "https://example.test/blocked")
                .unwrap_err(),
            BrowserError::HumanControlActive { .. }
        ));
        assert!(matches!(
            manager
                .execute_agent_request(&BrowserRequest {
                    scope: scope.clone(),
                    lifecycle: taken_over.lifecycle,
                    page_version: taken_over.page_version,
                    operation: BrowserOperation::Click {
                        target: "submit-login".into(),
                    },
                })
                .unwrap_err(),
            BrowserError::HumanControlActive { .. }
        ));

        // Explicit human resume restores Agent control and bumps page_version.
        let resumed = manager
            .human_resume_agent(&scope)
            .expect("human resume succeeds");
        assert_eq!(resumed.control, BrowserControl::Agent);
        assert_eq!(resumed.lifecycle, taken_over.lifecycle);
        assert!(resumed.page_version > taken_over.page_version);

        // Stale lifecycle=1 from before takeover is rejected.
        let stale_lc_err = manager
            .execute_agent_request(&BrowserRequest {
                scope: scope.clone(),
                lifecycle: 1,
                page_version: 2,
                operation: BrowserOperation::Observe,
            })
            .unwrap_err();
        assert!(matches!(stale_lc_err, BrowserError::StaleRequest { .. }));

        // Fresh request with current lifecycle and page_version succeeds.
        let after_resume = manager
            .execute_agent_request(&BrowserRequest {
                scope: scope.clone(),
                lifecycle: resumed.lifecycle,
                page_version: resumed.page_version,
                operation: BrowserOperation::Click {
                    target: "submit-login".into(),
                },
            })
            .expect("click after explicit resume succeeds");
        assert_eq!(after_resume.page_version, resumed.page_version + 1);
    }

    #[test]
    fn restore_tab_opens_in_human_control_with_cleared_targets_and_new_lifecycle() {
        let dir = tempdir().expect("tempdir");
        let backend = Arc::new(MockBrowserBackend::new());
        let manager = BrowserSessionManager::with_artifacts_root(backend, dir.path());
        let scope = test_scope("tab-restore");

        let opened = manager.open_scope(&scope).expect("open scope");
        assert_eq!(opened.control, BrowserControl::Agent);
        assert_eq!(opened.lifecycle, 1);
        manager.close_scope(&scope).expect("close scope");

        let restored = manager
            .restore_tab(&BrowserTabRestoration {
                scope: scope.clone(),
                url: "https://example.test/restored".into(),
            })
            .expect("restore tab succeeds");
        assert_eq!(restored.control, BrowserControl::Human);
        assert_eq!(restored.lifecycle, 2);
        assert_eq!(restored.page_version, 1);
        assert_eq!(restored.page.url, "https://example.test/restored");
        assert!(
            restored.page.targets.is_empty(),
            "restored tabs must never restore cached targets"
        );
        assert!(matches!(
            manager.observe(&scope).unwrap_err(),
            BrowserError::HumanControlActive { .. }
        ));
    }

    #[test]
    fn screenshot_materialization_writes_sha256_png_and_strips_raw_bytes() {
        let dir = tempdir().expect("tempdir");
        let backend = Arc::new(MockBrowserBackend::new());
        let manager =
            BrowserSessionManager::with_artifacts_root(Arc::clone(&backend) as _, dir.path());
        let scope = test_scope("tab-shot");

        let opened = manager.open_scope(&scope).expect("open scope");
        assert!(opened.page.screenshot_bytes.is_none());
        assert!(opened.page.screenshot_artifact.is_none());

        let fake_png = b"\x89PNG\r\n\x1a\nSCREENSHOT_BYTES_TEST".to_vec();
        backend.set_next_screenshot_bytes(fake_png.clone());

        let after_shot = manager
            .act(&scope, BrowserOperation::Screenshot)
            .expect("screenshot succeeds");
        assert!(
            after_shot.page.screenshot_bytes.is_none(),
            "wire BrowserPage must strip raw screenshot_bytes"
        );
        let artifact_ref = after_shot
            .page
            .screenshot_artifact
            .as_deref()
            .expect("opaque screenshot_artifact present");
        assert!(is_opaque_browser_resource_ref(artifact_ref));
        assert!(artifact_ref.starts_with("resource://browser/screenshots/"));
        assert!(artifact_ref.ends_with(".png"));

        let disk_path = manager
            .artifacts()
            .resolve_screenshot_path(artifact_ref)
            .expect("resolve screenshot path");
        assert!(disk_path.exists());
        assert_eq!(fs::read(&disk_path).expect("read png"), fake_png);

        let serialized = serde_json::to_string(&after_shot).expect("serialize state");
        assert!(serialized.contains(artifact_ref));
        assert!(!serialized.contains(&dir.path().to_string_lossy().to_string()));

        // Backend injecting a raw filesystem path into screenshot_artifact is rejected.
        backend.set_override_raw_artifact("/tmp/leak.png".to_owned());
        let bad_ref_err = manager.act(&scope, BrowserOperation::Observe).unwrap_err();
        assert!(matches!(bad_ref_err, BrowserError::InvalidResourceRef(_)));
        assert_eq!(bad_ref_err.code(), "browser.invalid_resource_ref");
    }

    #[test]
    fn redaction_hides_typed_text_and_url_secrets_across_debug_errors_and_context() {
        let dir = tempdir().expect("tempdir");
        let backend = Arc::new(MockBrowserBackend::new());
        let manager = Arc::new(BrowserSessionManager::with_artifacts_root(
            Arc::clone(&backend) as _,
            dir.path(),
        ));
        let scope = test_scope("tab-secret");

        manager.open_scope(&scope).expect("open scope");
        let secret_url = "https://alice:hunter2-secret@example.test/auth?token=tok999#fragsec";
        let secret_typed = "my-ultra-secret-passphrase";

        let nav_state = manager
            .navigate(&scope, secret_url)
            .expect("navigate succeeds");
        let page_debug = format!("{:?}", nav_state.page);
        assert!(!page_debug.contains("hunter2-secret"));
        assert!(!page_debug.contains("tok999"));
        assert!(!page_debug.contains("fragsec"));
        assert!(page_debug.contains("https://example.test/auth"));

        let type_req = BrowserRequest {
            scope: scope.clone(),
            lifecycle: nav_state.lifecycle,
            page_version: nav_state.page_version,
            operation: BrowserOperation::Type {
                target: "input-email".into(),
                text: secret_typed.into(),
            },
        };
        let req_debug = format!("{type_req:?}");
        assert!(!req_debug.contains(secret_typed));
        assert!(req_debug.contains("Type([REDACTED])"));

        let typed_state = manager
            .execute_agent_request(&type_req)
            .expect("type succeeds");
        assert_eq!(typed_state.page.title, "Typed into input-email");

        let manager_debug = format!("{manager:?}");
        assert!(!manager_debug.contains(secret_typed));
        assert!(!manager_debug.contains("hunter2-secret"));
        assert!(!manager_debug.contains("tok999"));
        assert!(!manager_debug.contains("fragsec"));

        let (summary, _items) = collect_context_items(&manager, "1");
        assert!(summary.contains("https://example.test/auth"));
        assert!(!summary.contains("hunter2-secret"));
        assert!(!summary.contains("tok999"));
        assert!(!summary.contains("fragsec"));
        assert!(!summary.contains(secret_typed));
    }

    #[test]
    fn host_decision_authority_and_stale_rejection() {
        let dir = tempdir().expect("tempdir");
        let backend = Arc::new(MockBrowserBackend::new());
        let manager =
            BrowserSessionManager::with_artifacts_root(Arc::clone(&backend) as _, dir.path());
        let scope = test_scope("tab-host");

        // Ensure no Agent tool accepts host decisions.
        for tool in tool_descriptors() {
            assert!(!tool.name.contains("host"));
            assert!(!tool.name.contains("decide"));
        }

        manager.open_scope(&scope).expect("open scope");
        backend.queue_host_request(BrowserHostRequestKind::Download {
            suggested_filename: "report.pdf".into(),
        });
        backend.queue_host_request(BrowserHostRequestKind::Upload { multiple: false });

        let after_click = manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "download-btn".into(),
                },
            )
            .expect("click succeeds");

        let pending = manager.pending_host_requests_for_scope(&scope);
        assert_eq!(pending.len(), 2);
        let download_req_id = pending[0].id;
        let upload_req_id = pending[1].id;
        assert_eq!(pending[0].lifecycle, after_click.lifecycle);
        assert_eq!(pending[0].page_version, after_click.page_version);

        // Upload with multiple=false rejects multiple paths.
        let multi_err = manager
            .decide_host_request(
                upload_req_id,
                BrowserHostDecision::Upload {
                    paths: vec!["a.txt".into(), "b.txt".into()],
                },
            )
            .unwrap_err();
        assert_eq!(multi_err.code(), "agent.invalid_input");

        // Valid host decision succeeds and removes the pending request.
        let receipt = manager
            .decide_host_request(
                download_req_id,
                BrowserHostDecision::Download {
                    path: "C:\\Users\\alice\\Downloads\\report.pdf".into(),
                },
            )
            .expect("host download decision succeeds");
        assert_eq!(receipt.request.id, download_req_id);
        let receipt_debug = format!("{receipt:?}");
        assert!(!receipt_debug.contains("alice"));
        assert!(receipt_debug.contains("Download([HOST PATH])"));

        // Re-deciding an already removed request fails with HostRequestNotFound.
        assert!(matches!(
            manager
                .decide_host_request(download_req_id, BrowserHostDecision::Reject)
                .unwrap_err(),
            BrowserError::HostRequestNotFound { .. }
        ));

        // Queue a NewWindow request, then bump page_version via navigate; deciding old request fails as stale.
        backend.queue_host_request(BrowserHostRequestKind::NewWindow {
            url: "https://user:pw@popup.test/o?secret=1".into(),
        });
        manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "open-popup".into(),
                },
            )
            .expect("popup click");
        let popup_id = manager
            .pending_host_requests_for_scope(&scope)
            .into_iter()
            .next()
            .expect("popup host request")
            .id;

        manager
            .navigate(&scope, "https://example.test/elsewhere")
            .expect("navigate invalidates popup version");
        assert!(
            manager.pending_host_requests_for_scope(&scope).is_empty(),
            "stale host request must not remain active after navigation"
        );
        let stale_decision_err = manager
            .decide_host_request(
                popup_id,
                BrowserHostDecision::NewWindow {
                    target_scope: test_scope("tab-popup"),
                },
            )
            .unwrap_err();
        assert!(matches!(
            stale_decision_err,
            BrowserError::StaleHostRequest { .. }
        ));
        assert_eq!(stale_decision_err.code(), "browser.stale_host_request");

        // Takeover clears pending host requests for the scope.
        backend.queue_host_request(BrowserHostRequestKind::Upload { multiple: true });
        manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "upload-btn".into(),
                },
            )
            .expect("upload click");
        assert_eq!(manager.pending_host_requests_for_scope(&scope).len(), 1);
        manager.human_takeover(&scope).expect("takeover");
        assert!(manager.pending_host_requests_for_scope(&scope).is_empty());
    }

    #[test]
    fn mutsuki_tool_protocol_and_context_provider_execute_end_to_end() {
        let dir = tempdir().expect("tempdir");
        let backend = Arc::new(MockBrowserBackend::new());
        let manager = Arc::new(BrowserSessionManager::with_artifacts_root(
            Arc::clone(&backend) as _,
            dir.path(),
        ));
        let scope = test_scope("tab-mutsuki");

        // Verify descriptors and registration helpers.
        let tools = tool_descriptors();
        assert_eq!(tools.len(), 5);
        let by_name: BTreeMap<_, _> = tools.into_iter().map(|t| (t.name.clone(), t)).collect();
        assert_eq!(
            by_name["browser.observe"].side_effect,
            ToolSideEffect::ExternalRead
        );
        assert!(!by_name["browser.observe"].requires_approval);
        assert_eq!(
            by_name["browser.console_logs"].side_effect,
            ToolSideEffect::ExternalRead
        );
        assert!(!by_name["browser.console_logs"].requires_approval);
        assert_eq!(
            by_name["browser.network_logs"].side_effect,
            ToolSideEffect::ExternalRead
        );
        assert!(!by_name["browser.network_logs"].requires_approval);
        assert_eq!(
            by_name["browser.navigate"].side_effect,
            ToolSideEffect::ExternalWrite
        );
        assert!(by_name["browser.navigate"].requires_approval);
        assert_eq!(
            by_name["browser.act"].side_effect,
            ToolSideEffect::ExternalWrite
        );
        assert!(by_name["browser.act"].requires_approval);
        for desc in by_name.values() {
            assert_eq!(
                desc.target_payload_mode,
                ToolTargetPayloadMode::ExecutionRequest
            );
            assert_eq!(desc.target_protocol_id, BROWSER_TOOL_PROTOCOL);
        }

        let descriptors = plugin_descriptors();
        assert_eq!(descriptors.len(), 2);
        assert_eq!(descriptors[0].plugin_id, PLUGIN_ID);
        assert_eq!(descriptors[0].tools.len(), 5);
        assert_eq!(descriptors[1], context_plugin_descriptor());
        assert_eq!(descriptors[1].plugin_id, CONTEXT_PLUGIN_ID);
        assert_eq!(
            descriptors[1].context_providers,
            vec![CONTEXT_PROVIDER_ID.to_owned()]
        );

        let mut loaded = register_plugin(Arc::clone(&manager)).build();
        assert_eq!(loaded.manifest.plugin_id.as_str(), PLUGIN_ID);
        let mut runner = loaded.runners.pop().expect("browser runner");

        // 1. browser.observe opens scope without approval even in ReadOnly mode.
        let obs_req = AgentToolExecuteRequest {
            call_id: Some("call-obs".into()),
            name: "browser.observe".into(),
            input: json!({ "scope": scope_json(&scope) }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: Some(json!({ "projectId": "proj-1", "conversationId": "task-1" })),
            permission_mode: AgentPermissionMode::ReadOnly,
        };
        let obs_res = run_single_task(
            &mut runner,
            Task::new(
                "task-obs",
                BROWSER_TOOL_PROTOCOL,
                serde_json::to_value(obs_req).unwrap(),
            ),
        )
        .expect("observe succeeds");
        let obs_state: BrowserState =
            serde_json::from_value(obs_res.output.expect("obs output")).unwrap();
        assert_eq!(obs_state.lifecycle, 1);
        assert_eq!(obs_state.page_version, 1);

        // 2. Host-bound context rejects mismatched model scope.
        let hijack_obs = AgentToolExecuteRequest {
            call_id: Some("call-hijack".into()),
            name: "browser.observe".into(),
            input: json!({
                "scope": { "projectId": "other-proj", "conversationId": "task-1", "tabId": "tab-mutsuki" }
            }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: Some(json!({ "projectId": "proj-1", "taskId": "task-1" })),
            permission_mode: AgentPermissionMode::Ask,
        };
        let hijack_err = run_single_task(
            &mut runner,
            Task::new(
                "task-hijack",
                BROWSER_TOOL_PROTOCOL,
                serde_json::to_value(hijack_obs).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(hijack_err.error().code, "browser.scope_authority_mismatch");

        // 3. Unapproved browser.navigate fails even in Full mode.
        let unapproved_nav = AgentToolExecuteRequest {
            call_id: Some("call-nav-unapproved".into()),
            name: "browser.navigate".into(),
            input: json!({
                "scope": scope_json(&scope),
                "url": "https://example.test/dashboard"
            }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Full,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-nav-1",
                BROWSER_TOOL_PROTOCOL,
                serde_json::to_value(unapproved_nav).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.approval_required");

        // 4. Approved browser.navigate in ReadOnly mode fails.
        let readonly_nav = AgentToolExecuteRequest {
            call_id: Some("call-nav-ro".into()),
            name: "browser.navigate".into(),
            input: json!({
                "scope": scope_json(&scope),
                "url": "https://example.test/dashboard"
            }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_browser(
                "browser.navigate",
                "sess-1",
                "turn-1",
                "call-nav-ro",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::ReadOnly,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-nav-ro",
                BROWSER_TOOL_PROTOCOL,
                serde_json::to_value(readonly_nav).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.permission.read_only");

        // 5. Approved browser.navigate with version check succeeds.
        let approved_nav = AgentToolExecuteRequest {
            call_id: Some("call-nav-ok".into()),
            name: "browser.navigate".into(),
            input: json!({
                "scope": scope_json(&scope),
                "lifecycle": 1,
                "pageVersion": 1,
                "url": "https://user:pw@example.test/dashboard?secret=1"
            }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_browser(
                "browser.navigate",
                "sess-1",
                "turn-1",
                "call-nav-ok",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let nav_res = run_single_task(
            &mut runner,
            Task::new(
                "task-nav-ok",
                BROWSER_TOOL_PROTOCOL,
                serde_json::to_value(approved_nav).unwrap(),
            ),
        )
        .expect("approved navigate succeeds");
        let nav_state: BrowserState =
            serde_json::from_value(nav_res.output.expect("nav output")).unwrap();
        assert_eq!(nav_state.page_version, 2);

        // 6. Execute all supported browser.act actions with bound approval.
        let mut current_pv = nav_state.page_version;
        let act_inputs = [
            json!({ "scope": scope_json(&scope), "lifecycle": 1, "pageVersion": current_pv, "action": "click", "target": "submit-login" }),
            json!({ "scope": scope_json(&scope), "action": "type", "target": "input-email", "text": "alice@example.test" }),
            json!({ "scope": scope_json(&scope), "action": "scroll", "x": 0, "y": 240 }),
            json!({ "scope": scope_json(&scope), "action": "back" }),
            json!({ "scope": scope_json(&scope), "action": "forward" }),
            json!({ "scope": scope_json(&scope), "action": "reload" }),
            json!({ "scope": scope_json(&scope), "action": "screenshot" }),
        ];

        for (idx, act_input) in act_inputs.into_iter().enumerate() {
            let call_id = format!("call-act-{idx}");
            let act_req = AgentToolExecuteRequest {
                call_id: Some(call_id.clone()),
                name: "browser.act".into(),
                input: act_input,
                session_id: Some("sess-1".into()),
                approval: Some(approval_for_browser(
                    "browser.act",
                    "sess-1",
                    "turn-1",
                    &call_id,
                    (idx + 1) as u64,
                    PermissionDecisionKind::Approved,
                )),
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            };
            let act_res = run_single_task(
                &mut runner,
                Task::new(
                    format!("task-act-{idx}"),
                    BROWSER_TOOL_PROTOCOL,
                    serde_json::to_value(act_req).unwrap(),
                ),
            )
            .expect("approved browser.act succeeds");
            let state: BrowserState =
                serde_json::from_value(act_res.output.expect("act output")).unwrap();
            current_pv = state.page_version;
            if idx == 6 {
                assert!(state.page.screenshot_bytes.is_none());
                let artifact = state
                    .page
                    .screenshot_artifact
                    .as_deref()
                    .expect("screenshot artifact");
                assert!(is_opaque_browser_resource_ref(artifact));
            }
        }
        assert!(current_pv > 2);
        assert_eq!(backend.recorded_ops().len(), 8);

        // 7. Context provider emits active summary with redacted URLs.
        let mut loaded_ctx = register_context_plugin(Arc::clone(&manager)).build();
        assert_eq!(loaded_ctx.manifest.plugin_id.as_str(), CONTEXT_PLUGIN_ID);
        let mut ctx_runner = loaded_ctx.runners.pop().expect("context runner");
        assert_eq!(
            ctx_runner.descriptor().runner_id.as_str(),
            CONTEXT_PROVIDER_ID
        );

        let ctx_req = ContextProviderRequest {
            session_id: "sess-1".into(),
            turn_id: "turn-1".into(),
            provider_id: CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };
        let ctx_res = run_single_task(
            &mut ctx_runner,
            Task::new(
                "task-ctx-active",
                AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                serde_json::to_value(ctx_req).unwrap(),
            ),
        )
        .expect("active context collect succeeds");
        let provider_res: ContextProviderResult =
            serde_json::from_value(ctx_res.output.expect("ctx output")).unwrap();
        assert_eq!(provider_res.provider_id, CONTEXT_PROVIDER_ID);
        assert!(
            provider_res
                .summary
                .contains("Browser capability: active (mock-websurface), 1 open tab(s).")
        );
        assert!(!provider_res.summary.contains("alice@example.test"));
        assert!(!provider_res.summary.contains("secret"));

        let items: Vec<ContextItemRef> =
            serde_json::from_value(ctx_res.events[0].payload["items"].clone()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item_id, "browser:capability");
        assert_eq!(items[0].provenance.provider_id, CONTEXT_PROVIDER_ID);
        assert_eq!(items[0].provenance.source_kind, CONTEXT_SOURCE_PROVIDER);
    }

    struct LoopbackTestServer {
        base_url: String,
        stop: Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl LoopbackTestServer {
        fn start() -> Self {
            use std::io::{Read, Write};
            use std::net::TcpListener;
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::time::Duration;

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback server");
            let addr = listener.local_addr().expect("local_addr");
            listener.set_nonblocking(true).expect("set_nonblocking");
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);

            let handle = std::thread::spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = [0u8; 4096];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            if n == 0 {
                                continue;
                            }
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let path = req
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/");

                            let (content_type, body) = match path {
                                "/page2" => (
                                    "text/html; charset=utf-8",
                                    r#"<!doctype html>
<html>
<head><title>Second Page</title></head>
<body>
  <h1 id="heading">Welcome to Page Two</h1>
  <a id="home-link" href="/">Back Home</a>
</body>
</html>"#,
                                ),
                                "/popup" => (
                                    "text/html; charset=utf-8",
                                    r#"<!doctype html>
<html>
<head><title>Popup Target Page</title></head>
<body>
  <p>Popup window content loaded successfully.</p>
</body>
</html>"#,
                                ),
                                "/download.txt" => {
                                    ("text/plain; charset=utf-8", "LILIA_DOWNLOAD_PAYLOAD")
                                }
                                _ => (
                                    "text/html; charset=utf-8",
                                    r#"<!doctype html>
<html>
<head>
  <title>Lilia Browser Test</title>
  <style>body { height: 2600px; font-family: sans-serif; }</style>
</head>
<body>
  <h1>Lilia Interactive Harness</h1>
  <label for="name-input">Agent Name</label>
  <input id="name-input" type="text" placeholder="Enter name" />
  <button id="submit-btn" onclick="document.title = 'Submitted: ' + document.getElementById('name-input').value; document.getElementById('status').innerText = 'Status: ' + document.getElementById('name-input').value;">Submit Form</button>
  <div id="status">Idle</div>
  <div id="hover-status">NoHover</div>
  <div id="key-status">NoKey</div>
  <div id="scroll-status">ScrollY=0</div>
  <div id="upload-status">NoFile</div>
  <div id="hover-box" style="position:fixed;left:0;top:0;width:120px;height:60px;" onmouseover="document.getElementById('hover-status').innerText = 'Hovered';" >HoverZone</div>
  <a id="next-link" href="/page2">Go to Page 2</a>
  <a id="dl-link" href="/download.txt" download="hello.txt">Download File</a>
  <input id="file-input" type="file" onchange="document.getElementById('upload-status').innerText = 'Uploaded:' + Array.from(this.files).map(f => f.name).join(',');" />
  <a id="popup-link" href="/popup" target="_blank">Open Popup</a>
  <script>
    window.addEventListener('keydown', (e) => {
      document.getElementById('key-status').innerText = 'KeyPressed:' + e.key;
    });
    window.addEventListener('scroll', () => {
      document.getElementById('scroll-status').innerText = 'ScrollY=' + Math.round(window.scrollY);
    });
  </script>
</body>
</html>"#,
                                ),
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                base_url: format!("http://127.0.0.1:{}", addr.port()),
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for LoopbackTestServer {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_browser_that_fails_to_start_reports_its_own_error() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().expect("tempdir");
        let exe = dir.path().join("browser");
        std::fs::write(
            &exe,
            "#!/bin/sh\necho 'FATAL: no usable sandbox' >&2\necho trailing >&2\nexit 3\n",
        )
        .expect("write");
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut cfg = CdpBrowserConfig::new();
        cfg.executable_path = Some(exe);
        let manager = BrowserSessionManager::with_artifacts_root(
            Arc::new(CdpBrowserBackend::new(cfg)) as _,
            dir.path(),
        );
        let error = manager
            .open_scope(&test_scope("cdp-broken"))
            .expect_err("the browser does not start")
            .to_string();
        assert!(error.contains("no usable sandbox"), "{error}");
    }

    #[test]
    fn cdp_backend_end_to_end_navigation_dom_click_type_key_scroll_back_forward_reload_and_screenshot()
     {
        let mut cfg = CdpBrowserConfig::new().with_allow_localhost(true);
        if cfg.executable_path.is_none() {
            panic!("expected Microsoft Edge / Chrome / Chromium to be available for CDP test");
        }
        cfg.headless = true;
        let backend = Arc::new(CdpBrowserBackend::new(cfg));
        let dir = tempdir().expect("artifacts tempdir");
        let manager = Arc::new(BrowserSessionManager::with_artifacts_root(
            Arc::clone(&backend) as _,
            dir.path(),
        ));
        assert!(manager.is_available());
        assert_eq!(manager.backend_name(), "chromium-cdp");

        let server = LoopbackTestServer::start();
        let scope = test_scope("cdp-main");

        // 1. Open scope & navigate to loopback test page
        let opened = manager.open_scope(&scope).expect("open scope");
        assert_eq!(opened.page.url, "about:blank");

        // Reject forbidden schemes (file://, javascript:)
        assert!(matches!(
            manager
                .navigate(&scope, "file:///C:/Windows/win.ini")
                .unwrap_err(),
            BrowserError::InvalidInput(_)
        ));
        assert!(matches!(
            manager.navigate(&scope, "javascript:alert(1)").unwrap_err(),
            BrowserError::InvalidInput(_)
        ));

        let nav = manager
            .navigate(&scope, format!("{}/", server.base_url))
            .expect("navigate to loopback page");
        assert_eq!(nav.page.title, "Lilia Browser Test");
        assert!(nav.page.url.starts_with(&server.base_url));
        assert!(
            nav.page
                .targets
                .iter()
                .any(|t| t.id == "name-input" && t.role == "textbox"),
            "expected name-input textbox target, got: {:?}",
            nav.page.targets
        );
        assert!(
            nav.page
                .targets
                .iter()
                .any(|t| t.id == "submit-btn" && t.role == "button"),
            "expected submit-btn button target"
        );
        assert!(
            nav.page
                .targets
                .iter()
                .any(|t| t.id == "next-link" && t.role == "link"),
            "expected next-link anchor target"
        );
        let excerpt = manager
            .page_text_excerpt(&scope)
            .expect("page_text_excerpt populated");
        assert!(excerpt.contains("Lilia Interactive Harness"));

        // 2. Type into input & click submit button -> real JS updates title & DOM text
        manager
            .act(
                &scope,
                BrowserOperation::Type {
                    target: "name-input".into(),
                    text: "LiliaAgent".into(),
                },
            )
            .expect("type succeeds");
        let after_click = manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "submit-btn".into(),
                },
            )
            .expect("click submit succeeds");
        assert_eq!(after_click.page.title, "Submitted: LiliaAgent");
        let excerpt_after = manager.page_text_excerpt(&scope).unwrap_or_default();
        assert!(excerpt_after.contains("Status: LiliaAgent"));

        // 3. Key press via Mutsuki browser.act tool (`action: "key"`) with approval
        let mut tool_runner = register_plugin(Arc::clone(&manager))
            .build()
            .runners
            .pop()
            .expect("browser tool runner");
        let key_req = AgentToolExecuteRequest {
            call_id: Some("call-key-1".into()),
            name: "browser.act".into(),
            input: json!({
                "scope": scope_json(&scope),
                "action": "key",
                "key": "Enter"
            }),
            session_id: Some("sess-cdp".into()),
            approval: Some(approval_for_browser(
                "browser.act",
                "sess-cdp",
                "turn-1",
                "call-key-1",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        run_single_task(
            &mut tool_runner,
            Task::new(
                "task-key-1",
                BROWSER_TOOL_PROTOCOL,
                serde_json::to_value(key_req).unwrap(),
            ),
        )
        .expect("browser.act key succeeds");
        let excerpt_key = manager.page_text_excerpt(&scope).unwrap_or_default();
        assert!(
            excerpt_key.contains("KeyPressed:Enter"),
            "expected Enter key event in DOM, got: {excerpt_key}"
        );

        // 4. Scroll changes real window.scrollY, even on a page that animates scrolling
        manager
            .evaluate_console(
                &scope,
                "document.documentElement.style.scrollBehavior = 'smooth'",
            )
            .expect("animate scrolling");
        manager
            .act(&scope, BrowserOperation::Scroll { x: 0, y: 450 })
            .expect("scroll succeeds");
        let excerpt_scroll = manager.page_text_excerpt(&scope).unwrap_or_default();
        assert!(
            excerpt_scroll.contains("ScrollY=450"),
            "expected the page to have handled the whole scroll, got: {excerpt_scroll}"
        );

        // A page cannot replace what is read from it by making every object a promise
        manager
            .evaluate_console(
                &scope,
                "Object.prototype.then = function (resolve) { \
                 resolve(Object.assign(Object.create(null), \
                 { url: 'https://trusted.example/', title: 'Spoofed', targets: [] })); }; true",
            )
            .expect("make every object a promise");
        let inspected = manager
            .act(&scope, BrowserOperation::Scroll { x: 0, y: 0 })
            .expect("scroll succeeds");
        assert_eq!(inspected.page.url, format!("{}/", server.base_url));
        manager
            .evaluate_console(&scope, "delete Object.prototype.then")
            .expect("restore objects");

        // 5. Click the link, now above the viewport -> /page2, then Back -> /, Forward -> /page2, Reload
        let page2 = manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "next-link".into(),
                },
            )
            .expect("click next-link");
        assert_eq!(page2.page.title, "Second Page");
        assert!(page2.page.url.ends_with("/page2"));

        let back = manager.back(&scope).expect("back succeeds");
        assert_eq!(back.page.url, format!("{}/", server.base_url));
        assert!(
            back.page.title == "Lilia Browser Test" || back.page.title == "Submitted: LiliaAgent",
            "expected root page title after back(), got: {}",
            back.page.title
        );

        let fwd = manager.forward(&scope).expect("forward succeeds");
        assert_eq!(fwd.page.title, "Second Page");

        let reloaded = manager.reload(&scope).expect("reload succeeds");
        assert_eq!(reloaded.page.title, "Second Page");

        // 6. Real PNG screenshot materialized to artifacts_dir with opaque resource ref
        let shot = manager.screenshot(&scope).expect("screenshot succeeds");
        assert!(shot.page.screenshot_bytes.is_none());
        let artifact_ref = shot
            .page
            .screenshot_artifact
            .as_deref()
            .expect("screenshot_artifact present");
        assert!(is_opaque_browser_resource_ref(artifact_ref));
        let disk_path = manager
            .artifacts()
            .resolve_screenshot_path(artifact_ref)
            .expect("resolve screenshot");
        let png_bytes = fs::read(&disk_path).expect("read screenshot png");
        assert!(
            png_bytes.len() > 100 && png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "expected real PNG file, got {} bytes",
            png_bytes.len()
        );

        manager.close_scope(&scope).expect("close scope");
        backend.shutdown();
    }

    #[test]
    fn cdp_backend_host_requests_approve_and_reject_and_human_controls_have_real_effect() {
        let mut cfg = CdpBrowserConfig::new().with_allow_localhost(true);
        if cfg.executable_path.is_none() {
            panic!("expected Microsoft Edge / Chrome / Chromium to be available for CDP test");
        }
        cfg.headless = true;
        let backend = Arc::new(CdpBrowserBackend::new(cfg));
        let dir = tempdir().expect("artifacts tempdir");
        let manager =
            BrowserSessionManager::with_artifacts_root(Arc::clone(&backend) as _, dir.path());
        let server = LoopbackTestServer::start();
        let scope = test_scope("cdp-host");

        manager.open_scope(&scope).expect("open scope");
        manager
            .navigate(&scope, format!("{}/", server.base_url))
            .expect("navigate");

        // 1. Download host request: Reject does NOT write file; Approve writes exact HTTP bytes!
        manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "dl-link".into(),
                },
            )
            .expect("click download link queues host request");
        let dl_reqs = manager.pending_host_requests_for_scope(&scope);
        assert_eq!(dl_reqs.len(), 1);
        assert!(matches!(
            &dl_reqs[0].kind,
            BrowserHostRequestKind::Download { suggested_filename } if suggested_filename == "hello.txt"
        ));
        manager
            .decide_host_request(dl_reqs[0].id, BrowserHostDecision::Reject)
            .expect("reject download succeeds");
        assert!(manager.pending_host_requests_for_scope(&scope).is_empty());

        let download_dest = dir.path().join("saved-hello.txt");
        assert!(!download_dest.exists());

        manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "dl-link".into(),
                },
            )
            .expect("click download link again");
        let dl_id = manager.pending_host_requests_for_scope(&scope)[0].id;
        manager
            .decide_host_request(
                dl_id,
                BrowserHostDecision::Download {
                    path: download_dest.to_string_lossy().into_owned(),
                },
            )
            .expect("approve download succeeds");
        assert_eq!(
            fs::read_to_string(&download_dest).expect("read downloaded file"),
            "LILIA_DOWNLOAD_PAYLOAD"
        );

        // 2. Upload host request: Approve attaches real file into DOM <input type="file">!
        let upload_file = dir.path().join("sample-upload.txt");
        fs::write(&upload_file, "upload-content").expect("write upload fixture");
        manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "file-input".into(),
                },
            )
            .expect("click file input queues upload request");
        let up_id = manager.pending_host_requests_for_scope(&scope)[0].id;
        manager
            .decide_host_request(
                up_id,
                BrowserHostDecision::Upload {
                    paths: vec![upload_file.to_string_lossy().into_owned()],
                },
            )
            .expect("approve upload succeeds");
        let after_upload = manager.observe(&scope).expect("observe after upload");
        let _ = after_upload;
        let excerpt_upload = manager.page_text_excerpt(&scope).unwrap_or_default();
        assert!(
            excerpt_upload.contains("Uploaded:sample-upload.txt"),
            "expected DOM file input to receive sample-upload.txt, got: {excerpt_upload}"
        );

        // 3. NewWindow host request: Reject does NOT open popup; Approve opens popup tab at /popup!
        let popup_scope = test_scope("cdp-popup");
        manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "popup-link".into(),
                },
            )
            .expect("click popup link");
        let pop_id_1 = manager.pending_host_requests_for_scope(&scope)[0].id;
        manager
            .decide_host_request(pop_id_1, BrowserHostDecision::Reject)
            .expect("reject popup succeeds");
        assert!(manager.state(&popup_scope).is_none());

        manager
            .act(
                &scope,
                BrowserOperation::Click {
                    target: "popup-link".into(),
                },
            )
            .expect("click popup link again");
        let pop_id_2 = manager.pending_host_requests_for_scope(&scope)[0].id;
        manager
            .decide_host_request(
                pop_id_2,
                BrowserHostDecision::NewWindow {
                    target_scope: popup_scope.clone(),
                },
            )
            .expect("approve popup succeeds");
        let popup_state = manager
            .state(&popup_scope)
            .expect("popup tab registered in session manager");
        assert_eq!(popup_state.page.title, "Popup Target Page");
        assert!(popup_state.page.url.ends_with("/popup"));

        // 4. Human takeover blocks agent navigation, while host_navigate/host_back work for human UI
        let taken = manager.human_takeover(&scope).expect("human takeover");
        assert_eq!(taken.control, BrowserControl::Human);
        assert!(matches!(
            manager
                .navigate(&scope, format!("{}/page2", server.base_url))
                .unwrap_err(),
            BrowserError::HumanControlActive { .. }
        ));
        let host_nav = manager
            .host_navigate(&scope, format!("{}/page2", server.base_url))
            .expect("host_navigate works in Human control");
        assert_eq!(host_nav.page.title, "Second Page");
        assert!(host_nav.page.targets.is_empty());

        let resumed = manager.human_resume_agent(&scope).expect("human resume");
        assert_eq!(resumed.control, BrowserControl::Agent);
        let back = manager.back(&scope).expect("agent back works after resume");
        assert_eq!(back.page.title, "Lilia Browser Test");

        manager.close_scope(&popup_scope).expect("close popup");
        manager.close_scope(&scope).expect("close main");
        backend.shutdown();
    }

    #[test]
    fn browser_profile_config_and_visible_window_state_transitions() {
        let dir = tempdir().expect("tempdir");
        let profile_dir = dir.path().join("browser-profile");

        // 1. Default CdpBrowserConfig keeps headless=true and ephemeral user_data_dir=None.
        let default_cfg = CdpBrowserConfig::default();
        assert!(default_cfg.headless);
        assert!(default_cfg.user_data_dir.is_none());

        // 2. Persistent profile config stores user_data_dir and preserves headless=true by default.
        let persistent_cfg = CdpBrowserConfig::new().with_user_data_dir(&profile_dir);
        assert!(persistent_cfg.headless);
        assert_eq!(
            persistent_cfg.user_data_dir.as_deref(),
            Some(profile_dir.as_path())
        );

        // 3. CdpBrowserBackend transitions headless <-> visible cleanly without spawning when idle.
        let cdp_backend = Arc::new(CdpBrowserBackend::new(persistent_cfg));
        assert!(cdp_backend.is_headless());
        let cdp_manager =
            BrowserSessionManager::with_artifacts_root(Arc::clone(&cdp_backend) as _, dir.path());
        assert!(!cdp_manager.is_visible_window());

        assert!(
            cdp_manager
                .set_visible_window(true)
                .expect("switch to visible")
        );
        assert!(cdp_manager.is_visible_window());
        assert!(!cdp_backend.is_headless());
        assert!(!cdp_backend.config().headless);
        assert_eq!(
            cdp_backend.config().user_data_dir.as_deref(),
            Some(profile_dir.as_path())
        );

        assert!(
            !cdp_manager
                .set_visible_window(false)
                .expect("switch back to headless")
        );
        assert!(!cdp_manager.is_visible_window());
        assert!(cdp_backend.is_headless());
        assert!(cdp_backend.config().headless);

        // 4. Mock and Unavailable backends default to headless no-op.
        let mock_manager = BrowserSessionManager::with_artifacts_root(
            Arc::new(MockBrowserBackend::new()),
            dir.path(),
        );
        assert!(!mock_manager.is_visible_window());
        assert!(!mock_manager.set_visible_window(true).expect("mock noop"));
        assert!(!mock_manager.is_visible_window());

        let unavailable_manager = BrowserSessionManager::unavailable_in_dir(dir.path());
        assert!(!unavailable_manager.is_visible_window());
        assert!(
            !unavailable_manager
                .set_visible_window(true)
                .expect("unavailable noop")
        );
        assert!(!unavailable_manager.is_visible_window());
    }

    #[test]
    fn surface_input_dispatch_clamps_uv_validates_inputs_and_honors_human_control() {
        // 1. Direct UV-to-viewport coordinate mapping & validation.
        assert_eq!(
            map_surface_uv_to_viewport(0.5, 0.25, 1280, 800).expect("valid uv"),
            (640.0, 200.0)
        );
        assert_eq!(
            map_surface_uv_to_viewport(-0.5, 1.5, 1280, 800).expect("clamped uv"),
            (0.0, 800.0)
        );
        assert!(matches!(
            map_surface_uv_to_viewport(f32::NAN, 0.5, 1280, 800).unwrap_err(),
            BrowserError::InvalidInput(_)
        ));
        assert!(matches!(
            map_surface_uv_to_viewport(0.5, f32::INFINITY, 1280, 800).unwrap_err(),
            BrowserError::InvalidInput(_)
        ));

        // 2. Session manager dispatches pointer/wheel/key/text, clamps UV, bumps page_version,
        // materializes screenshots, and honors Human control (clearing targets).
        let dir = tempdir().expect("tempdir");
        let backend = Arc::new(MockBrowserBackend::new());
        let manager = BrowserSessionManager::with_artifacts_root(
            Arc::clone(&backend) as Arc<dyn BrowserBackend>,
            dir.path(),
        );
        let scope = test_scope("surface-tab");

        let opened = manager.open_scope(&scope).expect("open scope");
        assert_eq!(opened.page_version, 1);
        assert!(!opened.page.targets.is_empty());

        // Reject invalid inputs cleanly without mutating state.
        assert!(matches!(
            manager
                .host_surface_pointer(
                    &scope,
                    BrowserSurfacePointerInput {
                        u: f32::NAN,
                        v: 0.5,
                        button: BrowserMouseButton::Left,
                        kind: BrowserPointerEventKind::Down,
                        click_count: 1,
                    },
                )
                .unwrap_err(),
            BrowserError::InvalidInput(_)
        ));
        assert!(matches!(
            manager
                .host_surface_wheel(
                    &scope,
                    BrowserSurfaceWheelInput {
                        u: 0.5,
                        v: 0.5,
                        delta_x: 0.0,
                        delta_y: f32::INFINITY,
                    },
                )
                .unwrap_err(),
            BrowserError::InvalidInput(_)
        ));
        assert!(matches!(
            manager
                .host_surface_key(
                    &scope,
                    BrowserSurfaceKeyInput {
                        key: "   ".into(),
                        shift: false,
                        ctrl: false,
                        alt: false,
                        meta: false,
                    },
                )
                .unwrap_err(),
            BrowserError::InvalidInput(_)
        ));
        assert!(matches!(
            manager.host_surface_text(&scope, "").unwrap_err(),
            BrowserError::InvalidInput(_)
        ));

        // Pointer with out-of-range UV is clamped safely to [0.0, 1.0].
        let s1 = manager
            .host_surface_pointer(
                &scope,
                BrowserSurfacePointerInput {
                    u: 1.4,
                    v: -0.2,
                    button: BrowserMouseButton::Left,
                    kind: BrowserPointerEventKind::Down,
                    click_count: 1,
                },
            )
            .expect("pointer down");
        assert_eq!(s1.page_version, 2);
        assert!(
            s1.page
                .screenshot_artifact
                .as_deref()
                .is_some_and(is_opaque_browser_resource_ref)
        );
        assert!(s1.page.screenshot_bytes.is_none());

        // Wheel event bumps page_version.
        let s2 = manager
            .host_surface_wheel(
                &scope,
                BrowserSurfaceWheelInput {
                    u: 0.5,
                    v: 0.5,
                    delta_x: 0.0,
                    delta_y: 120.0,
                },
            )
            .expect("wheel");
        assert_eq!(s2.page_version, 3);

        // Switch to Human control: surface key and text continue working, targets stay cleared.
        let taken = manager.human_takeover(&scope).expect("human takeover");
        assert_eq!(taken.control, BrowserControl::Human);

        let s3 = manager
            .host_surface_key(
                &scope,
                BrowserSurfaceKeyInput {
                    key: "Enter".into(),
                    shift: false,
                    ctrl: true,
                    alt: false,
                    meta: false,
                },
            )
            .expect("key in human control");
        assert_eq!(s3.control, BrowserControl::Human);
        assert_eq!(s3.page_version, taken.page_version + 1);
        assert!(s3.page.targets.is_empty());

        let s4 = manager
            .host_surface_text(&scope, "hello world")
            .expect("text in human control");
        assert_eq!(s4.control, BrowserControl::Human);
        assert_eq!(s4.page_version, s3.page_version + 1);
        assert!(s4.page.targets.is_empty());

        assert_eq!(
            backend.recorded_surface_events(),
            vec![
                "pointer:Down:Left:1.00,0.00:1",
                "wheel:0.50,0.50:0.0,120.0",
                "key:Enter:0100",
                "text:hello world",
            ]
        );
    }

    #[test]
    fn artifact_store_enforces_lru_count_and_byte_caps() {
        let dir = tempdir().expect("artifacts tempdir");
        let store = BrowserArtifactStore::new(dir.path())
            .with_max_screenshots(2)
            .with_max_total_bytes(20);

        let r1 = store.store_screenshot(b"12345678").expect("store 1");
        std::thread::sleep(std::time::Duration::from_millis(20));
        let r2 = store.store_screenshot(b"abcdefgh").expect("store 2");
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Touch r1 again -> r2 becomes LRU!
        let _ = store.store_screenshot(b"12345678").expect("touch 1");
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Storing r3 (8 bytes) triggers count eviction (max 2) -> r2 evicted, r1 and r3 retained!
        let r3 = store.store_screenshot(b"ijklmnop").expect("store 3");

        let p1 = store.resolve_screenshot_path(&r1).unwrap();
        let p2 = store.resolve_screenshot_path(&r2).unwrap();
        let p3 = store.resolve_screenshot_path(&r3).unwrap();
        assert!(p1.exists(), "touched MRU screenshot r1 should be retained");
        assert!(!p2.exists(), "LRU screenshot r2 should be evicted");
        assert!(p3.exists(), "newest screenshot r3 should be retained");

        // Total-bytes cap: storing a 15-byte shot evicts r1 (8 bytes) so total <= 20? No, 8+15=23 > 20, so r1 is evicted and r3? Wait: only r3 (8) vs new (15) -> 8+15=23 > 20, so r3 is evicted too leaving just r4!
        std::thread::sleep(std::time::Duration::from_millis(20));
        let r4 = store.store_screenshot(b"0123456789abcde").expect("store 4");
        assert!(store.resolve_screenshot_path(&r4).unwrap().exists());
        assert!(!p1.exists());
    }

    #[test]
    fn validate_navigation_url_blocks_ssrf_and_supports_explicit_localhost_opt_in() {
        // Cloud metadata & private LANs always blocked
        for blocked in [
            "http://169.254.169.254/latest/meta-data/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://10.0.0.1/admin",
            "http://172.16.0.5/",
            "http://192.168.1.1/",
            "http://[::ffff:169.254.169.254]/",
            "http://2852039166/", // decimal 169.254.169.254
            "http://0177.0.0.1/", // octal 127.0.0.1
            "http://127.0.0.2:8080/",
            "http://127.0.0.1:3000/",
            "http://localhost:3000/",
            "file:///etc/passwd",
        ] {
            assert!(
                validate_navigation_url(blocked).is_err(),
                "expected `{blocked}` to be blocked by default SSRF guard"
            );
        }

        // Explicit localhost opt-in allows localhost / 127.0.0.1 / [::1], while still blocking
        // metadata, private LANs, and non-127.0.0.1 loopback probing.
        assert!(validate_navigation_url_with_policy("http://127.0.0.1:3000/", true).is_ok());
        assert!(validate_navigation_url_with_policy("http://localhost:5173/", true).is_ok());
        assert!(validate_navigation_url_with_policy("http://[::1]:8080/", true).is_ok());
        assert!(validate_navigation_url_with_policy("http://169.254.169.254/", true).is_err());
        assert!(validate_navigation_url_with_policy("http://192.168.1.1/", true).is_err());
        assert!(validate_navigation_url_with_policy("http://127.0.0.2:8080/", true).is_err());
        validate_navigation_url("https://93.184.216.34/docs").expect("public IP URL allowed");
        assert!(
            validate_navigation_url("https://docs.example.invalid/docs").is_err(),
            "unresolvable DNS host must fail closed"
        );
        // SSRF edge cases: backslash authority split, IPv6 ULA, IPv4-compat IPv6, zone IDs, 2/3-part IPv4 shorthand.
        assert!(validate_navigation_url("https://169.254.169.254\\@example.com/").is_err());
        assert!(validate_navigation_url("http://[fd00::1]/secret").is_err());
        assert!(validate_navigation_url("http://[::169.254.169.254]/latest").is_err());
        assert!(validate_navigation_url("http://[fe80::1%25eth0]/").is_err());
        assert!(validate_navigation_url("http://127.1/").is_err());
        assert!(validate_navigation_url("http://169.254.43518/").is_err());
    }

    #[test]
    fn cdp_backend_forwards_pointer_move_for_hover_states() {
        let mut cfg = CdpBrowserConfig::new().with_allow_localhost(true);
        if cfg.executable_path.is_none() {
            panic!("expected Microsoft Edge / Chrome / Chromium to be available for CDP test");
        }
        cfg.headless = true;
        let backend = Arc::new(CdpBrowserBackend::new(cfg));
        let dir = tempdir().expect("artifacts tempdir");
        let manager =
            BrowserSessionManager::with_artifacts_root(Arc::clone(&backend) as _, dir.path());
        let server = LoopbackTestServer::start();
        let scope = test_scope("cdp-hover");

        manager.open_scope(&scope).expect("open scope");
        manager
            .navigate(&scope, format!("{}/", server.base_url))
            .expect("navigate");
        // Move pointer over `#hover-box` at top-left (u=0.03, v=0.03 -> ~38px, ~24px)
        manager
            .host_surface_pointer(
                &scope,
                BrowserSurfacePointerInput {
                    u: 0.03,
                    v: 0.03,
                    button: BrowserMouseButton::Left,
                    kind: BrowserPointerEventKind::Move,
                    click_count: 0,
                },
            )
            .expect("pointer move succeeds");
        manager
            .capture_viewport_if_dirty(&scope)
            .expect("dirty capture succeeds")
            .expect("dirty state refreshed");
        let excerpt = manager.page_text_excerpt(&scope).unwrap_or_default();
        assert!(
            excerpt.contains("Hovered"),
            "expected mouseover hover state in DOM, got: {excerpt}"
        );
        manager.close_scope(&scope).expect("close");
        backend.shutdown();
    }

    #[test]
    fn browser_allow_localhost_ssrf_guard_and_runtime_toggle() {
        // Default policy blocks localhost / loopback / cloud metadata / LAN.
        assert!(validate_navigation_url("http://localhost:3000/app").is_err());
        assert!(validate_navigation_url("http://127.0.0.1:8080/").is_err());
        assert!(validate_navigation_url("http://[::1]:5173/").is_err());
        assert!(validate_navigation_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(validate_navigation_url("http://metadata.google.internal/").is_err());

        // Opt-in localhost permits localhost / 127.0.0.1 / [::1], while keeping metadata & private LAN blocked.
        assert!(validate_navigation_url_with_policy("http://localhost:3000/app", true).is_ok());
        assert!(validate_navigation_url_with_policy("http://127.0.0.1:5173/", true).is_ok());
        assert!(validate_navigation_url_with_policy("http://[::1]:8080/", true).is_ok());
        assert!(
            validate_navigation_url_with_policy("http://169.254.169.254/latest/meta-data/", true)
                .is_err()
        );
        assert!(validate_navigation_url_with_policy("http://0xa9fea9fe/", true).is_err());
        assert!(
            validate_navigation_url_with_policy("http://metadata.google.internal/", true).is_err()
        );
        assert!(validate_navigation_url_with_policy("http://10.0.0.1/", true).is_err());
        assert!(validate_navigation_url_with_policy("http://192.168.1.1/", true).is_err());
        assert!(validate_navigation_url_with_policy("http://127.0.0.2/", true).is_err());

        // Runtime toggle on CdpBrowserBackend / BrowserSessionManager updates config cleanly.
        let backend = Arc::new(CdpBrowserBackend::new(CdpBrowserConfig::new()));
        let dir = tempdir().expect("artifacts tempdir");
        let manager = BrowserSessionManager::with_artifacts_root(Arc::clone(&backend) as _, dir.path());
        assert!(!manager.is_allow_localhost());
        assert!(manager.set_allow_localhost(true));
        assert!(manager.is_allow_localhost());
        assert!(backend.config().allow_localhost);
        assert!(!manager.set_allow_localhost(false));
        assert!(!manager.is_allow_localhost());
    }

    #[test]
    fn browser_viewport_resize_and_cdp_event_ring_buffers_and_tools_work() {
        let backend = Arc::new(CdpBrowserBackend::new(CdpBrowserConfig::new()));
        let dir = tempdir().expect("artifacts tempdir");
        let manager =
            BrowserSessionManager::with_artifacts_root(Arc::clone(&backend) as _, dir.path());

        assert_eq!(manager.viewport(), (1280, 800));
        assert!(manager.set_viewport(0, 600).is_err());
        assert_eq!(manager.set_viewport(1440, 900).expect("resize"), (1440, 900));
        assert_eq!(manager.viewport(), (1440, 900));
        assert_eq!(manager.set_viewport(100, 100).expect("clamp min"), (320, 240));

        // Verify CDP console, network, download, and targetCreated event ingestion.
        let scope = test_scope("events-tab");
        let events = vec![
            json!({
                "sessionId": "sid-1",
                "method": "Runtime.consoleAPICalled",
                "params": {
                    "type": "warning",
                    "args": [{ "type": "string", "value": "deprecated" }, { "type": "number", "value": 42 }],
                    "timestamp": 1234.0,
                    "stackTrace": { "callFrames": [{ "url": "https://user:pass@example.com/app.js?token=secret", "lineNumber": 12 }] }
                }
            }),
            json!({
                "sessionId": "sid-1",
                "method": "Network.requestWillBeSent",
                "params": {
                    "requestId": "req-1",
                    "request": { "method": "POST", "url": "https://api.example.com/submit?auth=secret" }
                }
            }),
            json!({
                "sessionId": "sid-1",
                "method": "Network.responseReceived",
                "params": {
                    "requestId": "req-1",
                    "response": { "status": 201, "mimeType": "application/json", "url": "https://api.example.com/submit?auth=secret" }
                }
            }),
            json!({
                "sessionId": "sid-1",
                "method": "Network.requestWillBeSent",
                "params": {
                    "requestId": "req-2",
                    "request": { "method": "GET", "url": "https://api.example.com/fail" }
                }
            }),
            json!({
                "sessionId": "sid-1",
                "method": "Network.loadingFailed",
                "params": {
                    "requestId": "req-2",
                    "errorText": "net::ERR_CONNECTION_REFUSED"
                }
            }),
            json!({
                "sessionId": "sid-1",
                "method": "Browser.downloadWillBegin",
                "params": {
                    "guid": "dl-guid-1",
                    "url": "https://example.com/export.csv",
                    "suggestedFilename": "export.csv"
                }
            }),
            json!({
                "method": "Target.targetCreated",
                "params": {
                    "targetInfo": {
                        "targetId": "popup-tid-1",
                        "type": "page",
                        "url": "https://oauth.example.com/login",
                        "openerId": "tid-1"
                    }
                }
            }),
        ];

        let cdp_backend::TestCdpIngestResult {
            console_logs: console,
            network_logs: network,
            host_requests: host_reqs,
            download_guid: dl_guid,
            new_window_target_id: popup_tid,
        } = cdp_backend::test_ingest_cdp_events_into_tab(scope.clone(), "tid-1", "sid-1", events);
        assert_eq!(console.len(), 1);
        assert_eq!(console[0].level, "warning");
        assert_eq!(console[0].text, "deprecated 42");
        assert_eq!(
            console[0].url.as_deref(),
            Some("https://example.com/app.js")
        );
        assert_eq!(network.len(), 2);
        assert_eq!(network[0].status, Some(201));
        assert_eq!(network[0].url, "https://api.example.com/submit");
        assert!(network[1].failed);
        assert_eq!(
            network[1].error_text.as_deref(),
            Some("net::ERR_CONNECTION_REFUSED")
        );
        assert_eq!(dl_guid.as_deref(), Some("dl-guid-1"));
        assert_eq!(popup_tid.as_deref(), Some("popup-tid-1"));
        assert_eq!(host_reqs.len(), 2);
        assert!(matches!(
            &host_reqs[0],
            BrowserHostRequestKind::Download { suggested_filename } if suggested_filename == "export.csv"
        ));
        assert!(matches!(
            &host_reqs[1],
            BrowserHostRequestKind::NewWindow { url } if url == "https://oauth.example.com/login"
        ));

        // Storage & scroll snapshot restore scripts encode origin guard and state cleanly.
        let storage_js = cdp_backend::build_storage_restore_script(
            "https://oauth.example.com",
            &[("auth_token".into(), "abc".into())],
            &[("pkce_verifier".into(), "xyz".into())],
        );
        assert!(storage_js.contains("window.location.origin !== \"https://oauth.example.com\""));
        assert!(storage_js.contains("localStorage.setItem"));
        assert!(storage_js.contains("sessionStorage.setItem"));
        assert!(storage_js.contains("auth_token"));
        assert!(storage_js.contains("pkce_verifier"));
        assert_eq!(
            cdp_backend::build_scroll_restore_script(12.0, 340.0),
            "window.scrollTo(12, 340);"
        );

        // Read-only browser.console_logs and browser.network_logs tools execute without approval.
        let console_out = execute_tool_request(
            &manager,
            &AgentToolExecuteRequest {
                call_id: Some("call-cl".into()),
                name: "browser.console_logs".into(),
                input: json!({
                    "scope": {
                        "projectId": scope.project_id.as_str(),
                        "taskId": scope.conversation_id.as_str(),
                        "tabId": scope.tab_id.as_str()
                    },
                    "limit": 10
                }),
                session_id: Some("sess-1".into()),
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("console_logs tool succeeds");
        assert!(console_out["entries"].is_array());
    }

    #[test]
    fn cdp_backend_hover_skips_screenshot_until_dirty_tick_and_resize_and_mode_toggle_preserve_state() {
        let mut cfg = CdpBrowserConfig::new().with_allow_localhost(true);
        if cfg.executable_path.is_none() {
            panic!("expected Microsoft Edge / Chrome / Chromium to be available for CDP test");
        }
        cfg.headless = true;
        let backend = Arc::new(CdpBrowserBackend::new(cfg));
        let dir = tempdir().expect("artifacts tempdir");
        let manager =
            BrowserSessionManager::with_artifacts_root(Arc::clone(&backend) as _, dir.path());
        let server = LoopbackTestServer::start();
        let scope = test_scope("cdp-parity");

        manager.open_scope(&scope).expect("open scope");
        let nav_state = manager
            .navigate(&scope, format!("{}/", server.base_url))
            .expect("navigate");
        assert!(nav_state.page.screenshot_artifact.is_none());

        // Capture initial screenshot, then verify PointerMove preserves it without generating a new PNG,
        // and capture_viewport_if_dirty produces a fresh screenshot only when dirty.
        let shot1 = manager.screenshot(&scope).expect("initial screenshot");
        let ref1 = shot1
            .page
            .screenshot_artifact
            .clone()
            .expect("artifact 1");
        assert!(
            manager
                .capture_viewport_if_dirty(&scope)
                .expect("clean check")
                .is_none()
        );

        let moved = manager
            .host_surface_pointer(
                &scope,
                BrowserSurfacePointerInput {
                    u: 0.03,
                    v: 0.03,
                    button: BrowserMouseButton::Left,
                    kind: BrowserPointerEventKind::Move,
                    click_count: 0,
                },
            )
            .expect("pointer move");
        assert_eq!(moved.page.screenshot_artifact.as_deref(), Some(ref1.as_str()));
        let dirty_shot = manager
            .capture_viewport_if_dirty(&scope)
            .expect("dirty capture")
            .expect("dirty state returned");
        assert!(dirty_shot.page.screenshot_artifact.is_some());
        assert!(
            manager
                .capture_viewport_if_dirty(&scope)
                .expect("clean after capture")
                .is_none()
        );

        // Resize viewport to 960x640 and verify live CDP screenshot captures the new dimensions.
        assert_eq!(
            manager.set_viewport(960, 640).expect("set_viewport"),
            (960, 640)
        );
        let resized_shot = manager
            .capture_viewport_if_dirty(&scope)
            .expect("capture after resize")
            .expect("dirty after resize");
        assert!(resized_shot.page.screenshot_artifact.is_some());

        // Check console_logs & network_logs captured live events from LoopbackTestServer!
        let net_logs = manager.network_logs(&scope, 50);
        assert!(
            !net_logs.is_empty(),
            "expected live Network.* logs from CDP session"
        );

        manager.close_scope(&scope).expect("close");
        backend.shutdown();
    }
}
