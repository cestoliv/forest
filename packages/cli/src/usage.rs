//! Holds every task back when the Claude subscription has no room left to spend.

use std::time::Duration;

use jiff::{Timestamp, ToSpan, ZonedDateTime as Zoned, civil::Time};
use serde::Deserialize;

use crate::config::{UsageConfig, UsageRegime};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const SESSION_WINDOW_HOURS: i64 = 5;

/// Both rate-limit windows, as percentages of the real cap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Snapshot {
    pub weekly_percent: f64,
    pub weekly_resets_at: Option<Timestamp>,
    pub session_percent: f64,
    pub session_resets_at: Option<Timestamp>,
}

/// `hold` is why nothing may start this tick. `cap_bonus` raises both worktree caps
/// in the last hours of the week, when what the limit still holds is lost at the reset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    pub hold: Option<String>,
    pub cap_bonus: usize,
}

fn hold(reason: String) -> Verdict {
    Verdict {
        hold: Some(reason),
        cap_bonus: 0,
    }
}

/// The weekly test is a decreasing reserve: `daily_reserve_percent` per day left to the
/// reset stays free for interactive work, so the gate loosens as the reset nears.
pub fn check(cfg: &UsageConfig, u: &Snapshot, now: &Zoned) -> Verdict {
    let hours_to_reset = u
        .weekly_resets_at
        .map(|r| r.duration_since(now.timestamp()).as_secs_f64() / 3600.0);

    if let Some(h) = hours_to_reset
        && h <= cfg.pre_reset_hours
    {
        if u.weekly_percent >= 100.0 {
            return hold(format!("weekly limit spent ({})", pct(u.weekly_percent)));
        }
        return Verdict {
            hold: None,
            cap_bonus: cfg.pre_reset_bonus_worktrees,
        };
    }

    let night = cfg.night.as_ref().filter(|n| in_window(n.hours, now));
    let regime: UsageRegime =
        night.map_or_else(|| cfg.regime(), crate::config::NightConfig::regime);

    let reserve = hours_to_reset.map_or(0.0, |h| regime.daily_reserve_percent * h / 24.0);
    if 100.0 - u.weekly_percent - reserve <= 0.0 {
        return hold(if reserve == 0.0 {
            format!("weekly limit spent ({})", pct(u.weekly_percent))
        } else {
            format!(
                "weekly reserve holds ({} spent, {} reserved for the {}h to the reset)",
                pct(u.weekly_percent),
                pct(reserve),
                fmt(hours_to_reset.unwrap_or_default())
            )
        });
    }

    if u.session_percent >= regime.session_max_percent {
        return hold(format!(
            "5h window at {} (ceiling {})",
            pct(u.session_percent),
            pct(regime.session_max_percent)
        ));
    }

    if let Some(n) = night {
        let window_ends = u
            .session_resets_at
            .filter(|r| *r > now.timestamp())
            .unwrap_or_else(|| now.timestamp() + SESSION_WINDOW_HOURS.hours());
        let guard = next_hour(now, n.morning_guard_hour);
        if window_ends > guard.timestamp() {
            let local = window_ends.to_zoned_datetime(now.time_zone().clone());
            return hold(format!(
                "5h window would run past the morning guard ({} > {})",
                local.strftime("%H:%M"),
                guard.strftime("%H:%M")
            ));
        }
    }

    Verdict::default()
}

/// Local `[start, end)` hours. An end at or before the start wraps midnight.
fn in_window(hours: [f64; 2], now: &Zoned) -> bool {
    let [start, end] = hours;
    let h = f64::from(now.hour()) + f64::from(now.minute()) / 60.0;
    if start <= end {
        h >= start && h < end
    } else {
        h >= start || h < end
    }
}

/// The next time the local clock strikes `hour`, today or tomorrow.
#[expect(
    clippy::cast_possible_truncation,
    reason = "clamped to the minutes of a day"
)]
fn next_hour(now: &Zoned, hour: f64) -> Zoned {
    let mins = (hour * 60.0).round().clamp(0.0, 1439.0) as i64;
    let t = Time::new(
        i8::try_from(mins / 60).unwrap_or(0),
        i8::try_from(mins % 60).unwrap_or(0),
        0,
        0,
    )
    .unwrap_or(Time::midnight());
    let today = now.with().time(t).build().unwrap_or_else(|_| now.clone());
    if today.timestamp() > now.timestamp() {
        today
    } else {
        today.checked_add(1.day()).unwrap_or(today)
    }
}

fn pct(v: f64) -> String {
    format!("{}%", fmt(v))
}

fn fmt(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

#[derive(Deserialize)]
struct Window {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Deserialize)]
struct Payload {
    five_hour: Option<Window>,
    seven_day: Option<Window>,
}

pub fn parse(body: &str) -> Option<Snapshot> {
    let p: Payload = serde_json::from_str(body).ok()?;
    let percent = |w: &Option<Window>| {
        w.as_ref()
            .and_then(|w| w.utilization)
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 100.0))
    };
    let instant = |w: &Option<Window>| {
        w.as_ref()
            .and_then(|w| w.resets_at.as_deref())
            .and_then(|s| s.parse().ok())
    };
    Some(Snapshot {
        weekly_percent: percent(&p.seven_day)?,
        weekly_resets_at: instant(&p.seven_day),
        session_percent: percent(&p.five_hour).unwrap_or(0.0),
        session_resets_at: instant(&p.five_hour),
    })
}

/// Reads Claude's own quota endpoint with the token Claude Code stores. `None` on any
/// failure, which reads as an open gate: an expired token must not freeze the queue.
pub fn fetch() -> Option<Snapshot> {
    fetch_from(USAGE_URL, &read_claude_token()?)
}

pub fn fetch_from(url: &str, token: &str) -> Option<Snapshot> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let body = agent
        .get(url)
        .header("Authorization", &format!("Bearer {token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .call()
        .ok()?
        .body_mut()
        .read_to_string()
        .ok()?;
    parse(&body)
}

/// The macOS Keychain first, then `$CLAUDE_CONFIG_DIR/.credentials.json`.
fn read_claude_token() -> Option<String> {
    let from_keychain = || {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let user = std::env::var("USER").ok()?;
        let out = crate::exec::run(
            "security",
            &[
                "find-generic-password",
                "-s",
                "Claude Code-credentials",
                "-a",
                &user,
                "-w",
            ],
            None,
            Some(Duration::from_secs(3)),
        );
        out.success().then(|| parse_token(&out.stdout)).flatten()
    };
    let from_file = || {
        let dir = std::env::var("CLAUDE_CONFIG_DIR")
            .ok()
            .filter(|d| !d.trim().is_empty())
            .map_or_else(
                || crate::config::expand_home("~/.claude"),
                std::path::PathBuf::from,
            );
        parse_token(&std::fs::read_to_string(dir.join(".credentials.json")).ok()?)
    };
    from_keychain().or_else(from_file)
}

fn parse_token(raw: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    v.pointer("/claudeAiOauth/accessToken")?
        .as_str()
        .filter(|t| !t.trim().is_empty())
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> Zoned {
        format!("{s}[Europe/Paris]").parse().unwrap()
    }

    fn snap(weekly: f64, resets_in_h: Option<i64>, session: f64, now: &Zoned) -> Snapshot {
        Snapshot {
            weekly_percent: weekly,
            weekly_resets_at: resets_in_h.map(|h| now.timestamp() + h.hours()),
            session_percent: session,
            session_resets_at: None,
        }
    }

    fn day_only() -> UsageConfig {
        UsageConfig {
            night: None,
            ..UsageConfig::default()
        }
    }

    #[test]
    fn reserve_shrinks_as_the_reset_nears() {
        let now = at("2026-12-15T14:00");
        let cfg = day_only();
        // 3 days left: 39% reserved. 70% spent leaves no room.
        let v = check(&cfg, &snap(70.0, Some(72), 0.0, &now), &now);
        assert_eq!(
            v.hold.as_deref(),
            Some("weekly reserve holds (70% spent, 39% reserved for the 72h to the reset)")
        );
        // 1 day left: 13% reserved. 70% spent leaves room.
        assert_eq!(
            check(&cfg, &snap(70.0, Some(24), 0.0, &now), &now),
            Verdict::default()
        );
    }

    #[test]
    fn session_ceiling_holds() {
        let now = at("2026-12-15T14:00");
        let v = check(&day_only(), &snap(10.0, None, 50.0, &now), &now);
        assert_eq!(v.hold.as_deref(), Some("5h window at 50% (ceiling 50%)"));
    }

    #[test]
    fn pre_reset_window_grants_the_bonus() {
        let now = at("2026-12-15T14:00");
        let v = check(&day_only(), &snap(95.0, Some(4), 99.0, &now), &now);
        assert_eq!(
            v,
            Verdict {
                hold: None,
                cap_bonus: 2
            }
        );
        let spent = check(&day_only(), &snap(100.0, Some(4), 0.0, &now), &now);
        assert!(spent.hold.unwrap().starts_with("weekly limit spent"));
    }

    #[test]
    fn night_uses_its_regime_and_the_morning_guard() {
        let cfg = UsageConfig::default();
        let early = at("2026-12-15T02:30");
        // Night ceiling is 90%, so 60% passes where the day's 50% would hold.
        assert_eq!(
            check(&cfg, &snap(10.0, None, 60.0, &early), &early),
            Verdict::default()
        );
        let late = at("2026-12-15T03:30");
        let v = check(&cfg, &snap(10.0, None, 0.0, &late), &late);
        assert_eq!(
            v.hold.as_deref(),
            Some("5h window would run past the morning guard (08:30 > 08:00)")
        );
    }

    #[test]
    fn midnight_wrap() {
        assert!(in_window([22.0, 4.0], &at("2026-12-15T23:00")));
        assert!(in_window([22.0, 4.0], &at("2026-12-15T03:59")));
        assert!(!in_window([22.0, 4.0], &at("2026-12-15T04:00")));
    }

    #[test]
    fn parses_the_payload() {
        let s = parse(r#"{"five_hour":{"utilization":12.5,"resets_at":null},"seven_day":{"utilization":130,"resets_at":"2026-12-20T00:00:00Z"}}"#).unwrap();
        assert!((s.weekly_percent - 100.0).abs() < f64::EPSILON);
        assert!((s.session_percent - 12.5).abs() < f64::EPSILON);
        assert!(s.weekly_resets_at.is_some());
        assert!(parse(r#"{"five_hour":{"utilization":1}}"#).is_none());
        assert_eq!(
            parse_token(r#"{"claudeAiOauth":{"accessToken":"t"}}"#).as_deref(),
            Some("t")
        );
    }

    #[test]
    fn fetch_sends_the_token() {
        let mut server = mockito::Server::new();
        let m = server
            .mock("GET", "/u")
            .match_header("authorization", "Bearer tok")
            .with_body(r#"{"seven_day":{"utilization":5}}"#)
            .create();
        let s = fetch_from(&format!("{}/u", server.url()), "tok").unwrap();
        assert!((s.weekly_percent - 5.0).abs() < f64::EPSILON);
        m.assert();
    }
}
