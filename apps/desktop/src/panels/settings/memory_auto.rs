use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, dynamic, group_row_on_line, segmented, segmented_option,
    settings_group, settings_row, status_badge, text, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, Button, ControlSize, SegmentedOptionChosen, SemanticColorRole, Stack, StatusTone,
    TextArea,
};
use nana_ui::theme::SpacingStep;

use crate::messages::{PendingConfirmAction, SettingsMsg, ShellMsg};
use crate::panels::outlined_item_card;
use crate::store::{
    AutomationItemRowStoreFields, AutomationRunRowStoreFields, MemoryItemRowStoreFields,
    SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

use super::{
    danger_small_button, list_section_column, reactive_tag, scope_label_zh, section_heading,
    settings_empty_card, settings_form_footer, settings_item_header, settings_row_actions_bar,
    settings_section_column, subtle_small_button,
};

fn automation_run_status_display(raw: &str) -> (&'static str, StatusTone) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "已完成" | "succeeded" | "completed" => ("已完成", StatusTone::Success),
        "失败" | "failed" => ("失败", StatusTone::Danger),
        "等待审批" | "等待中" | "waiting" => ("等待审批", StatusTone::Warning),
        "已取消" | "cancelled" | "canceled" => ("已取消", StatusTone::Warning),
        "运行中" | "running" => ("运行中", StatusTone::Info),
        "排队中" | "queued" => ("排队中", StatusTone::Neutral),
        _ => ("已记录", StatusTone::Neutral),
    }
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

pub(super) fn build_memories_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings = store.settings();
    let form_card = dynamic(
        move || !settings.draft_editing_memory_id().get().trim().is_empty(),
        move |is_editing| {
            let is_editing = *is_editing;
            let scope_pills = bind_target(
                segmented().label("作用域").children((
                    segmented_option("全局")
                        .selected(move || settings.draft_memory_scope().get() != "project")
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
                )),
                target_ids::SETTINGS_MEMORY_SCOPE,
            );

            settings_group(
                Some(String::from(if is_editing {
                    "编辑长期记忆"
                } else {
                    "新增长期记忆"
                })),
                vec![
                    group_row_on_line(
                        settings_row("作用域")
                            .hint("项目级记忆仅在打开对应项目时生效")
                            .control(scope_pills),
                    ),
                    group_row_on_line(
                        settings_row("标题").stacked(true).control(bind_target(
                            text_input()
                                .placeholder("简短摘要标题")
                                .model(settings.draft_memory_title()),
                            target_ids::SETTINGS_MEMORY_TITLE,
                        )),
                    ),
                    group_row_on_line(
                        settings_row("记忆内容").stacked(true).control(bind_target(
                            widget(TextArea::new("").auto_grow(2, 5))
                                .placeholder("记录偏好规范、项目约束或重要决策")
                                .model(settings.draft_memory_content()),
                            target_ids::SETTINGS_MEMORY_CONTENT,
                        )),
                    ),
                    group_row_on_line(
                        settings_row("标签（可选）")
                            .stacked(true)
                            .control(bind_target(
                                text_input()
                                    .placeholder("多个标签以逗号分隔，如 代码规范, 架构")
                                    .model(settings.draft_memory_tags()),
                                target_ids::SETTINGS_MEMORY_TAGS,
                            )),
                    ),
                ],
            )
            .footer(settings_form_footer(
                is_editing,
                target_ids::SETTINGS_MEMORY_CANCEL_EDIT,
                || SettingsMsg::CancelEditMemory.into(),
                target_ids::SETTINGS_MEMORY_SAVE,
                "保存记忆",
                move || {
                    settings.draft_memory_title().get().trim().is_empty()
                        || settings.draft_memory_content().get().trim().is_empty()
                },
                || SettingsMsg::SaveMemory.into(),
            ))
        },
    );

    let list_section = widget(list_section_column()).children((
        section_heading("已保存的长期记忆"),
        settings_empty_card(
            move || settings.memories().is_empty(),
            "暂无长期记忆",
            "在上方添加后，智能代理将在相关对话中自动检索这些背景信息。",
        ),
        settings.memories().keyed(|row| row.id.clone()).each(|row| {
            let id_val = row.id().get_untracked();
            let edit_id = id_val.clone();
            let delete_id = id_val.clone();
            let edit_target = format!("{}{}", target_ids::SETTINGS_MEMORY_EDIT_PREFIX, id_val);
            let delete_target = format!("{}{}", target_ids::SETTINGS_MEMORY_DELETE_PREFIX, id_val);

            widget(outlined_item_card(SpacingStep::Xs)).children((
                widget(settings_item_header()).children((
                    text(row.title()).foreground(Some(SemanticColorRole::Text)),
                    widget(Stack::spacer()),
                    reactive_tag(move || scope_label_zh(&row.scope().get()).to_owned()),
                    reactive_tag(move || memory_source_label_zh(&row.source().get()).to_owned()),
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
                                ShellMsg::RequestConfirm(PendingConfirmAction::DeleteMemory(
                                    delete_id.clone(),
                                )),
                            ));
                        },
                    ),
                )),
            ))
        }),
    ));

    widget(settings_section_column()).children((form_card, list_section))
}

pub(super) fn build_automations_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let form_card = dynamic(
        move || {
            !settings
                .draft_editing_automation_id()
                .get()
                .trim()
                .is_empty()
        },
        move |is_editing| {
            let is_editing = *is_editing;
            settings_group(
                Some(String::from(if is_editing {
                    "编辑定时任务"
                } else {
                    "新增定时任务"
                })),
                vec![
                    group_row_on_line(
                        settings_row("任务名称").stacked(true).control(bind_target(
                            text_input()
                                .placeholder("如 每日构建与测试巡检")
                                .model(settings.draft_automation_name()),
                            target_ids::SETTINGS_AUTOMATION_NAME,
                        )),
                    ),
                    group_row_on_line(
                        settings_row("执行指令").stacked(true).control(bind_target(
                            widget(TextArea::new("").auto_grow(2, 5))
                                .placeholder("输入定时触发时交给代理执行的指令")
                                .model(settings.draft_automation_prompt()),
                            target_ids::SETTINGS_AUTOMATION_PROMPT,
                        )),
                    ),
                    group_row_on_line(
                        settings_row("执行间隔（秒）")
                            .stacked(true)
                            .error(move || {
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
                                        .min_width(nana_ui::runtime::LengthSpec::Px(0.0)),
                                )
                                .children((
                                    bind_target(
                                        text_input()
                                            .placeholder("如 300（5 分钟）或 3600（1 小时）")
                                            .model(settings.draft_automation_interval_secs()),
                                        target_ids::SETTINGS_AUTOMATION_INTERVAL,
                                    ),
                                    text(move || {
                                        format_interval_preview_zh(
                                            &settings.draft_automation_interval_secs().get(),
                                        )
                                    })
                                    .foreground(Some(SemanticColorRole::Muted)),
                                )),
                            ),
                    ),
                ],
            )
            .footer(settings_form_footer(
                is_editing,
                target_ids::SETTINGS_AUTOMATION_CANCEL_EDIT,
                || SettingsMsg::CancelEditAutomation.into(),
                target_ids::SETTINGS_AUTOMATION_SAVE,
                "保存定时任务",
                move || {
                    let valid_interval = settings
                        .draft_automation_interval_secs()
                        .get()
                        .trim()
                        .parse::<u64>()
                        .is_ok_and(|v| v >= 60);
                    settings.draft_automation_name().get().trim().is_empty()
                        || settings.draft_automation_prompt().get().trim().is_empty()
                        || !valid_interval
                },
                || SettingsMsg::SaveAutomation.into(),
            ))
        },
    );

    let list_section = widget(list_section_column()).children((
        section_heading("定时任务列表"),
        settings_empty_card(
            move || settings.automations().is_empty(),
            "暂无定时任务",
            "可在上方创建周期性巡检、汇总或检查任务。",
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

                widget(outlined_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        text(row.name()).foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        reactive_tag(move || format_interval_zh(row.interval_secs().get())),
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
                        widget(outlined_item_card(SpacingStep::Xs)).children((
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
                                        text(run.started_at_label())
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
                        ))
                    }),
            ))
        },
    );

    widget(settings_section_column()).children((form_card, list_section, runs_section))
}
