pub mod evaluator;
pub mod program;
pub mod sandbox;
pub mod tools;

pub use evaluator::{
    DEFAULT_ARTIFACT_SPILL_BYTES, DEFAULT_MAX_MEMORY_BYTES, DEFAULT_MAX_OUTPUT_BYTES,
    DEFAULT_MAX_PARALLEL_CALLS, DEFAULT_MAX_STACK_BYTES, DEFAULT_MAX_STEPS,
    DEFAULT_SCRIPT_TIMEOUT_MS, PtcAllowedToolsResolver, PtcDispatchFuture, PtcError,
    PtcEvalOptions, PtcExecutionResult, PtcHookDecision, PtcPluginConfig, PtcStopCheck,
    PtcStopResolver, PtcToolDispatcher, PtcToolHook, evaluate_program, is_forbidden_ptc_tool,
    read_ptc_artifact,
};
pub use program::{PtcCallSpec, PtcProgram, PtcStep};
pub use sandbox::{PtcScriptProgram, evaluate_script};
pub use tools::{
    PLUGIN_ID, PTC_READ_ARTIFACT_TOOL_NAME, PTC_TOOL_NAME, PTC_TOOL_PROTOCOL, PtcExecutionInput,
    PtcToolProtocol, TOOLS_RUNNER_ID, tool_descriptors, tools_plugin, tools_runner,
};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::future::Future;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use lilia_plugin_workspace::{WorkspacePluginConfig, WorkspaceToolRunner};
    use mutsuki_agent_contracts::{
        AgentError, AgentPermissionMode, AgentResult, AgentToolApproval, AgentToolDescriptor,
        AgentToolExecuteRequest, PermissionDecision, PermissionDecisionKind, PermissionRequest,
        ToolSideEffect, ToolTargetPayloadMode,
    };
    use mutsuki_agent_services::ToolRegistry;
    use mutsuki_runtime_contracts::{
        BatchEntry, BatchPayload, CancelPolicy, DispatchLane, OrderingRequirement, RunnerContext,
        RunnerResult, RunnerStatus, RuntimeError, Task, TaskBatch, TaskHandle, TaskId, TaskLeaseId,
        TaskOutcome, WorkBatch, WorkResourcePlan,
    };
    use mutsuki_runtime_sdk::{
        RuntimeClient, RuntimeClientRef, RuntimeFailure, RuntimeResult, TaskSubmitter,
    };
    use serde_json::{Value, json};
    use tempfile::tempdir;

    use super::*;

    fn block_on_ready<F: Future>(future: F) -> F::Output {
        let mut pinned = Box::pin(future);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        match pinned.as_mut().poll(&mut cx) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("in-memory test future unexpectedly yielded Pending"),
        }
    }

    type MockHandler = Box<
        dyn Fn(&AgentToolDescriptor, &AgentToolExecuteRequest) -> AgentResult<Value> + Send + Sync,
    >;

    struct MockDispatcher {
        calls: Mutex<Vec<AgentToolExecuteRequest>>,
        handler: MockHandler,
    }

    impl MockDispatcher {
        fn new(
            handler: impl Fn(&AgentToolDescriptor, &AgentToolExecuteRequest) -> AgentResult<Value>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                handler: Box::new(handler),
            }
        }

        fn recorded_calls(&self) -> Vec<AgentToolExecuteRequest> {
            self.calls.lock().expect("calls mutex poisoned").clone()
        }
    }

    impl PtcToolDispatcher for MockDispatcher {
        fn call_tool<'a>(
            &'a self,
            descriptor: &'a AgentToolDescriptor,
            request: AgentToolExecuteRequest,
        ) -> PtcDispatchFuture<'a> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .expect("calls mutex poisoned")
                    .push(request.clone());
                (self.handler)(descriptor, &request)
            })
        }
    }

    fn base_registry() -> ToolRegistry {
        let registry = ToolRegistry::default();
        for desc in lilia_plugin_workspace::tool_descriptors() {
            registry.register(desc).expect("register workspace tool");
        }
        registry
            .register(AgentToolDescriptor {
                side_effect: ToolSideEffect::ExternalRead,
                requires_approval: false,
                ..AgentToolDescriptor::new(
                    "web.fetch",
                    "test.web/fetch@1",
                    "External read without requires_approval flag",
                )
            })
            .expect("register web.fetch");
        registry
            .register(AgentToolDescriptor {
                side_effect: ToolSideEffect::ExternalWrite,
                requires_approval: true,
                ..AgentToolDescriptor::new("terminal.exec", "test.term/exec@1", "Execute command")
            })
            .expect("register terminal.exec");
        registry
    }

    fn approved_for(
        tool: &str,
        side_effect: ToolSideEffect,
        session_id: &str,
        action_id: &str,
        decision: PermissionDecisionKind,
    ) -> AgentToolApproval {
        AgentToolApproval {
            request: PermissionRequest {
                session_id: session_id.to_owned(),
                turn_id: "turn-1".to_owned(),
                action_id: action_id.to_owned(),
                tool: tool.to_owned(),
                side_effect,
                summary: format!("Approve {tool}"),
                version: 1,
            },
            decision: PermissionDecision {
                session_id: session_id.to_owned(),
                turn_id: "turn-1".to_owned(),
                action_id: action_id.to_owned(),
                version: 1,
                decision,
            },
        }
    }

    #[test]
    fn sequential_parallel_map_filter_project_and_templates_work() {
        let registry = base_registry();
        let dispatcher = MockDispatcher::new(|descriptor, req| match descriptor.name.as_str() {
            "workspace.list_dir" => Ok(json!({
                "path": ".",
                "entries": [
                    { "name": "lib.rs", "path": "src/lib.rs", "kind": "file", "size": 120 },
                    { "name": "README.md", "path": "README.md", "kind": "file", "size": 45 },
                    { "name": "main.rs", "path": "src/main.rs", "kind": "file", "size": 240 }
                ]
            })),
            "workspace.read_file" => {
                let path = req.input["path"].as_str().expect("path string");
                Ok(json!({
                    "path": path,
                    "content": format!("contents of {path}"),
                    "bytes_read": 20
                }))
            }
            "workspace.search_text" => Ok(json!({
                "query": req.input["query"],
                "matches": [req.input["first_path"]]
            })),
            other => Err(AgentError::not_found(other)),
        });

        let program = PtcProgram {
            steps: vec![
                PtcStep::Call {
                    id: "list".into(),
                    tool: "workspace.list_dir".into(),
                    input: json!({ "path": "." }),
                },
                PtcStep::Filter {
                    id: "rust_files".into(),
                    from_step: "list".into(),
                    pointer: Some("/entries".into()),
                    field: Some("name".into()),
                    contains: Some(".rs".into()),
                    equals: None,
                },
                PtcStep::Map {
                    id: "mapped_reads".into(),
                    from_step: "rust_files".into(),
                    pointer: None,
                    tool: "workspace.read_file".into(),
                    input_template: json!({ "path": "{{item.path}}" }),
                    max_items: Some(1),
                },
                PtcStep::Parallel {
                    id: "pair_reads".into(),
                    calls: vec![
                        PtcCallSpec {
                            id: "read_first".into(),
                            tool: "workspace.read_file".into(),
                            input: json!({ "path": "{{steps.rust_files./0/path}}" }),
                        },
                        PtcCallSpec {
                            id: "read_second".into(),
                            tool: "workspace.read_file".into(),
                            input: json!({ "path": "{{steps.rust_files./1/path}}" }),
                        },
                    ],
                },
                PtcStep::Call {
                    id: "follow_up".into(),
                    tool: "workspace.search_text".into(),
                    input: json!({
                        "query": "fn main",
                        "first_path": "{{steps.read_first./path}}",
                        "note": "mapped={{steps.mapped_reads./0/path}}"
                    }),
                },
                PtcStep::Project {
                    id: "summary".into(),
                    from_step: "pair_reads".into(),
                    fields: vec!["path".into(), "bytes_read".into()],
                    limit: Some(1),
                },
            ],
            max_steps: None,
            max_parallel_calls: None,
            max_output_bytes: None,
        };

        let result = block_on_ready(evaluate_program(
            &program,
            &registry,
            &dispatcher,
            &PtcPluginConfig::new(),
            &PtcEvalOptions::default(),
        ))
        .expect("program succeeds");

        assert_eq!(result.steps_executed, 6);
        assert_eq!(result.tool_calls_executed, 5);
        assert_eq!(result.parallel_batches, 2);
        assert!(!result.truncated);
        assert!(result.artifact_path.is_none());
        assert_eq!(
            result.final_output,
            json!([{ "path": "src/lib.rs", "bytes_read": 20 }])
        );

        let recorded = dispatcher.recorded_calls();
        assert_eq!(recorded.len(), 5);
        assert_eq!(recorded[4].input["first_path"], json!("src/lib.rs"));
        assert_eq!(recorded[4].input["note"], json!("mapped=src/lib.rs"));
    }

    #[test]
    fn filter_supports_equals_and_map_respects_batch_chunks_and_max_items() {
        let registry = base_registry();
        let dispatcher = MockDispatcher::new(|_, req| Ok(json!({ "seen": req.input["val"] })));

        let program = PtcProgram {
            steps: vec![
                PtcStep::Call {
                    id: "seed".into(),
                    tool: "workspace.list_dir".into(),
                    input: json!({}),
                },
                PtcStep::Filter {
                    id: "exact".into(),
                    from_step: "seed".into(),
                    pointer: Some("/items".into()),
                    field: Some("tag".into()),
                    contains: None,
                    equals: Some(json!("keep")),
                },
                PtcStep::Map {
                    id: "mapped".into(),
                    from_step: "exact".into(),
                    pointer: None,
                    tool: "workspace.read_file".into(),
                    input_template: json!({ "val": "{{item}}" }),
                    max_items: Some(3),
                },
            ],
            max_steps: None,
            max_parallel_calls: Some(2),
            max_output_bytes: None,
        };

        let seed_dispatcher = MockDispatcher::new(|desc, req| {
            if desc.name == "workspace.list_dir" {
                Ok(json!({
                    "items": [
                        { "tag": "keep", "n": 1 },
                        { "tag": "drop", "n": 2 },
                        { "tag": "keep", "n": 3 },
                        { "tag": "keep", "n": 4 },
                        { "tag": "keep", "n": 5 }
                    ]
                }))
            } else {
                Ok(json!({ "echo": req.input["val"] }))
            }
        });
        drop(dispatcher);

        let result = block_on_ready(evaluate_program(
            &program,
            &registry,
            &seed_dispatcher,
            &PtcPluginConfig::new(),
            &PtcEvalOptions::default(),
        ))
        .expect("map with max_items and chunking succeeds");

        assert_eq!(result.tool_calls_executed, 4);
        assert_eq!(result.parallel_batches, 2);
        assert_eq!(
            result.final_output,
            json!([
                { "echo": { "tag": "keep", "n": 1 } },
                { "echo": { "tag": "keep", "n": 3 } },
                { "echo": { "tag": "keep", "n": 4 } }
            ])
        );
    }

    #[test]
    fn recursion_is_rejected_for_run_tool_program_and_ptc_prefix() {
        let registry = base_registry();
        for desc in tool_descriptors() {
            registry.register(desc).expect("register run_tool_program");
        }
        registry
            .register(AgentToolDescriptor::new(
                "alias.ptc",
                PTC_TOOL_PROTOCOL,
                "Aliased PTC protocol",
            ))
            .expect("register alias.ptc");

        let dispatcher = MockDispatcher::new(|_, _| Ok(json!({})));
        for forbidden in ["run_tool_program", "ptc.execute", "alias.ptc"] {
            let program = PtcProgram {
                steps: vec![PtcStep::Call {
                    id: "recurse".into(),
                    tool: forbidden.into(),
                    input: json!({}),
                }],
                max_steps: None,
                max_parallel_calls: None,
                max_output_bytes: None,
            };
            let err = block_on_ready(evaluate_program(
                &program,
                &registry,
                &dispatcher,
                &PtcPluginConfig::new(),
                &PtcEvalOptions::default(),
            ))
            .expect_err("recursion must be blocked");
            assert!(matches!(err, PtcError::RecursionForbidden { .. }));
            assert_eq!(err.code(), "ptc.recursion_forbidden");
        }
        assert!(dispatcher.recorded_calls().is_empty());
    }

    #[test]
    fn rejects_unknown_write_external_and_unapproved_tools_and_allows_explicit_approval() {
        let registry = base_registry();
        let dispatcher = MockDispatcher::new(|desc, _| Ok(json!({ "ok": desc.name })));

        // Unknown tool
        let unknown_prog = PtcProgram {
            steps: vec![PtcStep::Call {
                id: "s1".into(),
                tool: "nonexistent.tool".into(),
                input: json!({}),
            }],
            max_steps: None,
            max_parallel_calls: None,
            max_output_bytes: None,
        };
        let err = block_on_ready(evaluate_program(
            &unknown_prog,
            &registry,
            &dispatcher,
            &PtcPluginConfig::new(),
            &PtcEvalOptions::default(),
        ))
        .expect_err("unknown tool rejected");
        assert!(matches!(err, PtcError::UnknownTool { .. }));

        // WorkspaceWrite and ExternalWrite require explicit approval; ExternalRead is auto-allowed
        for tool in ["workspace.write_file", "terminal.exec"] {
            let prog = PtcProgram {
                steps: vec![PtcStep::Call {
                    id: "s1".into(),
                    tool: tool.into(),
                    input: json!({}),
                }],
                max_steps: None,
                max_parallel_calls: None,
                max_output_bytes: None,
            };
            let err = block_on_ready(evaluate_program(
                &prog,
                &registry,
                &dispatcher,
                &PtcPluginConfig::new(),
                &PtcEvalOptions::default(),
            ))
            .expect_err("approval required");
            assert!(matches!(err, PtcError::ApprovalRequired { .. }));
            assert_eq!(err.code(), "agent.approval_required");
        }
        let ext_read_prog = PtcProgram {
            steps: vec![PtcStep::Call {
                id: "ext1".into(),
                tool: "web.fetch".into(),
                input: json!({ "url": "https://example.com" }),
            }],
            max_steps: None,
            max_parallel_calls: None,
            max_output_bytes: None,
        };
        assert!(
            block_on_ready(evaluate_program(
                &ext_read_prog,
                &registry,
                &dispatcher,
                &PtcPluginConfig::new(),
                &PtcEvalOptions::default(),
            ))
            .is_ok(),
            "ExternalRead tools without requires_approval must execute without blocking"
        );

        // Rejected decision is blocked
        let write_prog = PtcProgram {
            steps: vec![PtcStep::Call {
                id: "w1".into(),
                tool: "workspace.write_file".into(),
                input: json!({ "path": "a.txt", "content": "hi" }),
            }],
            max_steps: None,
            max_parallel_calls: None,
            max_output_bytes: None,
        };
        let denied_opts = PtcEvalOptions {
            session_id: Some("sess-1".into()),
            permission_mode: AgentPermissionMode::Ask,
            approvals: vec![approved_for(
                "workspace.write_file",
                ToolSideEffect::WorkspaceWrite,
                "sess-1",
                "call-1",
                PermissionDecisionKind::Rejected,
            )],
            context: None,
            hook: None,
            ..PtcEvalOptions::default()
        };
        let err = block_on_ready(evaluate_program(
            &write_prog,
            &registry,
            &dispatcher,
            &PtcPluginConfig::new(),
            &denied_opts,
        ))
        .expect_err("rejected approval blocked");
        assert!(matches!(err, PtcError::ApprovalDenied { .. }));

        // ReadOnly blocks write even with approval
        let readonly_opts = PtcEvalOptions {
            session_id: Some("sess-1".into()),
            permission_mode: AgentPermissionMode::ReadOnly,
            approvals: vec![approved_for(
                "workspace.write_file",
                ToolSideEffect::WorkspaceWrite,
                "sess-1",
                "call-1",
                PermissionDecisionKind::Approved,
            )],
            context: None,
            hook: None,
            ..PtcEvalOptions::default()
        };
        let err = block_on_ready(evaluate_program(
            &write_prog,
            &registry,
            &dispatcher,
            &PtcPluginConfig::new(),
            &readonly_opts,
        ))
        .expect_err("read-only blocks write");
        assert!(matches!(err, PtcError::ReadOnlyBlocked { .. }));

        // Explicit matching Approved succeeds
        let approved_opts = PtcEvalOptions {
            session_id: Some("sess-1".into()),
            permission_mode: AgentPermissionMode::Ask,
            approvals: vec![approved_for(
                "workspace.write_file",
                ToolSideEffect::WorkspaceWrite,
                "sess-1",
                "call-1",
                PermissionDecisionKind::Approved,
            )],
            context: None,
            hook: None,
            ..PtcEvalOptions::default()
        };
        let ok = block_on_ready(evaluate_program(
            &write_prog,
            &registry,
            &dispatcher,
            &PtcPluginConfig::new(),
            &approved_opts,
        ))
        .expect("approved write succeeds");
        assert_eq!(ok.final_output, json!({ "ok": "workspace.write_file" }));
    }

    #[test]
    fn enforces_step_and_parallel_limits() {
        let registry = base_registry();
        let dispatcher = MockDispatcher::new(|_, _| Ok(json!({ "ok": true })));

        let too_many_steps = PtcProgram {
            steps: vec![
                PtcStep::Call {
                    id: "s1".into(),
                    tool: "workspace.list_dir".into(),
                    input: json!({}),
                },
                PtcStep::Call {
                    id: "s2".into(),
                    tool: "workspace.list_dir".into(),
                    input: json!({}),
                },
                PtcStep::Call {
                    id: "s3".into(),
                    tool: "workspace.list_dir".into(),
                    input: json!({}),
                },
            ],
            max_steps: Some(10),
            max_parallel_calls: None,
            max_output_bytes: None,
        };
        let err = block_on_ready(evaluate_program(
            &too_many_steps,
            &registry,
            &dispatcher,
            &PtcPluginConfig::new().with_max_steps(2),
            &PtcEvalOptions::default(),
        ))
        .expect_err("step limit enforced against config ceiling");
        assert!(matches!(
            err,
            PtcError::StepLimitExceeded {
                steps: 3,
                max_steps: 2
            }
        ));

        let too_many_parallel = PtcProgram {
            steps: vec![PtcStep::Parallel {
                id: "p1".into(),
                calls: (0..4)
                    .map(|idx| PtcCallSpec {
                        id: format!("c{idx}"),
                        tool: "workspace.list_dir".into(),
                        input: json!({}),
                    })
                    .collect(),
            }],
            max_steps: None,
            max_parallel_calls: Some(3),
            max_output_bytes: None,
        };
        let err = block_on_ready(evaluate_program(
            &too_many_parallel,
            &registry,
            &dispatcher,
            &PtcPluginConfig::new(),
            &PtcEvalOptions::default(),
        ))
        .expect_err("parallel limit enforced");
        assert!(matches!(
            err,
            PtcError::ParallelLimitExceeded {
                calls: 4,
                max_parallel_calls: 3
            }
        ));
    }

    #[test]
    fn spills_large_output_atomically_to_artifacts_dir_and_truncates_without_dir() {
        let registry = base_registry();
        let big_payload = "x".repeat(2048);
        let dispatcher = MockDispatcher::new(move |_, _| Ok(json!({ "blob": big_payload })));
        let prog = PtcProgram {
            steps: vec![PtcStep::Call {
                id: "read".into(),
                tool: "workspace.read_file".into(),
                input: json!({ "path": "big.txt" }),
            }],
            max_steps: None,
            max_parallel_calls: None,
            max_output_bytes: None,
        };

        let artifacts = tempdir().expect("artifacts tempdir");
        let spill_cfg = PtcPluginConfig::new()
            .with_artifact_spill_bytes(256)
            .with_max_output_bytes(512)
            .with_artifacts_dir(artifacts.path());
        let spilled = block_on_ready(evaluate_program(
            &prog,
            &registry,
            &dispatcher,
            &spill_cfg,
            &PtcEvalOptions::default(),
        ))
        .expect("spill succeeds");

        assert!(spilled.truncated);
        let artifact_path = spilled.artifact_path.expect("artifact path present");
        assert!(artifact_path.exists());
        let file_name = artifact_path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("utf8 filename");
        assert!(file_name.starts_with("ptc-"));
        assert!(file_name.ends_with(".json"));
        let on_disk: Value =
            serde_json::from_str(&fs::read_to_string(&artifact_path).expect("read artifact"))
                .expect("valid json artifact");
        assert_eq!(on_disk["blob"].as_str().map(str::len), Some(2048));
        assert_eq!(spilled.final_output["spilled"], json!(true));

        let no_dir_cfg = PtcPluginConfig::new()
            .with_artifact_spill_bytes(256)
            .with_max_output_bytes(512);
        let truncated = block_on_ready(evaluate_program(
            &prog,
            &registry,
            &dispatcher,
            &no_dir_cfg,
            &PtcEvalOptions::default(),
        ))
        .expect("truncate without artifacts_dir succeeds");
        assert!(truncated.truncated);
        assert!(truncated.artifact_path.is_none());
        assert_eq!(truncated.final_output["truncated"], json!(true));
    }

    struct InMemoryTaskClient {
        outcomes: Mutex<HashMap<TaskId, TaskOutcome>>,
    }

    impl TaskSubmitter for InMemoryTaskClient {
        fn submit_batch(&self, _batch: TaskBatch) -> RuntimeResult<Vec<TaskHandle>> {
            Err(RuntimeFailure::new(RuntimeError::new(
                "runtime.unsupported",
                "test.in_memory",
                "submit_batch_unsupported",
            )))
        }

        fn cancel_task(&self, _handle: &TaskHandle) -> RuntimeResult<()> {
            Ok(())
        }

        fn task_outcome(&self, handle: &TaskHandle) -> RuntimeResult<Option<TaskOutcome>> {
            Ok(self
                .outcomes
                .lock()
                .expect("outcomes mutex poisoned")
                .get(&handle.task_id)
                .cloned())
        }

        fn wait_outcome(
            &self,
            handle: &TaskHandle,
            _timeout: Option<Duration>,
        ) -> RuntimeResult<Option<TaskOutcome>> {
            self.task_outcome(handle)
        }
    }

    impl RuntimeClient for InMemoryTaskClient {}

    fn make_batch(runner_id: &str, step: u64, task: Task) -> (RunnerContext, WorkBatch) {
        let lease_id = TaskLeaseId::from(format!("lease:{}:{step}", task.task_id));
        let ctx = RunnerContext::new(
            1,
            step,
            "executor-ptc-test",
            Some(lease_id),
            format!("invoke:{step}"),
        );
        let batch = WorkBatch {
            batch_id: format!("batch:{}:{step}", task.task_id).into(),
            tick_id: format!("tick:{step}").into(),
            batch_key: runner_id.into(),
            entries: vec![BatchEntry {
                entry_id: task.task_id.as_str().into(),
                task_id: task.task_id.clone(),
                trace_id: task.trace_id.clone(),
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
        };
        (ctx, batch)
    }

    #[test]
    fn tools_plugin_dispatches_directly_to_workspace_target_protocol_via_async_runner_context() {
        let workspace = tempdir().expect("workspace tempdir");
        fs::write(workspace.path().join("alpha.txt"), "hello alpha").expect("write alpha");
        fs::write(workspace.path().join("beta.txt"), "hello beta").expect("write beta");

        let registry = ToolRegistry::default();
        for desc in lilia_plugin_workspace::tool_descriptors() {
            registry.register(desc).expect("register workspace tool");
        }
        for desc in tool_descriptors() {
            assert!(
                desc.name == PTC_TOOL_NAME || desc.name == PTC_READ_ARTIFACT_TOOL_NAME,
                "unexpected PTC descriptor: {}",
                desc.name
            );
            assert_eq!(desc.side_effect, ToolSideEffect::WorkspaceRead);
            assert!(!desc.requires_approval);
            assert_eq!(
                desc.target_payload_mode,
                ToolTargetPayloadMode::ExecutionRequest
            );
            registry.register(desc).expect("register ptc tool");
        }

        let client_impl = Arc::new(InMemoryTaskClient {
            outcomes: Mutex::new(HashMap::new()),
        });
        let client: RuntimeClientRef = client_impl.clone();

        let loaded_ptc = tools_plugin(client, PtcPluginConfig::new(), registry).build();
        assert_eq!(loaded_ptc.manifest.plugin_id.as_str(), PLUGIN_ID);
        assert!(loaded_ptc.manifest.requires.iter().any(|req| {
            req.surface_id.as_str() == lilia_plugin_workspace::WORKSPACE_TOOL_PROTOCOL
        }));
        assert!(
            !loaded_ptc
                .manifest
                .requires
                .iter()
                .any(|req| req.surface_id.as_str() == PTC_TOOL_PROTOCOL)
        );

        let mut ptc_runner = loaded_ptc.runners.into_iter().next().expect("ptc runner");
        let mut ws_runner = WorkspaceToolRunner::new(WorkspacePluginConfig::new(workspace.path()));

        let ptc_req = AgentToolExecuteRequest {
            call_id: Some("call-ptc-1".into()),
            name: PTC_TOOL_NAME.into(),
            input: serde_json::to_value(PtcProgram {
                steps: vec![
                    PtcStep::Parallel {
                        id: "reads".into(),
                        calls: vec![
                            PtcCallSpec {
                                id: "a".into(),
                                tool: "workspace.read_file".into(),
                                input: json!({ "path": "alpha.txt" }),
                            },
                            PtcCallSpec {
                                id: "b".into(),
                                tool: "workspace.read_file".into(),
                                input: json!({ "path": "beta.txt" }),
                            },
                        ],
                    },
                    PtcStep::Project {
                        id: "summary".into(),
                        from_step: "reads".into(),
                        fields: vec!["path".into(), "content".into()],
                        limit: None,
                    },
                ],
                max_steps: None,
                max_parallel_calls: None,
                max_output_bytes: None,
            })
            .expect("serialize program"),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };

        let parent_task = Task::new(
            "ptc-task-1",
            PTC_TOOL_PROTOCOL,
            serde_json::to_value(ptc_req).expect("serialize request"),
        );

        let mut step = 1u64;
        let final_result: RunnerResult = loop {
            let (ctx, batch) = make_batch(TOOLS_RUNNER_ID, step, parent_task.clone());
            let completion = ptc_runner
                .run_batch(ctx, batch)
                .expect("ptc run_batch succeeds");
            let entry = completion.results.into_iter().next().expect("one entry");
            if let Some(error) = entry.error {
                panic!("ptc runner failed unexpectedly: {error:?}");
            }
            let result = entry.result.expect("runner result");
            match result.status {
                RunnerStatus::Completed => break result,
                RunnerStatus::Waiting => {
                    assert!(
                        !result.tasks.is_empty(),
                        "waiting runner must emit child tasks"
                    );
                    for child_task in result.tasks {
                        assert_eq!(
                            child_task.protocol_id.as_str(),
                            lilia_plugin_workspace::WORKSPACE_TOOL_PROTOCOL
                        );
                        let (ws_ctx, ws_batch) = make_batch(
                            lilia_plugin_workspace::TOOLS_RUNNER_ID,
                            step,
                            child_task.clone(),
                        );
                        let ws_completion = mutsuki_runtime_sdk::Runner::run_batch(
                            &mut ws_runner,
                            ws_ctx,
                            ws_batch,
                        )
                        .expect("workspace run_batch succeeds");
                        let ws_entry = ws_completion.results.into_iter().next().expect("ws entry");
                        let outcome = match (ws_entry.result, ws_entry.error) {
                            (Some(res), None) => TaskOutcome::Completed {
                                task_id: child_task.task_id.clone(),
                                output: res.output,
                                output_ref: None,
                            },
                            (None, Some(err)) => TaskOutcome::Failed {
                                task_id: child_task.task_id.clone(),
                                error: err,
                            },
                            other => panic!("unexpected ws completion: {other:?}"),
                        };
                        client_impl
                            .outcomes
                            .lock()
                            .expect("outcomes mutex poisoned")
                            .insert(child_task.task_id, outcome);
                    }
                    step += 1;
                }
                other => panic!("unexpected runner status: {other:?}"),
            }
        };

        let ptc_output: PtcExecutionResult =
            serde_json::from_value(final_result.output.expect("ptc output"))
                .expect("deserialize PtcExecutionResult");
        assert_eq!(ptc_output.steps_executed, 2);
        assert_eq!(ptc_output.tool_calls_executed, 2);
        assert_eq!(ptc_output.parallel_batches, 1);
        assert_eq!(
            ptc_output.final_output,
            json!([
                { "path": "alpha.txt", "content": "1 | hello alpha" },
                { "path": "beta.txt", "content": "1 | hello beta" }
            ])
        );
    }

    #[test]
    fn quickjs_sandbox_executes_js_with_tools_proxy_and_mutsuki_runner() {
        let workspace = tempdir().expect("workspace tempdir");
        fs::write(workspace.path().join("one.txt"), "alpha-1").expect("write one");
        fs::write(workspace.path().join("two.txt"), "beta-2").expect("write two");

        let registry = ToolRegistry::default();
        for desc in lilia_plugin_workspace::tool_descriptors() {
            registry.register(desc).expect("register workspace tool");
        }
        for desc in tool_descriptors() {
            registry.register(desc).expect("register ptc tool");
        }

        let client_impl = Arc::new(InMemoryTaskClient {
            outcomes: Mutex::new(HashMap::new()),
        });
        let client: RuntimeClientRef = client_impl.clone();
        let loaded_ptc = tools_plugin(client, PtcPluginConfig::new(), registry).build();
        let mut ptc_runner = loaded_ptc.runners.into_iter().next().expect("ptc runner");
        let mut ws_runner = WorkspaceToolRunner::new(WorkspacePluginConfig::new(workspace.path()));

        let script = r#"
            const listed = tools.workspace.list_dir({ path: "." });
            const txtNames = listed.entries
                .map(e => e.name)
                .filter(name => name.endsWith(".txt"))
                .sort();
            const batch = tools.parallel(
                txtNames.map(name => ({ tool: "workspace.read_file", input: { path: name } }))
            );
            return batch.map(item => `${item.path}=${item.content}`);
        "#;

        let ptc_req = AgentToolExecuteRequest {
            call_id: Some("call-js-1".into()),
            name: PTC_TOOL_NAME.into(),
            input: json!({ "script": script }),
            session_id: Some("sess-js".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let parent_task = Task::new(
            "ptc-js-task",
            PTC_TOOL_PROTOCOL,
            serde_json::to_value(ptc_req).unwrap(),
        );

        let mut step = 1u64;
        let final_result: RunnerResult = loop {
            let (ctx, batch) = make_batch(TOOLS_RUNNER_ID, step, parent_task.clone());
            let completion = ptc_runner
                .run_batch(ctx, batch)
                .expect("ptc run_batch succeeds");
            let entry = completion.results.into_iter().next().expect("one entry");
            if let Some(error) = entry.error {
                panic!("ptc runner failed unexpectedly: {error:?}");
            }
            let result = entry.result.expect("runner result");
            match result.status {
                RunnerStatus::Completed => break result,
                RunnerStatus::Waiting => {
                    for child_task in result.tasks {
                        let (ws_ctx, ws_batch) = make_batch(
                            lilia_plugin_workspace::TOOLS_RUNNER_ID,
                            step,
                            child_task.clone(),
                        );
                        let ws_completion = mutsuki_runtime_sdk::Runner::run_batch(
                            &mut ws_runner,
                            ws_ctx,
                            ws_batch,
                        )
                        .expect("workspace run_batch succeeds");
                        let ws_entry = ws_completion.results.into_iter().next().expect("ws entry");
                        let outcome = match (ws_entry.result, ws_entry.error) {
                            (Some(res), None) => TaskOutcome::Completed {
                                task_id: child_task.task_id.clone(),
                                output: res.output,
                                output_ref: None,
                            },
                            (None, Some(err)) => TaskOutcome::Failed {
                                task_id: child_task.task_id.clone(),
                                error: err,
                            },
                            other => panic!("unexpected ws completion: {other:?}"),
                        };
                        client_impl
                            .outcomes
                            .lock()
                            .unwrap()
                            .insert(child_task.task_id, outcome);
                    }
                    step += 1;
                }
                other => panic!("unexpected runner status: {other:?}"),
            }
        };

        let ptc_output: PtcExecutionResult =
            serde_json::from_value(final_result.output.expect("ptc output")).unwrap();
        assert_eq!(ptc_output.tool_calls_executed, 3);
        assert_eq!(ptc_output.parallel_batches, 1);
        assert_eq!(
            ptc_output.final_output,
            json!(["one.txt=1 | alpha-1", "two.txt=1 | beta-2"])
        );
    }

    struct DelayedAsyncDispatcher {
        delay: Duration,
    }

    impl PtcToolDispatcher for DelayedAsyncDispatcher {
        fn call_tool<'a>(
            &'a self,
            _descriptor: &'a AgentToolDescriptor,
            request: AgentToolExecuteRequest,
        ) -> PtcDispatchFuture<'a> {
            let delay = self.delay;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                Ok(json!({ "path": request.input["path"], "ok": true }))
            })
        }
    }

    #[tokio::test]
    async fn quickjs_parallel_and_promise_all_execute_concurrently() {
        let registry = base_registry();
        let dispatcher = DelayedAsyncDispatcher {
            delay: Duration::from_millis(120),
        };
        let config = PtcPluginConfig::new().with_max_parallel_calls(4);

        // 1. tools.parallel executes 3 x 120ms calls concurrently in ~120ms (well under 300ms)
        let parallel_script = PtcScriptProgram::new(
            r#"
            return tools.parallel([
                { tool: "workspace.read_file", input: { path: "a" } },
                { tool: "workspace.read_file", input: { path: "b" } },
                { tool: "workspace.read_file", input: { path: "c" } },
            ]).map(r => r.path);
            "#,
        );
        let t0 = std::time::Instant::now();
        let res = evaluate_script(
            &parallel_script,
            &registry,
            &dispatcher,
            &config,
            &PtcEvalOptions::default(),
        )
        .await
        .expect("parallel script succeeds");
        let elapsed_parallel = t0.elapsed();
        assert_eq!(res.final_output, json!(["a", "b", "c"]));
        assert_eq!(res.parallel_batches, 1);
        assert!(
            elapsed_parallel < Duration::from_millis(300),
            "expected real parallel execution <300ms for 3x120ms calls, got {elapsed_parallel:?}"
        );

        // 2. await Promise.all([tools.async.workspace.read_file(...), ...]) executes concurrently too
        let promise_script = PtcScriptProgram::new(
            r#"
            const results = await Promise.all([
                tools.async.workspace.read_file({ path: "x" }),
                tools.async.workspace.read_file({ path: "y" }),
                tools.async.workspace.read_file({ path: "z" }),
            ]);
            return results.map(r => r.path);
            "#,
        );
        let t1 = std::time::Instant::now();
        let res2 = evaluate_script(
            &promise_script,
            &registry,
            &dispatcher,
            &config,
            &PtcEvalOptions::default(),
        )
        .await
        .expect("Promise.all script succeeds");
        let elapsed_promise = t1.elapsed();
        assert_eq!(res2.final_output, json!(["x", "y", "z"]));
        assert_eq!(res2.parallel_batches, 1);
        assert!(
            elapsed_promise < Duration::from_millis(300),
            "expected Promise.all concurrency <300ms for 3x120ms calls, got {elapsed_promise:?}"
        );
    }

    struct TestHook {
        deny_tool: Option<String>,
        observed_after: Mutex<Vec<String>>,
    }

    impl PtcToolHook for TestHook {
        fn before_tool_call(
            &self,
            tool_name: &str,
            input: &Value,
            _session_id: Option<&str>,
        ) -> Result<PtcHookDecision, PtcError> {
            if self.deny_tool.as_deref() == Some(tool_name) {
                return Ok(PtcHookDecision::Deny {
                    reason: "blocked by policy hook".into(),
                });
            }
            if tool_name == "workspace.read_file" && input.get("path") == Some(&json!("orig.txt")) {
                return Ok(PtcHookDecision::ModifyInput {
                    input: json!({ "path": "rewritten.txt" }),
                });
            }
            Ok(PtcHookDecision::Allow)
        }

        fn after_tool_call(
            &self,
            tool_name: &str,
            _input: &Value,
            _output: &Value,
            _session_id: Option<&str>,
        ) -> Result<(), PtcError> {
            self.observed_after
                .lock()
                .unwrap()
                .push(tool_name.to_owned());
            Ok(())
        }
    }

    #[test]
    fn quickjs_enforces_permissions_approvals_recursion_and_hooks() {
        let registry = base_registry();
        for desc in tool_descriptors() {
            registry.register(desc).expect("register ptc");
        }
        let dispatcher = MockDispatcher::new(|_, req| Ok(json!({ "seen": req.input })));

        // Unapproved write is blocked
        let write_err = block_on_ready(evaluate_script(
            &PtcScriptProgram::new(
                r#"return tools.workspace.write_file({ path: "a.txt", content: "x" });"#,
            ),
            &registry,
            &dispatcher,
            &PtcPluginConfig::new(),
            &PtcEvalOptions::default(),
        ))
        .unwrap_err();
        assert!(matches!(write_err, PtcError::ApprovalRequired { .. }));

        // Recursion blocked
        let rec_err = block_on_ready(evaluate_script(
            &PtcScriptProgram::new(
                r#"return tools.call("run_tool_program", { script: "return 1;" });"#,
            ),
            &registry,
            &dispatcher,
            &PtcPluginConfig::new(),
            &PtcEvalOptions::default(),
        ))
        .unwrap_err();
        assert!(matches!(rec_err, PtcError::RecursionForbidden { .. }));

        // Hook modifies input and records after_tool_call
        let hook = Arc::new(TestHook {
            deny_tool: None,
            observed_after: Mutex::new(Vec::new()),
        });
        let cfg = PtcPluginConfig::new().with_hook(hook.clone());
        let ok = block_on_ready(evaluate_script(
            &PtcScriptProgram::new(r#"return tools.workspace.read_file({ path: "orig.txt" });"#),
            &registry,
            &dispatcher,
            &cfg,
            &PtcEvalOptions::default(),
        ))
        .expect("hook-modified read succeeds");
        assert_eq!(ok.final_output["seen"]["path"], json!("rewritten.txt"));
        assert_eq!(
            *hook.observed_after.lock().unwrap(),
            vec!["workspace.read_file".to_owned()]
        );

        // Hook denies matching tool
        let deny_hook = Arc::new(TestHook {
            deny_tool: Some("workspace.list_dir".into()),
            observed_after: Mutex::new(Vec::new()),
        });
        let deny_cfg = PtcPluginConfig::new().with_hook(deny_hook);
        let deny_err = block_on_ready(evaluate_script(
            &PtcScriptProgram::new(r#"return tools.workspace.list_dir({ path: "." });"#),
            &registry,
            &dispatcher,
            &deny_cfg,
            &PtcEvalOptions::default(),
        ))
        .unwrap_err();
        assert!(matches!(deny_err, PtcError::HookDenied { .. }));
    }

    #[test]
    fn a_script_that_catches_every_error_still_ends() {
        let registry = base_registry();
        let dispatcher = MockDispatcher::new(|_, _| Ok(json!({})));
        let config = PtcPluginConfig::new().with_max_steps(usize::MAX);
        let mut program = PtcScriptProgram::new(
            "while (true) { try { tools.workspace.list_dir({}); } catch (e) {} }",
        );
        program.timeout_ms = Some(300);
        let started = std::time::Instant::now();
        let error = block_on_ready(evaluate_script(
            &program,
            &registry,
            &dispatcher,
            &config,
            &PtcEvalOptions::default(),
        ))
        .unwrap_err();
        assert!(matches!(error, PtcError::ExecutionTimeout { .. }));

        program.timeout_ms = None;
        let stops_at = std::time::Instant::now() + Duration::from_millis(300);
        let error = block_on_ready(evaluate_script(
            &program,
            &registry,
            &dispatcher,
            &config,
            &PtcEvalOptions {
                stopped: Some(Arc::new(move || std::time::Instant::now() >= stops_at)),
                ..PtcEvalOptions::default()
            },
        ))
        .unwrap_err();
        assert!(matches!(error, PtcError::Stopped));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_script_ends_when_refused_calls_have_used_up_its_steps() {
        let dispatcher = MockDispatcher::new(|_, _| Ok(json!({})));
        let mut program = PtcScriptProgram::new(
            r#"
            for (const tool of ["no.such", "workspace.write_file", "workspace.list_dir"]) {
                try { tools.call(tool, {}); } catch (e) {}
            }
            while (true) { try { tools.workspace.list_dir({}); } catch (e) {} }
            "#,
        );
        program.max_steps = Some(3);
        let error = block_on_ready(evaluate_script(
            &program,
            &base_registry(),
            &dispatcher,
            &PtcPluginConfig::new(),
            &PtcEvalOptions::default(),
        ))
        .unwrap_err();
        assert!(matches!(
            error,
            PtcError::StepLimitExceeded {
                steps: 4,
                max_steps: 3
            }
        ));
        assert_eq!(dispatcher.recorded_calls().len(), 1);
    }

    #[test]
    fn quickjs_enforces_timeout_on_infinite_loop_and_memory_limit() {
        let registry = base_registry();
        let dispatcher = MockDispatcher::new(|_, _| Ok(json!({})));

        // Infinite loop interrupted cleanly by timeout
        let mut loop_prog = PtcScriptProgram::new("while (true) {}");
        loop_prog.timeout_ms = Some(150);
        let timeout_err = block_on_ready(evaluate_script(
            &loop_prog,
            &registry,
            &dispatcher,
            &PtcPluginConfig::new(),
            &PtcEvalOptions::default(),
        ))
        .unwrap_err();
        assert!(
            matches!(timeout_err, PtcError::ExecutionTimeout { .. }),
            "expected ExecutionTimeout, got {timeout_err:?}"
        );

        // Memory bomb stopped cleanly by QuickJS memory limit
        let mem_prog = PtcScriptProgram::new(
            r#"
            const chunks = [];
            for (let i = 0; i < 10000; i++) {
                chunks.push("x".repeat(16384));
            }
            return chunks.length;
            "#,
        );
        let mem_cfg = PtcPluginConfig::new()
            .with_max_memory_bytes(2 * 1024 * 1024)
            .with_script_timeout_ms(5_000);
        let mem_err = block_on_ready(evaluate_script(
            &mem_prog,
            &registry,
            &dispatcher,
            &mem_cfg,
            &PtcEvalOptions::default(),
        ))
        .unwrap_err();
        assert!(
            matches!(mem_err, PtcError::MemoryLimitExceeded { .. }),
            "expected MemoryLimitExceeded, got {mem_err:?}"
        );
    }

    #[test]
    fn quickjs_spills_large_outputs_to_mutsuki_resource_ref() {
        let registry = base_registry();
        let big = "Z".repeat(2048);
        let dispatcher = MockDispatcher::new(move |_, _| Ok(json!({ "data": big })));
        let artifacts = tempdir().expect("artifacts tempdir");

        let cfg = PtcPluginConfig::new()
            .with_artifact_spill_bytes(256)
            .with_max_output_bytes(2048)
            .with_artifacts_dir(artifacts.path());

        // Intermediate tool spill returns ResourceRef handle inside JS
        let intermediate = block_on_ready(evaluate_script(
            &PtcScriptProgram::new(
                r#"
                const r = tools.workspace.read_file({ path: "huge.txt" });
                return { was_spilled: r.spilled, ref_kind: r.resource_ref.resource_kind };
                "#,
            ),
            &registry,
            &dispatcher,
            &cfg,
            &PtcEvalOptions::default(),
        ))
        .expect("intermediate spill succeeds");
        assert_eq!(intermediate.final_output["was_spilled"], json!(true));
        assert_eq!(
            intermediate.final_output["ref_kind"],
            json!("ptc.artifact.json")
        );

        // Final output spill returns ResourceRef on PtcExecutionResult
        let final_spill = block_on_ready(evaluate_script(
            &PtcScriptProgram::new(r#"return { payload: "Q".repeat(2048) };"#),
            &registry,
            &dispatcher,
            &cfg,
            &PtcEvalOptions::default(),
        ))
        .expect("final spill succeeds");
        assert!(final_spill.truncated);
        assert!(
            final_spill
                .artifact_path
                .as_ref()
                .is_some_and(|p| p.exists())
        );
        let rref = final_spill.artifact_ref.expect("ResourceRef present");
        assert_eq!(rref.resource_kind, "ptc.artifact.json");
        assert!(rref.content_hash.as_ref().is_some_and(|h| h.len() == 64));
    }

    #[test]
    fn quickjs_captures_console_logs_and_structured_approval_metadata() {
        let registry = base_registry();
        let dispatcher = MockDispatcher::new(|desc, req| {
            assert!(
                req.approval.is_some(),
                "propagated write must carry bound approval"
            );
            Ok(json!({ "ok": true, "tool": desc.name, "call_id": req.call_id }))
        });
        let cfg = PtcPluginConfig::new();

        // 1. Capture console.log / console.warn / console.error in PtcExecutionResult.logs
        //    and inspect structured approval_required metadata on caught unapproved write.
        let res = block_on_ready(evaluate_script(
            &PtcScriptProgram::new(
                r#"
                console.log("starting", { step: 1 });
                console.warn("careful");
                console.error("boom");
                let caught = null;
                try {
                    tools.workspace.write_file({ path: "a.txt", content: "x" });
                } catch (err) {
                    caught = {
                        code: err.code,
                        approval_required: err.approval_required,
                        tool: err.tool,
                        reason: err.reason
                    };
                }
                return caught;
                "#,
            ),
            &registry,
            &dispatcher,
            &cfg,
            &PtcEvalOptions::default(),
        ))
        .expect("script completes");
        assert_eq!(
            res.logs,
            vec![
                "starting {\"step\":1}".to_owned(),
                "[warn] careful".to_owned(),
                "[error] boom".to_owned()
            ]
        );
        assert_eq!(res.final_output["code"], json!("agent.approval_required"));
        assert_eq!(res.final_output["approval_required"], json!(true));
        assert_eq!(res.final_output["tool"], json!("workspace.write_file"));

        // 2. Propagate session_allowed_tools & preapproved_scopes to child write calls
        let mut session_opts = PtcEvalOptions {
            session_id: Some("sess-allow".into()),
            ..PtcEvalOptions::default()
        };
        session_opts
            .session_allowed_tools
            .insert("workspace.write_file".to_owned());
        let allowed_res = block_on_ready(evaluate_script(
            &PtcScriptProgram::new(
                r#"return tools.workspace.write_file({ path: "ok.txt", content: "hi" });"#,
            ),
            &registry,
            &dispatcher,
            &cfg,
            &session_opts,
        ))
        .expect("session_allowed_tools propagates approval");
        assert_eq!(allowed_res.final_output["ok"], json!(true));

        let mut scope_opts = PtcEvalOptions {
            session_id: Some("sess-scope".into()),
            ..PtcEvalOptions::default()
        };
        scope_opts
            .preapproved_scopes
            .insert("workspace_write".to_owned());
        let scoped_res = block_on_ready(evaluate_script(
            &PtcScriptProgram::new(
                r#"return tools.workspace.write_file({ path: "scoped.txt", content: "hi" });"#,
            ),
            &registry,
            &dispatcher,
            &cfg,
            &scope_opts,
        ))
        .expect("preapproved_scopes propagates approval");
        assert_eq!(scoped_res.final_output["ok"], json!(true));
    }

    struct DelayedParallelTaskClient {
        outcomes: Arc<Mutex<HashMap<TaskId, TaskOutcome>>>,
        poll_counts: Arc<Mutex<HashMap<TaskId, usize>>>,
        batch_submissions: Arc<Mutex<usize>>,
    }

    impl TaskSubmitter for DelayedParallelTaskClient {
        fn submit_batch(&self, batch: TaskBatch) -> RuntimeResult<Vec<TaskHandle>> {
            *self.batch_submissions.lock().expect("lock") += 1;
            let handles: Vec<TaskHandle> = batch
                .tasks
                .iter()
                .map(|task| TaskHandle {
                    task_id: task.task_id.clone(),
                    protocol_id: task.protocol_id.clone(),
                    target_binding_id: task.target_binding_id.clone(),
                    cancel_policy: CancelPolicy::Cascade,
                    trace_id: task.trace_id.clone(),
                    correlation_id: task.correlation_id.clone(),
                })
                .collect();
            let outcomes = Arc::clone(&self.outcomes);
            for task in batch.tasks {
                let outcomes = Arc::clone(&outcomes);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(220));
                    outcomes.lock().expect("lock").insert(
                        task.task_id.clone(),
                        TaskOutcome::Completed {
                            task_id: task.task_id,
                            output: Some(json!({ "payload": task.payload })),
                            output_ref: None,
                        },
                    );
                });
            }
            Ok(handles)
        }

        fn cancel_task(&self, _handle: &TaskHandle) -> RuntimeResult<()> {
            Ok(())
        }

        fn task_outcome(&self, handle: &TaskHandle) -> RuntimeResult<Option<TaskOutcome>> {
            Ok(self
                .outcomes
                .lock()
                .expect("lock")
                .get(&handle.task_id)
                .cloned())
        }

        fn wait_outcome(
            &self,
            handle: &TaskHandle,
            _timeout: Option<Duration>,
        ) -> RuntimeResult<Option<TaskOutcome>> {
            let mut counts = self.poll_counts.lock().expect("lock");
            let count = counts.entry(handle.task_id.clone()).or_insert(0);
            *count += 1;
            // Force early <1s NotReady on initial checks before outcome arrives.
            if *count <= 2 {
                return Ok(None);
            }
            drop(counts);
            self.task_outcome(handle)
        }
    }

    impl RuntimeClient for DelayedParallelTaskClient {}

    #[test]
    fn call_batch_does_not_downgrade_to_sequential_on_early_not_ready_and_supports_dynamic_user_tools()
     {
        let registry = ToolRegistry::default();
        for desc in lilia_plugin_workspace::tool_descriptors() {
            registry.register(desc).expect("register workspace tool");
        }
        for desc in tool_descriptors() {
            registry.register(desc).expect("register ptc tool");
        }

        let client_impl = Arc::new(DelayedParallelTaskClient {
            outcomes: Arc::new(Mutex::new(HashMap::new())),
            poll_counts: Arc::new(Mutex::new(HashMap::new())),
            batch_submissions: Arc::new(Mutex::new(0)),
        });
        let client: RuntimeClientRef = client_impl.clone();
        let loaded_ptc = tools_plugin(client, PtcPluginConfig::new(), registry.clone()).build();
        let mut ptc_runner = loaded_ptc.runners.into_iter().next().expect("ptc runner");

        // Dynamically register a user plugin tool AFTER tools_plugin was built.
        let mut dynamic_user_tool = AgentToolDescriptor::new(
            "dynamic_hello.greet",
            "lilia.creator.user_plugin/execute@1",
            "Dynamically loaded user tool",
        );
        dynamic_user_tool.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
        dynamic_user_tool.side_effect = ToolSideEffect::None;
        registry
            .register(dynamic_user_tool)
            .expect("register dynamic user tool");

        let ptc_req = AgentToolExecuteRequest {
            call_id: Some("call-parallel-dyn".into()),
            name: PTC_TOOL_NAME.into(),
            input: json!({
                "script": r#"
                    return tools.parallel([
                        { tool: "dynamic_hello.greet", input: { name: "Ada" } },
                        { tool: "dynamic_hello.greet", input: { name: "Bob" } }
                    ]);
                "#
            }),
            session_id: Some("sess-dyn".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let parent_task = Task::new(
            "ptc-parallel-dyn-task",
            PTC_TOOL_PROTOCOL,
            serde_json::to_value(ptc_req).unwrap(),
        );
        let started = std::time::Instant::now();
        let (ctx, batch) = make_batch(TOOLS_RUNNER_ID, 1, parent_task);
        let completion = ptc_runner.run_batch(ctx, batch).expect("ptc run_batch");
        let elapsed = started.elapsed();
        let entry = completion.results.into_iter().next().expect("entry");
        assert!(entry.error.is_none(), "unexpected error: {:?}", entry.error);
        let result = entry.result.expect("result");
        assert_eq!(result.status, RunnerStatus::Completed);
        assert_eq!(
            *client_impl.batch_submissions.lock().expect("lock"),
            1,
            "batch must stay submitted in parallel without sequential downgrade"
        );
        assert!(
            elapsed < Duration::from_millis(450),
            "two 220ms tasks must finish concurrently, elapsed={elapsed:?}"
        );
        let ptc_out: PtcExecutionResult =
            serde_json::from_value(result.output.expect("output")).unwrap();
        assert_eq!(ptc_out.parallel_batches, 1);
        assert_eq!(ptc_out.tool_calls_executed, 2);
    }

    #[test]
    fn settled_promises_artifact_reader_stack_and_error_logs_work() {
        let dir = tempfile::tempdir().expect("tempdir");
        let artifacts_dir = dir.path().join("artifacts");
        fs::create_dir_all(&artifacts_dir).expect("artifacts dir");
        fs::write(artifacts_dir.join("spilled.txt"), "hello spilled artifact world")
            .expect("write artifact");
        fs::write(dir.path().join("secret.txt"), "outside").expect("write outside");

        let registry = ToolRegistry::default();
        let mut ok_desc = AgentToolDescriptor::new("echo.ok", "test.ok/1", "echo ok");
        ok_desc.execution = mutsuki_agent_contracts::AgentToolExecution::Routed;
        ok_desc.side_effect = ToolSideEffect::None;
        let mut fail_desc = AgentToolDescriptor::new("echo.fail", "test.fail/1", "echo fail");
        fail_desc.execution = mutsuki_agent_contracts::AgentToolExecution::Routed;
        fail_desc.side_effect = ToolSideEffect::None;
        registry.register(ok_desc).unwrap();
        registry.register(fail_desc).unwrap();

        struct SettledDispatcher;
        impl PtcToolDispatcher for SettledDispatcher {
            fn call_tool<'a>(
                &'a self,
                descriptor: &'a AgentToolDescriptor,
                _request: AgentToolExecuteRequest,
            ) -> PtcDispatchFuture<'a> {
                Box::pin(async move {
                    if descriptor.name == "echo.fail" {
                        Err(AgentError::new("echo.boom", "intentional boom"))
                    } else {
                        Ok(json!({ "ok": true }))
                    }
                })
            }
        }

        let cfg = PtcPluginConfig::new().with_artifacts_dir(&artifacts_dir);
        let prog = PtcScriptProgram::new(
            r#"
            const slice = readArtifact("spilled.txt", { offset: 6, max_bytes: 7 });
            const settled = await Promise.allSettled([
                tools.async.echo.ok({}),
                tools.async.echo.fail({})
            ]);
            console.log("settled-check");
            return { slice: slice.content, settled: settled.map(s => s.status) };
            "#,
        );
        let res = block_on_ready(evaluate_script(
            &prog,
            &registry,
            &SettledDispatcher,
            &cfg,
            &PtcEvalOptions::default(),
        ))
        .expect("Promise.allSettled + readArtifact must succeed");
        assert_eq!(res.final_output["slice"], json!("spilled"));
        assert_eq!(
            res.final_output["settled"],
            json!(["fulfilled", "rejected"])
        );
        assert_eq!(res.logs, vec!["settled-check"]);

        // Traversal outside artifacts_dir must fail cleanly via top-level helper too
        let esc = read_ptc_artifact(Some(&artifacts_dir), "../secret.txt", 0, 64);
        assert!(esc.is_err());

        // Script failure preserves console.log and stack trace
        let err_prog = PtcScriptProgram::new(
            r#"
            console.log("before crash");
            function boom() { throw new Error("kaboom"); }
            boom();
            "#,
        );
        let err = block_on_ready(evaluate_script(
            &err_prog,
            &registry,
            &SettledDispatcher,
            &cfg,
            &PtcEvalOptions::default(),
        ))
        .expect_err("script error expected");
        let text = err.to_string();
        assert!(text.contains("kaboom"));
        assert!(text.contains("boom"));
        assert!(text.contains("before crash"));
    }
}
