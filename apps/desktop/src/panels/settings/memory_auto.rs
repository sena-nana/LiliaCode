use std::sync::{Arc, Mutex};

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    AnyView, IntoView, Store, StoreList, StorePath, node_ref, on_cleanup, on_mount, search_input,
    segmented_option, select, settings_row, signal, status_badge, text, text_input, use_context,
    when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, SegmentedOptionChosen, SelectChanged,
    SelectOption, SemanticColorRole, StableNodeId, Stack, StatusTone, TextArea,
};
use nana_ui::theme::SpacingStep;

use crate::messages::{PendingConfirmAction, SettingsMsg, ShellMsg};
use crate::panels::{nowrap_text, single_line_segmented, surface_item_card, truncating_text};
use crate::store::{
    AutomationItemRowStoreFields, AutomationRunRowStoreFields, MemoryItemRowStoreFields,
    SettingsEditor, SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, parse_cost_limit_cents,
};
use crate::target_ids::{self, TargetRegistry, bind_target, bind_target_dynamic};

use super::{
    danger_small_button, drawer_form_section, ghost_small_button, list_section_column,
    primary_small_button, reactive_tag, scope_label_zh, section_header_with_add, section_heading,
    settings_empty_action_card, settings_item_header, settings_row_actions_bar,
    settings_section_column, subtle_small_button,
};

fn automation_run_status_display(raw: &str) -> (&'static str, StatusTone) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "已完成" | "succeeded" | "completed" => ("已完成", StatusTone::Success),
        "失败" | "failed" => ("失败", StatusTone::Danger),
        "等待审批" | "等待中" | "waiting" | "waiting_approval" => {
            ("等待审批", StatusTone::Warning)
        }
        "已取消" | "cancelled" | "canceled" => ("已取消", StatusTone::Warning),
        "运行中" | "running" => ("运行中", StatusTone::Info),
        "排队中" | "queued" => ("排队中", StatusTone::Neutral),
        _ => ("已记录", StatusTone::Neutral),
    }
}

fn local_timezone_hint_label() -> String {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let offset_secs = lilia_harness::automation_service::local_timezone_offset_secs(now_secs);
    let sign = if offset_secs >= 0 { '+' } else { '-' };
    let abs = offset_secs.abs();
    let hours = abs / 3600;
    let mins = (abs % 3600) / 60;
    format!("UTC{sign}{hours:02}:{mins:02}")
}

fn validate_cron_timezone_error(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("local")
        || trimmed.eq_ignore_ascii_case("utc")
        || trimmed.eq_ignore_ascii_case("z")
    {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 6
        && matches!(bytes[0], b'+' | b'-')
        && bytes[3] == b':'
        && let (Ok(h), Ok(m)) = (trimmed[1..3].parse::<u8>(), trimmed[4..6].parse::<u8>())
        && h <= 14
        && m < 60
    {
        return None;
    }
    Some("时区格式无效，请输入 local、UTC 或 ±HH:MM（如 +08:00）")
}

fn memory_source_label_zh(source: &str) -> &'static str {
    match source {
        "manual" => "手动添加",
        "auto_extracted" | "auto_extract" => "自动提取",
        "imported" => "旧版导入",
        _ => "系统记录",
    }
}

fn format_interval_zh(secs: u64) -> String {
    if secs >= 86_400 && secs.is_multiple_of(86_400) {
        format!("每 {} 天", secs / 86_400)
    } else if secs >= 3_600 && secs.is_multiple_of(3_600) {
        format!("每 {} 小时", secs / 3_600)
    } else if secs >= 60 && secs.is_multiple_of(60) {
        format!("每 {} 分钟", secs / 60)
    } else {
        format!("每 {secs} 秒")
    }
}

fn format_interval_preview_zh(raw: &str) -> String {
    let Ok(secs) = raw.trim().parse::<u64>() else {
        return String::from("最小间隔为 60 秒");
    };
    if secs < 60 {
        return String::from("最小间隔为 60 秒");
    }
    if secs >= 86_400 {
        let days = secs / 86_400;
        let rem_hours = (secs % 86_400) / 3_600;
        if rem_hours > 0 {
            format!("{secs} 秒（约 {days} 天 {rem_hours} 小时）")
        } else {
            format!("{secs} 秒（{days} 天）")
        }
    } else if secs >= 3_600 {
        let hours = secs / 3_600;
        let rem_mins = (secs % 3_600) / 60;
        if rem_mins > 0 {
            format!("{secs} 秒（约 {hours} 小时 {rem_mins} 分钟）")
        } else {
            format!("{secs} 秒（{hours} 小时）")
        }
    } else {
        let mins = secs / 60;
        let rem_secs = secs % 60;
        if rem_secs > 0 {
            format!("{secs} 秒（约 {mins} 分 {rem_secs} 秒）")
        } else {
            format!("{secs} 秒（{mins} 分钟）")
        }
    }
}

pub(super) fn build_memory_editor_body(store: Store<WorkbenchStore>) -> AnyView {
    let shell = store.shell();
    let settings = store.settings();
    let scope_pills = bind_target(
        single_line_segmented("作用域").children((
            segmented_option("全局")
                .selected(move || {
                    let s = settings.draft_memory_scope().get();
                    s != "project" && s != "task"
                })
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftMemoryScope("global"),
                    ));
                }),
            segmented_option("当前项目")
                .disabled(move || shell.active_project_id().get().is_empty())
                .selected(move || settings.draft_memory_scope().get() == "project")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftMemoryScope("project"),
                    ));
                }),
            segmented_option("当前任务")
                .disabled(move || shell.active_task_id().get().is_empty())
                .selected(move || settings.draft_memory_scope().get() == "task")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftMemoryScope("task"),
                    ));
                }),
        )),
        target_ids::SETTINGS_MEMORY_SCOPE,
    );

    drawer_form_section(
        None,
        vec![
            settings_row("作用域")
                .hint("项目级与任务级记忆分别绑定对应项目或会话任务")
                .control(scope_pills)
                .into_any(),
            settings_row("标题")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("简短摘要标题")
                        .model(settings.draft_memory_title()),
                    target_ids::SETTINGS_MEMORY_TITLE,
                ))
                .into_any(),
            settings_row("记忆内容")
                .stacked(true)
                .control(bind_target(
                    widget(TextArea::new("").auto_grow(3, 8))
                        .placeholder("记录偏好规范、项目约束或重要决策")
                        .model(settings.draft_memory_content()),
                    target_ids::SETTINGS_MEMORY_CONTENT,
                ))
                .into_any(),
            settings_row("标签（可选）")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("多个标签以逗号分隔，如 代码规范, 架构")
                        .model(settings.draft_memory_tags()),
                    target_ids::SETTINGS_MEMORY_TAGS,
                ))
                .into_any(),
        ],
    )
}

pub(super) fn build_memory_editor_footer(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    widget(super::settings_footer_bar())
        .children((
            bind_target(
                ghost_small_button("取消"),
                target_ids::SETTINGS_MEMORY_CANCEL_EDIT,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CancelEditMemory,
                ));
            }),
            bind_target(
                primary_small_button("保存记忆"),
                target_ids::SETTINGS_MEMORY_SAVE,
            )
            .disabled(move || {
                settings.draft_memory_title().get().trim().is_empty()
                    || settings.draft_memory_content().get().trim().is_empty()
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SaveMemory,
                ));
            }),
        ))
        .into_any()
}

pub(super) fn build_memories_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings = store.settings();
    let search_sig = signal(settings.memory_search_query().get_untracked());
    let search_input_ref = node_ref();
    let registered: Arc<Mutex<Option<StableNodeId>>> = Arc::new(Mutex::new(None));
    if let Some(registry) = use_context::<TargetRegistry>() {
        let mount_reg = registry.clone();
        let mount_slot = Arc::clone(&registered);
        on_mount(move |_| {
            if let Some(id) = search_input_ref.get_untracked() {
                mount_reg.register(target_ids::SETTINGS_MEMORY_SEARCH, id);
                if let Ok(mut guard) = mount_slot.lock() {
                    *guard = Some(id);
                }
            }
        });
        on_cleanup(move || {
            if let Ok(mut guard) = registered.lock()
                && let Some(id) = guard.take()
            {
                registry.unregister(target_ids::SETTINGS_MEMORY_SEARCH, id);
            }
        });
    }

    let filter_bar = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::row(0.0)
                .width(LengthSpec::Px(0.0))
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .with_layout(|layout| {
                    layout.allow_shrink = true;
                }),
        )
        .children(
            search_input(search_sig)
                .node_ref(search_input_ref)
                .accessible_name("搜索长期记忆")
                .placeholder("按标题、内容或标签过滤记忆...")
                .clear_label("清空")
                .on_change(move |next| {
                    if settings.memory_search_query().get_untracked() != next {
                        settings.memory_search_query().set(next);
                    }
                }),
        ),
        bind_target(
            single_line_segmented("筛选作用域").children((
                segmented_option("全部")
                    .selected(move || {
                        let s = settings.memory_scope_filter().get();
                        s.is_empty() || s == "all"
                    })
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SetMemoryFilterScope("all"),
                        ));
                    }),
                segmented_option("全局")
                    .selected(move || settings.memory_scope_filter().get() == "global")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SetMemoryFilterScope("global"),
                        ));
                    }),
                segmented_option("当前项目")
                    .selected(move || settings.memory_scope_filter().get() == "project")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SetMemoryFilterScope("project"),
                        ));
                    }),
                segmented_option("任务")
                    .selected(move || settings.memory_scope_filter().get() == "task")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SetMemoryFilterScope("task"),
                        ));
                    }),
            )),
            target_ids::SETTINGS_MEMORY_FILTER_SCOPE,
        ),
    ));

    let list_section = widget(list_section_column()).children((
        section_header_with_add(
            "已保存的长期记忆",
            "新增记忆",
            target_ids::SETTINGS_MEMORY_NEW,
            SettingsEditor::Memory,
        ),
        filter_bar,
        settings_empty_action_card(
            move || settings.memories().is_empty(),
            "暂无长期记忆",
            "添加后，智能代理将在相关对话中自动检索这些背景信息。",
            "新增记忆",
            SettingsEditor::Memory,
        ),
        when(
            move || {
                if settings.memories().is_empty() {
                    return false;
                }
                let scope_filter = settings.memory_scope_filter().get();
                let active_project = shell.active_project_id().get();
                let active_ids = settings.active_project_memory_ids().get();
                let q = settings.memory_search_query().get();
                let trimmed = q.trim().to_ascii_lowercase();
                !settings.memories().get().iter().any(|row| {
                    if scope_filter == "global" && row.scope != "global" {
                        return false;
                    }
                    if scope_filter == "project"
                        && (active_project.trim().is_empty()
                            || !active_ids.iter().any(|id| id == &row.id))
                    {
                        return false;
                    }
                    if scope_filter == "task" && row.scope != "task" {
                        return false;
                    }
                    trimmed.is_empty()
                        || row.title.to_ascii_lowercase().contains(&trimmed)
                        || row.content.to_ascii_lowercase().contains(&trimmed)
                        || row.tags_text.to_ascii_lowercase().contains(&trimmed)
                })
            },
            move || {
                widget(surface_item_card(SpacingStep::Sm)).children((
                    widget(settings_item_header()).children((
                        text("没有符合筛选条件的记忆").foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        bind_target(
                            subtle_small_button("清空筛选"),
                            target_ids::SETTINGS_MEMORY_CLEAR_FILTER,
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            search_sig.set(String::new());
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetMemoryFilterScope("all"),
                            ));
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::SetMemorySearchQuery(String::new()),
                            ));
                        }),
                    )),
                    text("尝试切换作用域筛选或清空搜索关键词。")
                        .foreground(Some(SemanticColorRole::Muted)),
                ))
            },
        ),
        settings
            .memories()
            .keyed(|row| row.id.clone())
            .each(move |row| {
                let id_val = row.id().get_untracked();
                let filter_id = id_val.clone();
                let edit_id = id_val.clone();
                let delete_id = id_val.clone();
                let edit_target = format!("{}{}", target_ids::SETTINGS_MEMORY_EDIT_PREFIX, id_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_MEMORY_DELETE_PREFIX, id_val);

                widget(surface_item_card(SpacingStep::Xs))
                    .visible(move || {
                        let scope_filter = settings.memory_scope_filter().get();
                        if scope_filter == "global" && row.scope().get() != "global" {
                            return false;
                        }
                        if scope_filter == "project" {
                            if shell.active_project_id().get().trim().is_empty() {
                                return false;
                            }
                            let in_active_project = settings
                                .active_project_memory_ids()
                                .with(|ids| ids.iter().any(|id| id == &filter_id));
                            if !in_active_project {
                                return false;
                            }
                        }
                        if scope_filter == "task" && row.scope().get() != "task" {
                            return false;
                        }
                        let q = settings.memory_search_query().get();
                        let trimmed = q.trim().to_ascii_lowercase();
                        if trimmed.is_empty() {
                            return true;
                        }
                        row.title().get().to_ascii_lowercase().contains(&trimmed)
                            || row.content().get().to_ascii_lowercase().contains(&trimmed)
                            || row
                                .tags_text()
                                .get()
                                .to_ascii_lowercase()
                                .contains(&trimmed)
                    })
                    .children((
                        widget(settings_item_header()).children((
                            truncating_text(row.title()).foreground(Some(SemanticColorRole::Text)),
                            widget(Stack::spacer()),
                            reactive_tag(move || scope_label_zh(&row.scope().get()).to_owned()),
                            reactive_tag(move || {
                                memory_source_label_zh(&row.source().get()).to_owned()
                            }),
                        )),
                        text(row.content()).foreground(Some(SemanticColorRole::Muted)),
                        when(
                            move || !row.tags_text().get().is_empty(),
                            move || {
                                text(move || format!("标签：{}", row.tags_text().get()))
                                    .foreground(Some(SemanticColorRole::Muted))
                            },
                        ),
                        widget(settings_row_actions_bar()).children((
                            bind_target_dynamic(subtle_small_button("编辑"), edit_target).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        SettingsMsg::EditMemory(edit_id.clone()),
                                    ));
                                },
                            ),
                            bind_target_dynamic(danger_small_button("删除"), delete_target).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::RequestConfirm(
                                            PendingConfirmAction::DeleteMemory(delete_id.clone()),
                                        ),
                                    ));
                                },
                            ),
                        )),
                    ))
            }),
    ));

    widget(settings_section_column()).children(list_section)
}

pub(super) fn build_automation_editor_body(store: Store<WorkbenchStore>) -> AnyView {
    let shell = store.shell();
    let settings = store.settings();
    let schedule_pills = bind_target(
        single_line_segmented("调度模式").children((
            segmented_option("固定间隔")
                .selected(move || settings.draft_automation_schedule_kind().get() != "cron")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftAutomationScheduleKind("interval"),
                    ));
                }),
            segmented_option("Cron 表达式")
                .selected(move || settings.draft_automation_schedule_kind().get() == "cron")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftAutomationScheduleKind("cron"),
                    ));
                }),
        )),
        target_ids::SETTINGS_AUTOMATION_SCHEDULE_KIND,
    );
    let permission_select = bind_target(
        select()
            .label("执行权限模式")
            .options(vec![
                SelectOption::new("ask", "每次确认"),
                SelectOption::new("full", "自动编辑"),
                SelectOption::new("bypass", "自动放行"),
                SelectOption::new("read_only", "仅只读"),
            ])
            .value(move || {
                let mode = settings.draft_automation_permission_mode().get();
                if mode.is_empty() {
                    Some(Arc::from("ask"))
                } else {
                    Some(Arc::from(mode))
                }
            })
            .on_cx(|_, ev: &SelectChanged, cx| {
                let mode = match ev.value.as_ref() {
                    "full" => "full",
                    "bypass" => "bypass",
                    "read_only" => "read_only",
                    _ => "ask",
                };
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SetDraftAutomationPermissionMode(mode),
                ));
            }),
        target_ids::SETTINGS_AUTOMATION_PERMISSION,
    );
    let project_select = bind_target(
        select()
            .label("目标项目")
            .bind(move |s| {
                let mut options = vec![SelectOption::new("", "跟随当前项目")];
                for p in shell.projects().get() {
                    options.push(SelectOption::new(p.id.clone(), p.name.clone()));
                }
                if s.options != options {
                    s.options = options;
                }
            })
            .value(move || Some(Arc::from(settings.draft_automation_project_id().get())))
            .on_cx(|_, ev: &SelectChanged, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SetDraftAutomationProject(ev.value.to_string()),
                ));
            }),
        target_ids::SETTINGS_AUTOMATION_PROJECT,
    );

    drawer_form_section(
        None,
        vec![
            settings_row("任务名称")
                .stacked(true)
                .control(bind_target(
                    text_input()
                        .placeholder("如 每日构建与测试巡检")
                        .model(settings.draft_automation_name()),
                    target_ids::SETTINGS_AUTOMATION_NAME,
                ))
                .into_any(),
            settings_row("执行指令")
                .stacked(true)
                .control(bind_target(
                    widget(TextArea::new("").auto_grow(3, 8))
                        .placeholder("输入定时触发时交给代理执行的指令")
                        .model(settings.draft_automation_prompt()),
                    target_ids::SETTINGS_AUTOMATION_PROMPT,
                ))
                .into_any(),
            settings_row("调度方式")
                .control(schedule_pills)
                .into_any(),
            when(
                move || settings.draft_automation_schedule_kind().get() != "cron",
                move || {
                    settings_row("执行间隔（秒）")
                        .stacked(true)
                        .error(move || {
                            if settings.draft_automation_schedule_kind().get() == "cron" {
                                return None;
                            }
                            let raw = settings.draft_automation_interval_secs().get();
                            let trimmed = raw.trim();
                            if trimmed.is_empty() {
                                return None;
                            }
                            match trimmed.parse::<u64>() {
                                Ok(v) if v >= 60 => None,
                                _ => Some(Arc::from("执行间隔必须为不少于 60 的整数秒")),
                            }
                        })
                        .control(
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xxs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                bind_target(
                                    text_input()
                                        .placeholder("如 300（5 分钟）或 3600（1 小时）")
                                        .model(settings.draft_automation_interval_secs())
                                        .bind(move |inp| {
                                            if settings.draft_automation_schedule_kind().get()
                                                == "cron"
                                            {
                                                inp.invalid = false;
                                                return;
                                            }
                                            let raw =
                                                settings.draft_automation_interval_secs().get();
                                            let trimmed = raw.trim();
                                            inp.invalid = !trimmed.is_empty()
                                                && !trimmed.parse::<u64>().is_ok_and(|v| v >= 60);
                                        }),
                                    target_ids::SETTINGS_AUTOMATION_INTERVAL,
                                ),
                                text(move || {
                                    format_interval_preview_zh(
                                        &settings.draft_automation_interval_secs().get(),
                                    )
                                })
                                .foreground(Some(SemanticColorRole::Muted)),
                            )),
                        )
                },
            )
            .into_any(),
            when(
                move || settings.draft_automation_schedule_kind().get() == "cron",
                move || {
                    settings_row("Cron 表达式")
                        .hint(format!(
                            "5 段标准 Cron（分 时 日 月 周），如 0 9 * * 1-5 · 当前系统时区：{}",
                            local_timezone_hint_label()
                        ))
                        .stacked(true)
                        .error(move || {
                            if settings.draft_automation_schedule_kind().get() != "cron" {
                                return None;
                            }
                            let raw = settings.draft_automation_cron_expr().get();
                            let trimmed = raw.trim();
                            (!trimmed.is_empty() && trimmed.split_whitespace().count() != 5)
                                .then(|| Arc::from("Cron 表达式需包含 5 个空格分隔字段"))
                        })
                        .control(bind_target(
                            text_input()
                                .placeholder("如 0 9 * * 1-5")
                                .model(settings.draft_automation_cron_expr())
                                .bind(move |inp| {
                                    if settings.draft_automation_schedule_kind().get() != "cron" {
                                        inp.invalid = false;
                                        return;
                                    }
                                    let raw = settings.draft_automation_cron_expr().get();
                                    let trimmed = raw.trim();
                                    inp.invalid = !trimmed.is_empty()
                                        && trimmed.split_whitespace().count() != 5;
                                }),
                            target_ids::SETTINGS_AUTOMATION_CRON,
                        ))
                },
            )
            .into_any(),
            when(
                move || settings.draft_automation_schedule_kind().get() == "cron",
                move || {
                    settings_row("调度时区（可选）")
                        .hint(format!(
                            "留空使用本机时区（{}），或输入 UTC、+08:00、-05:00",
                            local_timezone_hint_label()
                        ))
                        .stacked(true)
                        .error(move || {
                            if settings.draft_automation_schedule_kind().get() != "cron" {
                                return None;
                            }
                            validate_cron_timezone_error(
                                &settings.draft_automation_timezone().get(),
                            )
                            .map(Arc::from)
                        })
                        .control(
                            widget(
                                Stack::row(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .align(AlignSpec::Center)
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                bind_target(
                                    text_input()
                                        .placeholder(format!(
                                            "留空使用本机时区 ({})",
                                            local_timezone_hint_label()
                                        ))
                                        .model(settings.draft_automation_timezone())
                                        .bind(move |inp| {
                                            if settings.draft_automation_schedule_kind().get()
                                                != "cron"
                                            {
                                                inp.invalid = false;
                                                return;
                                            }
                                            inp.invalid = validate_cron_timezone_error(
                                                &settings.draft_automation_timezone().get(),
                                            )
                                            .is_some();
                                        }),
                                    target_ids::SETTINGS_AUTOMATION_TIMEZONE,
                                )
                                .flex_grow(1.0)
                                .flex_shrink(1.0)
                                .min_width(LengthSpec::Px(0.0)),
                                when(
                                    move || {
                                        !settings
                                            .draft_automation_timezone()
                                            .get()
                                            .trim()
                                            .is_empty()
                                    },
                                    || {
                                        bind_target(
                                            subtle_small_button("恢复本机时区").on_cx(
                                                |_, _: &Activate, cx| {
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            SettingsMsg::ClearDraftAutomationTimezone,
                                                        ),
                                                    );
                                                },
                                            ),
                                            target_ids::SETTINGS_AUTOMATION_TIMEZONE_CLEAR,
                                        )
                                    },
                                ),
                            )),
                        )
                },
            )
            .into_any(),
            settings_row("目标项目").control(project_select).into_any(),
            settings_row("权限模式").control(permission_select).into_any(),
            settings_row("单次运行费用上限（美元，可选）")
                .stacked(true)
                .error(move || {
                    parse_cost_limit_cents(&settings.draft_automation_cost_limit().get())
                        .is_err()
                        .then(|| Arc::from("请输入大于 0 的金额"))
                })
                .control(bind_target(
                    text_input()
                        .placeholder("留空表示不限制，如 2.50")
                        .model(settings.draft_automation_cost_limit())
                        .bind(move |inp| {
                            inp.invalid = parse_cost_limit_cents(
                                &settings.draft_automation_cost_limit().get(),
                            )
                            .is_err();
                        }),
                    target_ids::SETTINGS_AUTOMATION_COST_LIMIT,
                ))
                .into_any(),
        ],
    )
}

pub(super) fn build_automation_editor_footer(store: Store<WorkbenchStore>) -> AnyView {
    let settings = store.settings();
    widget(super::settings_footer_bar())
        .children((
            bind_target(
                ghost_small_button("取消"),
                target_ids::SETTINGS_AUTOMATION_CANCEL_EDIT,
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::CancelEditAutomation,
                ));
            }),
            bind_target(
                primary_small_button("保存定时任务"),
                target_ids::SETTINGS_AUTOMATION_SAVE,
            )
            .disabled(move || {
                let schedule_ok = if settings.draft_automation_schedule_kind().get() == "cron" {
                    settings
                        .draft_automation_cron_expr()
                        .get()
                        .split_whitespace()
                        .count()
                        == 5
                        && validate_cron_timezone_error(&settings.draft_automation_timezone().get())
                            .is_none()
                } else {
                    settings
                        .draft_automation_interval_secs()
                        .get()
                        .trim()
                        .parse::<u64>()
                        .is_ok_and(|v| v >= 60)
                };
                settings.draft_automation_name().get().trim().is_empty()
                    || settings.draft_automation_prompt().get().trim().is_empty()
                    || !schedule_ok
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    SettingsMsg::SaveAutomation,
                ));
            }),
        ))
        .into_any()
}

pub(super) fn build_automations_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let list_section = widget(list_section_column()).children((
        section_header_with_add(
            "定时任务列表",
            "新增定时任务",
            target_ids::SETTINGS_AUTOMATION_NEW,
            SettingsEditor::Automation,
        ),
        settings_empty_action_card(
            move || settings.automations().is_empty(),
            "暂无定时任务",
            "可创建周期性巡检、汇总或检查任务。",
            "新增定时任务",
            SettingsEditor::Automation,
        ),
        settings
            .automations()
            .keyed(|row| row.id.clone())
            .each(move |row| {
                let id_val = row.id().get_untracked();
                let toggle_id = id_val.clone();
                let run_id = id_val.clone();
                let run_check_id = id_val.clone();
                let edit_id = id_val.clone();
                let delete_id = id_val.clone();

                let toggle_target = format!(
                    "{}{}",
                    target_ids::SETTINGS_AUTOMATION_TOGGLE_PREFIX,
                    id_val
                );
                let run_target =
                    format!("{}{}", target_ids::SETTINGS_AUTOMATION_RUN_PREFIX, id_val);
                let edit_target =
                    format!("{}{}", target_ids::SETTINGS_AUTOMATION_EDIT_PREFIX, id_val);
                let delete_target = format!(
                    "{}{}",
                    target_ids::SETTINGS_AUTOMATION_DELETE_PREFIX,
                    id_val
                );

                let schedule_id = id_val.clone();
                widget(surface_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        truncating_text(row.name()).foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        reactive_tag(move || {
                            if let Some(label) = settings
                                .automation_schedules()
                                .with(|m| m.get(&schedule_id).cloned())
                                && !label.is_empty()
                            {
                                return label;
                            }
                            format_interval_zh(row.interval_secs().get())
                        }),
                        when(
                            move || !row.timezone().get().trim().is_empty(),
                            move || reactive_tag(move || row.timezone().get()),
                        ),
                        status_badge(move || {
                            if row.enabled().get() {
                                Arc::from("运行中")
                            } else {
                                Arc::from("已暂停")
                            }
                        })
                        .tone(move || {
                            if row.enabled().get() {
                                StatusTone::Success
                            } else {
                                StatusTone::Neutral
                            }
                        })
                        .compact(true),
                    )),
                    text(row.prompt()).foreground(Some(SemanticColorRole::Muted)),
                    when(
                        move || !row.last_run_label().get().is_empty(),
                        move || {
                            text(row.last_run_label()).foreground(Some(SemanticColorRole::Muted))
                        },
                    ),
                    widget(settings_row_actions_bar()).children((
                        bind_target_dynamic(
                            widget(
                                Button::new("")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .label(move || {
                                if row.enabled().get() {
                                    String::from("暂停")
                                } else {
                                    String::from("启用")
                                }
                            }),
                            toggle_target,
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                SettingsMsg::ToggleAutomation {
                                    id: toggle_id.clone(),
                                    enabled: !row.enabled().get_untracked(),
                                },
                            ));
                        }),
                        bind_target_dynamic(subtle_small_button("立即运行"), run_target)
                            .disabled(move || {
                                settings.running_automation_id().get() == run_check_id
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::RunAutomationNow(run_id.clone()),
                                ));
                            }),
                        bind_target_dynamic(subtle_small_button("编辑"), edit_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::EditAutomation(edit_id.clone()),
                                ));
                            },
                        ),
                        bind_target_dynamic(danger_small_button("删除"), delete_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(
                                        PendingConfirmAction::DeleteAutomation(delete_id.clone()),
                                    ),
                                ));
                            },
                        ),
                    )),
                ))
            }),
    ));

    let runs_section = when(
        move || !settings.automation_runs().is_empty(),
        move || {
            widget(list_section_column()).children((
                section_heading("最近执行记录"),
                settings
                    .automation_runs()
                    .keyed(|run| run.run_id.clone())
                    .each(move |run| {
                        let run_id_for_task = run.run_id().get_untracked();
                        let run_id_for_btn = run_id_for_task.clone();
                        let open_task_target = format!(
                            "{}{}",
                            target_ids::SETTINGS_AUTOMATION_RUN_OPEN_TASK_PREFIX,
                            run_id_for_task
                        );
                        widget(surface_item_card(SpacingStep::Xs)).children((
                            widget(settings_item_header()).children((
                                text(move || {
                                    let aid = run.automation_id().get();
                                    settings
                                        .automations()
                                        .get()
                                        .into_iter()
                                        .find(|item| item.id == aid)
                                        .map(|item| item.name)
                                        .unwrap_or(aid)
                                })
                                .foreground(Some(SemanticColorRole::Text)),
                                widget(Stack::spacer()),
                                when(
                                    move || !run.started_at_label().get().is_empty(),
                                    move || {
                                        nowrap_text(run.started_at_label())
                                            .foreground(Some(SemanticColorRole::Muted))
                                    },
                                ),
                                status_badge(move || {
                                    let raw = run.status().get();
                                    let (label, _) = automation_run_status_display(&raw);
                                    Arc::<str>::from(label)
                                })
                                .tone(move || automation_run_status_display(&run.status().get()).1)
                                .compact(true),
                            )),
                            text(move || {
                                let err = run.error().get();
                                if err.is_empty() {
                                    run.summary().get()
                                } else {
                                    err
                                }
                            })
                            .foreground(Some(SemanticColorRole::Muted)),
                            when(
                                move || {
                                    settings.automation_run_tasks().with(|m| {
                                        m.get(&run_id_for_task).is_some_and(|t| !t.is_empty())
                                    })
                                },
                                move || {
                                    let lookup_id = run_id_for_btn.clone();
                                    widget(settings_row_actions_bar()).children(
                                        bind_target_dynamic(
                                            subtle_small_button("查看会话"),
                                            open_task_target.clone(),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                if let Some(task_id) = settings
                                                    .automation_run_tasks()
                                                    .with(|m| m.get(&lookup_id).cloned())
                                                    && !task_id.is_empty()
                                                {
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            SettingsMsg::OpenAutomationRunTask(
                                                                task_id,
                                                            ),
                                                        ),
                                                    );
                                                }
                                            },
                                        ),
                                    )
                                },
                            ),
                        ))
                    }),
            ))
        },
    );

    widget(settings_section_column()).children((list_section, runs_section))
}
