//! Telling an agent CLI's usage limit from other failures, and reading when
//! it resets.
//!
//! A usage limit belongs to the account the CLI signs in with, not to the
//! ticket: every turn on that account fails until the limit resets, hours
//! later. The drivers report it on the turn's result, so that the lifecycle
//! keeps the ticket's session and the scheduler waits for the reset instead
//! of retrying.

use chrono::{DateTime, Duration, FixedOffset, Local, NaiveTime, TimeZone, Utc};

/// How long ago a time of day may have passed and still be the reset the CLI
/// means: the provider can refuse for a little while after the minute it
/// gave (the reset is cut to the minute, and clocks differ).
const RECENTLY: Duration = Duration::hours(1);

/// How soon to try again after a reset that passed only `RECENTLY`.
const SOON: Duration = Duration::minutes(5);

/// The agent's account reached its usage limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageLimit {
    /// When the CLI said the limit resets; `None` when it did not say, or
    /// said it in a form that cannot be read.
    pub resets_at: Option<DateTime<Utc>>,
    /// The CLI's message, one line.
    pub detail: String,
}

/// What the CLIs say when an account reached its limit, in lower case.
/// Claude Code says `You've hit your 5-hour limit · resets 8:40pm (UTC)`
/// (older versions `Claude AI usage limit reached|<epoch>`), and Codex
/// `You've hit your usage limit. … try again in 2 hours 3 minutes.`
const MARKERS: [&str; 3] = ["hit your", "usage limit", "limit reached"];

/// The usage limit `text` reports, read at `now`; `None` when it reports
/// another failure. Only read the text of a turn that failed.
pub fn usage_limit(text: &str, now: DateTime<Utc>) -> Option<UsageLimit> {
    let line = text.lines().find(|l| is_limit(l))?;
    Some(UsageLimit {
        resets_at: reset_time(text, now),
        detail: crate::process::tail(line.trim(), 300),
    })
}

fn is_limit(line: &str) -> bool {
    let lower = line.to_lowercase();
    lower.contains("limit") && MARKERS.iter().any(|m| lower.contains(m))
}

/// When the limit `text` reports resets, read at `now`: a time of day
/// (`resets 8:40pm (UTC)`, `try again at 8:40 PM`), which means tomorrow once
/// it has passed today, a wait (`try again in 2 hours 3 minutes`), or an epoch
/// (`limit reached|1766700000`). A time of day that passed less than an hour
/// ago is the reset that has not quite happened yet: try again in a few
/// minutes, not tomorrow. A zone named otherwise than UTC, GMT or a fixed
/// offset (`Europe/Paris`) is the local time of this machine, where the CLI
/// runs.
pub fn reset_time(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let lower = text.to_lowercase();
    if let Some(rest) = after(&lower, "resets ").or_else(|| after(&lower, "try again at ")) {
        return next_time(rest, now);
    }
    if let Some(rest) = after(&lower, "try again in ") {
        return wait(rest).map(|d| now + d);
    }
    let epoch = after(&lower, "limit reached|")?;
    let digits: String = epoch.chars().take_while(char::is_ascii_digit).collect();
    DateTime::from_timestamp(digits.parse().ok()?, 0)
}

fn after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    text.find(marker).map(|i| &text[i + marker.len()..])
}

/// The next time `text` names, such as `8:40pm (utc)`, after `now`.
fn next_time(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (time, rest) = time_of_day(text)?;
    let rest = rest.trim_start();
    let Some(zone) = rest.strip_prefix('(') else {
        // No zone: the CLI runs on this machine, in its local time.
        return next_at(&Local, time, now);
    };
    let zone = zone.split(')').next()?;
    match offset(zone.trim()) {
        Some(offset) => next_at(&offset, time, now),
        // A zone name: the CLI prints the zone of this machine by name.
        None => next_at(&Local, time, now),
    }
}

/// A time of day at the start of `text` (`8:40pm`, `8pm`, `20:40`, `8:40 pm`),
/// and what follows it.
fn time_of_day(text: &str) -> Option<(NaiveTime, &str)> {
    let (hour, rest) = number(text)?;
    let (minute, rest) = match rest.strip_prefix(':') {
        Some(rest) => number(rest)?,
        None => (0, rest),
    };
    let trimmed = rest.trim_start();
    let (hour, rest) = if let Some(rest) = trimmed.strip_prefix("am") {
        (if hour == 12 { 0 } else { hour }, rest)
    } else if let Some(rest) = trimmed.strip_prefix("pm") {
        (if hour == 12 { 12 } else { hour + 12 }, rest)
    } else {
        (hour, rest)
    };
    Some((NaiveTime::from_hms_opt(hour, minute, 0)?, rest))
}

/// The digits at the start of `text`, and what follows them.
fn number(text: &str) -> Option<(u32, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    Some((text[..end].parse().ok()?, &text[end..]))
}

/// A zone the parser can read without a time zone database: `utc`, `gmt`,
/// `z`, `utc+2`, `gmt-05:30`, `+02:00` or `-0500`.
fn offset(zone: &str) -> Option<FixedOffset> {
    let shift = ["utc", "gmt", "z"]
        .iter()
        .find_map(|name| zone.strip_prefix(name))
        .unwrap_or(zone);
    if shift.is_empty() {
        return FixedOffset::east_opt(0);
    }
    let (sign, digits) = match shift.as_bytes().first()? {
        b'+' => (1, &shift[1..]),
        b'-' => (-1, &shift[1..]),
        _ => return None,
    };
    let (hours, minutes) = match digits.split_once(':') {
        Some((h, m)) => (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?),
        None if digits.len() > 2 => {
            let (h, m) = digits.split_at(digits.len() - 2);
            (h.parse().ok()?, m.parse().ok()?)
        }
        None => (digits.parse().ok()?, 0),
    };
    FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))
}

/// The first `time` in `zone` after `now`: today, or tomorrow when it has
/// passed today. When it passed less than `RECENTLY` ago, `SOON` from now.
fn next_at<Z: TimeZone>(zone: &Z, time: NaiveTime, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let today = now.with_timezone(zone).date_naive();
    let at = today
        .and_time(time)
        .and_local_timezone(zone.clone())
        .earliest()?
        .with_timezone(&Utc);
    let last = if at <= now {
        at
    } else {
        at - Duration::days(1)
    };
    if now - last < RECENTLY {
        return Some(now + SOON);
    }
    Some(if at <= now {
        at + Duration::days(1)
    } else {
        at
    })
}

/// A wait such as `2 hours 3 minutes`, `45 seconds` or `1 day 2 hours`.
fn wait(text: &str) -> Option<Duration> {
    let mut total = Duration::zero();
    let mut words = text.split_whitespace();
    while let Some(count) = words.next().and_then(|w| w.parse::<i64>().ok()) {
        let unit = words.next()?;
        total += match unit.chars().next()? {
            'd' => Duration::days(count),
            'h' => Duration::hours(count),
            'm' => Duration::minutes(count),
            's' => Duration::seconds(count),
            _ => return None,
        };
    }
    (total > Duration::zero()).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().to_utc()
    }

    const CLAUDE: &str = "You've hit your 5-hour limit · resets 8:40pm (UTC)";

    #[test]
    fn a_time_of_day_still_ahead_is_today() {
        let found = usage_limit(CLAUDE, at("2026-12-15T17:33:59Z")).unwrap();
        assert_eq!(found.resets_at, Some(at("2026-12-15T20:40:00Z")));
        assert_eq!(found.detail, CLAUDE);
    }

    #[test]
    fn a_time_of_day_already_past_is_tomorrow() {
        let found = usage_limit(CLAUDE, at("2026-12-15T23:46:55Z")).unwrap();
        assert_eq!(found.resets_at, Some(at("2026-12-16T20:40:00Z")));
    }

    /// Tried again at the reset, the provider can still refuse for a few
    /// seconds and say the same time: that is no 24-hour wait.
    #[test]
    fn a_reset_that_just_passed_is_tried_again_soon() {
        for now in [
            "2026-12-15T20:40:00Z",
            "2026-12-15T20:40:37Z",
            "2026-12-15T21:39:00Z",
        ] {
            let now = at(now);
            assert_eq!(reset_time(CLAUDE, now), Some(now + SOON), "{now}");
        }
        // Just after midnight, yesterday's late reset is recent too.
        let now = at("2026-12-16T00:02:00Z");
        assert_eq!(reset_time("resets 11:59pm (UTC)", now), Some(now + SOON));
        // An hour on, it is tomorrow's.
        let later = reset_time(CLAUDE, at("2026-12-15T21:41:00Z"));
        assert_eq!(later, Some(at("2026-12-16T20:40:00Z")));
    }

    #[test]
    fn reads_the_forms_of_a_time_and_its_zone() {
        let now = at("2026-12-15T10:00:00Z");
        let cases = [
            ("resets 8pm (UTC)", "2026-12-15T20:00:00Z"),
            ("resets 20:40 (UTC)", "2026-12-15T20:40:00Z"),
            ("resets 12am (UTC)", "2026-12-16T00:00:00Z"),
            ("resets 12:30pm (GMT)", "2026-12-15T12:30:00Z"),
            ("resets 8:40 PM (UTC+2)", "2026-12-15T18:40:00Z"),
            ("resets 6am (-05:00)", "2026-12-15T11:00:00Z"),
            ("resets 1am (+0130)", "2026-12-15T23:30:00Z"),
        ];
        for (text, want) in cases {
            assert_eq!(reset_time(text, now), Some(at(want)), "{text}");
        }
    }

    #[test]
    fn an_unknown_zone_or_form_gives_no_reset() {
        let now = at("2026-12-15T10:00:00Z");
        for text in [
            "You've hit your weekly limit · resets Dec 26",
            "You've hit your 5-hour limit",
        ] {
            let found = usage_limit(text, now).unwrap();
            assert_eq!(found.resets_at, None, "{text}");
        }
    }

    #[test]
    fn reads_codex_waits_and_old_epochs() {
        let now = at("2026-12-15T10:00:00Z");
        let codex = "You've hit your usage limit. Upgrade to Pro \
                     (https://chatgpt.com/explore/pro) or try again in 2 hours 3 minutes.";
        let found = usage_limit(codex, now).unwrap();
        assert_eq!(found.resets_at, Some(at("2026-12-15T12:03:00Z")));
        let days = reset_time("try again in 1 day 45 seconds.", now);
        assert_eq!(days, Some(at("2026-12-16T10:00:45Z")));
        let old = usage_limit("Claude AI usage limit reached|1766700000", now).unwrap();
        assert_eq!(old.resets_at, DateTime::from_timestamp(1_766_700_000, 0));
    }

    #[test]
    fn a_time_without_a_zone_or_with_a_zone_name_is_local() {
        let local = |text: &str, now: DateTime<Local>| {
            let reset = reset_time(text, now.to_utc()).unwrap();
            reset.with_timezone(&Local).time()
        };
        // Noon of a fixed day, in this machine's zone: 8:40pm is still ahead.
        let day = chrono::NaiveDate::from_ymd_opt(2026, 7, 1).unwrap();
        let noon = day.and_hms_opt(12, 0, 0).unwrap();
        let now = noon.and_local_timezone(Local).earliest().unwrap();
        let want = NaiveTime::from_hms_opt(20, 40, 0).unwrap();
        assert_eq!(local("try again at 8:40 PM.", now), want);
        let named = "You've hit your limit · resets 8:40pm (Europe/Paris)";
        assert_eq!(local(named, now), want);
    }

    #[test]
    fn other_failures_are_no_limit() {
        let now = at("2026-12-15T10:00:00Z");
        for text in [
            "API Error: 500 Internal Server Error",
            "No conversation found with session ID: sess-1",
            "Error: the output token limit was exceeded",
            "",
        ] {
            assert_eq!(usage_limit(text, now), None, "{text}");
        }
    }
}
