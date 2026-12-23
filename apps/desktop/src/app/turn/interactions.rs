use super::*;

impl LiliaDesktopApp {
    pub fn toggle_ask_user_option(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        interaction_id: &str,
        question_id: &str,
        value: &str,
        multi_select: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let prefix = format!("{interaction_id}::{question_id}::");
        let key = format!("{prefix}{value}");
        let mut selected = store
            .conversation()
            .interactions()
            .ask_user_selected()
            .get_untracked();
        if multi_select {
            if let Some(pos) = selected.iter().position(|item| item == &key) {
                selected.remove(pos);
            } else {
                selected.push(key);
            }
        } else {
            let was_selected = selected.iter().any(|item| item == &key);
            selected.retain(|item| !item.starts_with(&prefix));
            if !was_selected {
                selected.push(key);
            }
        }
        store
            .conversation()
            .interactions()
            .ask_user_selected()
            .set(selected);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn set_conversation_permission_mode(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        mode_key: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mode = parse_lilia_permission_mode(mode_key);
        let normalized_key = lilia_permission_mode_key(mode);
        let current_conversation = store.shell().active_conversation_id().get_untracked();
        let was_plan = store
            .conversation()
            .composer()
            .plan_mode_enabled()
            .get_untracked();
        {
            let guard = self.harness_read();
            guard.set_global_lilia_permission_mode(mode)?;
            if !current_conversation.is_empty() {
                let parsed_conversation =
                    ConversationId::new(&current_conversation).map_err(HarnessError::from)?;
                if was_plan {
                    let _ = guard.set_conversation_plan_mode(&parsed_conversation, false);
                }
                guard.set_conversation_lilia_permission_mode(&parsed_conversation, mode)?;
            }
        }
        if was_plan {
            store
                .conversation()
                .composer()
                .plan_mode_enabled()
                .set(false);
        }
        store
            .conversation()
            .composer()
            .permission_mode()
            .set(normalized_key.to_owned());
        let label = permission_mode_label_zh(normalized_key);
        self.show_toast(store, "info", format!("已切换执行模式：{label}"));
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn allow_tool_for_session_and_approve(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        resolution: ApprovalResolution,
        tool: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_conversation = store.shell().active_conversation_id().get_untracked();
        if !current_conversation.is_empty() && !tool.trim().is_empty() {
            let parsed_conversation =
                ConversationId::new(&current_conversation).map_err(HarnessError::from)?;
            self.harness_read()
                .allow_tool_for_session(&parsed_conversation, tool)?;
            self.show_toast(store, "success", format!("本会话将自动允许工具 `{tool}`"));
            self.sync_window_toast(window_id, cx)?;
        }
        match context {
            Some(ctx) => self.start_async_approval(window_id, cx, ctx, resolution),
            None => self.resolve_approval(window_id, cx, resolution),
        }
    }

    pub(in crate::app) fn allow_tool_durably_and_approve(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        resolution: ApprovalResolution,
        tool: &str,
        pattern: Option<&str>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !tool.trim().is_empty() {
            let trimmed_tool = tool.trim().to_owned();
            let approval_summary = store
                .conversation()
                .interactions()
                .approvals()
                .get_untracked()
                .into_iter()
                .find(|item| item.action_id == resolution.action_id)
                .map(|item| item.summary)
                .unwrap_or_default();
            let (command_prefix, path_glob) =
                extract_approval_rule_scope(&trimmed_tool, &approval_summary, pattern);
            let scope_tag = command_prefix
                .as_deref()
                .or(path_glob.as_deref())
                .unwrap_or("all");
            let slug: String = scope_tag
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .take(36)
                .collect();
            let rule_id = format!("allow-{trimmed_tool}-{slug}");
            let rule = PermissionRule {
                id: rule_id,
                tool: trimmed_tool.clone(),
                command_prefix: command_prefix.clone(),
                path_glob: path_glob.clone(),
                action: PermissionRuleAction::Allow,
                enabled: true,
            };
            self.harness_read().upsert_permission_rule(rule)?;
            let scope_desc = command_prefix
                .or(path_glob)
                .map(|s| format!("（范围：{s}）"))
                .unwrap_or_default();
            self.show_toast(
                store,
                "success",
                format!("已添加永久允许规则：`{trimmed_tool}`{scope_desc}"),
            );
            self.sync_window_toast(window_id, cx)?;
        }
        match context {
            Some(ctx) => self.start_async_approval(window_id, cx, ctx, resolution),
            None => self.resolve_approval(window_id, cx, resolution),
        }
    }

    pub(in crate::app) fn add_durable_permission_rule(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        tool: &str,
        pattern: Option<&str>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed_tool = tool.trim();
        if trimmed_tool.is_empty() {
            return Ok(());
        }
        let clean_pattern = pattern
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let rule = PermissionRule {
            id: match &clean_pattern {
                Some(pat) => format!("allow-{trimmed_tool}-{pat}"),
                None => format!("allow-{trimmed_tool}"),
            },
            tool: trimmed_tool.to_owned(),
            command_prefix: clean_pattern,
            path_glob: None,
            action: PermissionRuleAction::Allow,
            enabled: true,
        };
        self.harness_read().upsert_permission_rule(rule)?;
        self.show_toast(
            store,
            "success",
            format!("已添加永久规则：`{trimmed_tool}`"),
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn remove_durable_permission_rule(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rule_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness_read().remove_permission_rule(rule_id)?;
        self.show_toast(store, "info", "已移除权限规则");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn approve_all_pending(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if conversation_id.is_empty() {
            return Ok(());
        }
        if Self::is_conversation_generating(store, &conversation_id) {
            self.show_toast(store, "warning", "当前会话正在生成回复，请等待完成后再审批");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let approvals = store
            .conversation()
            .interactions()
            .approvals()
            .get_untracked();
        if approvals.is_empty() {
            return Ok(());
        }
        let turn_id = approvals[0].turn_id.clone();
        let decisions: Vec<PermissionDecision> = approvals
            .iter()
            .filter(|a| a.turn_id == turn_id)
            .map(|a| PermissionDecision {
                session_id: a.session_id.clone(),
                turn_id: a.turn_id.clone(),
                action_id: a.action_id.clone(),
                version: a.version,
                decision: PermissionDecisionKind::Approved,
            })
            .collect();
        let approved_ids: std::collections::HashSet<String> =
            decisions.iter().map(|d| d.action_id.clone()).collect();
        let mut remaining = approvals;
        remaining.retain(|a| !approved_ids.contains(&a.action_id));
        let remaining_len = remaining.len();
        store
            .conversation()
            .interactions()
            .approvals()
            .set(remaining);
        store
            .conversation()
            .interactions()
            .pending_approval_count()
            .set(remaining_len);
        if let Some(ctx) = context {
            self.spawn_turn_worker(
                window_id,
                cx,
                ctx,
                conversation_id,
                "已全部批准，正在继续执行...",
                move |exec, tid| exec.submit_conversation_approval(tid, &turn_id, decisions),
            )
        } else {
            let parsed_conversation =
                ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
            self.harness_read().submit_conversation_approval(
                &parsed_conversation,
                &turn_id,
                decisions,
            )?;
            let current_project = store.shell().active_project_id().get_untracked();
            self.sync_store_from_harness(
                store,
                (!current_project.is_empty()).then_some(current_project.as_str()),
                Some(&conversation_id),
                None,
            )?;
            cx.flush_reactive()?;
            Ok(())
        }
    }

    pub fn resolve_approval(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        resolution: ApprovalResolution,
    ) -> Result<(), DesktopError> {
        self.resolve_approval_with_reason(window_id, cx, resolution, None)
    }

    pub fn resolve_approval_with_reason(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        resolution: ApprovalResolution,
        reason: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.shell().active_project_id().get_untracked();
        let current_conversation = store.shell().active_conversation_id().get_untracked();
        if current_conversation.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "当前没有选中用于审批的任务",
            ))));
        }
        if self.guard_conversation_writable(window_id, cx, &current_conversation)? {
            return Ok(());
        }

        let parsed_conversation =
            ConversationId::new(&current_conversation).map_err(HarnessError::from)?;
        let kind = if resolution.approved {
            PermissionDecisionKind::Approved
        } else {
            PermissionDecisionKind::Rejected
        };
        let action_id_key = resolution.action_id.clone();
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id.clone(),
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        let mut reasons_map = HashMap::new();
        if !resolution.approved
            && let Some(r) = reason.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            reasons_map.insert(action_id_key.clone(), r.to_owned());
        }
        let mut stored_reasons = store
            .conversation()
            .interactions()
            .approval_rejection_reasons()
            .get_untracked();
        if stored_reasons.remove(&action_id_key).is_some() {
            store
                .conversation()
                .interactions()
                .approval_rejection_reasons()
                .set(stored_reasons);
        }
        let result = self
            .harness_read()
            .submit_conversation_approval_with_reasons(
                &parsed_conversation,
                &resolution.turn_id,
                vec![decision],
                reasons_map,
            )?;
        self.sync_store_from_harness(
            store,
            (!current_project.is_empty()).then_some(current_project.as_str()),
            Some(&current_conversation),
            None,
        )?;
        if !resolution.approved {
            let toast_msg = match result.status {
                lilia_harness::AgentRunStatus::Cancelled => "已停止生成",
                _ => "已拒绝本次调用，代理将继续调整方案",
            };
            self.show_toast(store, "info", toast_msg);
            self.sync_window_toast(window_id, cx)?;
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn start_async_submit_ask_user(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        interaction_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if Self::is_conversation_generating(store, &conversation_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if conversation_id.is_empty() {
            return Ok(());
        }
        let parsed_conversation =
            ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        let pending = self
            .harness_read()
            .conversation_pending_interactions(&parsed_conversation)?;
        let Some(req) = pending
            .into_iter()
            .find(|item| item.interaction_id == interaction_id)
        else {
            return Ok(());
        };
        let Some(form) = parse_ask_user_form(&req) else {
            return Ok(());
        };
        let selected_keys = store
            .conversation()
            .interactions()
            .ask_user_selected()
            .get_untracked();
        let free_texts = store
            .conversation()
            .interactions()
            .ask_user_free_texts()
            .get_untracked();
        let answers = build_ask_user_answers(interaction_id, &form, &selected_keys, &free_texts);
        let all_answered = !answers.is_empty()
            && answers
                .iter()
                .all(|ans| !ans.selected_options.is_empty() || ans.free_text.is_some());
        if !all_answered {
            self.show_toast(store, "warning", "请先回答所有必填问题后再提交");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let turn_id = req.turn_id.clone();
        let resolution = build_ask_user_resolution(&req, answers);
        let mut next_free_texts = free_texts;
        let prefix = format!("{interaction_id}::");
        next_free_texts.retain(|k, _| !k.starts_with(&prefix));
        store
            .conversation()
            .interactions()
            .ask_user_free_texts()
            .set(next_free_texts);
        store
            .conversation()
            .interactions()
            .ask_user_selected()
            .set(Vec::new());
        let mut remaining_asks = store
            .conversation()
            .interactions()
            .pending_ask_users()
            .get_untracked();
        remaining_asks.retain(|item| item.interaction_id != interaction_id);
        store
            .conversation()
            .interactions()
            .pending_ask_users()
            .set(remaining_asks);
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            conversation_id,
            "正在提交回答并继续执行...",
            move |exec, tid| exec.submit_conversation_interaction(tid, &turn_id, vec![resolution]),
        )
    }

    pub(in crate::app) fn start_async_approve_plan(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        interaction_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if Self::is_conversation_generating(store, &conversation_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if conversation_id.is_empty() {
            return Ok(());
        }
        let parsed_conversation =
            ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        let pending = self
            .harness_read()
            .conversation_pending_interactions(&parsed_conversation)?;
        let Some(req) = pending
            .into_iter()
            .find(|item| item.interaction_id == interaction_id)
        else {
            return Ok(());
        };
        let mut feedbacks = store
            .conversation()
            .interactions()
            .plan_revision_feedbacks()
            .get_untracked();
        let note_raw = feedbacks.remove(interaction_id).unwrap_or_default();
        let note = (!note_raw.trim().is_empty()).then(|| note_raw.trim().to_owned());
        let turn_id = req.turn_id.clone();
        let resolution = approve_plan_resolution(&req, note);
        store
            .conversation()
            .interactions()
            .plan_revision_feedbacks()
            .set(feedbacks);
        let mut remaining_plans = store
            .conversation()
            .interactions()
            .pending_plan_reviews()
            .get_untracked();
        remaining_plans.retain(|item| item.interaction_id != interaction_id);
        store
            .conversation()
            .interactions()
            .pending_plan_reviews()
            .set(remaining_plans);
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            conversation_id,
            "已批准计划，正在执行...",
            move |exec, tid| exec.submit_conversation_interaction(tid, &turn_id, vec![resolution]),
        )
    }

    pub(in crate::app) fn start_async_revise_plan(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        interaction_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if Self::is_conversation_generating(store, &conversation_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let mut feedbacks = store
            .conversation()
            .interactions()
            .plan_revision_feedbacks()
            .get_untracked();
        let feedback = feedbacks.get(interaction_id).cloned().unwrap_or_default();
        let trimmed = feedback.trim().to_owned();
        if trimmed.is_empty() {
            self.show_toast(store, "warning", "请先输入计划修改意见");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if conversation_id.is_empty() {
            return Ok(());
        }
        let parsed_conversation =
            ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        let pending = self
            .harness_read()
            .conversation_pending_interactions(&parsed_conversation)?;
        let Some(req) = pending
            .into_iter()
            .find(|item| item.interaction_id == interaction_id)
        else {
            return Ok(());
        };
        let turn_id = req.turn_id.clone();
        let resolution = reject_plan_with_feedback_resolution(&req, trimmed);
        feedbacks.remove(interaction_id);
        store
            .conversation()
            .interactions()
            .plan_revision_feedbacks()
            .set(feedbacks);
        let mut remaining_plans = store
            .conversation()
            .interactions()
            .pending_plan_reviews()
            .get_untracked();
        remaining_plans.retain(|item| item.interaction_id != interaction_id);
        store
            .conversation()
            .interactions()
            .pending_plan_reviews()
            .set(remaining_plans);
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            conversation_id,
            "正在按修改意见修订计划...",
            move |exec, tid| exec.submit_conversation_interaction(tid, &turn_id, vec![resolution]),
        )
    }

    pub(in crate::app) fn start_async_cancel_interaction(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        interaction_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if Self::is_conversation_generating(store, &conversation_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if conversation_id.is_empty() {
            return Ok(());
        }
        let parsed_conversation =
            ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        let pending = self
            .harness_read()
            .conversation_pending_interactions(&parsed_conversation)?;
        let Some(req) = pending
            .into_iter()
            .find(|item| item.interaction_id == interaction_id)
        else {
            return Ok(());
        };
        let turn_id = req.turn_id.clone();
        let resolution = cancel_interaction_resolution(&req, Some(String::from("用户取消了交互")));
        let mut next_free_texts = store
            .conversation()
            .interactions()
            .ask_user_free_texts()
            .get_untracked();
        let prefix = format!("{interaction_id}::");
        next_free_texts.retain(|k, _| !k.starts_with(&prefix));
        store
            .conversation()
            .interactions()
            .ask_user_free_texts()
            .set(next_free_texts);
        store
            .conversation()
            .interactions()
            .ask_user_selected()
            .set(Vec::new());
        let mut feedbacks = store
            .conversation()
            .interactions()
            .plan_revision_feedbacks()
            .get_untracked();
        feedbacks.remove(interaction_id);
        store
            .conversation()
            .interactions()
            .plan_revision_feedbacks()
            .set(feedbacks);
        let mut remaining_asks = store
            .conversation()
            .interactions()
            .pending_ask_users()
            .get_untracked();
        remaining_asks.retain(|item| item.interaction_id != interaction_id);
        store
            .conversation()
            .interactions()
            .pending_ask_users()
            .set(remaining_asks);
        let mut remaining_plans = store
            .conversation()
            .interactions()
            .pending_plan_reviews()
            .get_untracked();
        remaining_plans.retain(|item| item.interaction_id != interaction_id);
        store
            .conversation()
            .interactions()
            .pending_plan_reviews()
            .set(remaining_plans);
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            conversation_id,
            "正在取消当前交互...",
            move |exec, tid| exec.submit_conversation_interaction(tid, &turn_id, vec![resolution]),
        )
    }

    pub(in crate::app) fn start_async_approval(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        resolution: ApprovalResolution,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if Self::is_conversation_generating(store, &conversation_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if conversation_id.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "当前没有选中用于交互确认的任务",
            ))));
        }
        let kind = if resolution.approved {
            PermissionDecisionKind::Approved
        } else {
            PermissionDecisionKind::Rejected
        };
        let turn_id = resolution.turn_id.clone();
        let resolved_action_id = resolution.action_id.clone();
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id,
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        let mut remaining_approvals = store
            .conversation()
            .interactions()
            .approvals()
            .get_untracked();
        remaining_approvals.retain(|item| item.action_id != resolved_action_id);
        let remaining_count = remaining_approvals.len();
        store
            .conversation()
            .interactions()
            .approvals()
            .set(remaining_approvals);
        store
            .conversation()
            .interactions()
            .pending_approval_count()
            .set(remaining_count);
        let initial_status = if resolution.approved {
            "正在继续执行..."
        } else {
            self.show_toast(store, "info", "已拒绝本次调用，代理将继续调整方案");
            self.sync_window_toast(window_id, cx)?;
            "已拒绝本次调用，代理将继续调整方案..."
        };
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            conversation_id,
            initial_status,
            move |exec, tid| exec.submit_conversation_approval(tid, &turn_id, vec![decision]),
        )
    }

    pub(in crate::app) fn start_async_approval_with_reason(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        resolution: ApprovalResolution,
        reason: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if Self::is_conversation_generating(store, &conversation_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if conversation_id.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "当前没有选中用于交互确认的任务",
            ))));
        }
        let kind = if resolution.approved {
            PermissionDecisionKind::Approved
        } else {
            PermissionDecisionKind::Rejected
        };
        let turn_id = resolution.turn_id.clone();
        let resolved_action_id = resolution.action_id.clone();
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id,
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        let mut reasons_map = HashMap::new();
        if !resolution.approved
            && let Some(r) = reason.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            reasons_map.insert(resolved_action_id.clone(), r.to_owned());
        }
        let mut stored_reasons = store
            .conversation()
            .interactions()
            .approval_rejection_reasons()
            .get_untracked();
        if stored_reasons.remove(&resolved_action_id).is_some() {
            store
                .conversation()
                .interactions()
                .approval_rejection_reasons()
                .set(stored_reasons);
        }
        let mut remaining_approvals = store
            .conversation()
            .interactions()
            .approvals()
            .get_untracked();
        remaining_approvals.retain(|item| item.action_id != resolved_action_id);
        let remaining_count = remaining_approvals.len();
        store
            .conversation()
            .interactions()
            .approvals()
            .set(remaining_approvals);
        store
            .conversation()
            .interactions()
            .pending_approval_count()
            .set(remaining_count);
        let initial_status = if resolution.approved {
            "正在继续执行..."
        } else {
            self.show_toast(store, "info", "已拒绝本次调用，代理将继续调整方案");
            self.sync_window_toast(window_id, cx)?;
            "已拒绝本次调用，代理将继续调整方案..."
        };
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            conversation_id,
            initial_status,
            move |exec, tid| {
                exec.submit_conversation_approval_with_reasons(
                    tid,
                    &turn_id,
                    vec![decision],
                    reasons_map,
                )
            },
        )
    }
}

pub(crate) fn build_ask_user_answers(
    interaction_id: &str,
    form: &lilia_harness::AskUserForm,
    selected_keys: &[String],
    free_texts: &BTreeMap<String, String>,
) -> Vec<AskUserAnswer> {
    form.questions
        .iter()
        .map(|q| {
            let prefix = format!("{interaction_id}::{}::", q.id);
            let chosen: Vec<String> = selected_keys
                .iter()
                .filter_map(|k| k.strip_prefix(&prefix).map(str::to_owned))
                .collect();
            let free_key = format!("{interaction_id}::{}", q.id);
            let q_free_text = if q.allow_free_text {
                free_texts
                    .get(&free_key)
                    .map(|raw| raw.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            } else {
                None
            };
            AskUserAnswer {
                question_id: q.id.clone(),
                selected_options: chosen,
                free_text: q_free_text,
            }
        })
        .collect()
}

pub(crate) fn interaction_rows_from_requests(
    requests: &[InteractionRequest],
) -> (Vec<AskUserCardRow>, Vec<PlanReviewCardRow>) {
    let mut ask_rows = Vec::new();
    let mut plan_rows = Vec::new();
    for req in requests {
        if let Some(plan) = parse_plan_submission(req) {
            plan_rows.push(PlanReviewCardRow {
                session_id: req.session_id.clone(),
                turn_id: req.turn_id.clone(),
                version: req.version,
                interaction_id: req.interaction_id.clone(),
                title: plan.title,
                summary: plan.summary.unwrap_or_default(),
                plan_markdown: plan.plan,
                steps: plan
                    .steps
                    .into_iter()
                    .map(|step| PlanStepRow {
                        title: step.title,
                        detail: step.detail.unwrap_or_default(),
                    })
                    .collect(),
                risks: plan.risks,
            });
        } else if let Some(form) = parse_ask_user_form(req) {
            ask_rows.push(AskUserCardRow {
                session_id: req.session_id.clone(),
                turn_id: req.turn_id.clone(),
                version: req.version,
                interaction_id: req.interaction_id.clone(),
                prompt: form.prompt.unwrap_or_default(),
                questions: form
                    .questions
                    .into_iter()
                    .map(|q| AskUserQuestionRow {
                        id: q.id,
                        question: q.question,
                        options: q
                            .options
                            .into_iter()
                            .map(|opt| {
                                let value = opt.effective_value().to_owned();
                                AskUserOptionRow {
                                    label: opt.label,
                                    description: opt.description.unwrap_or_default(),
                                    value,
                                }
                            })
                            .collect(),
                        multi_select: q.multi_select,
                        allow_free_text: q.allow_free_text,
                    })
                    .collect(),
            });
        }
    }
    (ask_rows, plan_rows)
}

pub(crate) fn extract_approval_rule_scope(
    tool_name: &str,
    summary: &str,
    fallback_pattern: Option<&str>,
) -> (Option<String>, Option<String>) {
    let tool_lower = tool_name.trim().to_ascii_lowercase();
    let trimmed_summary = summary.trim();
    let fallback = fallback_pattern
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let parsed_json = trimmed_summary
        .starts_with('{')
        .then(|| serde_json::from_str::<serde_json::Value>(trimmed_summary).ok())
        .flatten();

    let is_shell_tool = matches!(
        tool_lower.as_str(),
        "terminal.exec"
            | "bash"
            | "shell"
            | "run_command"
            | "terminal"
            | "execute"
            | "exec"
            | "cmd"
            | "powershell"
    ) || tool_lower.contains("bash")
        || tool_lower.contains("shell")
        || tool_lower.contains("command")
        || tool_lower.contains("terminal")
        || tool_lower.contains("exec");

    if is_shell_tool {
        let json_cmd = parsed_json.as_ref().and_then(|val| {
            val.get("command")
                .or_else(|| val.get("cmd"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        let mut line = json_cmd
            .as_deref()
            .unwrap_or_else(|| trimmed_summary.lines().next().unwrap_or("").trim())
            .trim();
        for prefix in ["执行命令:", "执行命令：", "命令:", "命令：", "Run:", "run:"] {
            if let Some(rest) = line.strip_prefix(prefix) {
                line = rest.trim();
                break;
            }
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let cmd_prefix = if let Some(first) = tokens.first() {
            let clean_first = first.trim_matches(|c| c == '"' || c == '\'' || c == '`');
            if clean_first.is_empty() || clean_first.starts_with('{') {
                None
            } else if tokens.len() >= 2
                && matches!(
                    clean_first.to_ascii_lowercase().as_str(),
                    "cargo"
                        | "git"
                        | "npm"
                        | "pnpm"
                        | "yarn"
                        | "python"
                        | "python3"
                        | "pytest"
                        | "go"
                        | "docker"
                        | "kubectl"
                        | "uv"
                        | "pip"
                        | "rustup"
                )
            {
                let second = tokens[1].trim_matches(|c| c == '"' || c == '\'' || c == '`');
                if !second.is_empty() && !second.starts_with('-') {
                    Some(format!("{clean_first} {second}"))
                } else {
                    Some(clean_first.to_owned())
                }
            } else {
                Some(clean_first.to_owned())
            }
        } else {
            None
        };
        return (cmd_prefix.or(fallback), None);
    }

    let is_file_tool = tool_lower.starts_with("workspace.")
        || tool_lower == "coding.apply_patch"
        || matches!(
            tool_lower.as_str(),
            "read_file"
                | "write_file"
                | "edit_file"
                | "replace_file_content"
                | "multi_replace_file_content"
                | "apply_patch"
                | "delete_file"
                | "list_dir"
                | "search_files"
                | "find_by_name"
                | "grep_search"
                | "glob"
        )
        || tool_lower.contains("file")
        || tool_lower.contains("dir")
        || tool_lower.contains("path")
        || tool_lower.contains("patch")
        || tool_lower.contains("edit")
        || tool_lower.contains("write")
        || tool_lower.contains("read");

    if is_file_tool {
        let mut candidate_path = parsed_json.as_ref().and_then(|val| {
            [
                "path",
                "file_path",
                "target_path",
                "new_path",
                "old_path",
                "directory",
                "dir",
            ]
            .into_iter()
            .find_map(|key| val.get(key).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.replace('\\', "/"))
        });
        if candidate_path.is_none() {
            for raw_tok in trimmed_summary.split_whitespace() {
                let tok = raw_tok.trim_matches(|c: char| {
                    matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']')
                });
                if tok.is_empty() || tok.starts_with('{') || tok.contains("://") {
                    continue;
                }
                if tok.contains('/') || tok.contains('\\') || tok.contains('.') {
                    candidate_path = Some(tok.replace('\\', "/"));
                    break;
                }
            }
        }
        let glob = candidate_path.map(|path| {
            let trimmed = path.trim_end_matches('/');
            if let Some((parent, _file)) = trimmed.rsplit_once('/') {
                if parent.is_empty() {
                    trimmed.to_owned()
                } else {
                    format!("{parent}/**")
                }
            } else {
                trimmed.to_owned()
            }
        });
        return (None, glob.or(fallback));
    }

    (fallback, None)
}
