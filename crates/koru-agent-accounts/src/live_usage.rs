// SPDX-License-Identifier: MPL-2.0

//! **Plan usage windows, live-event parsing, merging, and on-disk cache**
//! (docs/features/agent-accounts §6–§7).
//!
//! Kept free of HTTP dependencies so `koru-session-runtime` and
//! `koru-bots-engine` can record live rate-limit updates emitted during active
//! Claude (`_meta["_claude/rateLimit"]`) and Codex (`account/rateLimits/updated`)
//! turns without linking `reqwest`. The desktop window merges live readings
//! with polled readings and persists active `Retry-After` cooldowns so
//! restarts never hammer a rate-limited endpoint.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Filename inside `<root>/agent/sessions` for the shared non-secret usage
/// cache and rate-limit cooldown table.
pub const CACHE_FILE: &str = "account-usage-cache.json";

/// Minimum gap between identical on-disk writes from live turn updates.
const LIVE_WRITE_DEBOUNCE_MS: i64 = 10_000;

/// Which window a figure is for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum WindowKind {
    /// The short window: Claude's five hours, Codex's 300 minutes.
    Session,
    /// The week.
    Weekly,
    /// A week for one model family (Claude's Opus or Sonnet week).
    WeeklyModel(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub windows: Vec<UsageWindow>,
    /// When it was read, Unix milliseconds.
    pub read_at_ms: i64,
}

/// Persisted per-account usage snapshot and rate-limit cooldown.
/// Holds only counts and timestamps — never tokens, emails, or text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CachedUsage {
    #[serde(default)]
    pub windows: Vec<UsageWindow>,
    #[serde(default)]
    pub read_at_ms: i64,
    /// Earliest Unix millisecond at which the polled endpoint may be tried
    /// again after a `Retry-After` response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CacheFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, CachedUsage>,
}

const CACHE_VERSION: u32 = 1;

static CACHE_LOCK: Mutex<()> = Mutex::new(());

/// Canonical cache key for `(kind, account_id)`.
pub fn cache_key(kind: &str, account_id: Option<&str>) -> String {
    match account_id.filter(|id| !id.trim().is_empty()) {
        Some(id) => format!("{kind}:{id}"),
        None => format!("{kind}:default"),
    }
}

/// Path to the shared usage cache under `<root>/agent/sessions`.
pub fn cache_path(sessions_dir: &Path) -> PathBuf {
    sessions_dir.join(CACHE_FILE)
}

/// Drop windows whose reset time has already passed (agent-accounts §6).
pub fn prune_expired(windows: &[UsageWindow], now_ms: i64) -> Vec<UsageWindow> {
    windows
        .iter()
        .filter(|window| {
            (0.0..=100.0).contains(&window.used_percent)
                && window.resets_at_ms.is_none_or(|resets| resets > now_ms)
        })
        .cloned()
        .collect()
}

/// **Merge incoming windows into held ones per agent-accounts §6:**
/// - Expired windows (`resets_at_ms <= now_ms`) are dropped.
/// - A later `resets_at_ms` replaces the held window (a new window began).
/// - The same `resets_at_ms` keeps the higher `used_percent`.
/// - An earlier `resets_at_ms` is a late message about a past window and is
///   dropped.
pub fn merge_windows(
    existing: &[UsageWindow],
    incoming: &[UsageWindow],
    now_ms: i64,
) -> Vec<UsageWindow> {
    let mut merged = prune_expired(existing, now_ms);
    for candidate in prune_expired(incoming, now_ms) {
        if let Some(slot) = merged.iter_mut().find(|w| w.kind == candidate.kind) {
            match (slot.resets_at_ms, candidate.resets_at_ms) {
                (Some(held_reset), Some(new_reset)) => {
                    if new_reset > held_reset {
                        *slot = candidate;
                    } else if new_reset == held_reset {
                        slot.used_percent = slot.used_percent.max(candidate.used_percent);
                    }
                    // Earlier `resets_at_ms` is a late message about a past window: drop.
                }
                _ => {
                    *slot = candidate;
                }
            }
        } else {
            merged.push(candidate);
        }
    }
    merged.sort_by(|a, b| a.kind.cmp(&b.kind));
    merged
}

/// Parse one live Claude `_meta["_claude/rateLimit"]` (`SDKRateLimitInfo`)
/// payload into a [`UsageWindow`].
///
/// Anthropic's Agent SDK delivers `utilization` as a `0.0..=1.0` fraction
/// (from `anthropic-ratelimit-unified-*-utilization` headers), or omits it
/// while `status == "allowed"`. When `status == "rejected"` and `utilization`
/// is omitted, the window is 100% used.
pub fn claude_live_window(info: &serde_json::Value) -> Option<UsageWindow> {
    let obj = info.as_object()?;
    let kind = match obj.get("rateLimitType").and_then(|v| v.as_str())? {
        "five_hour" => WindowKind::Session,
        "seven_day" => WindowKind::Weekly,
        "seven_day_opus" => WindowKind::WeeklyModel("Opus".into()),
        "seven_day_sonnet" => WindowKind::WeeklyModel("Sonnet".into()),
        _ => return None,
    };
    let status = obj.get("status").and_then(|v| v.as_str());
    let used_percent = if let Some(raw) = obj.get("utilization").and_then(|v| v.as_f64()) {
        if !raw.is_finite() || raw < 0.0 || raw > 100.0 {
            return None;
        }
        // SDK unified rate-limit headers express utilization as 0.0..=1.0;
        // if an adapter ever normalizes to 0..=100 (> 1.0), keep it as-is.
        if raw <= 1.0 {
            (raw * 100.0) as f32
        } else {
            raw as f32
        }
    } else if status == Some("rejected") {
        100.0
    } else {
        return None;
    };
    let resets_at_ms = obj
        .get("resetsAt")
        .or_else(|| obj.get("resets_at"))
        .and_then(time_ms);
    Some(UsageWindow {
        kind,
        used_percent,
        resets_at_ms,
    })
}

/// The windows in a Codex `RateLimitSnapshot`, classed by length: 300 minutes
/// is the session window, 10080 the weekly one (§7). Shared by both polled
/// `account/rateLimits/read` and live `account/rateLimits/updated` events.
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

/// A time as the services spell it: ISO text, epoch seconds or epoch
/// milliseconds.
pub(crate) fn time_ms(value: &serde_json::Value) -> Option<i64> {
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

/// Read the cached usage entries under `sessions_dir`. Missing or corrupt
/// files return an empty map (usage never breaks launches or UI).
pub fn read_cache(sessions_dir: &Path) -> BTreeMap<String, CachedUsage> {
    let path = cache_path(sessions_dir);
    let Ok(bytes) = fs::read(&path) else {
        return BTreeMap::new();
    };
    let Ok(file) = serde_json::from_slice::<CacheFile>(&bytes) else {
        return BTreeMap::new();
    };
    file.entries
}

fn update_cache(
    sessions_dir: &Path,
    mutate: impl FnOnce(&mut BTreeMap<String, CachedUsage>) -> bool,
) {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|held| held.into_inner());
    let path = cache_path(sessions_dir);
    let mut entries = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CacheFile>(&bytes).ok())
        .map(|file| file.entries)
        .unwrap_or_default();
    if !mutate(&mut entries) {
        return;
    }
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let file = CacheFile {
        version: CACHE_VERSION,
        entries,
    };
    let Ok(bytes) = serde_json::to_vec(&file) else {
        return;
    };
    let tmp = parent.join(format!("{CACHE_FILE}.{}.tmp", uuid::Uuid::new_v4()));
    if fs::write(&tmp, bytes).is_ok() {
        if fs::rename(&tmp, &path).is_err() {
            // Windows rename does not replace an existing file in some cases;
            // fall back to direct write and clean up the temporary file.
            let _ = fs::write(&path, fs::read(&tmp).unwrap_or_default());
            let _ = fs::remove_file(&tmp);
        }
    }
}

/// Record live usage windows received during an active Claude or Codex turn.
/// Merges per §6 and skips writing disk when nothing changed recently.
pub fn record_live(
    sessions_dir: &Path,
    kind: &str,
    account_id: Option<&str>,
    windows: &[UsageWindow],
) {
    if windows.is_empty() {
        return;
    }
    let now_ms = crate::now_ms();
    let key = cache_key(kind, account_id);
    update_cache(sessions_dir, |entries| {
        let entry = entries.entry(key).or_default();
        let merged = merge_windows(&entry.windows, windows, now_ms);
        if merged.is_empty() {
            return false;
        }
        let same_windows = merged == entry.windows;
        if same_windows && now_ms.saturating_sub(entry.read_at_ms) < LIVE_WRITE_DEBOUNCE_MS {
            return false;
        }
        entry.windows = merged;
        entry.read_at_ms = now_ms;
        true
    });
}

/// Record a polled usage reading and clear any active rate-limit cooldown.
pub fn record_polled(sessions_dir: &Path, kind: &str, account_id: Option<&str>, reading: &Reading) {
    let now_ms = crate::now_ms();
    let key = cache_key(kind, account_id);
    update_cache(sessions_dir, |entries| {
        let entry = entries.entry(key).or_default();
        let merged = merge_windows(&entry.windows, &reading.windows, now_ms);
        entry.windows = merged;
        entry.read_at_ms = reading.read_at_ms.max(entry.read_at_ms);
        entry.cooldown_until_ms = None;
        true
    });
}

/// Persist an active `Retry-After` cooldown without erasing held windows.
pub fn record_cooldown(sessions_dir: &Path, kind: &str, account_id: Option<&str>, until_ms: i64) {
    let key = cache_key(kind, account_id);
    update_cache(sessions_dir, |entries| {
        let entry = entries.entry(key).or_default();
        if entry.cooldown_until_ms.is_some_and(|cur| cur >= until_ms) {
            return false;
        }
        entry.cooldown_until_ms = Some(until_ms);
        true
    });
}

/// Drop cached usage and cooldown when an account is removed or changes login.
pub fn forget_account(sessions_dir: &Path, kind: &str, account_id: Option<&str>) {
    let key = cache_key(kind, account_id);
    update_cache(sessions_dir, |entries| entries.remove(&key).is_some());
}

/// Whether the cached usage for `(kind, account_id)` shows an active
/// (non-expired) window at 100% usage. Used by handoff to skip asking an
/// exhausted account for a handoff note and go straight to exporting the
/// conversation transcript for the next account or agent.
pub fn is_exhausted(
    sessions_dir: &Path,
    kind: &str,
    account_id: Option<&str>,
    now_ms: i64,
) -> bool {
    let entries = read_cache(sessions_dir);
    let Some(entry) = entries.get(&cache_key(kind, account_id)) else {
        return false;
    };
    prune_expired(&entry.windows, now_ms)
        .iter()
        .any(|window| window.used_percent >= 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_live_window_scales_fraction_and_handles_rejected() {
        let frac = serde_json::json!({
            "status": "allowed_warning",
            "rateLimitType": "five_hour",
            "utilization": 0.72,
            "resetsAt": 1_796_014_800,
        });
        let w = claude_live_window(&frac).expect("parsed");
        assert_eq!(w.kind, WindowKind::Session);
        assert!((w.used_percent - 72.0).abs() < 0.01);
        assert_eq!(w.resets_at_ms, Some(1_796_014_800_000));

        // Omitted utilization under allowed status produces no fabricated figure.
        let allowed = serde_json::json!({
            "status": "allowed",
            "rateLimitType": "five_hour",
            "resetsAt": 1_796_014_800,
        });
        assert!(claude_live_window(&allowed).is_none());

        // Rejected status without utilization means 100% used.
        let rejected = serde_json::json!({
            "status": "rejected",
            "rateLimitType": "seven_day",
            "resetsAt": 1_796_342_400,
        });
        let w = claude_live_window(&rejected).expect("rejected => 100%");
        assert_eq!(w.kind, WindowKind::Weekly);
        assert_eq!(w.used_percent, 100.0);
    }

    #[test]
    fn merge_windows_follows_section_6_reset_and_monotonic_rules() {
        let now = 1_000_000;
        let held = vec![
            UsageWindow {
                kind: WindowKind::Session,
                used_percent: 40.0,
                resets_at_ms: Some(now + 60_000),
            },
            UsageWindow {
                kind: WindowKind::Weekly,
                used_percent: 90.0,
                // Already expired: must be dropped.
                resets_at_ms: Some(now - 1_000),
            },
        ];
        // Same reset with lower usage keeps 40%; earlier reset is dropped; later reset replaces.
        let same_lower = vec![UsageWindow {
            kind: WindowKind::Session,
            used_percent: 25.0,
            resets_at_ms: Some(now + 60_000),
        }];
        let m1 = merge_windows(&held, &same_lower, now);
        assert_eq!(m1.len(), 1);
        assert_eq!(m1[0].used_percent, 40.0);

        let same_higher = vec![UsageWindow {
            kind: WindowKind::Session,
            used_percent: 55.0,
            resets_at_ms: Some(now + 60_000),
        }];
        let m2 = merge_windows(&m1, &same_higher, now);
        assert_eq!(m2[0].used_percent, 55.0);

        let newer_window = vec![UsageWindow {
            kind: WindowKind::Session,
            used_percent: 5.0,
            resets_at_ms: Some(now + 120_000),
        }];
        let m3 = merge_windows(&m2, &newer_window, now);
        assert_eq!(m3[0].used_percent, 5.0);
        assert_eq!(m3[0].resets_at_ms, Some(now + 120_000));
    }

    #[test]
    fn cache_persists_live_readings_and_cooldowns_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let future_reset = crate::now_ms() + 3_600_000;
        record_live(
            dir.path(),
            "claude",
            Some("acct-1"),
            &[UsageWindow {
                kind: WindowKind::Session,
                used_percent: 33.0,
                resets_at_ms: Some(future_reset),
            }],
        );
        let cooldown = crate::now_ms() + 3_600_000;
        record_cooldown(dir.path(), "claude", Some("acct-1"), cooldown);
        let cache = read_cache(dir.path());
        let entry = cache.get("claude:acct-1").expect("cached");
        assert_eq!(entry.windows.len(), 1);
        assert_eq!(entry.windows[0].used_percent, 33.0);
        assert_eq!(entry.cooldown_until_ms, Some(cooldown));

        forget_account(dir.path(), "claude", Some("acct-1"));
        assert!(!read_cache(dir.path()).contains_key("claude:acct-1"));
    }

    #[test]
    fn is_exhausted_detects_active_100_percent_and_ignores_expired() {
        let dir = tempfile::tempdir().unwrap();
        let now = crate::now_ms();
        assert!(!is_exhausted(dir.path(), "claude", Some("koru"), now));

        record_live(
            dir.path(),
            "claude",
            Some("koru"),
            &[UsageWindow {
                kind: WindowKind::Weekly,
                used_percent: 100.0,
                resets_at_ms: Some(now + 60_000),
            }],
        );
        assert!(is_exhausted(dir.path(), "claude", Some("koru"), now));
        assert!(
            !is_exhausted(dir.path(), "claude", Some("koru"), now + 60_000),
            "expired 100% window is no longer exhausted"
        );

        record_live(
            dir.path(),
            "claude",
            Some("personal"),
            &[UsageWindow {
                kind: WindowKind::Weekly,
                used_percent: 80.0,
                resets_at_ms: Some(now + 60_000),
            }],
        );
        assert!(!is_exhausted(dir.path(), "claude", Some("personal"), now));
    }
}
