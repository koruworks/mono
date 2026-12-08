// SPDX-License-Identifier: MPL-2.0

//! The profiling log: what every Koru process is using, while it is on.
//!
//! A person reports a hot, slow computer an hour after a large import. The
//! logs said what each process had been asked to do and nothing about what it
//! cost: which process was busy, which of its threads, and how much memory it
//! held. This writes that down.
//!
//! **One switch for every process, with no restart.** Profiling is on while
//! the file [`MARKER`] exists in the logs folder. Settings creates and
//! removes it; every Koru process looks for it on its own clock, so the
//! window, the agent, the Store and each worker all start and stop together,
//! including workers started later. A switch in the window's own settings
//! would have reached only the window.
//!
//! **One file for all of them.** Every process appends to
//! `koru-profile.log`, so a report reads as one timeline: at 16:52 the read
//! worker was at 276% in `read-page`, the agent at 116%, the window at 100%.
//! It goes out with the other logs because it is in the same folder.
//!
//! **Quiet when nothing happens.** A process writes a line when it is busy,
//! when its memory has moved, and otherwise every five minutes, so a day of
//! idle processes is a few kilobytes and the log bundle's size limit is left
//! for the logs that say why.
//!
//! Off, the cost is one check for a file every fifteen seconds. A line holds
//! numbers and thread names, which are names the code gave them; never a
//! document, a path or anything a person wrote.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use koru_process_stats::{Process, Thread, busy_percent};

/// The file in the logs folder whose presence turns profiling on.
pub const MARKER: &str = "profiling.on";

/// The profiling log's file name; dated like the others.
pub const FILE: &str = "koru-profile.log";

/// How often a process looks, and measures when profiling is on.
const TICK: Duration = Duration::from_secs(15);

/// A process this busy, in percent of one core, writes a line every tick.
const BUSY: u32 = 3;

/// Memory that has moved by this share of itself since the last line is
/// worth a line.
const MEMORY_MOVED: f64 = 0.05;

/// An idle process still writes this often, so the log shows it was alive.
const QUIET: Duration = Duration::from_secs(300);

/// How many kinds of thread one line names.
const THREADS_NAMED: usize = 6;

fn marker(root: &Path) -> PathBuf {
    root.join(crate::LOG_DIR).join(MARKER)
}

/// Whether profiling is on for the processes that log under `root`.
pub fn enabled(root: &Path) -> bool {
    marker(root).exists()
}

/// Turn profiling on or off for every process that logs under `root`. Each
/// notices within fifteen seconds.
pub fn set_enabled(root: &Path, on: bool) -> std::io::Result<()> {
    let marker = marker(root);
    if on {
        if let Some(folder) = marker.parent() {
            std::fs::create_dir_all(folder)?;
        }
        std::fs::write(&marker, b"")
    } else {
        match std::fs::remove_file(&marker) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// Start this process's profiling thread, once. `process` is the name its
/// lines carry, which is its own log's name.
pub(crate) fn start(root: &Path, process: &str) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let root = root.to_owned();
    let process = process.trim_end_matches(".log").to_owned();
    // A thread that cannot start costs the process nothing but its profile.
    let _ = std::thread::Builder::new()
        .name("koru-profile".into())
        .spawn(move || run(&root, &process));
}

fn run(root: &Path, process: &str) {
    let mut writer: Option<tracing::Dispatch> = None;
    let mut sampler: Option<Sampler> = None;
    loop {
        std::thread::sleep(TICK);
        if !enabled(root) {
            sampler = None;
            continue;
        }
        let reading = Reading::take();
        let Some(sampler) = sampler.as_mut() else {
            // The first reading has nothing to be compared with: it says
            // where the process stood when profiling began.
            let dispatch = writer.get_or_insert_with(|| open(root)).clone();
            write(&dispatch, process, &Line::first(&reading));
            sampler = Some(Sampler::new(reading));
            continue;
        };
        if let (Some(line), Some(dispatch)) = (sampler.next(reading), writer.as_ref()) {
            write(dispatch, process, &line);
        }
    }
}

/// The profiling log as its own destination, apart from the process's log
/// and its filter: these lines are wanted whatever that filter says.
fn open(root: &Path) -> tracing::Dispatch {
    use tracing_subscriber::layer::SubscriberExt as _;

    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix(FILE)
        .max_log_files(3)
        .build(root.join(crate::LOG_DIR));
    match appender {
        Ok(appender) => tracing::Dispatch::new(
            tracing_subscriber::registry().with(
                tracing_subscriber::fmt::layer()
                    .with_target(false)
                    .with_level(false)
                    .with_ansi(false)
                    .with_writer(std::sync::Mutex::new(appender)),
            ),
        ),
        // No file: the lines go nowhere, and the process is not disturbed.
        Err(_) => tracing::Dispatch::none(),
    }
}

fn write(dispatch: &tracing::Dispatch, process: &str, line: &Line) {
    tracing::dispatcher::with_default(dispatch, || {
        tracing::info!(
            process,
            pid = std::process::id(),
            cpu_percent = line.cpu_percent,
            memory_mb = line.memory_mb,
            threads = line.threads,
            busy = %line.busy,
            "profile"
        );
    });
}

/// One reading of the process and its threads, with when it was taken.
struct Reading {
    at: Instant,
    process: Process,
    threads: Vec<Thread>,
}

impl Reading {
    fn take() -> Self {
        Self {
            at: Instant::now(),
            process: koru_process_stats::process(),
            threads: koru_process_stats::threads(),
        }
    }
}

/// What one line says.
#[derive(Debug, PartialEq, Eq)]
struct Line {
    cpu_percent: u32,
    memory_mb: u64,
    threads: u32,
    /// The busiest kinds of thread, as `name 98%, name x8 212%`.
    busy: String,
}

impl Line {
    fn first(reading: &Reading) -> Self {
        Self {
            cpu_percent: 0,
            memory_mb: megabytes(&reading.process),
            threads: reading.process.threads.unwrap_or(0),
            busy: "profiling started".to_owned(),
        }
    }
}

fn megabytes(process: &Process) -> u64 {
    process.resident_bytes.unwrap_or(0) / (1024 * 1024)
}

/// Turns successive readings into the lines worth writing.
struct Sampler {
    last: Reading,
    written_at: Instant,
    written_memory_mb: u64,
}

impl Sampler {
    fn new(first: Reading) -> Self {
        Self {
            written_at: first.at,
            written_memory_mb: megabytes(&first.process),
            last: first,
        }
    }

    /// The line for the time between the last reading and `reading`, if that
    /// time is worth one.
    fn next(&mut self, reading: Reading) -> Option<Line> {
        let elapsed = reading.at.saturating_duration_since(self.last.at);
        let cpu_percent = busy_percent(
            self.last.process.cpu.unwrap_or_default(),
            reading.process.cpu.unwrap_or_default(),
            elapsed,
        );
        let memory_mb = megabytes(&reading.process);
        let moved = memory_mb.abs_diff(self.written_memory_mb) as f64
            > self.written_memory_mb as f64 * MEMORY_MOVED;
        let quiet_for = reading.at.saturating_duration_since(self.written_at);
        let worth_a_line = cpu_percent >= BUSY || moved || quiet_for >= QUIET;
        let line = worth_a_line.then(|| Line {
            cpu_percent,
            memory_mb,
            threads: reading.process.threads.unwrap_or(0),
            busy: busiest(&self.last.threads, &reading.threads, elapsed),
        });
        if line.is_some() {
            self.written_at = reading.at;
            self.written_memory_mb = memory_mb;
        }
        self.last = reading;
        line
    }
}

/// The kinds of thread that used the processor between two readings, the
/// busiest first. Threads that share a name are one kind, with how many of
/// them there are: a pool of eight workers is one entry, not eight.
fn busiest(before: &[Thread], after: &[Thread], elapsed: Duration) -> String {
    let before: HashMap<u64, Duration> = before
        .iter()
        .map(|thread| (thread.id, thread.cpu))
        .collect();
    let mut kinds: Vec<(&str, u32, u32)> = Vec::new();
    for thread in after {
        // A thread that was not there before has used all its time since.
        let was = before.get(&thread.id).copied().unwrap_or_default();
        let percent = busy_percent(was, thread.cpu, elapsed);
        let name = if thread.name.is_empty() {
            "unnamed"
        } else {
            thread.name.as_str()
        };
        match kinds.iter_mut().find(|(known, _, _)| *known == name) {
            Some((_, count, total)) => {
                *count += 1;
                *total += percent;
            }
            None => kinds.push((name, 1, percent)),
        }
    }
    kinds.retain(|(_, _, percent)| *percent >= 1);
    kinds.sort_by_key(|kind| std::cmp::Reverse(kind.2));
    let named: Vec<String> = kinds
        .iter()
        .take(THREADS_NAMED)
        .map(|(name, count, percent)| {
            if *count > 1 {
                format!("{name} x{count} {percent}%")
            } else {
                format!("{name} {percent}%")
            }
        })
        .collect();
    if named.is_empty() {
        "idle".to_owned()
    } else {
        named.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: u64, name: &str, cpu_ms: u64) -> Thread {
        Thread {
            id,
            name: name.to_owned(),
            cpu: Duration::from_millis(cpu_ms),
        }
    }

    fn reading(at: Instant, cpu_ms: u64, memory_mb: u64, threads: Vec<Thread>) -> Reading {
        Reading {
            at,
            process: Process {
                resident_bytes: Some(memory_mb * 1024 * 1024),
                cpu: Some(Duration::from_millis(cpu_ms)),
                threads: Some(threads.len() as u32),
            },
            threads,
        }
    }

    /// Threads that share a name are one entry with their count, the busiest
    /// kind first, and a thread that did nothing is not named.
    #[test]
    fn the_busiest_kinds_of_thread_are_named_once_each() {
        let before = [
            thread(1, "main", 1_000),
            thread(2, "worker", 0),
            thread(3, "worker", 0),
            thread(4, "idle-one", 500),
        ];
        let after = [
            thread(1, "main", 6_000),
            thread(2, "worker", 10_000),
            thread(3, "worker", 5_000),
            thread(4, "idle-one", 500),
            thread(5, "", 1_000),
        ];
        assert_eq!(
            busiest(&before, &after, Duration::from_secs(10)),
            "worker x2 150%, main 50%, unnamed 10%"
        );
        assert_eq!(busiest(&after, &after, Duration::from_secs(10)), "idle");
    }

    /// A busy process writes every tick; an idle one whose memory is steady
    /// writes nothing until five minutes have passed; memory that moves is
    /// worth a line at once.
    #[test]
    fn a_line_is_written_when_there_is_something_to_say() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut sampler = Sampler::new(reading(at(0), 0, 100, Vec::new()));

        let busy = sampler.next(reading(at(15), 15_000, 100, Vec::new()));
        assert_eq!(busy.map(|line| line.cpu_percent), Some(100));

        assert!(
            sampler
                .next(reading(at(30), 15_000, 101, Vec::new()))
                .is_none()
        );

        let grown = sampler.next(reading(at(45), 15_000, 140, Vec::new()));
        assert_eq!(grown.map(|line| line.memory_mb), Some(140));

        assert!(
            sampler
                .next(reading(at(60), 15_000, 140, Vec::new()))
                .is_none()
        );
        let alive = sampler.next(reading(at(45 + 300), 15_000, 140, Vec::new()));
        assert_eq!(alive.map(|line| line.busy), Some("idle".to_owned()));
    }

    /// A line reaches the profiling log's own file, whatever the process's
    /// filter is, with the process, the numbers and the busy threads.
    #[test]
    fn a_line_is_written_to_the_profiling_log() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(crate::LOG_DIR)).unwrap();
        let dispatch = open(root.path());
        write(
            &dispatch,
            "koru-read-worker",
            &Line {
                cpu_percent: 276,
                memory_mb: 452,
                threads: 18,
                busy: "read-page x4 270%".to_owned(),
            },
        );
        drop(dispatch);
        let written: String = std::fs::read_dir(root.path().join(crate::LOG_DIR))
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(FILE))
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect();
        assert!(written.contains("profile"), "{written}");
        assert!(
            written.contains("process=\"koru-read-worker\""),
            "{written}"
        );
        assert!(written.contains("cpu_percent=276"), "{written}");
        assert!(written.contains("memory_mb=452"), "{written}");
        assert!(written.contains("busy=read-page x4 270%"), "{written}");
    }

    /// The switch is a file every process can see, and turning it off twice
    /// is not an error.
    #[test]
    fn the_switch_is_a_file_in_the_logs_folder() {
        let root = tempfile::tempdir().unwrap();
        assert!(!enabled(root.path()));
        set_enabled(root.path(), true).unwrap();
        assert!(enabled(root.path()));
        assert!(root.path().join(crate::LOG_DIR).join(MARKER).exists());
        set_enabled(root.path(), false).unwrap();
        set_enabled(root.path(), false).unwrap();
        assert!(!enabled(root.path()));
    }
}
