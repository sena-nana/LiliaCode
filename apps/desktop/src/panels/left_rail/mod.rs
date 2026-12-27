mod activity;
mod context_menu;
mod conversation_row;
mod label_menu;
mod search;
mod workspace_tree;

pub use context_menu::build_sidebar_context_menu;

use std::sync::{Arc, Mutex};

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::Icons;
use nana_ui::runtime::view::{
    IntoView, SidebarFrameElExt, SidebarRowSlotsElExt, Store, StoreList, StorePath, computed,
    divider, dynamic, each, empty_state, inline_edit_field, node_ref, on_cleanup, on_mount,
    search_input, signal, use_context, watch_effect, when, widget,
};
use nana_ui::runtime::{
    ActionId, Activate, AlignSpec, ControlSize, Entity, IconButton, IconGlyph, LengthSpec,
    RowToolsRest, SecondaryPress, SemanticColorRole, SettingsBack, SettingsSidebar,
    SettingsTabSelected, SidebarFrame, SidebarRow, SidebarRowIcon, SidebarRowState, SidebarRowTone,
    StableNodeId, Stack, Text, sidebar_row_depth_inset, sidebar_row_tool_button,
};
use nana_ui::theme::{SpacingRole, SpacingStep, TypeRole, space};

use crate::actions::ACTION_NEW_CONVERSATION;
use crate::messages::{ConversationMsg, SettingsMsg, ShellMsg};
use crate::panels::settings::{settings_model, settings_section_from_tab_id, settings_state_for};
use crate::store::{
    ConversationRow, ConversationRowStoreFields, ConversationStoreStoreFields,
    LiveStreamStoreStoreFields, ProjectRow, ProjectRowStoreFields, SettingsStoreStoreFields,
    ShellStoreStoreFields, SidebarMenuKind, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab,
};
use crate::target_ids::{self, TargetRegistry, bind_target};
use crate::view::DesktopDispatcher;

use workspace_tree::build_workspace_body;

pub(super) fn matches_search(haystack: &str, query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    haystack.to_lowercase().contains(&trimmed.to_lowercase())
}

pub(crate) fn format_relative_time_compact(updated_at_ms: i64, now_ms: i64) -> String {
    if updated_at_ms <= 0 {
        return String::new();
    }
    let elapsed_secs = now_ms.saturating_sub(updated_at_ms).max(0) / 1000;
    if elapsed_secs < 60 {
        String::from("刚刚")
    } else if elapsed_secs < 3600 {
        format!("{} 分钟", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("{} 小时", elapsed_secs / 3600)
    } else if elapsed_secs < 86_400 * 30 {
        format!("{} 天", elapsed_secs / 86_400)
    } else {
        format!("{} 个月", elapsed_secs / (86_400 * 30))
    }
}

pub(crate) fn sort_sidebar_conversations(
    conversations: &mut [ConversationRow],
    pinned_ids: &[String],
    sort_mode: &str,
) {
    conversations.sort_by(|a, b| {
        let a_pinned = pinned_ids.iter().any(|id| id == &a.id);
        let b_pinned = pinned_ids.iter().any(|id| id == &b.id);
        b_pinned
            .cmp(&a_pinned)
            .then_with(|| {
                if sort_mode == "title" {
                    a.title
                        .to_lowercase()
                        .cmp(&b.title.to_lowercase())
                        .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                } else {
                    b.updated_at_ms
                        .cmp(&a.updated_at_ms)
                        .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                }
            })
            .then_with(|| a.id.cmp(&b.id))
    });
}

pub fn build_left_rail(store: Store<WorkbenchStore>) -> impl IntoView {
    let show_workspace = move || {
        store.shell().sidebar_visible().get()
            && store.shell().active_tab().get() != WorkbenchTab::Settings
    };
    widget(SidebarFrame::new())
        .top(when(show_workspace, move || build_workspace_top(store)))
        .body(dynamic(
            move || {
                (
                    store.shell().active_tab().get() == WorkbenchTab::Settings,
                    store.shell().sidebar_visible().get(),
                )
            },
            move |(is_settings, visible)| {
                if *is_settings {
                    build_settings_sidebar(store).into_any()
                } else if *visible {
                    build_workspace_body(store).into_any()
                } else {
                    widget(Stack::row(0.0)).into_any()
                }
            },
        ))
        .footer(when(show_workspace, move || build_sidebar_footer(store)))
}

pub fn build_settings_sidebar(store: Store<WorkbenchStore>) -> impl IntoView {
    let registry = use_context::<TargetRegistry>();
    let registered = Arc::new(Mutex::new(Vec::<(String, StableNodeId)>::new()));
    let cleanup_registry = registry.clone();
    let cleanup_registered = Arc::clone(&registered);
    on_cleanup(move || {
        if let Some(registry) = cleanup_registry.as_ref()
            && let Ok(mut items) = cleanup_registered.lock()
        {
            for (target_id, node_id) in items.drain(..) {
                registry.unregister(&target_id, node_id);
            }
        }
    });

    let sidebar_ref = node_ref();
    if let Some(reg) = registry.clone() {
        let mount_ref = sidebar_ref;
        let mount_registered = Arc::clone(&registered);
        on_mount(move |cx| {
            let Some(sidebar_id) = mount_ref.get_untracked() else {
                return;
            };
            let Ok(Some(assembly)) = cx.read(
                Entity::<SettingsSidebar>::from_stable_id(sidebar_id),
                |sidebar| sidebar.assembly.clone(),
            ) else {
                return;
            };
            if let Ok(mut items) = mount_registered.lock()
                && items.is_empty()
            {
                if let Some(back_id) = assembly.back_row {
                    let target = String::from(target_ids::SETTINGS_BACK);
                    reg.register(&target, back_id);
                    items.push((target, back_id));
                }
                for (tab_id, &node_id) in &assembly.tab_rows {
                    let target = target_ids::settings_section_target_id(tab_id.as_str());
                    reg.register(&target, node_id);
                    items.push((target, node_id));
                }
            }
        });
    }

    let initial_section = store.settings().active_settings_section().get_untracked();
    widget(SettingsSidebar::new(
        settings_model(),
        settings_state_for(initial_section),
    ))
    .node_ref(sidebar_ref)
    .bind(move |sidebar| {
        sidebar.state = settings_state_for(store.settings().active_settings_section().get());
    })
    .on_cx(|_, _: &SettingsBack, cx| {
        cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::SelectTab(
            WorkbenchTab::Conversation,
        )));
    })
    .on_cx(|_, event: &SettingsTabSelected, cx| {
        if let Some(section) = settings_section_from_tab_id(&event.tab) {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                SettingsMsg::SelectSettingsSection(section),
            ));
        }
    })
}

fn build_workspace_top(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let new_chat = bind_target(
        widget(SidebarRow::new("新对话").size(ControlSize::Medium))
            .leading(widget(SidebarRowIcon::new(Icons::MessageSquarePlus)))
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::DispatchAction(ActionId::new(ACTION_NEW_CONVERSATION)),
                ));
            }),
        target_ids::NEW_CONVERSATION,
    );

    let search_toggle = bind_target(
        widget(SidebarRow::new("搜索").size(ControlSize::Medium))
            .leading(widget(SidebarRowIcon::new(tabler::SEARCH)))
            .bind(move |row| {
                row.state = if shell.sidebar_search_open().get()
                    || !shell.sidebar_search().get().is_empty()
                {
                    SidebarRowState::Active
                } else {
                    SidebarRowState::Idle
                };
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::ToggleSidebarSearch,
                ));
            }),
        target_ids::SIDEBAR_SEARCH_TOGGLE,
    );

    let query_sig = signal(shell.sidebar_search().get_untracked());
    let _search_sync = watch_effect(move || {
        let upstream = shell.sidebar_search().get();
        query_sig.set_if_changed(upstream);
    });
    let registry = use_context::<TargetRegistry>();
    let search_dispatcher = use_context::<DesktopDispatcher>();

    let search_and_sort = when(
        move || shell.sidebar_search_open().get() || !shell.sidebar_search().get().is_empty(),
        move || {
            let search_ref = node_ref();
            if let Some(registry) = registry.clone() {
                let mount_reg = registry.clone();
                let mounted: Arc<Mutex<Option<StableNodeId>>> = Arc::new(Mutex::new(None));
                let mount_slot = Arc::clone(&mounted);
                on_mount(move |_| {
                    if let Some(id) = search_ref.get_untracked() {
                        if let Ok(mut guard) = mount_slot.lock() {
                            *guard = Some(id);
                        }
                        mount_reg.register(target_ids::SIDEBAR_SEARCH, id);
                    }
                });
                on_cleanup(move || {
                    let id = mounted.lock().ok().and_then(|mut guard| guard.take());
                    if let Some(id) = id {
                        registry.unregister(target_ids::SIDEBAR_SEARCH, id);
                    }
                });
            }
            let dispatcher_clone = search_dispatcher.clone();
            let search = search_input(query_sig)
                .node_ref(search_ref)
                .placeholder("搜索项目与会话...")
                .accessible_name("搜索项目与会话")
                .clear_label("清空搜索")
                .size(ControlSize::Small)
                .on_change(move |next| {
                    if shell.sidebar_search().get_untracked() != next
                        && let Some(dispatcher) = dispatcher_clone.as_ref()
                    {
                        // Now, not with the message: it would put back what was typed since.
                        shell.sidebar_search().set(next);
                        dispatcher.dispatch(ShellMsg::SidebarSearchTyped.into());
                    }
                });

            let search_wrap = widget(
                Stack::row(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(search);

            let sort_toggle = bind_target(
                widget(IconButton::tool(
                    tabler::ARROWS_SORT,
                    "切换排序（最近活动 / 按标题）",
                ))
                .bind(move |btn| {
                    let is_title = shell.conversation_sort_mode().get() == "title";
                    btn.icon = if is_title {
                        tabler::SORT_A_Z
                    } else {
                        tabler::ARROWS_SORT
                    };
                    btn.selected = is_title;
                    let tip = if is_title {
                        "当前按标题排序，点击切换为最近活动"
                    } else {
                        "当前按最近活动排序，点击切换为按标题"
                    };
                    btn.label = Arc::from(tip);
                    if let Some(t) = btn.tooltip.as_mut() {
                        t.label = Arc::from(tip);
                    }
                })
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::ToggleConversationSortMode,
                    ));
                }),
                target_ids::SIDEBAR_SORT_TOGGLE,
            );

            let field = widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((search_wrap, sort_toggle));
            (field, search::build_tag_filter(store))
        },
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((new_chat, search_toggle, search_and_sort))
}

pub(super) fn build_inline_rename(
    current_value: impl Fn() -> Arc<str> + Send + Sync + 'static,
    accessible_name: &'static str,
    placeholder: &'static str,
) -> impl IntoView {
    let dispatcher = use_context::<DesktopDispatcher>();
    let commit_dispatcher = dispatcher.clone();
    let cancel_dispatcher = dispatcher;
    widget(
        Stack::row(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(
        inline_edit_field(current_value())
            .accessible_name(accessible_name)
            .placeholder(placeholder)
            .size(ControlSize::Small)
            .commit_on_blur(true)
            .allow_empty(false)
            .on_commit(move |next_name| {
                if let Some(dispatcher) = commit_dispatcher.as_ref() {
                    dispatcher.dispatch(ShellMsg::CommitRenameWithDraft(next_name).into());
                }
            })
            .on_cancel(move || {
                if let Some(dispatcher) = cancel_dispatcher.as_ref() {
                    dispatcher.dispatch(ShellMsg::CancelRename.into());
                }
            }),
    )
}

fn build_sidebar_footer(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings_row = bind_target(
        widget(SidebarRow::new("设置").size(ControlSize::Medium))
            .leading(widget(SidebarRowIcon::new(tabler::SETTINGS)))
            .bind(move |row| {
                row.state = if shell.active_tab().get() == WorkbenchTab::Settings {
                    SidebarRowState::Active
                } else {
                    SidebarRowState::Idle
                };
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::SelectTab(WorkbenchTab::Settings),
                ));
            }),
        target_ids::TAB_SETTINGS,
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Lg)
            .min_width(LengthSpec::Px(0.0)),
    )
    .visible(move || shell.active_tab().get() != WorkbenchTab::Settings)
    .children((divider(), settings_row))
}
