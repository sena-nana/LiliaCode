use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, empty_state, settings_row, status_badge, text,
    text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, LengthSpec, SemanticColorRole, SettingsGroup, Stack, StatusTone, Text,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};

use crate::panels::{CHAT_CONTENT_MAX_WIDTH, settings_card, vertical_fill_scroll};
use crate::store::{
    ContextProviderRowStoreFields, RuntimeScopeRowStoreFields, RuntimeToolRowStoreFields,
    UserPluginRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    mode_label_zh,
};
use crate::view::DesktopMessage;

pub fn build_plugins_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let header = widget(
        Stack::bar(space::SM)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::column(space::XXS)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Text::new("插件与扩展")
                    .role(TypeRole::Heading)
                    .weight(TextWeight::Semibold)
                    .color(SemanticColorRole::Text),
            ),
            text(move || {
                format!(
                    "当前模式: {} · {} 个作用域 · {} 个工具 · {} 个扩展",
                    mode_label_zh(&store.runtime_active_mode().get()),
                    store.runtime_scopes().len(),
                    store.runtime_tools().len(),
                    store.user_plugins().len()
                )
            })
            .foreground(Some(SemanticColorRole::Muted)),
        )),
        widget(Stack::row(space::SM).shrink(0.0)).children((
            button("刷新状态")
                .kind(ButtonKind::Subtle)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::RefreshRuntime);
                }),
            button("返回工作区")
                .kind(ButtonKind::Subtle)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::SelectTab(WorkbenchTab::Conversation));
                }),
        )),
    ));

    let plugins_list = widget(Stack::column(space::LG).min_width(LengthSpec::Px(0.0))).children((
        when(
            move || store.user_plugins().is_empty(),
            || {
                empty_state("暂未发现本地扩展")
                    .message(Some(Arc::from(
                        "可使用下方“新建本地扩展”生成新的本地扩展模板。",
                    )))
                    .compact(true)
            },
        ),
        store
            .user_plugins()
            .keyed(|plugin| plugin.plugin_id.clone())
            .each(|plugin| {
                let validate_id = plugin.plugin_id().get_untracked();
                let reload_id = validate_id.clone();

                widget(
                    Stack::column(space::SM)
                        .padding_xy(space::XXL, space::XL)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::bar(space::XS)
                            .wrap(true)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        text(plugin.plugin_id()).foreground(Some(SemanticColorRole::Text)),
                        text(move || {
                            let name = plugin.name().get();
                            let version = plugin.version().get();
                            if name.is_empty() {
                                String::new()
                            } else if version.is_empty() {
                                name
                            } else {
                                format!("{name} v{version}")
                            }
                        })
                        .foreground(Some(SemanticColorRole::Muted))
                        .visible(move || !plugin.name().get().is_empty()),
                        widget(Stack::spacer()),
                        status_badge(move || {
                            if plugin.valid().get() {
                                Arc::from("有效")
                            } else {
                                Arc::from("无效")
                            }
                        })
                        .tone(move || {
                            if plugin.valid().get() {
                                StatusTone::Success
                            } else {
                                StatusTone::Danger
                            }
                        })
                        .compact(true),
                        button("校验").kind(ButtonKind::Subtle).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::ValidatePlugin(
                                    validate_id.clone(),
                                ));
                            },
                        ),
                        button("重载").kind(ButtonKind::Primary).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::ReloadPlugin(
                                    reload_id.clone(),
                                ));
                            },
                        ),
                    )),
                    text(plugin.path()).foreground(Some(SemanticColorRole::Muted)),
                    text(plugin.errors_summary())
                        .foreground(Some(SemanticColorRole::Danger))
                        .visible(move || !plugin.errors_summary().get().is_empty()),
                ))
            })
            .gap(space::LG),
    ));

    let extensions_card = widget(settings_card("已安装本地扩展")).children(
        widget(SettingsGroup::new()).children((
            settings_row("当前模式")
                .hint("不同模式会挂载对应能力集合")
                .divided(true)
                .control(
                    status_badge(move || {
                        Arc::from(mode_label_zh(&store.runtime_active_mode().get()))
                    })
                    .tone(StatusTone::Info)
                    .compact(true),
                ),
            settings_row("已发现扩展")
                .hint("校验本地扩展清单并热重载到当前作用域")
                .stacked(true)
                .control(plugins_list),
        )),
    );

    let scaffold_card = widget(settings_card("新建本地扩展")).children(
        widget(SettingsGroup::new()).children((
            settings_row("扩展标识")
                .hint("小写字母、数字、- 或 _，2~48 位")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如 rust-workspace-helper")
                        .model(store.draft_plugin_id()),
                ),
            settings_row("显示名称")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("如 Rust Workspace Helper")
                        .model(store.draft_plugin_name()),
                ),
            settings_row("能力简介")
                .divided(true)
                .stacked(true)
                .control(
                    text_input()
                        .placeholder("一句话说明插件职责")
                        .model(store.draft_plugin_description()),
                ),
            settings_row("脚手架操作")
                .hint("在本地扩展目录创建新的 Rust 插件骨架")
                .control(
                    button("生成扩展模板")
                        .kind(ButtonKind::Primary)
                        .disabled(move || {
                            store.draft_plugin_id().get().trim().is_empty()
                                || store.draft_plugin_name().get().trim().is_empty()
                                || store.draft_plugin_description().get().trim().is_empty()
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::ScaffoldPlugin);
                        }),
                ),
        )),
    );

    let scopes_list = widget(Stack::column(space::LG).min_width(LengthSpec::Px(0.0))).children((
        when(
            move || store.runtime_scopes().is_empty(),
            || {
                empty_state("暂无运行作用域记录")
                    .message(Some(Arc::from("扩展激活后的作用域将在此处列出。")))
                    .compact(true)
            },
        ),
        store
            .runtime_scopes()
            .keyed(|scope| scope.scope_id.clone())
            .each(|scope| {
                widget(
                    Stack::bar(space::SM)
                        .wrap(true)
                        .padding_xy(space::XXL, space::LG)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    text(scope.plugin_id()).foreground(Some(SemanticColorRole::Text)),
                    text(move || {
                        format!(
                            "{} · 代次 {}",
                            scope.scope_id().get(),
                            scope.generation().get()
                        )
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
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
                ))
            })
            .gap(space::LG),
    ));

    let tools_list =
        widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
            when(
                move || store.runtime_tools().is_empty(),
                || empty_state("当前模式暂无已注册工具").compact(true),
            ),
            widget(
                Stack::row(space::XS)
                    .wrap(true)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(store.runtime_tools().keyed(|tool| tool.name.clone()).each(
                |tool| {
                    status_badge(move || Arc::<str>::from(tool.name().get()))
                        .tone(StatusTone::Info)
                        .compact(true)
                },
            )),
        ));

    let providers_list =
        widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
            when(
                move || store.runtime_context_providers().is_empty(),
                || empty_state("当前模式暂无已挂载上下文扩展").compact(true),
            ),
            widget(
                Stack::row(space::XS)
                    .wrap(true)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                store
                    .runtime_context_providers()
                    .keyed(|provider| provider.id.clone())
                    .each(|provider| {
                        status_badge(move || Arc::<str>::from(provider.id().get()))
                            .tone(StatusTone::Neutral)
                            .compact(true)
                    }),
            ),
        ));

    let runtime_card = widget(settings_card("运行时能力清单")).children(
        widget(SettingsGroup::new()).children((
            settings_row("运行作用域")
                .hint("已装载插件的隔离运行实例")
                .stacked(true)
                .divided(true)
                .control(scopes_list),
            settings_row("可用工具")
                .hint("当前模式下智能体可调用的工具能力")
                .stacked(true)
                .divided(true)
                .control(tools_list),
            settings_row("上下文扩展")
                .hint("自动注入工作区与会话信息的上下文提供者")
                .stacked(true)
                .control(providers_list),
        )),
    );

    let centered_column = widget(
        Stack::column(space::XXXL)
            .padding_xy(space::PAGE, space::PAGE)
            .width(LengthSpec::Percent(100.0))
            .max_width(CHAT_CONTENT_MAX_WIDTH)
            .with_layout(|layout| {
                layout.margin_left = Some(LengthSpec::Auto);
                layout.margin_right = Some(LengthSpec::Auto);
            })
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((header, extensions_card, scaffold_card, runtime_card));

    let scroll_content = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(centered_column);

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0)))
        .children(widget(vertical_fill_scroll("插件与扩展")).children(scroll_content))
}
