use std::collections::{BTreeMap, BTreeSet, HashSet};

use mutsuki_agent_contracts::AgentUsage;
use serde::{Deserialize, Serialize};

use crate::answered_by::{PricedModel, priced_model};
use crate::pricing::{
    estimate_usage_cost_usd_for_protocol, input_tokens_exclude_cache_for_protocol,
    lookup_model_spec,
};
use crate::session_digest::SessionDigest;

pub const DEFAULT_USAGE_HEATMAP_WEEKS: usize = 26;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageHeatmapDay {
    pub date_label: String,
    pub month: u32,
    pub day: u32,
    /// `0 = Monday .. 6 = Sunday`.
    pub weekday: u8,
    pub tokens: u64,
    pub sessions: u32,
    /// Intensity bucket `0..=4`.
    pub level: u8,
    pub is_future: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelUsageStats {
    pub model_id: String,
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub sessions: u32,
    pub estimated_cost_usd: f64,
    pub has_cost_estimate: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsageRangeStats {
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_hit_ratio: Option<f64>,
    pub estimated_cost_usd: f64,
    pub has_cost_estimate: bool,
    pub total_sessions: u32,
    pub total_messages: u64,
    pub active_days: u32,
    pub current_streak_days: u32,
    pub peak_hour: Option<u8>,
    pub favorite_model: Option<String>,
    pub models: Vec<ModelUsageStats>,
    pub heatmap_days: Vec<UsageHeatmapDay>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlobalUsageStats {
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_hit_ratio: Option<f64>,
    pub estimated_cost_usd: f64,
    pub has_cost_estimate: bool,
    pub total_sessions: u32,
    pub total_messages: u64,
    pub active_days: u32,
    pub current_streak_days: u32,
    pub peak_hour: Option<u8>,
    pub favorite_model: Option<String>,
    pub models: Vec<ModelUsageStats>,
    pub heatmap_weeks: usize,
    pub heatmap_days: Vec<UsageHeatmapDay>,
    pub range_30d: UsageRangeStats,
    pub range_7d: UsageRangeStats,
}

pub struct SessionUsageInput<'a> {
    pub session_id: &'a str,
    pub(crate) digest: &'a SessionDigest,
    pub updated_at_ms: i64,
    /// What answered where the log does not say it.
    pub model_id: Option<String>,
    pub protocol_family: Option<String>,
    /// The protocol of a provider.
    pub protocol_of: &'a dyn Fn(&str) -> Option<String>,
}

/// Converts days since Unix epoch (`1970-01-01 = 0`) to `(year, month, day)`.
///
/// Uses Howard Hinnant's civil-from-days algorithm so calendar bucketing needs no external crate.
pub fn civil_from_days(days_since_epoch: i64) -> (i32, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u32, d as u32)
}

/// `0 = Monday .. 6 = Sunday`. (`1970-01-01` was Thursday = `3`.)
pub fn weekday_mon0(days_since_epoch: i64) -> u8 {
    (days_since_epoch + 3).rem_euclid(7) as u8
}

pub(crate) fn local_day_from_unix_ms(unix_ms: i64, tz_offset_secs: i64) -> i64 {
    let local_secs = unix_ms.div_euclid(1_000).saturating_add(tz_offset_secs);
    local_secs.div_euclid(86_400)
}

fn local_hour_from_unix_ms(unix_ms: i64, tz_offset_secs: i64) -> u8 {
    let local_secs = unix_ms.div_euclid(1_000).saturating_add(tz_offset_secs);
    local_secs.div_euclid(3_600).rem_euclid(24) as u8
}

pub(crate) fn usage_tokens(usage: &AgentUsage) -> u64 {
    if usage.total_tokens > 0 {
        usage.total_tokens
    } else {
        usage.input_tokens.saturating_add(usage.output_tokens)
    }
}

pub(crate) fn add_usage(sum: &mut AgentUsage, usage: &AgentUsage) {
    let add = |sum: &mut u64, more: u64| *sum = sum.saturating_add(more);
    add(&mut sum.input_tokens, usage.input_tokens);
    add(&mut sum.output_tokens, usage.output_tokens);
    add(&mut sum.cache_read_tokens, usage.cache_read_tokens);
    add(&mut sum.cache_creation_tokens, usage.cache_creation_tokens);
    add(&mut sum.total_tokens, usage_tokens(usage));
}

/// `None` if the price of the model is not known.
pub(crate) fn usage_cost_usd(
    protocol_family: Option<&str>,
    model_id: Option<&str>,
    usage: &AgentUsage,
) -> Option<f64> {
    let model = model_id.map(str::trim).filter(|model| !model.is_empty())?;
    lookup_model_spec(model)?;
    Some(estimate_usage_cost_usd_for_protocol(
        protocol_family,
        Some(model),
        usage,
    ))
}

/// What a session adds to the statistics.
struct SessionLog<'a> {
    input: &'a SessionUsageInput<'a>,
    /// Without those that an earlier session has as well: a fork starts with a copy of its source.
    entries: Vec<LogEntry>,
    has_message_events: bool,
}

struct LogEntry {
    /// Unix epoch milliseconds, 0 if it is not known.
    at_ms: i64,
    /// By the model that answered. `None` for a message.
    usage: Option<Vec<(PricedModel, AgentUsage)>>,
}

fn session_logs<'a>(records: &'a [SessionUsageInput<'a>]) -> Vec<SessionLog<'a>> {
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    enum Kind {
        Sent,
        Answered,
        Usage,
    }
    let mut counted = HashSet::new();
    records
        .iter()
        .map(|input| {
            let digest = input.digest;
            let otherwise = (input.model_id.clone(), input.protocol_family.clone());
            let mut entries = Vec::new();
            let mut add = |kind, turn_id: &'a str, event_id: &'a str, recorded_at, usage| {
                if counted.insert((kind, turn_id, event_id, recorded_at)) {
                    entries.push(LogEntry {
                        at_ms: if recorded_at > 0 {
                            recorded_at
                        } else {
                            input.updated_at_ms.max(0)
                        },
                        usage,
                    });
                }
            };
            for (kind, messages) in [
                (Kind::Sent, &digest.sent),
                (Kind::Answered, &digest.answered),
            ] {
                for message in messages {
                    add(
                        kind,
                        &message.turn_id,
                        &message.event_id,
                        message.at_ms,
                        None,
                    );
                }
            }
            for entry in &digest.usage {
                let shares = entry.usage.iter().map(|(by, usage)| {
                    let model = priced_model(by.as_ref(), &otherwise, input.protocol_of);
                    (model, usage.clone())
                });
                let shares = Some(shares.collect());
                add(
                    Kind::Usage,
                    &entry.turn_id,
                    &entry.event_id,
                    entry.at_ms,
                    shares,
                );
            }
            SessionLog {
                input,
                entries,
                has_message_events: !digest.sent.is_empty() || !digest.answered.is_empty(),
            }
        })
        .collect()
}

#[derive(Default)]
struct ModelAccum {
    total_tokens: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    sessions: u32,
    estimated_cost_usd: f64,
    has_cost_estimate: bool,
}

fn compute_range_stats(
    logs: &[SessionLog<'_>],
    today_day: i64,
    start_day: i64,
    end_day: i64,
    tz_offset_secs: i64,
    weeks: usize,
    range_days: Option<i64>,
) -> UsageRangeStats {
    let min_day = range_days.map(|n| today_day - n + 1);
    let day_in_range = |day_idx: i64| -> bool {
        match min_day {
            Some(min) => day_idx >= min && day_idx <= today_day,
            None => true,
        }
    };

    let mut total_tokens = 0u64;
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    let mut cache_read_tokens = 0u64;
    let mut cache_creation_tokens = 0u64;
    let mut cache_denom = 0u64;
    let mut estimated_cost_usd = 0.0f64;
    let mut has_cost_estimate = false;
    let mut total_sessions = 0u32;
    let mut total_messages = 0u64;

    let mut daily_tokens: BTreeMap<i64, u64> = BTreeMap::new();
    let mut daily_sessions: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();
    let mut hourly_tokens = [0u64; 24];
    let mut named_model_tokens: BTreeMap<String, u64> = BTreeMap::new();
    let mut model_accums: BTreeMap<String, ModelAccum> = BTreeMap::new();

    for log in logs {
        let record = log.input;
        let mut session_usage: BTreeMap<&PricedModel, AgentUsage> = BTreeMap::new();
        let mut session_has_usage = false;
        let mut session_messages = 0u64;
        let fallback_ts = record.updated_at_ms.max(0);

        for entry in &log.entries {
            let raw_ts = entry.at_ms;
            let event_in_range = if raw_ts > 0 {
                day_in_range(local_day_from_unix_ms(raw_ts, tz_offset_secs))
            } else {
                range_days.is_none()
            };
            if !event_in_range {
                continue;
            }

            match &entry.usage {
                None => session_messages = session_messages.saturating_add(1),
                Some(shares) => {
                    let mut event_total = 0u64;
                    for (model, usage) in shares {
                        event_total = event_total.saturating_add(usage_tokens(usage));
                        add_usage(session_usage.entry(model).or_default(), usage);
                    }
                    if event_total > 0 {
                        session_has_usage = true;
                    }

                    if raw_ts > 0 && event_total > 0 {
                        let day_idx = local_day_from_unix_ms(raw_ts, tz_offset_secs);
                        let entry = daily_tokens.entry(day_idx).or_insert(0);
                        *entry = entry.saturating_add(event_total);
                        daily_sessions
                            .entry(day_idx)
                            .or_default()
                            .insert(record.session_id.to_owned());

                        let hour = usize::from(local_hour_from_unix_ms(raw_ts, tz_offset_secs));
                        hourly_tokens[hour] = hourly_tokens[hour].saturating_add(event_total);
                    }
                }
            }
        }

        if !log.has_message_events && record.digest.message_count > 0 {
            let fallback_in_range = if fallback_ts > 0 {
                day_in_range(local_day_from_unix_ms(fallback_ts, tz_offset_secs))
            } else {
                range_days.is_none()
            };
            if fallback_in_range {
                session_messages = record.digest.message_count as u64;
            }
        }

        total_messages = total_messages.saturating_add(session_messages);

        if !session_has_usage {
            continue;
        }

        total_sessions = total_sessions.saturating_add(1);
        for ((model, protocol), usage) in &session_usage {
            if usage_tokens(usage) == 0 {
                continue;
            }
            total_tokens = total_tokens.saturating_add(usage.total_tokens);
            input_tokens = input_tokens.saturating_add(usage.input_tokens);
            output_tokens = output_tokens.saturating_add(usage.output_tokens);
            cache_read_tokens = cache_read_tokens.saturating_add(usage.cache_read_tokens);
            cache_creation_tokens =
                cache_creation_tokens.saturating_add(usage.cache_creation_tokens);

            let clean_model = model.as_deref().map(str::trim).filter(|m| !m.is_empty());
            let protocol = protocol.as_deref();

            if input_tokens_exclude_cache_for_protocol(protocol, clean_model, usage) {
                cache_denom = cache_denom.saturating_add(
                    usage
                        .input_tokens
                        .saturating_add(usage.cache_read_tokens)
                        .saturating_add(usage.cache_creation_tokens),
                );
            } else {
                cache_denom =
                    cache_denom.saturating_add(usage.input_tokens.max(usage.cache_read_tokens));
            }

            if let Some(model) = clean_model {
                *named_model_tokens.entry(model.to_owned()).or_insert(0) += usage.total_tokens;
            }
            let cost = usage_cost_usd(protocol, clean_model, usage);
            if let Some(cost) = cost {
                has_cost_estimate = true;
                estimated_cost_usd += cost;
            }

            let model_key = clean_model.unwrap_or("默认模型").to_owned();
            let entry = model_accums.entry(model_key).or_default();
            entry.total_tokens = entry.total_tokens.saturating_add(usage.total_tokens);
            entry.input_tokens = entry.input_tokens.saturating_add(usage.input_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(usage.output_tokens);
            entry.cache_read_tokens = entry
                .cache_read_tokens
                .saturating_add(usage.cache_read_tokens);
            entry.sessions = entry.sessions.saturating_add(1);
            if let Some(cost) = cost {
                entry.has_cost_estimate = true;
                entry.estimated_cost_usd += cost;
            }
        }
    }

    let cache_hit_ratio = if cache_denom > 0 {
        Some((cache_read_tokens as f64 / cache_denom as f64).clamp(0.0, 1.0))
    } else {
        None
    };

    let active_days = daily_tokens.values().filter(|&&t| t > 0).count() as u32;
    let current_streak_days = {
        let mut cursor = if daily_tokens.get(&today_day).copied().unwrap_or(0) > 0 {
            today_day
        } else {
            today_day - 1
        };
        let mut streak = 0u32;
        while daily_tokens.get(&cursor).copied().unwrap_or(0) > 0 {
            streak = streak.saturating_add(1);
            cursor -= 1;
        }
        streak
    };

    let peak_hour = hourly_tokens
        .iter()
        .enumerate()
        .filter(|&(_, &tok)| tok > 0)
        .max_by(|(h1, t1), (h2, t2)| t1.cmp(t2).then_with(|| h2.cmp(h1)))
        .map(|(h, _)| h as u8);

    let favorite_model = named_model_tokens
        .into_iter()
        .max_by(|(a_name, a_tok), (b_name, b_tok)| {
            a_tok.cmp(b_tok).then_with(|| b_name.cmp(a_name))
        })
        .map(|(name, _)| name);

    let mut models: Vec<ModelUsageStats> = model_accums
        .into_iter()
        .map(|(model_id, acc)| ModelUsageStats {
            model_id,
            total_tokens: acc.total_tokens,
            input_tokens: acc.input_tokens,
            output_tokens: acc.output_tokens,
            cache_read_tokens: acc.cache_read_tokens,
            sessions: acc.sessions,
            estimated_cost_usd: acc.estimated_cost_usd,
            has_cost_estimate: acc.has_cost_estimate,
        })
        .collect();
    models.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| a.model_id.cmp(&b.model_id))
    });

    let max_window_tokens = (start_day..=today_day)
        .filter(|&d| day_in_range(d))
        .filter_map(|d| daily_tokens.get(&d).copied())
        .max()
        .unwrap_or(0);

    let mut heatmap_days = Vec::with_capacity(weeks * 7);
    for day_idx in start_day..=end_day {
        let (year, month, day) = civil_from_days(day_idx);
        let weekday = weekday_mon0(day_idx);
        let is_future = day_idx > today_day;
        let in_scope = !is_future && day_in_range(day_idx);
        let tokens = if in_scope {
            daily_tokens.get(&day_idx).copied().unwrap_or(0)
        } else {
            0
        };
        let sessions = if in_scope {
            daily_sessions
                .get(&day_idx)
                .map(|s| s.len() as u32)
                .unwrap_or(0)
        } else {
            0
        };
        let level = if !in_scope || tokens == 0 || max_window_tokens == 0 {
            0
        } else {
            let scaled = ((tokens as f64 / max_window_tokens as f64) * 4.0).ceil();
            (scaled as u8).clamp(1, 4)
        };
        heatmap_days.push(UsageHeatmapDay {
            date_label: format!("{year:04}-{month:02}-{day:02}"),
            month,
            day,
            weekday,
            tokens,
            sessions,
            level,
            is_future,
        });
    }

    UsageRangeStats {
        total_tokens,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
        cache_hit_ratio,
        estimated_cost_usd,
        has_cost_estimate,
        total_sessions,
        total_messages,
        active_days,
        current_streak_days,
        peak_hour,
        favorite_model,
        models,
        heatmap_days,
    }
}

pub fn compute_global_usage_stats(
    records: &[SessionUsageInput<'_>],
    now_unix_ms: i64,
    tz_offset_secs: i64,
    heatmap_weeks: usize,
) -> GlobalUsageStats {
    let weeks = heatmap_weeks.max(1);
    let today_day = local_day_from_unix_ms(now_unix_ms, tz_offset_secs);
    let today_weekday = weekday_mon0(today_day);
    let current_week_monday = today_day - i64::from(today_weekday);
    let start_day = current_week_monday - ((weeks - 1) as i64) * 7;
    let end_day = current_week_monday + 6;

    let logs = session_logs(records);
    let all = compute_range_stats(
        &logs,
        today_day,
        start_day,
        end_day,
        tz_offset_secs,
        weeks,
        None,
    );
    let range_30d = compute_range_stats(
        &logs,
        today_day,
        start_day,
        end_day,
        tz_offset_secs,
        weeks,
        Some(30),
    );
    let range_7d = compute_range_stats(
        &logs,
        today_day,
        start_day,
        end_day,
        tz_offset_secs,
        weeks,
        Some(7),
    );

    GlobalUsageStats {
        total_tokens: all.total_tokens,
        input_tokens: all.input_tokens,
        output_tokens: all.output_tokens,
        cache_read_tokens: all.cache_read_tokens,
        cache_creation_tokens: all.cache_creation_tokens,
        cache_hit_ratio: all.cache_hit_ratio,
        estimated_cost_usd: all.estimated_cost_usd,
        has_cost_estimate: all.has_cost_estimate,
        total_sessions: all.total_sessions,
        total_messages: all.total_messages,
        active_days: all.active_days,
        current_streak_days: all.current_streak_days,
        peak_hour: all.peak_hour,
        favorite_model: all.favorite_model,
        models: all.models,
        heatmap_weeks: weeks,
        heatmap_days: all.heatmap_days,
        range_30d,
        range_7d,
    }
}

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::{AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentSession};
    use mutsuki_agent_sdk::{session_cell_ref, session_resource_ref};

    use super::*;

    fn make_session_with_usage(id: &str, events: Vec<(u64, AgentUsage)>) -> SessionDigest {
        let mut session = AgentSession::new(
            id,
            "lilia.profile.standard",
            session_resource_ref("test", id),
            session_cell_ref("test", id),
        );
        for (idx, (ts_ms, usage)) in events.into_iter().enumerate() {
            let mut meta = AgentEventMeta::new(format!("e-{idx}"), "test");
            meta.timestamp_unix_ms = ts_ms;
            let turn_id = format!("t-{idx}");
            session.events.push(AgentEventEnvelope {
                session_id: id.to_owned(),
                sequence: (idx * 3 + 1) as u64,
                meta: meta.clone(),
                event: AgentEvent::UserMessage {
                    turn_id: turn_id.clone(),
                    content: "hi".into(),
                    metadata: None,
                },
            });
            session.events.push(AgentEventEnvelope {
                session_id: id.to_owned(),
                sequence: (idx * 3 + 2) as u64,
                meta: meta.clone(),
                event: AgentEvent::FinalResponse {
                    turn_id: turn_id.clone(),
                    summary: "done".into(),
                    result: None,
                },
            });
            session.events.push(AgentEventEnvelope {
                session_id: id.to_owned(),
                sequence: (idx * 3 + 3) as u64,
                meta,
                event: AgentEvent::Usage { turn_id, usage },
            });
        }
        SessionDigest::of(&session)
    }

    #[test]
    fn civil_calendar_and_weekday_match_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(weekday_mon0(0), 3); // Thursday

        // 2026-12-08 is a Tuesday (weekday_mon0 == 1)
        let ts_2026_12_08_utc_ms = 1_796_688_000_000i64;
        let day = local_day_from_unix_ms(ts_2026_12_08_utc_ms, 0);
        assert_eq!(civil_from_days(day), (2026, 12, 8));
        assert_eq!(weekday_mon0(day), 1);
    }

    #[test]
    fn empty_sessions_produce_zero_stats_and_aligned_grid() {
        // 2026-12-08 12:00 UTC (Tuesday)
        let now_ms = 1_796_731_200_000i64;
        let stats = compute_global_usage_stats(&[], now_ms, 0, DEFAULT_USAGE_HEATMAP_WEEKS);
        assert_eq!(stats.total_tokens, 0);
        assert_eq!(stats.total_sessions, 0);
        assert_eq!(stats.total_messages, 0);
        assert_eq!(stats.active_days, 0);
        assert_eq!(stats.current_streak_days, 0);
        assert_eq!(stats.peak_hour, None);
        assert_eq!(stats.favorite_model, None);
        assert!(stats.models.is_empty());
        assert_eq!(stats.heatmap_weeks, 26);
        assert_eq!(stats.heatmap_days.len(), 182);
        assert_eq!(stats.range_30d.heatmap_days.len(), 182);
        assert_eq!(stats.range_7d.heatmap_days.len(), 182);
        assert_eq!(stats.heatmap_days.first().unwrap().weekday, 0);
        assert_eq!(stats.heatmap_days.last().unwrap().weekday, 6);
        // Tuesday (idx 1) -> Wed..Sun of last week (5 days) are future
        let future_count = stats.heatmap_days.iter().filter(|d| d.is_future).count();
        assert_eq!(future_count, 5);
        assert!(stats.heatmap_days.iter().all(|d| d.level == 0));
    }

    #[test]
    fn aggregates_tokens_cost_streak_timezone_peak_hour_and_ranges() {
        // Today in UTC+8: 2026-12-08 20:00+08:00 == 2026-12-08 12:00 UTC
        let tz_plus8 = 8 * 3600;
        let now_ms = 1_796_731_200_000i64;
        // 2026-12-07 23:30 UTC -> 2026-12-08 07:30+08:00 (today in UTC+8, hour 7)
        let utc_late_dec7_ms = 1_796_686_200_000u64;
        // 2026-12-07 10:00+08:00 == 2026-12-07 02:00 UTC (yesterday in UTC+8, hour 10)
        let dec7_local_ms = 1_796_608_800_000i64;
        // 45 days ago -> included in All, excluded from 30d & 7d
        let old_ms = (now_ms - 45 * 86_400_000) as u64;

        let s1 = make_session_with_usage(
            "s1",
            vec![(utc_late_dec7_ms, AgentUsage::with_cache(1_000, 500, 800, 0))],
        );
        // s2 has timestamp_unix_ms == 0, so it falls back to updated_at_ms (yesterday local, hour 10)
        let s2 = make_session_with_usage(
            "s2",
            vec![(0, AgentUsage::with_cache(2_000, 1_000, 500, 0))],
        );
        // s3 is 45 days old
        let s3 = make_session_with_usage(
            "s3",
            vec![(old_ms, AgentUsage::with_cache(4_000, 1_000, 0, 0))],
        );

        let inputs = vec![
            SessionUsageInput {
                session_id: "s1",
                digest: &s1,
                updated_at_ms: 0,
                model_id: Some("deepseek-chat".into()),
                protocol_family: Some("openai.chat-completions".into()),
                protocol_of: &|_| None,
            },
            SessionUsageInput {
                session_id: "s2",
                digest: &s2,
                updated_at_ms: dec7_local_ms,
                model_id: Some("claude-sonnet-4".into()),
                protocol_family: Some("anthropic.messages".into()),
                protocol_of: &|_| None,
            },
            SessionUsageInput {
                session_id: "s3",
                digest: &s3,
                updated_at_ms: old_ms as i64,
                model_id: Some("deepseek-chat".into()),
                protocol_family: Some("openai.chat-completions".into()),
                protocol_of: &|_| None,
            },
        ];

        let stats = compute_global_usage_stats(&inputs, now_ms, tz_plus8, 26);
        assert_eq!(stats.total_sessions, 3);
        assert_eq!(stats.total_messages, 6);
        assert_eq!(stats.total_tokens, 9_500);
        assert_eq!(stats.input_tokens, 7_000);
        assert_eq!(stats.output_tokens, 2_500);
        assert_eq!(stats.cache_read_tokens, 1_300);
        assert!(stats.has_cost_estimate);
        assert!(stats.estimated_cost_usd > 0.0);
        assert_eq!(stats.active_days, 3);
        assert_eq!(stats.current_streak_days, 2);
        assert_eq!(stats.favorite_model.as_deref(), Some("deepseek-chat"));
        assert_eq!(stats.models.len(), 2);
        assert_eq!(stats.models[0].model_id, "deepseek-chat");
        assert_eq!(stats.models[0].total_tokens, 6_500);

        // 30d & 7d filter out the 45-day-old session s3
        assert_eq!(stats.range_30d.total_sessions, 2);
        assert_eq!(stats.range_30d.total_messages, 4);
        assert_eq!(stats.range_30d.total_tokens, 4_500);
        assert_eq!(stats.range_30d.peak_hour, Some(10));
        assert_eq!(
            stats.range_30d.favorite_model.as_deref(),
            Some("claude-sonnet-4")
        );
        assert_eq!(stats.range_7d.total_sessions, 2);
        assert_eq!(stats.range_7d.total_tokens, 4_500);

        let dec8 = stats
            .heatmap_days
            .iter()
            .find(|d| d.date_label == "2026-12-08")
            .expect("dec 8 present");
        assert_eq!(dec8.tokens, 1_500);
        assert_eq!(dec8.sessions, 1);

        let dec7 = stats
            .heatmap_days
            .iter()
            .find(|d| d.date_label == "2026-12-07")
            .expect("dec 7 present");
        assert_eq!(dec7.tokens, 3_000);
        assert_eq!(dec7.sessions, 1);
    }

    #[test]
    fn streak_continues_from_yesterday_if_today_has_no_usage_yet() {
        let now_ms = 1_796_731_200_000i64; // 2026-12-08 12:00 UTC
        let yesterday_ms = (now_ms - 86_400_000) as u64;
        let two_days_ago_ms = (now_ms - 2 * 86_400_000) as u64;
        let s = make_session_with_usage(
            "s-streak",
            vec![
                (yesterday_ms, AgentUsage::with_cache(100, 50, 0, 0)),
                (two_days_ago_ms, AgentUsage::with_cache(200, 50, 0, 0)),
            ],
        );
        let inputs = vec![SessionUsageInput {
            session_id: "s-streak",
            digest: &s,
            updated_at_ms: now_ms,
            model_id: None,
            protocol_family: None,
            protocol_of: &|_| None,
        }];
        let stats = compute_global_usage_stats(&inputs, now_ms, 0, 26);
        assert_eq!(stats.active_days, 2);
        assert_eq!(stats.current_streak_days, 2);
    }
}
