// SPDX-License-Identifier: MPL-2.0

//! **How much of a plan is left** (D7, §7). Asked of the agent's own service
//! for one home at a time, on a thread that answers nobody.
//!
//! - *Claude*: `GET https://api.anthropic.com/api/oauth/usage` with the
//!   home's access token, read at the moment of the request and sent only
//!   there (D8). Koru sends its own client name (Agreed 2026-11-28). A token
//!   that is missing or expired is "no reading"; Koru never renews one.
//! - *Codex*: `account/rateLimits/read` on the CLI's own app-server started
//!   on the home (recorded on codex-cli 0.172.0 from
//!   `codex app-server generate-json-schema`). No credential is read.
//!
//! **Usage never decides whether an agent can run** (D7): a failed reading
//! is an empty one and changes nothing else.

use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::{CLAUDE, CODEX};

/// Which window a figure is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowKind {
    /// The short window: Claude's five hours, Codex's 300 minutes.
    Session,
    /// The week.
    Weekly,
    /// A week for one model family (Claude's Opus or Sonnet week).
    WeeklyModel(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct UsageWindow {
    pub kind: WindowKind,
    /// How much of the window is used, 0 to 100.
    pub used_percent: f32,
    /// When it resets, in Unix milliseconds.
    pub resets_at_ms: Option<i64>,
}

impl UsageWindow {
    /// How much is left, 0 to 100: what the person reads ("66% left").
    pub fn left_percent(&self) -> f32 {
        (100.0 - self.used_percent).clamp(0.0, 100.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub windows: Vec<UsageWindow>,
    /// When it was read, Unix milliseconds.
    pub read_at_ms: i64,
}

/// Why there is no reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoReading {
    /// Not signed in to a subscription, or the token has expired: the CLI
    /// renews it on its next run.
    NotSignedIn,
    /// The service refused or failed; try later.
    Unavailable(String),
}

impl std::fmt::Display for NoReading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSignedIn => f.write_str("not signed in"),
            Self::Unavailable(why) => write!(f, "unavailable: {why}"),
        }
    }
}

/// Read `kind`'s usage for the home at `home`.
pub fn read(kind: &str, home: &Path) -> Result<Reading, NoReading> {
    match kind {
        CLAUDE => claude(home),
        CODEX => codex(home),
        _ => Err(NoReading::Unavailable("no usage for this agent".into())),
    }
}

/// The Claude usage request.
pub fn claude(home: &Path) -> Result<Reading, NoReading> {
    let credentials: serde_json::Value = std::fs::read(home.join(".credentials.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(NoReading::NotSignedIn)?;
    let oauth = credentials
        .get("claudeAiOauth")
        .ok_or(NoReading::NotSignedIn)?;
    let token = oauth
        .get("accessToken")
        .and_then(|v| v.as_str())
        .filter(|token| !token.trim().is_empty())
        .ok_or(NoReading::NotSignedIn)?;
    if oauth
        .get("expiresAt")
        .and_then(|v| v.as_i64())
        .is_some_and(|expires| expires <= crate::now_ms())
    {
        return Err(NoReading::NotSignedIn);
    }
    // Anthropic's OAuth usage endpoint rate-limits bursts when multiple
    // accounts are polled concurrently; serialize requests with a small gap.
    static CLAUDE_USAGE_PACER: Mutex<Option<Instant>> = Mutex::new(None);
    let _pace_guard = {
        let mut last = CLAUDE_USAGE_PACER
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        if let Some(prev) = *last {
            let min_gap = Duration::from_millis(250);
            if let Some(wait) = min_gap.checked_sub(prev.elapsed()) {
                std::thread::sleep(wait);
            }
        }
        *last = Some(Instant::now());
    };
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("Koru/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| NoReading::Unavailable(error.to_string()))?;
    let response = client
        .get("https://api.anthropic.com/api/oauth/usage")
        .bearer_auth(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .send()
        .map_err(|error| NoReading::Unavailable(error.without_url().to_string()))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(NoReading::NotSignedIn);
    }
    if !status.is_success() {
        return Err(NoReading::Unavailable(format!("HTTP {}", status.as_u16())));
    }
    let body: serde_json::Value = response
        .json()
        .map_err(|error| NoReading::Unavailable(error.without_url().to_string()))?;
    Ok(Reading {
        windows: claude_windows(&body),
        read_at_ms: crate::now_ms(),
    })
}

/// The windows in a Claude usage answer. A figure outside 0–100 is dropped.
pub fn claude_windows(body: &serde_json::Value) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    for (key, kind) in [
        ("five_hour", WindowKind::Session),
        ("seven_day", WindowKind::Weekly),
        ("seven_day_opus", WindowKind::WeeklyModel("Opus".into())),
        ("seven_day_sonnet", WindowKind::WeeklyModel("Sonnet".into())),
    ] {
        let Some(window) = body.get(key).filter(|w| w.is_object()) else {
            continue;
        };
        let used = window
            .get("utilization")
            .or_else(|| window.get("used_percentage"))
            .and_then(|v| v.as_f64());
        let Some(used) = used.filter(|used| (0.0..=100.0).contains(used)) else {
            continue;
        };
        windows.push(UsageWindow {
            kind,
            used_percent: used as f32,
            resets_at_ms: window.get("resets_at").and_then(time_ms),
        });
    }
    windows
}

/// A time as the services spell it: ISO text, epoch seconds or epoch
/// milliseconds.
fn time_ms(value: &serde_json::Value) -> Option<i64> {
    if let Some(number) = value.as_i64() {
        return Some(if number > 10_000_000_000 {
            number
        } else {
            number * 1000
        });
    }
    parse_rfc3339_ms(value.as_str()?)
}

/// `2026-11-30T05:00:00.123456+00:00` or `…Z`, to Unix milliseconds.
fn parse_rfc3339_ms(text: &str) -> Option<i64> {
    let (date, rest) = text.split_once('T')?;
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let (clock, offset_ms) = if let Some(clock) = rest.strip_suffix('Z') {
        (clock, 0)
    } else if let Some(at) = rest.rfind(['+', '-']) {
        let (clock, offset) = rest.split_at(at);
        let sign = if offset.starts_with('-') { -1 } else { 1 };
        let mut parts = offset[1..].split(':').map(|part| part.parse::<i64>().ok());
        let hours = parts.next()??;
        let minutes = parts.next().flatten().unwrap_or(0);
        (clock, sign * (hours * 3600 + minutes * 60) * 1000)
    } else {
        (rest, 0)
    };
    let mut clock = clock.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let seconds: f64 = clock.next().unwrap_or("0").parse().ok()?;
    let days = days_from_civil(year, month, day);
    Some(
        days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + (seconds * 1000.0) as i64
            - offset_ms,
    )
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `account/rateLimits/read` on Codex's app-server started on `home`.
pub fn codex(home: &Path) -> Result<Reading, NoReading> {
    let answer = codex_call(home, "account/rateLimits/read", serde_json::Value::Null)?;
    let limits = answer
        .get("rateLimits")
        .ok_or_else(|| NoReading::Unavailable("no rate limits in the answer".into()))?;
    Ok(Reading {
        windows: codex_windows(limits),
        read_at_ms: crate::now_ms(),
    })
}

/// The windows in a Codex `RateLimitSnapshot`, classed by length: 300
/// minutes is the session window, 10080 the weekly one (§7).
pub fn codex_windows(limits: &serde_json::Value) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    for key in ["primary", "secondary"] {
        let Some(window) = limits.get(key).filter(|w| w.is_object()) else {
            continue;
        };
        let Some(used) = window
            .get("usedPercent")
            .and_then(|v| v.as_f64())
            .filter(|used| (0.0..=100.0).contains(used))
        else {
            continue;
        };
        let minutes = window.get("windowDurationMins").and_then(|v| v.as_i64());
        let kind = match minutes {
            Some(minutes) if minutes >= 7 * 24 * 60 => WindowKind::Weekly,
            Some(_) => WindowKind::Session,
            None if key == "primary" => WindowKind::Session,
            None => WindowKind::Weekly,
        };
        windows.push(UsageWindow {
            kind,
            used_percent: used as f32,
            resets_at_ms: window.get("resetsAt").and_then(time_ms),
        });
    }
    windows
}

/// One request to a fresh `codex app-server` on `home`, after its
/// handshake; the process is ended whatever happens.
fn codex_call(
    home: &Path,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, NoReading> {
    let program = koru_session_profiles::resolve_executable("codex")
        .map(std::path::PathBuf::into_os_string)
        .unwrap_or_else(|| "codex".into());
    let mut command = Command::new(program);
    koru_session_profiles::with_effective_path(&mut command);
    let env = crate::env_for(CODEX, "", home);
    for name in &env.unset {
        command.env_remove(name);
    }
    command
        .envs(env.set.iter().map(|(name, value)| (name, value)))
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::hide_window(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| NoReading::Unavailable(error.to_string()))?;
    let stdout = child.stdout.take();
    let (lines, answers) = mpsc::channel::<serde_json::Value>();
    std::thread::spawn(move || {
        let Some(stdout) = stdout else { return };
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line)
                && lines.send(value).is_err()
            {
                return;
            }
        }
    });
    let result = (|| {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| NoReading::Unavailable("no stdin".into()))?;
        let mut send = |value: serde_json::Value| {
            writeln!(stdin, "{value}")
                .and_then(|()| stdin.flush())
                .map_err(|error| NoReading::Unavailable(error.to_string()))
        };
        send(serde_json::json!({
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": { "name": "koru_accounts", "title": "Koru", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "experimentalApi": false },
            },
        }))?;
        wait_for(&answers, 1)?;
        send(serde_json::json!({ "method": "initialized", "params": {} }))?;
        let mut request = serde_json::json!({ "id": 2, "method": method });
        if !params.is_null() {
            request["params"] = params;
        }
        send(request)?;
        wait_for(&answers, 2)
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn wait_for(
    answers: &mpsc::Receiver<serde_json::Value>,
    id: i64,
) -> Result<serde_json::Value, NoReading> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let message = answers
            .recv_timeout(left)
            .map_err(|_| NoReading::Unavailable("Codex did not answer".into()))?;
        if message.get("id").and_then(|v| v.as_i64()) != Some(id) {
            continue;
        }
        if let Some(error) = message.get("error") {
            let text = error
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("error")
                .to_owned();
            return Err(if text.to_ascii_lowercase().contains("auth") {
                NoReading::NotSignedIn
            } else {
                NoReading::Unavailable(text)
            });
        }
        return Ok(message.get("result").cloned().unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_windows_read_percent_and_reset() {
        let body = serde_json::json!({
            "five_hour": { "utilization": 34.0, "resets_at": "2026-11-30T05:00:00.000000+00:00" },
            "seven_day": { "utilization": 12.5, "resets_at": "2026-12-04T00:00:00Z" },
            "seven_day_opus": null,
            "extra": { "x": 1 },
        });
        let windows = claude_windows(&body);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].kind, WindowKind::Session);
        assert_eq!(windows[0].left_percent(), 66.0);
        assert_eq!(windows[0].resets_at_ms, Some(1_796_014_800_000));
        assert_eq!(windows[1].kind, WindowKind::Weekly);
        assert_eq!(windows[1].resets_at_ms, Some(1_796_342_400_000));
    }

    #[test]
    fn a_figure_out_of_range_is_dropped() {
        let body = serde_json::json!({ "five_hour": { "utilization": 140.0 } });
        assert!(claude_windows(&body).is_empty());
    }

    #[test]
    fn codex_windows_are_classed_by_length() {
        let limits = serde_json::json!({
            "primary": { "usedPercent": 20, "windowDurationMins": 300, "resetsAt": 1_796_014_800 },
            "secondary": { "usedPercent": 70, "windowDurationMins": 10080, "resetsAt": null },
        });
        let windows = codex_windows(&limits);
        assert_eq!(windows[0].kind, WindowKind::Session);
        assert_eq!(windows[0].resets_at_ms, Some(1_796_014_800_000));
        assert_eq!(windows[1].kind, WindowKind::Weekly);
        assert_eq!(windows[1].left_percent(), 30.0);
    }
}
