// SPDX-License-Identifier: MPL-2.0

//! Zip recent application logs for an opt-in feedback attachment.
//!
//! The files themselves are read by the submit worker. This module only packs
//! already-loaded bytes so tests never touch the store log directory.

use std::io::{Cursor, Write};

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// Uncompressed bytes we are willing to pack. Oldest files are dropped first.
/// Log text packs to about a tenth of its size, so this much usually still
/// fits [`MAX_ZIP`]; when it does not, the loop below drops more.
pub const MAX_UNCOMPRESSED: usize = 10 * 1024 * 1024;
/// Zip size we are willing to attach. Vercel caps the whole request at 4.5 MB.
pub const MAX_ZIP: usize = 1536 * 1024;

/// A log is not cut shorter than this to make room; below it, whole files go.
const SHORTEST_KEPT: usize = 64 * 1024;

/// Pack `files` (name, bytes) into a zip that holds both size caps.
///
/// Older days go first, whole, whichever process wrote them, so a report
/// keeps today's log from every process before it keeps last week's from
/// one. An undated live `koru.log` is the last to go.
///
/// **The newest day is cut, not dropped.** When only the newest day is left
/// and it is still too large, the largest log loses its older half, again and
/// again, and every process keeps its most recent lines. Files used to be
/// dropped whole in name order here: a report sent during a large import
/// arrived without the Store's log, which was the largest file because it
/// was the busy one, and without the Agent's, whose name merely sorts first.
/// Those were the two that said why the import was slow.
pub fn zip_logs(mut files: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>, String> {
    files.sort_by(|a, b| age_key(&a.0).cmp(&age_key(&b.0)));
    while !files.is_empty() {
        let uncompressed: usize = files.iter().map(|(_, b)| b.len()).sum();
        if uncompressed <= MAX_UNCOMPRESSED {
            let zip = write(&files)?;
            if zip.len() <= MAX_ZIP {
                return Ok(zip);
            }
        }
        if older_than_newest_day(&files) {
            files.remove(0);
        } else if let Some(largest) = largest_log(&files) {
            keep_newer_half(&mut files[largest].1);
        } else {
            files.remove(0);
        }
    }
    Err("logs are too large to attach".into())
}

/// Whether the first (oldest) file is from a day before the newest dated one.
fn older_than_newest_day(files: &[(String, Vec<u8>)]) -> bool {
    let day = |name: &str| {
        basename(name)
            .rsplit_once(".log.")
            .map(|(_, day)| day.to_owned())
    };
    let newest = files.iter().filter_map(|(name, _)| day(name)).max();
    match (files.first().and_then(|(name, _)| day(name)), newest) {
        (Some(first), Some(newest)) => first < newest,
        _ => false,
    }
}

/// The largest log that is still long enough to cut. Only logs are cut: the
/// start of a crash report is the part that says what crashed.
fn largest_log(files: &[(String, Vec<u8>)]) -> Option<usize> {
    files
        .iter()
        .enumerate()
        .filter(|(_, (name, bytes))| name.contains(".log") && bytes.len() > SHORTEST_KEPT)
        .max_by_key(|(_, (_, bytes))| bytes.len())
        .map(|(at, _)| at)
}

/// Drop the older half of a log, from a line's start, and say so in its
/// first line.
fn keep_newer_half(bytes: &mut Vec<u8>) {
    let half = bytes.len() / 2;
    let from = bytes[half..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(half, |at| half + at + 1);
    let mut kept = b"[older lines were left out so this report could be sent]\n".to_vec();
    kept.extend_from_slice(&bytes[from..]);
    *bytes = kept;
}

fn write(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (name, bytes) in files {
        let name = basename(name);
        if name.is_empty() {
            continue;
        }
        archive
            .start_file(name, options)
            .map_err(|error| error.to_string())?;
        archive
            .write_all(bytes)
            .map_err(|error| error.to_string())?;
    }
    let cursor = archive.finish().map_err(|error| error.to_string())?;
    Ok(cursor.into_inner())
}

/// Oldest first: by the date a rotation file ends in (`koru.log.2026-09-01`),
/// then by name. A live `*.log` has no date and sorts after every dated file.
fn age_key(name: &str) -> (u8, &str, &str) {
    let base = basename(name);
    match base.rsplit_once(".log.") {
        Some((_, date)) => (0, date, base),
        None => (1, "", base),
    }
}

fn basename(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name).trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zip_contains_the_named_entries() {
        let zip = zip_logs(vec![
            ("koru.log".into(), b"hello".to_vec()),
            ("koru-agent.log".into(), b"agent".to_vec()),
        ])
        .expect("zip");
        let names = list(&zip);
        assert!(names.iter().any(|n| n == "koru.log"));
        assert!(names.iter().any(|n| n == "koru-agent.log"));
    }

    #[test]
    fn oversized_sets_drop_the_oldest_name() {
        let big = vec![0u8; MAX_UNCOMPRESSED / 2 + 16];
        let zip = zip_logs(vec![
            ("koru.log.2026-01-01".into(), big.clone()),
            ("koru.log.2026-01-02".into(), big.clone()),
            ("koru.log".into(), b"live".to_vec()),
        ])
        .expect("zip after dropping");
        let names = list(&zip);
        assert!(
            !names.iter().any(|n| n == "koru.log.2026-01-01"),
            "the oldest dated file is the one that goes"
        );
        assert!(names.iter().any(|n| n == "koru.log"));
    }

    #[test]
    fn the_oldest_day_goes_first_whichever_process_wrote_it() {
        let big = vec![0u8; MAX_UNCOMPRESSED / 2 + 16];
        let zip = zip_logs(vec![
            ("koru.log.2026-01-01".into(), big.clone()),
            ("koru-agent.log.2026-01-02".into(), big.clone()),
            ("koru.log.2026-01-02".into(), b"today".to_vec()),
        ])
        .expect("zip after dropping");
        let names = list(&zip);
        assert!(!names.iter().any(|n| n == "koru.log.2026-01-01"));
        assert!(
            names.iter().any(|n| n == "koru-agent.log.2026-01-02"),
            "today's log from another process outlives yesterday's from the window"
        );
    }

    /// One day, one log far past the cap: it is cut to its newest lines and
    /// every other log of that day is kept, whatever its name sorts as.
    #[test]
    fn the_largest_log_of_the_newest_day_is_cut_and_the_others_kept() {
        let mut busy = Vec::new();
        for line in 0..400_000 {
            busy.extend_from_slice(format!("request {line} took {}ms\n", line % 977).as_bytes());
        }
        assert!(busy.len() > MAX_UNCOMPRESSED / 2);
        let mut huge = busy.clone();
        huge.extend_from_slice(&busy);
        huge.extend_from_slice(b"the last line\n");
        assert!(huge.len() > MAX_UNCOMPRESSED);
        let zip = zip_logs(vec![
            ("koru-agent.log.2026-01-02".into(), b"agent".to_vec()),
            ("koru-api-gateway.log.2026-01-02".into(), huge),
            ("koru.log.2026-01-02".into(), b"window".to_vec()),
            (
                "koru-read-worker-2026-01-02-101500.ips".into(),
                b"crash".to_vec(),
            ),
        ])
        .expect("zip");
        assert!(zip.len() <= MAX_ZIP);
        assert_eq!(read(&zip, "koru-agent.log.2026-01-02"), b"agent");
        assert_eq!(read(&zip, "koru.log.2026-01-02"), b"window");
        assert_eq!(
            read(&zip, "koru-read-worker-2026-01-02-101500.ips"),
            b"crash"
        );
        let gateway = read(&zip, "koru-api-gateway.log.2026-01-02");
        assert!(gateway.starts_with(b"[older lines were left out"));
        assert!(gateway.ends_with(b"the last line\n"));
        let second = gateway.split(|byte| *byte == b'\n').nth(1).expect("a line");
        assert!(
            second.starts_with(b"request "),
            "cut at the start of a line"
        );
    }

    /// An older day still goes whole before anything of the newest is cut.
    #[test]
    fn an_older_day_goes_before_the_newest_is_cut() {
        let big = vec![b'x'; MAX_UNCOMPRESSED / 2 + 16];
        let zip = zip_logs(vec![
            ("koru-api-gateway.log.2026-01-01".into(), big.clone()),
            ("koru-api-gateway.log.2026-01-02".into(), big.clone()),
        ])
        .expect("zip");
        assert_eq!(list(&zip), vec!["koru-api-gateway.log.2026-01-02"]);
        assert_eq!(
            read(&zip, "koru-api-gateway.log.2026-01-02").len(),
            big.len()
        );
    }

    fn read(bytes: &[u8], name: &str) -> Vec<u8> {
        use std::io::Read as _;
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("archive");
        let mut entry = archive.by_name(name).expect("entry");
        let mut out = Vec::new();
        entry.read_to_end(&mut out).expect("read");
        out
    }

    #[test]
    fn a_path_is_stored_as_its_basename() {
        let zip = zip_logs(vec![("C:\\logs\\koru.log".into(), b"x".to_vec())]).expect("zip");
        assert_eq!(list(&zip), vec!["koru.log"]);
    }

    fn list(bytes: &[u8]) -> Vec<String> {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("archive");
        (0..archive.len())
            .map(|i| {
                let entry = archive.by_index(i).expect("entry");
                entry.name().expect("name").into_owned()
            })
            .collect()
    }
}
