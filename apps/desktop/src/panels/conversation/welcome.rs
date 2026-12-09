use std::collections::HashMap;
use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, Store, StoreList, StorePath, dynamic, segmented_option, signal, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, CalendarHeatmap, CalendarHeatmapDatum, CalendarHeatmapOptions,
    CalendarLevelStrategy, Card, ControlSize, EmptyState, FlexDirection, JustifySpec, LengthSpec,
    Progress, SegmentedControl, SelectionChrome, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{RadiusTier, SpacingStep, TextWeight, TypeRole};
use nana_ui::{ButtonKind, CardKind};

use crate::messages::{DesktopMessage, SettingsMsg};
use crate::panels::horizontal_scroll_strip;
use crate::panels::status_bar::format_compact_tokens;
use crate::store::{
    ConversationStoreStoreFields, DetectedEnvProviderRowStoreFields, GlobalUsageOverview,
    ModelUsageRow, SettingsSection, SettingsStoreStoreFields, ShellStoreStoreFields,
    TimelineStoreStoreFields, UsageRangeOverview, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

// 26 weeks * 15px + 25 gaps * 4px + 2px CalendarHeatmap hover-ring margin = 492px;
// 492px + 2 * SpacingStep::Lg (16px) card padding = 524px.
const CARD_WIDTH_PX: f32 = 524.0;
const HEATMAP_CELL_PX: f32 = 15.0;
const HEATMAP_GAP_PX: f32 = 4.0;
const HEATMAP_CELL_RADIUS_PX: f32 = 3.0;

fn format_grouped_u64(value: u64) -> String {
    let raw = value.to_string();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (idx, ch) in raw.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn short_model_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::from("--");
    }
    trimmed
        .rsplit_once('/')
        .map_or(trimmed, |(_, name)| name)
        .to_owned()
}

fn build_stat_tile(label: &'static str, value: String) -> impl IntoView {
    let mut card = Card::new()
        .kind(CardKind::Raised)
        .border(SemanticColorRole::BorderSoft)
        .radius(RadiusTier::Md);
    card.style = card
        .style
        .clone()
        .surface(SemanticColorRole::Raised)
        .padding_step(SpacingStep::Sm, SpacingStep::Sm)
        .gap_step(SpacingStep::Xxs);
    {
        let layout = card.style.layout_mut();
        layout.direction = Some(FlexDirection::Column);
        layout.width = Some(LengthSpec::Px(0.0));
        layout.flex_grow = Some(1.0);
        layout.flex_shrink = Some(1.0);
        layout.min_width = Some(LengthSpec::Px(0.0));
    }

    widget(card).children((
        widget(
            Text::new(label)
                .role(TypeRole::Meta)
                .color(SemanticColorRole::Muted)
                .truncating(),
        ),
        widget(
            Text::new(value)
                .role(TypeRole::Body)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text)
                .truncating(),
        ),
    ))
}

fn build_heatmap_matrix(range: &UsageRangeOverview) -> impl IntoView + use<> {
    let source_days = if range.heatmap_days.is_empty() {
        GlobalUsageOverview::empty_grid_now().all.heatmap_days
    } else {
        range.heatmap_days.clone()
    };

    let mut non_future: Vec<_> = source_days.iter().filter(|d| !d.is_future).collect();
    let fallback_days;
    if non_future.is_empty() {
        fallback_days = GlobalUsageOverview::empty_grid_now().all.heatmap_days;
        non_future = fallback_days.iter().filter(|d| !d.is_future).collect();
    }

    let mut by_date: HashMap<String, (u64, u32, u8)> = HashMap::with_capacity(non_future.len());
    let mut datums = Vec::with_capacity(non_future.len());
    for d in non_future {
        by_date.insert(d.date_label.clone(), (d.tokens, d.sessions, d.level));
        datums.push(CalendarHeatmapDatum::<()>::new(
            d.date_label.clone(),
            d.tokens as f32,
        ));
    }
    let by_date = Arc::new(by_date);
    let lookup_level = Arc::clone(&by_date);
    let lookup_title = Arc::clone(&by_date);

    let mut options = CalendarHeatmapOptions::<()>::default()
        .cell_metrics(HEATMAP_CELL_PX, HEATMAP_GAP_PX, HEATMAP_CELL_RADIUS_PX)
        .week_starts_on(1)
        .level_strategy(CalendarLevelStrategy::Custom {
            levels: 5,
            resolve: Arc::new(move |datum, _| {
                lookup_level.get(&datum.date).map_or(0, |(_, _, lvl)| *lvl)
            }),
        })
        .title_formatter(move |datum| {
            if let Some(&(tokens, sessions, _)) = lookup_title.get(&datum.date)
                && tokens > 0
            {
                format!(
                    "{} · {} Token · {} 次会话",
                    datum.date,
                    format_compact_tokens(tokens),
                    sessions
                )
            } else {
                format!("{} · 无使用记录", datum.date)
            }
        });
    options.label_width = 0.0;
    options.month_label_height = 0.0;
    options.weekday_labels = Some(Vec::new());
    options.month_formatter = Some(Arc::new(|_, _| String::new()));

    let heatmap = CalendarHeatmap::new(datums)
        .options(options)
        .label("近 26 周使用热力图");

    bind_target(widget(heatmap), target_ids::USAGE_HEATMAP_GRID)
}

fn build_overview_body(range: &UsageRangeOverview) -> AnyView {
    let tiles_row_1 = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_stat_tile("会话", format_grouped_u64(u64::from(range.total_sessions))),
        build_stat_tile("消息", format_grouped_u64(range.total_messages)),
        build_stat_tile("总 Token", format_compact_tokens(range.total_tokens)),
    ));

    let tiles_row_2 = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_stat_tile("活跃天数", format_grouped_u64(u64::from(range.active_days))),
        build_stat_tile("高峰时段", range.peak_hour_label.clone()),
        build_stat_tile("常用模型", short_model_name(&range.favorite_model)),
    ));

    let tiles_grid = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((tiles_row_1, tiles_row_2));

    let footer_copy = if range.total_tokens == 0 {
        String::from("暂无使用记录")
    } else {
        let mut parts = vec![format!(
            "输入 {} · 输出 {}",
            format_compact_tokens(range.input_tokens),
            format_compact_tokens(range.output_tokens)
        )];
        if range.cache_hit_label != "--" {
            parts.push(format!("缓存命中 {}", range.cache_hit_label));
        }
        if range.estimated_cost_label != "--" {
            parts.push(format!("估算费用 {}", range.estimated_cost_label));
        }
        parts.join(" · ")
    };

    let footer = widget(
        Text::new(footer_copy)
            .role(TypeRole::Meta)
            .color(SemanticColorRole::Muted)
            .truncating(),
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Md)
            .align(AlignSpec::Start)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((tiles_grid, build_heatmap_matrix(range), footer))
    .into_any()
}

fn build_model_row(row: &ModelUsageRow) -> AnyView {
    let pct = row.share_percent.clamp(0, 100);
    let cost_tail = if row.estimated_cost_label == "--" {
        String::new()
    } else {
        format!(" · {}", row.estimated_cost_label)
    };
    let top_row = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new(short_model_name(&row.model_id))
                .role(TypeRole::Meta)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text)
                .truncating(),
        )
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0)),
        widget(Stack::spacer()),
        widget(
            Text::new(format!(
                "{} · {}%{}",
                format_compact_tokens(row.total_tokens),
                row.share_percent,
                cost_tail
            ))
            .role(TypeRole::Meta)
            .color(SemanticColorRole::Muted)
            .nowrap(true),
        )
        .flex_shrink(0.0),
    ));

    let mut progress = Progress::new(f64::from(pct), 100.0)
        .thickness(4.0)
        .track(SemanticColorRole::Subtle)
        .fill(SemanticColorRole::Accent);
    progress.style.layout_mut().min_width = Some(LengthSpec::Px(0.0));

    let sub_row = widget(
        Text::new(format!(
            "输入 {} · 输出 {} · {} 次会话",
            format_compact_tokens(row.input_tokens),
            format_compact_tokens(row.output_tokens),
            row.sessions
        ))
        .role(TypeRole::Meta)
        .color(SemanticColorRole::Faint)
        .truncating(),
    );

    let mut card = Card::new()
        .kind(CardKind::Raised)
        .border(SemanticColorRole::BorderSoft)
        .radius(RadiusTier::Md);
    card.style = card
        .style
        .clone()
        .surface(SemanticColorRole::Raised)
        .padding_step(SpacingStep::Sm, SpacingStep::Sm)
        .gap_step(SpacingStep::Xs);
    {
        let layout = card.style.layout_mut();
        layout.direction = Some(FlexDirection::Column);
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
    }

    widget(card)
        .children((top_row, widget(progress), sub_row))
        .into_any()
}

fn build_models_body(range: &UsageRangeOverview) -> AnyView {
    if range.models.is_empty() {
        return widget(EmptyState::new("当前范围内暂无模型使用记录").compact(true)).into_any();
    }

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .with(|col| {
        for model in range.models.iter().take(6) {
            col.add(build_model_row(model));
        }
    })
    .into_any()
}

fn build_usage_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let active_tab = signal("overview");
    let active_range = signal(0u32);

    let tab_control = widget(
        SegmentedControl::new()
            .chrome(SelectionChrome::Tabs)
            .size(ControlSize::Small)
            .wrap(false)
            .label("使用统计视图"),
    )
    .children((
        bind_target(
            segmented_option("概览")
                .selected(move || active_tab.get() == "overview")
                .on_select(move || active_tab.set("overview")),
            target_ids::USAGE_TAB_OVERVIEW,
        ),
        bind_target(
            segmented_option("模型")
                .selected(move || active_tab.get() == "models")
                .on_select(move || active_tab.set("models")),
            target_ids::USAGE_TAB_MODELS,
        ),
    ));

    let range_control = widget(
        SegmentedControl::new()
            .chrome(SelectionChrome::Tabs)
            .size(ControlSize::Small)
            .wrap(false)
            .label("统计时间范围"),
    )
    .children((
        bind_target(
            segmented_option("全部")
                .selected(move || active_range.get() == 0)
                .on_select(move || active_range.set(0)),
            target_ids::USAGE_RANGE_ALL,
        ),
        bind_target(
            segmented_option("30 天")
                .selected(move || active_range.get() == 30)
                .on_select(move || active_range.set(30)),
            target_ids::USAGE_RANGE_30D,
        ),
        bind_target(
            segmented_option("7 天")
                .selected(move || active_range.get() == 7)
                .on_select(move || active_range.set(7)),
            target_ids::USAGE_RANGE_7D,
        ),
    ));

    let header_bar = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .justify(JustifySpec::SpaceBetween)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((tab_control, widget(Stack::spacer()), range_control));

    let body = dynamic(
        move || {
            (
                conv.timeline().global_usage().get(),
                active_tab.get(),
                active_range.get(),
            )
        },
        move |(usage, tab, range_days)| {
            let range = usage.for_range(*range_days);
            if *tab == "models" {
                build_models_body(range)
            } else {
                build_overview_body(range)
            }
        },
    );

    let mut card = Card::new()
        .kind(CardKind::Surface)
        .border(SemanticColorRole::BorderSoft)
        .radius(RadiusTier::Xl)
        .accessible_name("使用统计");
    card.style = card
        .style
        .clone()
        .padding_step(SpacingStep::Lg, SpacingStep::Md)
        .gap_step(SpacingStep::Md);
    {
        let layout = card.style.layout_mut();
        layout.direction = Some(FlexDirection::Column);
        layout.width = Some(LengthSpec::Fill);
        layout.max_width = Some(LengthSpec::Px(CARD_WIDTH_PX));
        layout.min_width = Some(LengthSpec::Px(0.0));
    }

    bind_target(
        widget(card).children((header_bar, body)),
        target_ids::USAGE_OVERVIEW_CARD,
    )
}

pub(super) fn build_welcome_header(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings = store.settings();

    let init_hint = when(
        move || !shell.providers_initialized().get(),
        move || {
            widget(
                Text::new("正在初始化模型服务...")
                    .role(TypeRole::Meta)
                    .color(SemanticColorRole::Muted)
                    .nowrap(true),
            )
        },
    );

    let onboarding_strip = when(
        move || shell.providers_initialized().get() && !settings.provider_ready().get(),
        move || {
            let configure_btn = bind_target(
                widget(
                    Button::new("配置模型服务")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small)
                        .icon(tabler::KEY),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        SettingsMsg::SelectSettingsSection(SettingsSection::Providers),
                    ));
                }),
                target_ids::WELCOME_CONFIGURE_PROVIDER,
            );

            let env_chips = when(
                move || !settings.detected_env_providers().is_empty(),
                move || {
                    settings
                        .detected_env_providers()
                        .keyed(|row| row.env_var.clone())
                        .each(|row| {
                            let env_var = row.env_var().get_untracked();
                            let label = row.label().get_untracked();
                            let target = target_ids::welcome_env_import_target_id(&env_var);
                            bind_target(
                                widget(
                                    Button::new(format!("一键导入 {label} ({env_var})"))
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small)
                                        .icon(tabler::SPARKLES),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            SettingsMsg::ImportEnvProvider(env_var.clone()),
                                        ));
                                    },
                                ),
                                target,
                            )
                        })
                        .container(widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xs)
                                .justify(JustifySpec::Center),
                        ))
                },
            );

            widget(horizontal_scroll_strip("快速配置操作")).children(
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xs)
                        .align(AlignSpec::Center)
                        .justify(JustifySpec::Center),
                )
                .children((configure_btn, env_chips)),
            )
        },
    );

    bind_target(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Md)
                .align(AlignSpec::Center)
                .width(LengthSpec::Percent(100.0))
                .min_width(LengthSpec::Px(0.0)),
        ),
        target_ids::TIMELINE,
    )
    .children((build_usage_card(store), init_hint, onboarding_strip))
}
