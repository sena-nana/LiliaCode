use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, SettingsRowElExt, Store, StoreList, StorePath, callout, dynamic, group_row_on_line,
    settings_group, settings_row, status_badge, switch, text, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, BrowseRequested, LengthSpec, PathField, QrCode, SemanticColorRole, Stack,
    StatusTone, TextChanged, ToggleChanged,
};
use nana_ui::theme::{SpacingRole, SpacingStep};

use crate::messages::{
    DesktopMessage, PendingConfirmAction, SettingsMsg, ShellMsg, WorkplaceMsg, WorktreeEnd,
};
use crate::panels::{nowrap_text, reason_when, surface_item_card, truncating_text};
use crate::store::{
    ComposerStoreStoreFields, ContextProviderRowStoreFields, ConversationStoreStoreFields,
    MigrationRunRowStoreFields, PromptLayerRowStoreFields, RemoteDeviceRowStoreFields,
    RuntimeScopeRowStoreFields, RuntimeToolRowStoreFields, SettingsStoreStoreFields,
    ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, format_bytes, mode_label_zh,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

use super::{
    danger_small_button, list_section_column, primary_small_button, reactive_tag, section_heading,
    settings_empty_card, settings_footer_bar, settings_item_header, settings_section_column,
    subtle_small_button,
};

fn remote_state_label_zh(state: &str) -> &'static str {
    match state {
        "disabled" => "未启用",
        "pairing" => "配对中",
        "ready" => "就绪",
        _ => "未知状态",
    }
}

fn format_unix_ms_relative(ts_ms: u64) -> String {
    if ts_ms == 0 {
        return String::from("未记录");
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if now_ms < ts_ms {
        return String::from("刚刚");
    }
    let secs = (now_ms - ts_ms) / 1_000;
    if secs < 60 {
        String::from("刚刚")
    } else if secs < 3_600 {
        format!("{} 分钟前", secs / 60)
    } else if secs < 86_400 {
        format!("{} 小时前", secs / 3_600)
    } else {
        format!("{} 天前", secs / 86_400)
    }
}

pub(super) fn build_remote_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings = store.settings();
    let host_card = settings_group(
        Some(String::from("远程主机控制")),
        vec![
            group_row_on_line(
                settings_row("远程访问")
                    .hint("允许已配对移动端连接并查看任务进度")
                    .control(
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Sm)
                                .align(AlignSpec::Center),
                        )
                        .children((
                            status_badge(move || {
                                if shell.remote_host_enabled().get() {
                                    Arc::from("已启用")
                                } else {
                                    Arc::from("已停用")
                                }
                            })
                            .tone(move || {
                                if shell.remote_host_enabled().get() {
                                    StatusTone::Success
                                } else {
                                    StatusTone::Neutral
                                }
                            })
                            .compact(true),
                            bind_target(
                                switch("")
                                    .checked(move || shell.remote_host_enabled().get())
                                    .on_cx(move |_, ev: &ToggleChanged, cx| {
                                        if ev.checked != shell.remote_host_enabled().get_untracked()
                                        {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ShellMsg::RemoteToggleHost,
                                                ),
                                            );
                                        }
                                    }),
                                target_ids::SETTINGS_REMOTE_TOGGLE,
                            ),
                        )),
                    ),
            ),
            group_row_on_line(
                settings_row("保持系统唤醒")
                    .hint("远程连接期间阻止计算机自动休眠")
                    .control(bind_target(
                        switch("")
                            .checked(move || shell.remote_keep_awake().get())
                            .on_cx(move |_, ev: &ToggleChanged, cx| {
                                if ev.checked != shell.remote_keep_awake().get_untracked() {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::RemoteToggleKeepAwake,
                                    ));
                                }
                            }),
                        target_ids::SETTINGS_REMOTE_KEEP_AWAKE,
                    )),
            ),
            group_row_on_line(
                settings_row("验证设备请求")
                    .hint("拒绝无法确认来自已配对设备的请求")
                    .control(bind_target(
                        switch("")
                            .checked(move || settings.remote_require_hmac().get())
                            .on_cx(move |_, ev: &ToggleChanged, cx| {
                                if ev.checked != settings.remote_require_hmac().get_untracked() {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        SettingsMsg::RemoteToggleRequireHmac,
                                    ));
                                }
                            }),
                        target_ids::SETTINGS_REMOTE_REQUIRE_HMAC,
                    )),
            ),
            group_row_on_line(
                settings_row("连接状态").control(
                    text(move || {
                        String::from(remote_state_label_zh(&shell.remote_state_label().get()))
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
            group_row_on_line(
                settings_row("主机名称")
                    .hint("在移动客户端配对列表与通知中显示的本机名称")
                    .stacked(true)
                    .control(
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingRole::Buttons)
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
                                    .with_layout(|l| {
                                        l.allow_shrink = true;
                                    }),
                            )
                            .children(bind_target(
                                text_input()
                                    .placeholder("输入主机名称（如 Lilia PC）")
                                    .model(settings.draft_remote_pc_name()),
                                target_ids::SETTINGS_REMOTE_PC_NAME_INPUT,
                            )),
                            bind_target(
                                subtle_small_button("保存名称"),
                                target_ids::SETTINGS_REMOTE_PC_NAME_SAVE,
                            )
                            .disabled(move || {
                                settings.draft_remote_pc_name().get().trim().is_empty()
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SaveRemotePcName,
                                ));
                            }),
                        )),
                    ),
            ),
            group_row_on_line(
                settings_row("固定服务端口")
                    .hint(move || {
                        Some(Arc::from(format!(
                            "当前配置端口：{}（1~65535，下次启动远控服务生效）",
                            settings.remote_configured_port().get()
                        )))
                    })
                    .stacked(true)
                    .error(move || {
                        let raw = settings.draft_remote_port().get();
                        let trimmed = raw.trim();
                        (!trimmed.is_empty() && !trimmed.parse::<u16>().is_ok_and(|p| p > 0))
                            .then(|| Arc::from("端口必须为 1 到 65535 之间的整数"))
                    })
                    .control(
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingRole::Buttons)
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
                                    .with_layout(|l| {
                                        l.allow_shrink = true;
                                    }),
                            )
                            .children(bind_target(
                                text_input()
                                    .placeholder("默认 41478")
                                    .model(settings.draft_remote_port())
                                    .bind(move |inp| {
                                        let raw = settings.draft_remote_port().get();
                                        let trimmed = raw.trim();
                                        inp.invalid = !trimmed.is_empty()
                                            && !trimmed.parse::<u16>().is_ok_and(|p| p > 0);
                                    }),
                                target_ids::SETTINGS_REMOTE_PORT_INPUT,
                            )),
                            bind_target(
                                subtle_small_button("保存端口"),
                                target_ids::SETTINGS_REMOTE_PORT_SAVE,
                            )
                            .disabled(move || {
                                !settings
                                    .draft_remote_port()
                                    .get()
                                    .trim()
                                    .parse::<u16>()
                                    .is_ok_and(|p| p > 0)
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::SaveRemotePort,
                                ));
                            }),
                        )),
                    ),
            ),
        ],
    );

    let pairing_qr = dynamic(
        move || shell.remote_pairing_uri().get(),
        |uri| {
            if uri.is_empty() {
                ().into_any()
            } else {
                let qr_view = match QrCode::encode(uri.as_bytes(), QrCode::DEFAULT_SIZE) {
                    Ok(qr) => widget(qr.label("远程配对二维码")).into_any(),
                    Err(_) => callout(
                        tabler::ALERT_TRIANGLE,
                        StatusTone::Warning,
                        "无法生成二维码",
                    )
                    .quiet()
                    .into_any(),
                };
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xs)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    qr_view,
                    text(uri.clone()).foreground(Some(SemanticColorRole::Muted)),
                ))
                .into_any()
            }
        },
    );

    let pairing_card = settings_group(
        Some(String::from("设备配对")),
        vec![group_row_on_line(
            settings_row("扫码配对")
                .hint("生成一次性配对二维码以连接移动客户端")
                .stacked(true)
                .control(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingRole::Buttons)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            bind_target(
                                primary_small_button("开始配对"),
                                target_ids::SETTINGS_REMOTE_START_PAIRING,
                            )
                            .disabled(move || {
                                !shell.remote_host_enabled().get()
                                    || !shell.remote_pairing_uri().get().is_empty()
                            })
                            .disabled_reason(move || {
                                if !shell.remote_host_enabled().get() {
                                    return Arc::from("先开启远程控制");
                                }
                                let is_pairing = !shell.remote_pairing_uri().get().is_empty();
                                reason_when(is_pairing, "正在等待手机扫码")
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RemoteStartPairing,
                                ));
                            }),
                            bind_target(
                                subtle_small_button("取消配对"),
                                target_ids::SETTINGS_REMOTE_CANCEL_PAIRING,
                            )
                            .disabled(move || shell.remote_pairing_uri().get().is_empty())
                            .disabled_reason(move || {
                                let is_idle = shell.remote_pairing_uri().get().is_empty();
                                reason_when(is_idle, "还没有开始配对")
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RemoteCancelPairing,
                                ));
                            }),
                            bind_target(
                                subtle_small_button("复制配对链接"),
                                target_ids::SETTINGS_REMOTE_COPY_PAIRING_URI,
                            )
                            .disabled(move || shell.remote_pairing_uri().get().is_empty())
                            .disabled_reason(move || {
                                let is_idle = shell.remote_pairing_uri().get().is_empty();
                                reason_when(is_idle, "还没有开始配对")
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::CopyRemotePairingUri,
                                ));
                            }),
                        )),
                        pairing_qr,
                    )),
                ),
        )],
    );

    let devices_section = widget(list_section_column()).children((
        section_heading("已配对设备"),
        settings_empty_card(
            move || shell.remote_devices().is_empty(),
            "暂无已配对设备",
            "点击上方“开始配对”后使用移动端扫码接入。",
        ),
        shell
            .remote_devices()
            .keyed(|device| device.device_id.clone())
            .each(|device| {
                let id_val = device.device_id().get_untracked();
                let revoke_id = id_val.clone();
                let revoke_target =
                    format!("{}{}", target_ids::SETTINGS_REMOTE_REVOKE_PREFIX, id_val);

                widget(surface_item_card(SpacingStep::Xs)).children(
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Sm)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xxs)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            truncating_text(device.device_name())
                                .foreground(Some(SemanticColorRole::Text)),
                            text(move || {
                                let paired =
                                    format_unix_ms_relative(device.paired_at_unix_ms().get());
                                let seen_ms = device.last_seen_unix_ms().get();
                                if seen_ms == 0 {
                                    format!("配对于 {paired} · 尚无活动记录")
                                } else {
                                    format!(
                                        "配对于 {paired} · 最近活跃 {}",
                                        format_unix_ms_relative(seen_ms)
                                    )
                                }
                            })
                            .foreground(Some(SemanticColorRole::Muted)),
                        )),
                        widget(Stack::spacer()),
                        bind_target_dynamic(danger_small_button("撤销"), revoke_target).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(
                                        PendingConfirmAction::RemoteRevokeDevice(revoke_id.clone()),
                                    ),
                                ));
                            },
                        ),
                    )),
                )
            }),
    ));

    widget(settings_section_column()).children((host_card, pairing_card, devices_section))
}

pub(super) fn build_worktrees_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    dynamic(
        move || settings.worktrees().get(),
        |worktrees| {
            let title = Some(String::from("会话的独立工作树"));
            let Some(worktrees) = worktrees else {
                return settings_group(
                    title,
                    vec![group_row_on_line(settings_row("正在计算占用空间…"))],
                )
                .into_any();
            };
            if worktrees.is_empty() {
                return settings_group(
                    title,
                    vec![group_row_on_line(settings_row("没有会话使用独立工作树"))],
                )
                .into_any();
            }
            let rows = worktrees
                .iter()
                .map(|row| {
                    let conversation_id = row.conversation_id.clone();
                    let target = format!(
                        "{}{conversation_id}",
                        target_ids::SETTINGS_WORKTREE_REMOVE_PREFIX
                    );
                    group_row_on_line(
                        settings_row(row.title.clone())
                            .hint(format!("{} · {}", row.branch, format_bytes(row.bytes)))
                            .control(bind_target_dynamic(
                                subtle_small_button("删除工作树…").on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            WorkplaceMsg::EndWorktree {
                                                conversation_id: conversation_id.clone(),
                                                end: WorktreeEnd::Remove,
                                            },
                                        ));
                                    },
                                ),
                                target,
                            )),
                    )
                })
                .collect();
            settings_group(title, rows).into_any()
        },
    )
}

pub(super) fn build_legacy_import_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    let wizard_card = settings_group(
        Some(String::from("旧版数据导入")),
        vec![
            group_row_on_line(
                settings_row("旧版数据库路径")
                    .hint("选择旧版 Lilia 数据库文件，支持先预览条目后再导入当前工作区")
                    .stacked(true)
                    .control(
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingRole::Buttons)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            bind_target(
                                widget(
                                    PathField::new("")
                                        .placeholder("选择或输入旧版数据库路径...")
                                        .label("旧版数据库路径"),
                                )
                                .bind(move |field| {
                                    let next: Arc<str> =
                                        Arc::from(settings.draft_legacy_db_path().get());
                                    if field.value != next {
                                        field.value = next;
                                    }
                                })
                                .on_cx(move |_, event: &TextChanged, cx| {
                                    let next = event.value.to_string();
                                    if settings.draft_legacy_db_path().get_untracked() != next {
                                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(SettingsMsg::SetDraftLegacyDbPath(next)));
                                    }
                                })
                                .on_cx(|_, _: &BrowseRequested, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(SettingsMsg::PickLegacyDbFile));
                                }),
                                target_ids::SETTINGS_IMPORT_PATH,
                            ),
                            bind_target(
                                subtle_small_button("预览导入"),
                                target_ids::SETTINGS_IMPORT_PREVIEW,
                            )
                            .disabled(move || {
                                settings.draft_legacy_db_path().get().trim().is_empty()
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(SettingsMsg::PreviewLegacyImport));
                            }),
                        )),
                    ),
            ),
            group_row_on_line(
                settings_row("导入预览与确认").stacked(true).control(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        when(
                            move || !settings.legacy_preview_ready().get(),
                            || {
                                text("请先选择旧版数据库并点击“预览导入”，核对条目数量后再确认执行。")
                                    .foreground(Some(SemanticColorRole::Muted))
                            },
                        ),
                        when(
                            move || settings.legacy_preview_ready().get(),
                            move || {
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Sm)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children((
                                    callout(
                                        tabler::INFO_CIRCLE,
                                        StatusTone::Info,
                                        move || settings.legacy_preview_summary().get(),
                                    )
                                    .quiet(),
                                    when(
                                        move || !settings.legacy_preview_warnings().get().is_empty(),
                                        move || {
                                            callout(
                                                tabler::ALERT_TRIANGLE,
                                                StatusTone::Warning,
                                                move || settings.legacy_preview_warnings().get(),
                                            )
                                            .quiet()
                                        },
                                    ),
                                    widget(settings_footer_bar()).children(
                                        bind_target(
                                            primary_small_button("确认执行导入"),
                                            target_ids::SETTINGS_IMPORT_EXECUTE,
                                        )
                                        .on_cx(|_, _: &Activate, cx| {
                                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(SettingsMsg::ExecuteLegacyImport));
                                        }),
                                    ),
                                ))
                            },
                        ),
                    )),
                ),
            ),
        ],
    );

    let history_section = widget(list_section_column()).children((
        section_heading("历史导入记录"),
        settings_empty_card(
            move || settings.migration_runs().is_empty(),
            "暂无导入记录",
            "每次执行旧数据导入后都会在此留下可追溯摘要。",
        ),
        settings
            .migration_runs()
            .keyed(|run| run.run_id.clone())
            .each(|run| {
                widget(surface_item_card(SpacingStep::Xs)).children((
                    widget(settings_item_header()).children((
                        truncating_text(move || {
                            nana_ui::path::display_path(run.source_path().get(), false)
                        })
                        .foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        status_badge(move || Arc::<str>::from(run.status().get()))
                            .tone(move || match run.status().get().as_str() {
                                "已完成" => StatusTone::Success,
                                "失败" => StatusTone::Danger,
                                _ => StatusTone::Info,
                            })
                            .compact(true),
                    )),
                    text(move || {
                        let err = run.error().get();
                        if err.is_empty() {
                            run.summary().get()
                        } else {
                            format!("{} · {}", run.summary().get(), err)
                        }
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                ))
            }),
    ));

    widget(settings_section_column()).children((wizard_card, history_section))
}

pub(super) fn build_telemetry_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let settings = store.settings();
    let cache_card = settings_group(
        Some(String::from("上下文缓存统计")),
        vec![
            group_row_on_line(
                settings_row("缓存命中率").control(
                    status_badge(move || Arc::<str>::from(settings.cache_hit_label().get()))
                        .tone(StatusTone::Info)
                        .compact(true),
                ),
            ),
            group_row_on_line(
                settings_row("累计总词元").control(
                    nowrap_text(move || format!("{}", settings.total_tokens().get()))
                        .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
            group_row_on_line(
                settings_row("累计缓存读取词元").control(
                    nowrap_text(move || format!("{}", settings.cache_read_tokens().get()))
                        .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
            group_row_on_line(
                settings_row("累计缓存创建词元").control(
                    nowrap_text(move || format!("{}", settings.cache_creation_tokens().get()))
                        .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
            group_row_on_line(
                settings_row("估算费用").control(
                    nowrap_text(move || {
                        let label = settings.estimated_cost_label().get();
                        if label.is_empty() {
                            String::from("--")
                        } else {
                            label
                        }
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
            group_row_on_line(
                settings_row("上下文占用").control(
                    status_badge(move || {
                        let label = settings.context_utilization_label().get();
                        if label.is_empty() {
                            Arc::from("--")
                        } else {
                            Arc::from(label)
                        }
                    })
                    .tone(move || {
                        let bp = settings.context_utilization_bp().get();
                        if bp >= 8_500 {
                            StatusTone::Warning
                        } else if bp > 0 {
                            StatusTone::Info
                        } else {
                            StatusTone::Neutral
                        }
                    })
                    .compact(true),
                ),
            ),
        ],
    );

    let prompt_card = settings_group(
        Some(String::from("提示词与模型适配")),
        vec![
            group_row_on_line(
                settings_row("生效模型与适配家族").control(
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center),
                    )
                    .children((
                        text(move || {
                            let model = settings.prompt_model_id().get();
                            if model.is_empty() {
                                String::from("--")
                            } else {
                                model
                            }
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                        status_badge(move || {
                            let family = settings.prompt_model_family().get();
                            if family.is_empty() {
                                Arc::from("Universal")
                            } else {
                                Arc::from(family)
                            }
                        })
                        .tone(StatusTone::Info)
                        .compact(true),
                        when(
                            move || settings.prompt_plan_mode_active().get(),
                            || {
                                status_badge("只读规划")
                                    .tone(StatusTone::Warning)
                                    .compact(true)
                            },
                        ),
                    )),
                ),
            ),
            group_row_on_line(
                settings_row("静态前缀与工具开销").control(
                    text(move || {
                        let hash = settings.prompt_prefix_hash().get();
                        let hash_label = if hash.is_empty() { "--" } else { hash.as_str() };
                        format!(
                            "{} 词元 · 工具 {} 词元 · #{}",
                            settings.prompt_prefix_tokens().get(),
                            settings.prompt_tool_tokens().get(),
                            hash_label,
                        )
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
            group_row_on_line(
                settings_row("提示词分层").stacked(true).control(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(super::horizontal_scroll_strip("提示词分层概览")).children(
                            widget(Stack::row(0.0).gap_step(SpacingStep::Xs)).children((
                                when(
                                    move || settings.prompt_layers().is_empty(),
                                    || {
                                        text("暂无分层数据")
                                            .foreground(Some(SemanticColorRole::Muted))
                                    },
                                ),
                                settings
                                    .prompt_layers()
                                    .keyed(|layer| layer.segment_id.clone())
                                    .each(|layer| {
                                        reactive_tag(move || {
                                            let placement = if layer.placement().get() == "Trailing"
                                            {
                                                "动态尾部"
                                            } else {
                                                "静态前缀"
                                            };
                                            format!(
                                                "{} · {} ({} 词元)",
                                                layer.label().get(),
                                                placement,
                                                layer.estimated_tokens().get()
                                            )
                                        })
                                    }),
                            )),
                        ),
                        widget(settings_footer_bar()).children(dynamic(
                            move || settings.prompt_preview_expanded().get(),
                            |expanded| {
                                let label = if *expanded {
                                    "收起分层内容"
                                } else {
                                    "查看分层内容"
                                };
                                bind_target(
                                    subtle_small_button(label),
                                    target_ids::SETTINGS_TELEMETRY_PROMPT_PREVIEW_TOGGLE,
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        SettingsMsg::TogglePromptPreview,
                                    ));
                                })
                            },
                        )),
                        when(
                            move || settings.prompt_preview_expanded().get(),
                            move || {
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xs)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children(
                                    settings
                                        .prompt_layers()
                                        .keyed(|layer| layer.segment_id.clone())
                                        .each(|layer| {
                                            widget(surface_item_card(SpacingStep::Xs)).children((
                                                widget(settings_item_header()).children((
                                                    text(layer.label())
                                                        .foreground(Some(SemanticColorRole::Text)),
                                                    widget(Stack::spacer()),
                                                    status_badge(move || {
                                                        if layer.placement().get() == "Trailing" {
                                                            Arc::from("动态尾部")
                                                        } else {
                                                            Arc::from("静态前缀")
                                                        }
                                                    })
                                                    .tone(move || {
                                                        if layer.placement().get() == "Trailing" {
                                                            StatusTone::Warning
                                                        } else {
                                                            StatusTone::Success
                                                        }
                                                    })
                                                    .compact(true),
                                                    text(move || {
                                                        format!(
                                                            "{} 词元",
                                                            layer.estimated_tokens().get()
                                                        )
                                                    })
                                                    .foreground(Some(SemanticColorRole::Muted)),
                                                )),
                                                text(layer.content())
                                                    .foreground(Some(SemanticColorRole::Muted)),
                                            ))
                                        }),
                                )
                            },
                        ),
                    )),
                ),
            ),
        ],
    );

    let runtime_card = settings_group(
        Some(String::from("运行环境状态")),
        vec![
            group_row_on_line(
                settings_row("当前工作模式").control(
                    status_badge(move || {
                        Arc::<str>::from(mode_label_zh(&conv.composer().active_mode().get()))
                    })
                    .tone(StatusTone::Info)
                    .compact(true),
                ),
            ),
            group_row_on_line(
                settings_row("模型服务状态").control(
                    status_badge(move || {
                        if settings.provider_ready().get() {
                            Arc::from("已就绪")
                        } else {
                            Arc::from("未配置")
                        }
                    })
                    .tone(move || {
                        if settings.provider_ready().get() {
                            StatusTone::Success
                        } else {
                            StatusTone::Warning
                        }
                    })
                    .compact(true),
                ),
            ),
            group_row_on_line(
                settings_row("已挂载能力").control(
                    nowrap_text(move || {
                        format!(
                            "{} 个运行实例 · {} 个工具 · {} 个扩展",
                            settings.runtime_scopes().len(),
                            settings.runtime_tools().len(),
                            settings.user_plugins().len()
                        )
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                ),
            ),
        ],
    );

    let scopes_section = widget(list_section_column()).children((
        section_heading("扩展运行实例"),
        settings_empty_card(
            move || settings.runtime_scopes().is_empty(),
            "暂无运行实例记录",
            "扩展激活后的运行状态将在此处列出。",
        ),
        settings
            .runtime_scopes()
            .keyed(|scope| scope.scope_id.clone())
            .each(|scope| {
                widget(surface_item_card(SpacingStep::Xs)).children(
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Sm)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        truncating_text(scope.plugin_id())
                            .foreground(Some(SemanticColorRole::Text)),
                        widget(Stack::spacer()),
                        status_badge(move || match scope.state().get().as_str() {
                            "Active" => Arc::from("运行中"),
                            "Disposed" => Arc::from("已释放"),
                            "FailedDirty" => Arc::from("异常"),
                            other => Arc::from(other.to_string()),
                        })
                        .tone(move || match scope.state().get().as_str() {
                            "Active" => StatusTone::Success,
                            "Disposed" => StatusTone::Neutral,
                            "FailedDirty" => StatusTone::Danger,
                            _ => StatusTone::Info,
                        })
                        .compact(true),
                    )),
                )
            }),
    ));

    let capabilities_card = settings_group(
        Some(String::from("已注册工具与上下文来源")),
        vec![
            group_row_on_line(
                settings_row("工具列表").stacked(true).control(
                    widget(super::horizontal_scroll_strip("已注册工具列表")).children(
                        widget(Stack::row(0.0).gap_step(SpacingStep::Xs)).children((
                            when(
                                move || settings.runtime_tools().is_empty(),
                                || {
                                    nowrap_text("暂无已注册工具")
                                        .foreground(Some(SemanticColorRole::Muted))
                                },
                            ),
                            settings
                                .runtime_tools()
                                .keyed(|tool| tool.name.clone())
                                .each(|tool| reactive_tag(move || tool.name().get())),
                        )),
                    ),
                ),
            ),
            group_row_on_line(
                settings_row("上下文提供方").stacked(true).control(
                    widget(super::horizontal_scroll_strip("已注册上下文提供方")).children(
                        widget(Stack::row(0.0).gap_step(SpacingStep::Xs)).children((
                            when(
                                move || settings.runtime_context_providers().is_empty(),
                                || {
                                    nowrap_text("暂无上下文提供方")
                                        .foreground(Some(SemanticColorRole::Muted))
                                },
                            ),
                            settings
                                .runtime_context_providers()
                                .keyed(|ctx| ctx.id.clone())
                                .each(|ctx| reactive_tag(move || ctx.id().get())),
                        )),
                    ),
                ),
            ),
        ],
    );

    let keyring_card = settings_group(
        Some(String::from("系统钥匙串健康诊断")),
        vec![group_row_on_line(
            settings_row("凭据存储健康状态")
                .hint("用于安全存储模型服务密钥与 MCP 认证令牌")
                .stacked(true)
                .control(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        when(
                            move || !settings.keyring_checked().get(),
                            || {
                                callout(
                                    tabler::INFO_CIRCLE,
                                    StatusTone::Info,
                                    "尚未完成系统钥匙串探测，可点击下方按钮检测。",
                                )
                                .quiet()
                            },
                        ),
                        when(
                            move || {
                                settings.keyring_checked().get()
                                    && settings.keyring_available().get()
                            },
                            move || {
                                callout(tabler::SHIELD_CHECK, StatusTone::Success, move || {
                                    let backend = settings.keyring_backend().get();
                                    if backend.is_empty() {
                                        String::from("系统钥匙串工作正常")
                                    } else {
                                        format!("系统钥匙串工作正常（后端：{backend}）")
                                    }
                                })
                                .quiet()
                            },
                        ),
                        when(
                            move || {
                                settings.keyring_checked().get()
                                    && !settings.keyring_available().get()
                            },
                            move || {
                                callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                                    let backend = settings.keyring_backend().get();
                                    let err = settings.keyring_error().get();
                                    if err.is_empty() {
                                        format!("系统钥匙串不可用（{backend}）")
                                    } else {
                                        format!("系统钥匙串不可用（{backend}）：{err}")
                                    }
                                })
                                .quiet()
                            },
                        ),
                        widget(settings_footer_bar()).children(
                            bind_target(
                                subtle_small_button("重新检测钥匙串"),
                                target_ids::SETTINGS_SYSTEM_REFRESH_KEYRING,
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    SettingsMsg::RefreshKeyringStatus,
                                ));
                            }),
                        ),
                    )),
                ),
        )],
    );

    widget(settings_section_column()).children((
        cache_card,
        prompt_card,
        runtime_card,
        keyring_card,
        scopes_section,
        capabilities_card,
    ))
}
