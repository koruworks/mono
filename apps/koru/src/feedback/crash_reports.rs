// SPDX-License-Identifier: MPL-2.0

//! The system's crash reports for Koru's own processes, for the same opt-in
//! attachment as the logs.
//!
//! A process that crashes or is killed writes no last line. A report from a
//! customer showed a worker replaced seven times with nothing in any log to
//! say how each one ended, and the only record was a file macOS had written
//! in the person's Library, which they would have had to find and send by
//! hand.
//!
//! **Koru's processes only, recent, and few.** A report is taken when its
//! name starts with `koru` (every executable Koru ships does), it was written
//! in the last three days, and it is one of the eight newest. Each is cut to
//! its beginning, which is the part that says what ended the process and
//! where.
//!
//! macOS only. Windows writes no crash file unless a person has turned that
//! on, and a Rust panic is already in the log on every system.

use std::time::{Duration, SystemTime};

/// How far back a report may have been written.
const RECENT: Duration = Duration::from_secs(3 * 24 * 60 * 60);
/// How many reports one bundle carries.
const MOST: usize = 8;
/// How much of one report is kept, from its start.
const LONGEST: usize = 256 * 1024;

/// The reports to attach, as (name, bytes). Empty where the system keeps
/// none, or none can be read.
pub(super) fn recent() -> Vec<(String, Vec<u8>)> {
    let Some(folder) = folder() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Vec::new();
    };
    let found = entries
        .flatten()
        .filter_map(|entry| {
            let written = entry.metadata().ok()?.modified().ok()?;
            Some((entry.file_name().to_string_lossy().into_owned(), written))
        })
        .collect();
    chosen(found, SystemTime::now())
        .into_iter()
        .filter_map(|name| {
            let mut bytes = std::fs::read(folder.join(&name)).ok()?;
            bytes.truncate(LONGEST);
            Some((name, bytes))
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn folder() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join("Library/Logs/DiagnosticReports"))
}

#[cfg(not(target_os = "macos"))]
fn folder() -> Option<std::path::PathBuf> {
    None
}

/// Which of the folder's files are attached: Koru's, recent, newest first,
/// at most [`MOST`].
fn chosen(mut found: Vec<(String, SystemTime)>, now: SystemTime) -> Vec<String> {
    found.retain(|(name, written)| {
        let lower = name.to_ascii_lowercase();
        lower.starts_with("koru")
            && [".ips", ".crash", ".diag", ".hang", ".spin"]
                .iter()
                .any(|kind| lower.ends_with(kind))
            && now.duration_since(*written).is_ok_and(|age| age <= RECENT)
    });
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    found.truncate(MOST);
    found.into_iter().map(|(name, _)| name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recent_reports_of_korus_own_processes_are_taken_newest_first() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let ago = |hours: u64| now - Duration::from_secs(hours * 3600);
        let found = vec![
            ("koru-read-worker-2026-12-09-152105.ips".to_owned(), ago(2)),
            ("Safari-2026-12-09-101010.ips".to_owned(), ago(1)),
            ("Koru-2026-12-09-160000.ips".to_owned(), ago(1)),
            (
                "koru-api-gateway-2026-12-01-090000.ips".to_owned(),
                ago(200),
            ),
            ("koru-notes.txt".to_owned(), ago(1)),
        ];
        assert_eq!(
            chosen(found, now),
            [
                "Koru-2026-12-09-160000.ips",
                "koru-read-worker-2026-12-09-152105.ips"
            ]
        );
    }

    #[test]
    fn a_bundle_carries_no_more_than_eight() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let found = (0..20)
            .map(|at| (format!("koru-{at:02}.ips"), now - Duration::from_secs(at)))
            .collect();
        let chosen = chosen(found, now);
        assert_eq!(chosen.len(), MOST);
        assert_eq!(chosen[0], "koru-00.ips");
    }
}
