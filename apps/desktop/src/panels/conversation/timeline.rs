use std::sync::{Arc, Mutex};

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Item, Store, StoreList, StorePath, computed, each_virtual, entity_ref, node_ref,
    on_cleanup, on_mount, scroll_foot_fade, search_input, signal, use_context, virtual_list_ref,
    watch_effect, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, PositionSpec, ScrollAxes, ScrollView,
    SemanticColorRole, SizeChanged, StableNodeId, Stack, Text, UserScroll, VirtualAlignment,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, ThemeToken, TypeRole, space};

use crate::messages::{ConversationMsg, DesktopMessage};
use crate::panels::build_timeline_row;
use crate::panels::conversation::timeline_primitives::row_action;
use crate::store::{
    ConversationStoreStoreFields, OutputsStoreStoreFields, ShellStoreStoreFields,
    TimelineStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, TargetRegistry, bind_target};
use crate::timeline::end_of_turn;
use crate::view::DesktopDispatcher;

use super::live_stream::build_live_streaming_row;
use super::undo_row::build_undo_rows;

/// Where the user was reading when another page took the place of the conversation.
#[derive(Clone, PartialEq)]
struct ReadingPlace {
    conversation_id: String,
    /// The entry at the top, as the list of the timeline knows it.
    entry: u64,
    inset: f32,
}

/// Kept by what shows the pages of the window.
#[derive(Clone, Default)]
pub(super) struct LeftAt(Arc<Mutex<Option<ReadingPlace>>>);

impl LeftAt {
    fn take(&self) -> Option<ReadingPlace> {
        self.0.lock().unwrap().take()
    }

    fn set(&self, place: ReadingPlace) {
        *self.0.lock().unwrap() = Some(place);
    }
}

pub(super) fn build_message_timeline(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let active = shell.active_conversation_id();
    let left_at = use_context::<LeftAt>().unwrap_or_default();
    let going_back = signal(
        left_at
            .take()
            .filter(|place| place.conversation_id == active.get_untracked()),
    );
    let at_bottom = signal(going_back.get_untracked().is_none());
    let scroll_ref = entity_ref::<ScrollView>();
    let list_ref = virtual_list_ref::<u64>();
    let keyed_timeline = conv
        .timeline()
        .timeline_entries()
        .keyed(|row| row.id.clone());
    let mut shown = active.get_untracked();
    let _reset_scroll_on_conversation = watch_effect(move || {
        let next = active.get();
        if shown != next {
            shown = next;
            going_back.set_if_changed(None);
            at_bottom.set_if_changed(true);
        }
    });
    let left_list_ref = list_ref.clone();
    let back_list_ref = list_ref.clone();
    // Signals are gone by the time of the cleanup.
    let away_in = Arc::new(Mutex::new(None));
    let is_away = Arc::clone(&away_in);
    let _follow_the_place = watch_effect(move || {
        let away = (!at_bottom.get()).then(|| active.get());
        *is_away.lock().unwrap() = away;
    });
    on_cleanup(move || {
        let Some(conversation_id) = away_in.lock().unwrap().take() else {
            return;
        };
        if let Some((entry, inset)) = left_list_ref.first_visible() {
            left_at.set(ReadingPlace {
                conversation_id,
                entry,
                inset,
            });
        }
    });
    let scroll_list_ref = list_ref.clone();
    let _scroll_to_search_match = watch_effect(move || {
        if !conv.timeline().search_open().get() {
            return;
        }
        let matches = conv.timeline().search_match_ids().get();
        if matches.is_empty() {
            return;
        }
        let idx = conv.timeline().search_active_index().get() % matches.len();
        if let Some(target_row_id) = matches.get(idx) {
            let row_key = Item::id(&keyed_timeline.at(target_row_id));
            going_back.set_if_changed(None);
            at_bottom.set_if_changed(false);
            scroll_list_ref.scroll_to(&row_key, VirtualAlignment::Center);
        }
    });

    let step_list_ref = list_ref.clone();
    let _scroll_to_step = watch_effect(move || {
        let wanted = store.outputs().step_to_show();
        let Some(step) = wanted.get() else {
            return;
        };
        wanted.set(None);
        going_back.set_if_changed(None);
        at_bottom.set_if_changed(false);
        let row = Item::id(&keyed_timeline.at(&step));
        step_list_ref.scroll_to(&row, VirtualAlignment::Center);
    });

    let fork_end = computed(move || {
        let turn = conv.timeline().last_copied_turn().get()?;
        let entries = conv.timeline().timeline_entries();
        entries.with(|rows| end_of_turn(rows, &turn).map(|row| row.id.clone()))
    });
    let list = each_virtual(keyed_timeline, Item::id, 64.0, move |row| {
        build_timeline_row(row, fork_end)
    })
    .measured()
    .gap(0.0)
    .list_ref(list_ref)
    .within(scroll_ref.node_ref());

    let timeline_flow = widget(
        Stack::column(0.0)
            .gap(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    // How far into an entry the place is only counts once the entry was measured.
    .on(move |_: &SizeChanged| {
        let Some(place) = going_back.get_untracked() else {
            return;
        };
        let is_there = back_list_ref.first_visible().is_some_and(|(entry, inset)| {
            entry == place.entry && (inset - place.inset).abs() < 1.0
        });
        if is_there {
            going_back.set(None);
        } else {
            back_list_ref.scroll_to_inset(&place.entry, place.inset);
        }
    })
    .children((
        build_undo_rows(store, None),
        list,
        build_live_streaming_row(store),
    ));

    let gutter = ThemeToken::Space(SpacingStep::PageTight);
    let scroller = widget(
        ScrollView::fill_gutter(ScrollAxes::Vertical, gutter)
            .label("对话时间线")
            .follow_end(true),
    )
    .entity_ref(scroll_ref)
    .bind(move |sv| {
        sv.follow_end = at_bottom.get();
    })
    .on(move |ev: &UserScroll| {
        going_back.set_if_changed(None);
        at_bottom.set_if_changed(ev.at_end);
    })
    .children(timeline_flow);

    let foot_fade =
        scroll_foot_fade(space::XXXL, SemanticColorRole::Background).clear_of_theme(gutter);

    let jump_bottom = when(
        move || !at_bottom.get(),
        move || {
            let mut btn = Button::new("回到底部")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::ARROW_DOWN);
            btn.style = btn
                .style
                .clone()
                .surface(SemanticColorRole::Surface)
                .border(SemanticColorRole::BorderSoft, HAIRLINE)
                .radius(RadiusTier::Full);
            widget(Stack::row(0.0).with_layout(|layout| {
                layout.position = PositionSpec::Absolute;
                layout.theme.offset_bottom = Some(ThemeToken::Space(SpacingStep::Md).into());
                layout.theme.offset_right = Some(ThemeToken::Space(SpacingStep::Lg).into());
                layout.z_index = Some(10);
            }))
            .children(bind_target(
                widget(btn).on(move |_: &Activate| {
                    going_back.set_if_changed(None);
                    at_bottom.set(true);
                }),
                target_ids::TIMELINE_JUMP_BOTTOM,
            ))
        },
    );

    let timeline_stage = widget(
        Stack::fill_column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.position = PositionSpec::Relative;
            }),
    )
    .children((scroller, foot_fade, jump_bottom));

    bind_target(
        widget(
            Stack::fill_column(0.0)
                .gap_step(SpacingStep::Xs)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .min_height(LengthSpec::Px(0.0)),
        ),
        target_ids::TIMELINE,
    )
    .children((build_conversation_search_bar(store), timeline_stage))
}

fn build_conversation_search_bar(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || conv.timeline().search_open().get(),
        move || {
            let query_sig = signal(conv.timeline().search_query().get_untracked());
            let _sync_query = watch_effect(move || {
                let upstream = conv.timeline().search_query().get();
                query_sig.set_if_changed(upstream);
            });
            let input_ref = node_ref();
            if let Some(registry) = use_context::<TargetRegistry>() {
                let mount_reg = registry.clone();
                let mounted: Arc<Mutex<Option<StableNodeId>>> = Arc::new(Mutex::new(None));
                let mount_slot = Arc::clone(&mounted);
                on_mount(move |_| {
                    if let Some(id) = input_ref.get_untracked() {
                        if let Ok(mut guard) = mount_slot.lock() {
                            *guard = Some(id);
                        }
                        mount_reg.register(target_ids::CONVERSATION_SEARCH_INPUT, id);
                    }
                });
                on_cleanup(move || {
                    let id = mounted.lock().ok().and_then(|mut guard| guard.take());
                    if let Some(id) = id {
                        registry.unregister(target_ids::CONVERSATION_SEARCH_INPUT, id);
                    }
                });
            }
            let dispatcher = use_context::<DesktopDispatcher>();
            let submit_dispatcher = dispatcher.clone();
            let input = search_input(query_sig)
                .node_ref(input_ref)
                .placeholder("在当前对话中搜索...")
                .accessible_name("在当前对话中搜索")
                .clear_label("清空搜索")
                .size(ControlSize::Small)
                .on_change(move |next| {
                    if conv.timeline().search_query().get_untracked() != next
                        && let Some(disp) = dispatcher.as_ref()
                    {
                        disp.dispatch(ConversationMsg::SetConversationSearchQuery(next).into());
                    }
                })
                .on_submit(move |_| {
                    if let Some(disp) = submit_dispatcher.as_ref() {
                        disp.dispatch(ConversationMsg::NextConversationSearchMatch.into());
                    }
                });

            let input_wrap = widget(
                Stack::row(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(input);

            let count_label = widget(
                Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted),
            )
            .value(move || {
                let query = conv.timeline().search_query().get();
                let matches = conv.timeline().search_match_ids().get();
                if query.trim().is_empty() {
                    String::new()
                } else if matches.is_empty() {
                    String::from("无匹配")
                } else {
                    let idx = conv.timeline().search_active_index().get() % matches.len();
                    format!("{}/{}", idx + 1, matches.len())
                }
            });

            let prev_btn = bind_target(
                widget(row_action(tabler::CHEVRON_UP, "上一个匹配")).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            ConversationMsg::PrevConversationSearchMatch,
                        ));
                    },
                ),
                target_ids::CONVERSATION_SEARCH_PREV,
            );
            let next_btn = bind_target(
                widget(row_action(tabler::CHEVRON_DOWN, "下一个匹配")).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            ConversationMsg::NextConversationSearchMatch,
                        ));
                    },
                ),
                target_ids::CONVERSATION_SEARCH_NEXT,
            );
            let close_btn = bind_target(
                widget(row_action(tabler::X, "关闭搜索")).on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::CloseConversationSearch,
                    ));
                }),
                target_ids::CONVERSATION_SEARCH_CLOSE,
            );

            bind_target(
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
                        .align(AlignSpec::Center)
                        .padding_step(SpacingStep::Md, SpacingStep::Xs)
                        .surface(SemanticColorRole::Surface)
                        .border(SemanticColorRole::BorderSoft, HAIRLINE)
                        .radius(RadiusTier::Md)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                ),
                target_ids::CONVERSATION_SEARCH_BAR,
            )
            .children((input_wrap, count_label, prev_btn, next_btn, close_btn))
        },
    )
}
