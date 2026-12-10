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

pub use crate::live_usage::{
    CachedUsage, Reading, UsageWindow, WindowKind, cache_key, cache_path, claude_live_window,
    codex_windows, forget_account, merge_windows, prune_expired, read_cache, record_cooldown,
    record_live, record_polled,
};
use crate::{CLAUDE, CODEX};

/// Upper bound on an honored `Retry-After` header so a malformed or extreme
/// server value cannot lock out refreshes indefinitely.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(6 * 3600);

/// Why there is no reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoReading {
    /// Not signed in to a subscription, or the token has expired: the CLI
    /// renews it on its next run.
    NotSignedIn,
    /// The service rate-limited the request (e.g. HTTP 429). `retry_after`
    /// carries the parsed `Retry-After` duration when supplied, which outranks
    /// all local backoff/floor waits (§7).
    RateLimited {
        retry_after: Option<Duration>,
        detail: String,
    },
    /// The service refused or failed; try later.
    Unavailable(String),
}

impl std::fmt::Display for NoReading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSignedIn => f.write_str("not signed in"),
            Self::RateLimited {
                retry_after: Some(wait),
                detail,
            } => write!(
                f,
                "rate limited ({detail}, retry after {}s)",
                wait.as_secs()
            ),
            Self::RateLimited {
                retry_after: None,
                detail,
            } => write!(f, "rate limited ({detail})"),
            Self::Unavailable(why) => write!(f, "unavailable: {why}"),
        }
    }
}

/// Parse an HTTP `Retry-After` header value (delta-seconds), clamped to
/// `[1s, MAX_RETRY_AFTER]`.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let secs: u64 = value.trim().parse().ok()?;
    Some(Duration::from_secs(secs.max(1)).min(MAX_RETRY_AFTER))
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
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
    {
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after);
        return Err(NoReading::RateLimited {
            retry_after,
            detail: format!("HTTP {}", status.as_u16()),
        });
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
            resets_at_ms: window.get("resets_at").and_then(crate::live_usage::time_ms),
        });
    }
    windows
}

/// `account/rateLimits/read` on Codex's app-server started on `home`.
/// Serialized through a process-wide mutex so multiple accounts never spawn
/// concurrent `codex app-server` subprocesses.
pub fn codex(home: &Path) -> Result<Reading, NoReading> {
    static CODEX_USAGE_PACER: Mutex<()> = Mutex::new(());
    let _guard = CODEX_USAGE_PACER
        .lock()
        .unwrap_or_else(|held| held.into_inner());
    let answer = codex_call(home, "account/rateLimits/read", serde_json::Value::Null)?;
    let limits = answer
        .get("rateLimits")
        .ok_or_else(|| NoReading::Unavailable("no rate limits in the answer".into()))?;
    Ok(Reading {
        windows: codex_windows(limits),
        read_at_ms: crate::now_ms(),
    })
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

    #[test]
    fn retry_after_parses_seconds_and_clamps_bounds() {
        assert_eq!(parse_retry_after("3600"), Some(Duration::from_secs(3600)));
        assert_eq!(parse_retry_after(" 0 "), Some(Duration::from_secs(1)));
        assert_eq!(parse_retry_after("999999"), Some(MAX_RETRY_AFTER));
        assert_eq!(parse_retry_after("not-a-number"), None);
    }
}
