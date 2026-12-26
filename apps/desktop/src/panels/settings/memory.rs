use std::sync::{Arc, Mutex};

use nana_ui::runtime::view::{
    AnyView, IntoView, Store, StoreList, StorePath, node_ref, on_cleanup, on_mount, search_input,
    segmented_option, settings_row, signal, text, text_input, use_context, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, LengthSpec, SegmentedOptionChosen, SemanticColorRole, StableNodeId, Stack,
    TextArea,
};
use nana_ui::theme::SpacingStep;

use crate::messages::{PendingConfirmAction, SettingsMsg, ShellMsg};
use crate::panels::{single_line_segmented, surface_item_card, truncating_text};
use crate::store::{
    MemoryItemRow, MemoryItemRowStoreFields, SettingsEditor, SettingsStoreStoreFields,
    ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, TargetRegistry, bind_target, bind_target_dynamic};

use super::{
    danger_small_button, drawer_form_section, ghost_small_button, list_section_column,
    memory_matches_filter, primary_small_button, reactive_tag, scope_label_zh,
    section_header_with_add, settings_empty_action_card, settings_item_header,
    settings_row_actions_bar, settings_section_column, subtle_small_button,
};

fn memory_source_label_zh(source: &str) -> &'static str {
    match source {
        "manual" => "手动添加",
        "auto_extracted" | "auto_extract" => "自动提取",
        "imported" => "旧版导入",
        _ => "系统记录",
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
                    s != "project" && s != "conversation"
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
                .disabled(move || shell.active_conversation_id().get().is_empty())
                .selected(move || settings.draft_memory_scope().get() == "conversation")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        SettingsMsg::SetDraftMemoryScope("conversation"),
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
                    .selected(move || settings.memory_scope_filter().get() == "conversation")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            SettingsMsg::SetMemoryFilterScope("conversation"),
                        ));
                    }),
            )),
            target_ids::SETTINGS_MEMORY_FILTER_SCOPE,
        ),
    ));

    let is_shown = move |row: &MemoryItemRow| {
        let project_memories = settings.active_project_memory_ids().get();
        let project_open = !shell.active_project_id().get().trim().is_empty();
        memory_matches_filter(
            row,
            &settings.memory_scope_filter().get(),
            project_open.then_some(&project_memories[..]),
            &settings.memory_search_query().get(),
        )
    };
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
                let memories = settings.memories().get();
                !memories.is_empty() && !memories.iter().any(is_shown)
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
                let edit_id = id_val.clone();
                let delete_id = id_val.clone();
                let edit_target = format!("{}{}", target_ids::SETTINGS_MEMORY_EDIT_PREFIX, id_val);
                let delete_target =
                    format!("{}{}", target_ids::SETTINGS_MEMORY_DELETE_PREFIX, id_val);

                widget(surface_item_card(SpacingStep::Xs))
                    .visible(move || is_shown(&row.get()))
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
