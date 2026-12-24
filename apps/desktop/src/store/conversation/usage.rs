use std::time::{SystemTime, UNIX_EPOCH};

use lilia_harness::{
    DEFAULT_USAGE_HEATMAP_WEEKS, GlobalUsageStats, ModelUsageStats, UsageHeatmapDay,
    UsageRangeStats, usage_stats::compute_global_usage_stats,
};
use nana_ui::runtime::view::Store;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct UsageHeatmapDayRow {
    pub date_label: String,
    pub month: u32,
    pub day: u32,
    pub weekday: u8,
    pub tokens: u64,
    pub sessions: u32,
    pub level: u8,
    pub is_future: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ModelUsageRow {
    pub model_id: String,
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub sessions: u32,
    pub share_percent: u8,
    pub estimated_cost_label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct UsageRangeOverview {
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_hit_label: String,
    pub estimated_cost_label: String,
    pub total_sessions: u32,
    pub total_messages: u64,
    pub active_days: u32,
    pub current_streak_days: u32,
    pub peak_hour_label: String,
    pub favorite_model: String,
    pub models: Vec<ModelUsageRow>,
    pub heatmap_days: Vec<UsageHeatmapDayRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct GlobalUsageOverview {
    pub heatmap_weeks: usize,
    pub all: UsageRangeOverview,
    pub days_30: UsageRangeOverview,
    pub days_7: UsageRangeOverview,
}

pub fn format_cost(cost_usd: f64) -> String {
    if cost_usd > 0.0 && cost_usd < 0.01 {
        format!("${cost_usd:.4}")
    } else {
        format!("${cost_usd:.2}")
    }
}

fn format_cost_label(has_cost: bool, cost_usd: f64) -> String {
    if has_cost && cost_usd.is_finite() {
        format_cost(cost_usd)
    } else {
        String::from("--")
    }
}

fn map_heatmap_days(days: &[UsageHeatmapDay]) -> Vec<UsageHeatmapDayRow> {
    days.iter()
        .map(|d| UsageHeatmapDayRow {
            date_label: d.date_label.clone(),
            month: d.month,
            day: d.day,
            weekday: d.weekday,
            tokens: d.tokens,
            sessions: d.sessions,
            level: d.level,
            is_future: d.is_future,
        })
        .collect()
}

fn map_model_rows(models: &[ModelUsageStats], total_tokens: u64) -> Vec<ModelUsageRow> {
    models
        .iter()
        .map(|m| {
            let share_percent = if total_tokens > 0 {
                ((m.total_tokens as f64 / total_tokens as f64) * 100.0)
                    .round()
                    .clamp(0.0, 100.0) as u8
            } else {
                0
            };
            ModelUsageRow {
                model_id: m.model_id.clone(),
                total_tokens: m.total_tokens,
                input_tokens: m.input_tokens,
                output_tokens: m.output_tokens,
                cache_read_tokens: m.cache_read_tokens,
                sessions: m.sessions,
                share_percent,
                estimated_cost_label: format_cost_label(m.has_cost_estimate, m.estimated_cost_usd),
            }
        })
        .collect()
}

impl UsageRangeOverview {
    pub fn from_harness(stats: &UsageRangeStats) -> Self {
        Self {
            total_tokens: stats.total_tokens,
            input_tokens: stats.input_tokens,
            output_tokens: stats.output_tokens,
            cache_read_tokens: stats.cache_read_tokens,
            cache_hit_label: crate::store::settings::format_cache_hit_ratio(
                stats.cache_hit_ratio,
                stats.total_tokens,
            ),
            estimated_cost_label: format_cost_label(
                stats.has_cost_estimate,
                stats.estimated_cost_usd,
            ),
            total_sessions: stats.total_sessions,
            total_messages: stats.total_messages,
            active_days: stats.active_days,
            current_streak_days: stats.current_streak_days,
            peak_hour_label: stats
                .peak_hour
                .map(|h| format!("{h:02}:00"))
                .unwrap_or_else(|| String::from("--")),
            favorite_model: stats.favorite_model.clone().unwrap_or_default(),
            models: map_model_rows(&stats.models, stats.total_tokens),
            heatmap_days: map_heatmap_days(&stats.heatmap_days),
        }
    }
}

impl GlobalUsageOverview {
    pub fn from_harness(stats: &GlobalUsageStats) -> Self {
        let all = UsageRangeOverview {
            total_tokens: stats.total_tokens,
            input_tokens: stats.input_tokens,
            output_tokens: stats.output_tokens,
            cache_read_tokens: stats.cache_read_tokens,
            cache_hit_label: crate::store::settings::format_cache_hit_ratio(
                stats.cache_hit_ratio,
                stats.total_tokens,
            ),
            estimated_cost_label: format_cost_label(
                stats.has_cost_estimate,
                stats.estimated_cost_usd,
            ),
            total_sessions: stats.total_sessions,
            total_messages: stats.total_messages,
            active_days: stats.active_days,
            current_streak_days: stats.current_streak_days,
            peak_hour_label: stats
                .peak_hour
                .map(|h| format!("{h:02}:00"))
                .unwrap_or_else(|| String::from("--")),
            favorite_model: stats.favorite_model.clone().unwrap_or_default(),
            models: map_model_rows(&stats.models, stats.total_tokens),
            heatmap_days: map_heatmap_days(&stats.heatmap_days),
        };
        Self {
            heatmap_weeks: stats.heatmap_weeks.max(1),
            all,
            days_30: UsageRangeOverview::from_harness(&stats.range_30d),
            days_7: UsageRangeOverview::from_harness(&stats.range_7d),
        }
    }

    pub fn for_range(&self, range_days: u32) -> &UsageRangeOverview {
        match range_days {
            30 => &self.days_30,
            7 => &self.days_7,
            _ => &self.all,
        }
    }

    /// Empty 26-week calendar grid for immediate initial mount before async DB hydration completes.
    pub fn empty_grid_now() -> Self {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(0))
            .unwrap_or(0);
        let empty = compute_global_usage_stats(&[], now_ms, 0, DEFAULT_USAGE_HEATMAP_WEEKS);
        Self::from_harness(&empty)
    }
}
