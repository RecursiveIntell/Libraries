//! Schedule occurrence construction: one-shot occurrences and recurring rules.
//!
//! Recurring rules are pure: given a window they list the due times, and each
//! due time becomes an ordinary [`ScheduleOccurrenceV1`] whose occurrence key
//! is the due time itself. Re-listing the same window yields the same
//! idempotency keys, so the durable queue drops repeats.

use aidens_contracts::{ArtifactId, CanonicalToolSideEffectClass, ScheduleOccurrenceV1};
use chrono::{
    DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc,
    Offset, Weekday,
};
use chrono_tz::{GapInfo, Tz};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ScheduleError {
    #[error("schedule id must not be empty")]
    EmptyScheduleId,
    #[error("occurrence key must not be empty")]
    EmptyOccurrenceKey,
    #[error("recurrence interval must be at least one second")]
    ZeroInterval,
    #[error("recurrence time {hour:02}:{minute:02} is not a valid time of day")]
    InvalidTimeOfDay { hour: u32, minute: u32 },
    #[error("utc offset {0} minutes is outside -18h..=+18h")]
    InvalidUtcOffset(i32),
    #[error("weekly recurrence needs at least one weekday")]
    NoWeekdays,
    #[error("unknown weekday '{0}'")]
    UnknownWeekday(String),
    #[error("catch-up limit must be at least one occurrence")]
    ZeroCatchUp,
    #[error("unknown time zone '{0}'; use an IANA name such as America/Chicago")]
    UnknownTimeZone(String),
    #[error("set either time_zone or a non-zero utc_offset_minutes, not both")]
    ConflictingZone,
    #[error("no recurrence instant is representable within the calendar range")]
    DateOutOfRange,
}

/// How a recurring schedule repeats.
///
/// Daily and weekly rules run at a wall-clock time. With `time_zone` set to an
/// IANA name (for example `America/Chicago`), that time follows the zone's
/// daylight-saving changes. Without it, `utc_offset_minutes` is a fixed offset
/// that never changes.
///
/// Across a daylight-saving change in a named zone:
/// - a time skipped when clocks go forward runs at the first valid local time
///   after the skipped stretch (02:30 on a 02:00 to 03:00 jump runs at 03:00);
/// - a time that happens twice when clocks go back runs once, at the earlier
///   of the two instants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RecurrenceRuleV1 {
    /// Every `every_seconds`, counted from `anchor`.
    Interval {
        anchor: DateTime<Utc>,
        every_seconds: u64,
    },
    /// Once a day at `hour:minute` in the given offset.
    Daily {
        hour: u32,
        minute: u32,
        #[serde(default)]
        utc_offset_minutes: i32,
        /// IANA time zone name. When set, the time follows daylight saving.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_zone: Option<String>,
    },
    /// On the listed weekdays (`mon`..`sun`) at `hour:minute` in the offset.
    Weekly {
        weekdays: Vec<String>,
        hour: u32,
        minute: u32,
        #[serde(default)]
        utc_offset_minutes: i32,
        /// IANA time zone name. When set, the time follows daylight saving.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_zone: Option<String>,
    },
}

/// A recurring schedule: its id, rule and how many missed runs to catch up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecurringScheduleV1 {
    pub schedule_id: String,
    pub rule: RecurrenceRuleV1,
    /// Most occurrences to emit for one window. Older due times beyond this
    /// are counted as missed, never silently dropped.
    #[serde(default = "default_max_catch_up")]
    pub max_catch_up: u32,
}

fn default_max_catch_up() -> u32 {
    1
}

/// Occurrences due in a window, plus the count of older ones not emitted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DueOccurrencesV1 {
    pub schedule_id: String,
    pub window_start_exclusive: DateTime<Utc>,
    pub window_end_inclusive: DateTime<Utc>,
    pub occurrences: Vec<ScheduleOccurrenceV1>,
    pub missed_count: u64,
    /// True when scanning stopped early, so `missed_count` is a minimum.
    pub missed_count_is_lower_bound: bool,
    pub next_due_at: Option<DateTime<Utc>>,
}

/// Upper bound on due times listed per window, so a long-idle schedule with a
/// one-second interval cannot allocate without limit.
const MAX_SCAN: u64 = 100_000;

impl RecurrenceRuleV1 {
    pub fn validate(&self) -> Result<(), ScheduleError> {
        match self {
            Self::Interval { every_seconds, .. } => {
                if *every_seconds == 0 {
                    return Err(ScheduleError::ZeroInterval);
                }
            }
            Self::Daily {
                hour,
                minute,
                utc_offset_minutes,
                time_zone,
            } => {
                time_of_day(*hour, *minute)?;
                WallClockZone::resolve(*utc_offset_minutes, time_zone.as_deref())?;
            }
            Self::Weekly {
                weekdays,
                hour,
                minute,
                utc_offset_minutes,
                time_zone,
            } => {
                time_of_day(*hour, *minute)?;
                WallClockZone::resolve(*utc_offset_minutes, time_zone.as_deref())?;
                parse_weekdays(weekdays)?;
            }
        }
        Ok(())
    }

    /// The first due time strictly after `after`.
    pub fn next_after(&self, after: DateTime<Utc>) -> Result<DateTime<Utc>, ScheduleError> {
        self.validate()?;
        match self {
            Self::Interval {
                anchor,
                every_seconds,
            } => {
                let step = i64::try_from(*every_seconds).unwrap_or(i64::MAX);
                if after < *anchor {
                    return Ok(*anchor);
                }
                let elapsed = (after - *anchor).num_seconds();
                let steps = elapsed / step + 1;
                Ok(*anchor + Duration::seconds(steps.saturating_mul(step)))
            }
            Self::Daily {
                hour,
                minute,
                utc_offset_minutes,
                time_zone,
            } => {
                let zone = WallClockZone::resolve(*utc_offset_minutes, time_zone.as_deref())?;
                next_matching_day(after, *hour, *minute, zone, |_| true)
            }
            Self::Weekly {
                weekdays,
                hour,
                minute,
                utc_offset_minutes,
                time_zone,
            } => {
                let zone = WallClockZone::resolve(*utc_offset_minutes, time_zone.as_deref())?;
                let days = parse_weekdays(weekdays)?;
                next_matching_day(after, *hour, *minute, zone, |day| days.contains(&day))
            }
        }
    }
}

fn time_of_day(hour: u32, minute: u32) -> Result<NaiveTime, ScheduleError> {
    NaiveTime::from_hms_opt(hour, minute, 0).ok_or(ScheduleError::InvalidTimeOfDay { hour, minute })
}

fn offset_seconds(minutes: i32) -> Result<i32, ScheduleError> {
    if !(-18 * 60..=18 * 60).contains(&minutes) {
        return Err(ScheduleError::InvalidUtcOffset(minutes));
    }
    Ok(minutes * 60)
}

fn parse_weekdays(names: &[String]) -> Result<Vec<Weekday>, ScheduleError> {
    if names.is_empty() {
        return Err(ScheduleError::NoWeekdays);
    }
    names
        .iter()
        .map(|name| match name.trim().to_ascii_lowercase().as_str() {
            "mon" | "monday" => Ok(Weekday::Mon),
            "tue" | "tuesday" => Ok(Weekday::Tue),
            "wed" | "wednesday" => Ok(Weekday::Wed),
            "thu" | "thursday" => Ok(Weekday::Thu),
            "fri" | "friday" => Ok(Weekday::Fri),
            "sat" | "saturday" => Ok(Weekday::Sat),
            "sun" | "sunday" => Ok(Weekday::Sun),
            _ => Err(ScheduleError::UnknownWeekday(name.clone())),
        })
        .collect()
}

/// The zone a daily or weekly rule reads its wall-clock time in.
#[derive(Debug, Clone, Copy)]
enum WallClockZone {
    Fixed(chrono::FixedOffset),
    Named(Tz),
}

impl WallClockZone {
    fn resolve(utc_offset_minutes: i32, time_zone: Option<&str>) -> Result<Self, ScheduleError> {
        match time_zone {
            Some(name) => {
                if utc_offset_minutes != 0 {
                    return Err(ScheduleError::ConflictingZone);
                }
                let tz = name
                    .trim()
                    .parse::<Tz>()
                    .map_err(|_| ScheduleError::UnknownTimeZone(name.to_string()))?;
                Ok(Self::Named(tz))
            }
            None => {
                let offset = chrono::FixedOffset::east_opt(offset_seconds(utc_offset_minutes)?)
                    .ok_or(ScheduleError::InvalidUtcOffset(utc_offset_minutes))?;
                Ok(Self::Fixed(offset))
            }
        }
    }

    fn local_date(self, instant: DateTime<Utc>) -> Result<NaiveDate, ScheduleError> {
        let utc = instant.naive_utc();
        let offset = match self {
            Self::Fixed(offset) => offset,
            Self::Named(tz) => tz.offset_from_utc_datetime(&utc).fix(),
        };
        utc.checked_add_offset(offset)
            .map(|local| local.date())
            .ok_or(ScheduleError::DateOutOfRange)
    }

    /// Use the earlier instant on a fold and the precise endpoint of a gap.
    fn instant_of(self, local: NaiveDateTime) -> Option<DateTime<Utc>> {
        match self {
            Self::Fixed(offset) => earliest(offset.from_local_datetime(&local)),
            Self::Named(tz) => match tz.from_local_datetime(&local) {
                LocalResult::None => GapInfo::new(&local, &tz)
                    .and_then(|gap| gap.end)
                    .map(|instant| instant.with_timezone(&Utc)),
                mapped => earliest(mapped),
            },
        }
    }
}

fn earliest<T: TimeZone>(result: LocalResult<DateTime<T>>) -> Option<DateTime<Utc>> {
    match result {
        LocalResult::Single(instant) => Some(instant.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, second) => {
            let (first, second) = (first.with_timezone(&Utc), second.with_timezone(&Utc));
            Some(first.min(second))
        }
        LocalResult::None => None,
    }
}

fn next_matching_day(
    after: DateTime<Utc>,
    hour: u32,
    minute: u32,
    zone: WallClockZone,
    day_matches: impl Fn(Weekday) -> bool,
) -> Result<DateTime<Utc>, ScheduleError> {
    let time = time_of_day(hour, minute)?;
    let local_date = zone.local_date(after)?;
    let first_day = if matches!(zone, WallClockZone::Named(_)) {
        -1
    } else {
        0
    };
    for days_ahead in first_day..=8 {
        let Some(date) = local_date.checked_add_signed(Duration::days(days_ahead)) else {
            continue;
        };
        if !day_matches(date.weekday()) {
            continue;
        }
        let Some(candidate) = zone.instant_of(date.and_time(time)) else {
            continue;
        };
        if candidate > after {
            return Ok(candidate);
        }
    }
    Err(ScheduleError::DateOutOfRange)
}

/// List the occurrences of `schedule` due in `(window_start, now]`.
///
/// At most `max_catch_up` occurrences are returned, the most recent ones;
/// any older due times in the window are counted in `missed_count`.
pub fn due_occurrences(
    namespace_id: ArtifactId,
    schedule: &RecurringScheduleV1,
    window_start_exclusive: DateTime<Utc>,
    now: DateTime<Utc>,
    payload: serde_json::Value,
    risk: CanonicalToolSideEffectClass,
) -> Result<DueOccurrencesV1, ScheduleError> {
    if schedule.schedule_id.trim().is_empty() {
        return Err(ScheduleError::EmptyScheduleId);
    }
    if schedule.max_catch_up == 0 {
        return Err(ScheduleError::ZeroCatchUp);
    }
    schedule.rule.validate()?;

    let keep = u64::from(schedule.max_catch_up);
    let mut total: u64 = 0;
    let mut cursor = window_start_exclusive;
    // Interval rules can be fast-forwarded exactly, so a long idle gap with a
    // short interval never has to be walked one step at a time.
    if let RecurrenceRuleV1::Interval {
        anchor,
        every_seconds,
    } = &schedule.rule
    {
        let step = i64::try_from(*every_seconds).unwrap_or(i64::MAX);
        let index_after = |instant: DateTime<Utc>| -> i64 {
            // Number of due times at or before `instant` (due times are anchor + k*step, k >= 0).
            if instant < *anchor {
                0
            } else {
                (instant - *anchor).num_seconds() / step + 1
            }
        };
        let in_window = index_after(now) - index_after(window_start_exclusive);
        let in_window = u64::try_from(in_window).unwrap_or(0);
        if in_window > keep {
            let skip = in_window - keep;
            total = skip;
            let skip_steps = i64::try_from(skip).unwrap_or(i64::MAX);
            let last_skipped_index = index_after(window_start_exclusive) + skip_steps - 1;
            cursor = *anchor + Duration::seconds(last_skipped_index.saturating_mul(step));
        }
    }
    let mut recent: std::collections::VecDeque<DateTime<Utc>> = std::collections::VecDeque::new();
    let mut missed_count_is_lower_bound = false;
    let mut scanned: u64 = 0;
    let next_due_at;
    loop {
        let due = schedule.rule.next_after(cursor)?;
        if due > now {
            next_due_at = Some(due);
            break;
        }
        total += 1;
        scanned += 1;
        recent.push_back(due);
        if recent.len() as u64 > keep {
            recent.pop_front();
        }
        cursor = due;
        if scanned >= MAX_SCAN {
            // Daily and weekly rules reach this only after centuries of idle
            // time; stop scanning and say the missed count is a lower bound.
            missed_count_is_lower_bound = true;
            next_due_at = Some(schedule.rule.next_after(now)?);
            break;
        }
    }

    let occurrences = recent
        .into_iter()
        .map(|due| {
            one_shot_occurrence(
                namespace_id.clone(),
                schedule.schedule_id.clone(),
                due.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                due,
                payload.clone(),
                risk.clone(),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let missed_count = total.saturating_sub(occurrences.len() as u64);
    Ok(DueOccurrencesV1 {
        schedule_id: schedule.schedule_id.clone(),
        window_start_exclusive,
        window_end_inclusive: now,
        occurrences,
        missed_count,
        missed_count_is_lower_bound,
        next_due_at,
    })
}

pub fn one_shot_occurrence(
    namespace_id: ArtifactId,
    schedule_id: impl Into<String>,
    occurrence_key: impl Into<String>,
    due_at: DateTime<Utc>,
    payload: serde_json::Value,
    risk: CanonicalToolSideEffectClass,
) -> Result<ScheduleOccurrenceV1, ScheduleError> {
    let schedule_id = schedule_id.into();
    let occurrence_key = occurrence_key.into();
    if schedule_id.trim().is_empty() {
        return Err(ScheduleError::EmptyScheduleId);
    }
    if occurrence_key.trim().is_empty() {
        return Err(ScheduleError::EmptyOccurrenceKey);
    }
    Ok(ScheduleOccurrenceV1::new(
        namespace_id,
        schedule_id,
        occurrence_key,
        due_at,
        payload,
        risk,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidens_contracts::DaemonNamespaceV1;

    #[test]
    fn daily_calendar_limit_is_checked_in_fixed_and_named_utc() {
        let min = DateTime::<Utc>::MIN_UTC;
        let expected = min.date_naive().and_hms_opt(8, 30, 0).unwrap().and_utc();
        for time_zone in [None, Some("UTC".into())] {
            let rule = RecurrenceRuleV1::Daily {
                hour: 8,
                minute: 30,
                utc_offset_minutes: 0,
                time_zone,
            };
            assert_eq!(rule.next_after(min).unwrap(), expected);
            assert!(matches!(
                rule.next_after(DateTime::<Utc>::MAX_UTC),
                Err(ScheduleError::DateOutOfRange)
            ));
        }
    }

    #[test]
    fn named_subminute_gap_uses_the_exact_end() {
        let rule = RecurrenceRuleV1::Daily {
            hour: 0,
            minute: 0,
            utc_offset_minutes: 0,
            time_zone: Some("Africa/Monrovia".into()),
        };
        assert_eq!(
            rule.next_after(utc("1972-01-07T00:44:29Z")).unwrap(),
            utc("1972-01-07T00:44:30Z")
        );
    }

    fn chicago_daily(hour: u32, minute: u32) -> RecurrenceRuleV1 {
        RecurrenceRuleV1::Daily {
            hour,
            minute,
            utc_offset_minutes: 0,
            time_zone: Some("America/Chicago".into()),
        }
    }

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .map(|time| time.with_timezone(&Utc))
            .unwrap_or_else(|error| panic!("bad test time {text}: {error}"))
    }

    #[test]
    fn named_zone_keeps_wall_clock_time_across_daylight_saving() {
        let rule = chicago_daily(8, 30);
        // Before the March 8, 2026 change Chicago is UTC-6.
        assert_eq!(
            rule.next_after(utc("2026-03-06T12:00:00Z")).ok(),
            Some(utc("2026-03-06T14:30:00Z"))
        );
        // After it, the same 8:30 local time is UTC-5.
        assert_eq!(
            rule.next_after(utc("2026-03-08T12:00:00Z")).ok(),
            Some(utc("2026-03-08T13:30:00Z"))
        );
        // And back to UTC-6 after November 1, 2026.
        assert_eq!(
            rule.next_after(utc("2026-11-01T12:00:00Z")).ok(),
            Some(utc("2026-11-01T14:30:00Z"))
        );
    }

    #[test]
    fn skipped_local_time_runs_when_the_clocks_jump() {
        // 2:30 AM does not exist in Chicago on March 8, 2026 (2:00 jumps to 3:00).
        let rule = chicago_daily(2, 30);
        assert_eq!(
            rule.next_after(utc("2026-03-08T07:00:00Z")).ok(),
            Some(utc("2026-03-08T08:00:00Z")),
            "runs at 3:00 AM CDT, the first valid time after the gap"
        );
        // The next day it is back to 2:30 local.
        assert_eq!(
            rule.next_after(utc("2026-03-08T08:00:00Z")).ok(),
            Some(utc("2026-03-09T07:30:00Z"))
        );
    }

    #[test]
    fn repeated_local_time_runs_once_at_the_earlier_instant() {
        // 1:30 AM happens twice in Chicago on November 1, 2026.
        let rule = chicago_daily(1, 30);
        let first = rule.next_after(utc("2026-11-01T05:00:00Z")).ok();
        assert_eq!(first, Some(utc("2026-11-01T06:30:00Z")), "1:30 AM CDT");
        // The second 1:30 (CST, 07:30Z) is not a second run.
        assert_eq!(
            rule.next_after(utc("2026-11-01T06:30:00Z")).ok(),
            Some(utc("2026-11-02T07:30:00Z"))
        );
    }

    #[test]
    fn weekly_rule_follows_named_zone() {
        let rule = RecurrenceRuleV1::Weekly {
            weekdays: vec!["mon".into()],
            hour: 9,
            minute: 0,
            utc_offset_minutes: 0,
            time_zone: Some("America/Chicago".into()),
        };
        assert_eq!(
            rule.next_after(utc("2026-03-03T00:00:00Z")).ok(),
            Some(utc("2026-03-09T14:00:00Z"))
        );
    }

    #[test]
    fn zone_errors_are_reported() {
        let unknown = RecurrenceRuleV1::Daily {
            hour: 9,
            minute: 0,
            utc_offset_minutes: 0,
            time_zone: Some("Mars/Olympus".into()),
        };
        assert!(matches!(
            unknown.validate(),
            Err(ScheduleError::UnknownTimeZone(_))
        ));
        let both = RecurrenceRuleV1::Daily {
            hour: 9,
            minute: 0,
            utc_offset_minutes: -360,
            time_zone: Some("America/Chicago".into()),
        };
        assert!(matches!(
            both.validate(),
            Err(ScheduleError::ConflictingZone)
        ));
    }

    #[test]
    fn rules_without_a_zone_serialize_as_before() {
        let rule = RecurrenceRuleV1::Daily {
            hour: 8,
            minute: 0,
            utc_offset_minutes: -360,
            time_zone: None,
        };
        let json = serde_json::to_value(&rule).unwrap_or_default();
        assert!(json.get("time_zone").is_none());
        let parsed: Result<RecurrenceRuleV1, _> = serde_json::from_value(serde_json::json!(
            {"kind":"daily","hour":8,"minute":0,"time_zone":"America/Chicago"}
        ));
        assert!(matches!(
            parsed,
            Ok(RecurrenceRuleV1::Daily {
                time_zone: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn occurrence_identity_includes_schedule_key_and_payload_digest() {
        let ns = DaemonNamespaceV1::new("schedule-test", "target/p11", "daemon");
        let occurrence = one_shot_occurrence(
            ns.namespace_id,
            "daily-refresh",
            "2026-04-27T00:00:00Z",
            Utc::now(),
            serde_json::json!({"task":"refresh"}),
            CanonicalToolSideEffectClass::ReadOnly,
        )
        .unwrap();
        assert!(occurrence.identity_is_not_timestamp_only());
        assert!(occurrence.idempotency_key.contains("daily-refresh"));
        assert!(occurrence.idempotency_key.contains("2026-04-27T00:00:00Z"));
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("fixture timestamp")
            .with_timezone(&Utc)
    }

    fn namespace() -> ArtifactId {
        DaemonNamespaceV1::new("schedule-recurring", "target/p11", "daemon").namespace_id
    }

    #[test]
    fn interval_rule_steps_from_its_anchor() {
        let rule = RecurrenceRuleV1::Interval {
            anchor: at("2026-12-17T00:00:00Z"),
            every_seconds: 3600,
        };
        assert_eq!(
            rule.next_after(at("2026-12-16T12:00:00Z")).unwrap(),
            at("2026-12-17T00:00:00Z")
        );
        assert_eq!(
            rule.next_after(at("2026-12-17T00:00:00Z")).unwrap(),
            at("2026-12-17T01:00:00Z")
        );
        assert_eq!(
            rule.next_after(at("2026-12-17T05:30:00Z")).unwrap(),
            at("2026-12-17T06:00:00Z")
        );
    }

    #[test]
    fn daily_rule_honors_the_utc_offset() {
        // 9:00 at UTC-6 is 15:00 UTC.
        let rule = RecurrenceRuleV1::Daily {
            hour: 9,
            minute: 0,
            utc_offset_minutes: -360,
            time_zone: None,
        };
        assert_eq!(
            rule.next_after(at("2026-12-17T14:59:59Z")).unwrap(),
            at("2026-12-17T15:00:00Z")
        );
        assert_eq!(
            rule.next_after(at("2026-12-17T15:00:00Z")).unwrap(),
            at("2026-12-18T15:00:00Z")
        );
    }

    #[test]
    fn weekly_rule_picks_the_next_listed_weekday() {
        // 2026-12-17 is a Thursday.
        let rule = RecurrenceRuleV1::Weekly {
            weekdays: vec!["mon".into(), "fri".into()],
            hour: 8,
            minute: 30,
            utc_offset_minutes: 0,
            time_zone: None,
        };
        assert_eq!(
            rule.next_after(at("2026-12-17T10:00:00Z")).unwrap(),
            at("2026-12-18T08:30:00Z")
        );
        assert_eq!(
            rule.next_after(at("2026-12-18T08:30:00Z")).unwrap(),
            at("2026-12-21T08:30:00Z")
        );
    }

    #[test]
    fn invalid_rules_are_rejected() {
        let cases = [
            RecurrenceRuleV1::Interval {
                anchor: at("2026-12-17T00:00:00Z"),
                every_seconds: 0,
            },
            RecurrenceRuleV1::Daily {
                hour: 24,
                minute: 0,
                utc_offset_minutes: 0,
                time_zone: None,
            },
            RecurrenceRuleV1::Daily {
                hour: 1,
                minute: 0,
                utc_offset_minutes: 19 * 60,
                time_zone: None,
            },
            RecurrenceRuleV1::Weekly {
                weekdays: vec![],
                hour: 1,
                minute: 0,
                utc_offset_minutes: 0,
                time_zone: None,
            },
            RecurrenceRuleV1::Weekly {
                weekdays: vec!["someday".into()],
                hour: 1,
                minute: 0,
                utc_offset_minutes: 0,
                time_zone: None,
            },
        ];
        for rule in cases {
            assert!(rule.validate().is_err(), "{rule:?} should be invalid");
        }
    }

    #[test]
    fn due_occurrences_catch_up_and_count_missed_runs() {
        let schedule = RecurringScheduleV1 {
            schedule_id: "hourly-refresh".into(),
            rule: RecurrenceRuleV1::Interval {
                anchor: at("2026-12-17T00:00:00Z"),
                every_seconds: 3600,
            },
            max_catch_up: 2,
        };
        let due = due_occurrences(
            namespace(),
            &schedule,
            at("2026-12-17T00:00:00Z"),
            at("2026-12-17T05:10:00Z"),
            serde_json::json!({"task": "refresh"}),
            CanonicalToolSideEffectClass::ReadOnly,
        )
        .unwrap();
        let keys: Vec<_> = due
            .occurrences
            .iter()
            .map(|occurrence| occurrence.occurrence_key.as_str())
            .collect();
        assert_eq!(keys, vec!["2026-12-17T04:00:00Z", "2026-12-17T05:00:00Z"]);
        assert_eq!(due.missed_count, 3);
        assert_eq!(due.next_due_at, Some(at("2026-12-17T06:00:00Z")));
    }

    #[test]
    fn long_idle_interval_fast_forwards_to_the_latest_runs() {
        let schedule = RecurringScheduleV1 {
            schedule_id: "every-second".into(),
            rule: RecurrenceRuleV1::Interval {
                anchor: at("2026-01-01T00:00:00Z"),
                every_seconds: 1,
            },
            max_catch_up: 1,
        };
        let due = due_occurrences(
            namespace(),
            &schedule,
            at("2026-01-01T00:00:00Z"),
            at("2026-12-17T00:00:00Z"),
            serde_json::json!({}),
            CanonicalToolSideEffectClass::ReadOnly,
        )
        .unwrap();
        assert_eq!(due.occurrences.len(), 1);
        assert_eq!(due.occurrences[0].due_at, at("2026-12-17T00:00:00Z"));
        let expected_total =
            (at("2026-12-17T00:00:00Z") - at("2026-01-01T00:00:00Z")).num_seconds();
        assert_eq!(due.missed_count, u64::try_from(expected_total - 1).unwrap());
        assert!(!due.missed_count_is_lower_bound);
        assert_eq!(due.next_due_at, Some(at("2026-12-17T00:00:01Z")));
    }

    #[test]
    fn listing_the_same_window_twice_gives_the_same_idempotency_keys() {
        let schedule = RecurringScheduleV1 {
            schedule_id: "daily-digest".into(),
            rule: RecurrenceRuleV1::Daily {
                hour: 9,
                minute: 0,
                utc_offset_minutes: -360,
                time_zone: None,
            },
            max_catch_up: 1,
        };
        let list = || {
            due_occurrences(
                namespace(),
                &schedule,
                at("2026-12-17T00:00:00Z"),
                at("2026-12-17T16:00:00Z"),
                serde_json::json!({}),
                CanonicalToolSideEffectClass::ReadOnly,
            )
            .unwrap()
        };
        let first = list();
        let second = list();
        assert_eq!(first.occurrences.len(), 1);
        assert_eq!(
            first.occurrences[0].idempotency_key,
            second.occurrences[0].idempotency_key
        );
        assert_eq!(first.occurrences[0].due_at, at("2026-12-17T15:00:00Z"));
    }

    #[test]
    fn a_window_with_nothing_due_emits_nothing() {
        let schedule = RecurringScheduleV1 {
            schedule_id: "weekly".into(),
            rule: RecurrenceRuleV1::Weekly {
                weekdays: vec!["mon".into()],
                hour: 9,
                minute: 0,
                utc_offset_minutes: 0,
                time_zone: None,
            },
            max_catch_up: 1,
        };
        let due = due_occurrences(
            namespace(),
            &schedule,
            at("2026-12-17T00:00:00Z"),
            at("2026-12-18T00:00:00Z"),
            serde_json::json!({}),
            CanonicalToolSideEffectClass::ReadOnly,
        )
        .unwrap();
        assert!(due.occurrences.is_empty());
        assert_eq!(due.missed_count, 0);
        assert_eq!(due.next_due_at, Some(at("2026-12-21T09:00:00Z")));
    }

    #[test]
    fn rule_round_trips_through_json() {
        let rule: RecurrenceRuleV1 = serde_json::from_value(serde_json::json!({
            "kind": "weekly",
            "weekdays": ["mon", "wed"],
            "hour": 7,
            "minute": 15
        }))
        .unwrap();
        assert!(rule.validate().is_ok());
        let back = serde_json::to_value(&rule).unwrap();
        assert_eq!(back["kind"], "weekly");
        assert_eq!(back["utc_offset_minutes"], 0);
    }

    #[test]
    fn empty_occurrence_key_is_rejected() {
        let ns = DaemonNamespaceV1::new("schedule-test-empty", "target/p11", "daemon");
        let err = one_shot_occurrence(
            ns.namespace_id,
            "daily-refresh",
            "",
            Utc::now(),
            serde_json::json!({}),
            CanonicalToolSideEffectClass::ReadOnly,
        )
        .unwrap_err();
        assert!(matches!(err, ScheduleError::EmptyOccurrenceKey));
    }
}
