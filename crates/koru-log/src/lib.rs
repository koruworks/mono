// SPDX-License-Identifier: MPL-2.0

//! Process-level tracing setup shared by Koru executables.
//!
//! The application chooses its targets, filter, file name, and whether a
//! console layer exists. This crate owns the mechanics that must not drift:
//! logs live under `<store root>/logs`, roll daily, retain seven files, write
//! off-thread, and keep the worker guard alive for the process lifetime.
//!
//! Two pieces of process setup ride along with the first successful
//! initialization, because every Koru executable passes through here exactly
//! once and both exist to make a failure readable in that log: the panic hook,
//! and [`raise_open_file_limit`].
//!
//! This is deliberately a leaf used by executable crates. Model, Store core,
//! transport, and UI libraries do not inherit a logging framework merely
//! because an embedder links them.

use std::path::Path;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The directory logs live in, under the Store root.
pub const LOG_DIR: &str = "logs";

pub mod profile;

/// Held for the logger's life.
///
/// Dropping it stops the non-blocking file writer and can silently lose later
/// records, so initializers return it instead of hiding it in a global.
#[must_use = "dropping the guard stops the log writer, silently"]
pub struct Logging {
    _guard: Option<WorkerGuard>,
}

fn filter(default_filter: &'static str) -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter))
}

/// Log only to stdout. Used by the Store's attached developer console.
pub fn init_stdout(default_filter: &'static str) -> Logging {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter(default_filter))
        .with_target(false)
        .with_writer(std::io::stdout)
        .try_init();
    Logging { _guard: None }
}

/// Log only to one daily rotating file.
pub fn init_file(
    root: &Path,
    filename_prefix: &'static str,
    default_filter: &'static str,
) -> Logging {
    let Some((writer, guard)) = file_writer(root, filename_prefix) else {
        // Logging must never decide whether the process itself can start.
        return Logging { _guard: None };
    };
    let initialized = tracing_subscriber::registry()
        .with(filter(default_filter))
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_ansi(false)
                .with_writer(writer),
        )
        .try_init()
        .is_ok();
    if initialized {
        process_setup(root, filename_prefix);
    }
    Logging {
        _guard: Some(guard),
    }
}

/// Log to stderr and the same rotating file.
///
/// MCP needs both: its host owns stderr, while the shared file is what a person
/// can tail when the host-launched child has no visible console. If the file
/// cannot be opened, stderr logging still starts.
pub fn init_file_and_stderr(
    root: &Path,
    filename_prefix: &'static str,
    default_filter: &'static str,
) -> Logging {
    let Some((writer, guard)) = file_writer(root, filename_prefix) else {
        let initialized = tracing_subscriber::fmt()
            .with_env_filter(filter(default_filter))
            .with_target(false)
            .with_writer(std::io::stderr)
            .try_init()
            .is_ok();
        if initialized {
            process_setup(root, filename_prefix);
        }
        return Logging { _guard: None };
    };
    let initialized = tracing_subscriber::registry()
        .with(filter(default_filter))
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_ansi(false)
                .with_writer(writer),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_writer(std::io::stderr),
        )
        .try_init()
        .is_ok();
    if initialized {
        process_setup(root, filename_prefix);
    }
    Logging {
        _guard: Some(guard),
    }
}

/// Log to stdout and the same rotating file.
///
/// An attached daemon needs the live console while it is being developed, but
/// the file is what survives after the terminal has closed. If the file cannot
/// be opened, stdout logging still starts; diagnostics must never decide
/// whether the process itself may run.
pub fn init_file_and_stdout(
    root: &Path,
    filename_prefix: &'static str,
    default_filter: &'static str,
) -> Logging {
    let Some((writer, guard)) = file_writer(root, filename_prefix) else {
        return init_stdout(default_filter);
    };
    let initialized = tracing_subscriber::registry()
        .with(filter(default_filter))
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_ansi(false)
                .with_writer(writer),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_writer(std::io::stdout),
        )
        .try_init()
        .is_ok();
    if initialized {
        process_setup(root, filename_prefix);
    }
    Logging {
        _guard: Some(guard),
    }
}

fn file_writer(
    root: &Path,
    filename_prefix: &str,
) -> Option<(tracing_appender::non_blocking::NonBlocking, WorkerGuard)> {
    let directory = root.join(LOG_DIR);
    std::fs::create_dir_all(&directory).ok()?;
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix(filename_prefix)
        .max_log_files(7)
        .build(&directory)
        .ok()?;
    Some(tracing_appender::non_blocking(appender))
}

/// What a process gets once, with its log: see the module documentation.
fn process_setup(root: &Path, filename_prefix: &str) {
    install_panic_hook();
    raise_open_file_limit();
    profile::start(root, filename_prefix);
}

/// How many descriptors a Koru process asks for. macOS refuses a soft limit
/// above `OPEN_MAX`, which is this number, whatever the hard limit says.
#[cfg_attr(not(unix), allow(dead_code))]
const OPEN_FILE_LIMIT: u64 = 10_240;

/// Raise this process's open-file limit to what the system allows, and say so.
///
/// **A macOS app started from the Dock or Finder gets 256 descriptors**, and a
/// shell gives its children whatever `ulimit -n` says, often the same. Koru
/// holds more than that in ordinary use: sockets to the gateway, event loops,
/// databases, fonts, file watchers. Running out does not fail one request. It
/// fails every later `open`, `socket` and `pipe` in the process, each with
/// `Too many open files`, wherever that happens to land. Raising the soft limit
/// toward the hard one needs no privilege and is what the limit pair is for.
///
/// The line it logs is the diagnosis for the next report: a process that hits
/// the error with `soft=256` never got here, and one that hits it at the raised
/// limit is leaking.
#[cfg(unix)]
pub fn raise_open_file_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid, writable `rlimit` for the duration of the call.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "could not read the open-file limit"
        );
        return;
    }
    let before = limit.rlim_cur;
    let hard = limit.rlim_max;
    let wanted = wanted_open_file_limit(before as u64, hard as u64) as libc::rlim_t;
    if wanted == before {
        tracing::info!(soft = before, hard, "open-file limit");
        return;
    }
    limit.rlim_cur = wanted;
    // SAFETY: `limit` is a valid `rlimit`; the call only reads it.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        tracing::warn!(
            soft = before,
            wanted,
            hard,
            error = %std::io::Error::last_os_error(),
            "could not raise the open-file limit"
        );
        return;
    }
    tracing::info!(
        soft = wanted,
        was = before,
        hard,
        "raised the open-file limit"
    );
}

/// Windows has no per-process descriptor table to run out of.
#[cfg(not(unix))]
pub fn raise_open_file_limit() {}

/// The soft limit to ask for: [`OPEN_FILE_LIMIT`], never above the hard limit
/// and never below what the process already has.
#[cfg_attr(not(unix), allow(dead_code))]
fn wanted_open_file_limit(soft: u64, hard: u64) -> u64 {
    OPEN_FILE_LIMIT.min(hard).max(soft)
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // A panic in an async transport worker can be followed immediately by
        // a second panic in dependency cleanup, which aborts before a user can
        // scroll back to the original failure. Force the first backtrace into
        // the durable log even when RUST_BACKTRACE was not set.
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(panic = %info, backtrace = %backtrace, "panic");
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdout_logging_creates_no_log_directory() {
        let dir = tempfile::tempdir().unwrap();
        let _logging = init_stdout("warn,koru_log=info");
        assert!(!dir.path().join(LOG_DIR).exists());
    }

    #[test]
    fn file_logging_creates_the_shared_log_directory() {
        let dir = tempfile::tempdir().unwrap();
        let logging = init_file(dir.path(), "koru-test.log", "warn,koru_log=info");
        assert!(dir.path().join(LOG_DIR).is_dir());
        drop(logging);
    }

    #[test]
    fn stderr_and_file_logging_creates_the_shared_log_directory() {
        let dir = tempfile::tempdir().unwrap();
        let logging = init_file_and_stderr(dir.path(), "koru-test.log", "warn,koru_log=info");
        assert!(dir.path().join(LOG_DIR).is_dir());
        drop(logging);
    }

    #[test]
    fn stdout_and_file_logging_creates_the_shared_log_directory() {
        let dir = tempfile::tempdir().unwrap();
        let logging = init_file_and_stdout(dir.path(), "koru-test.log", "warn,koru_log=info");
        assert!(dir.path().join(LOG_DIR).is_dir());
        drop(logging);
    }

    #[test]
    fn the_requested_prefix_names_the_rotating_file() {
        let dir = tempfile::tempdir().unwrap();
        let (_writer, guard) = file_writer(dir.path(), "koru-mcp.log").unwrap();
        drop(guard);
        let names = std::fs::read_dir(dir.path().join(LOG_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(
            names.iter().any(|name| name.starts_with("koru-mcp.log.")),
            "rotating file did not use the requested prefix: {names:?}"
        );
    }

    #[test]
    fn the_open_file_limit_is_raised_to_the_hard_limit_and_never_lowered() {
        // The macOS default pair: 256 soft, unlimited hard.
        assert_eq!(wanted_open_file_limit(256, u64::MAX), OPEN_FILE_LIMIT);
        // A container whose hard limit is below what Koru asks for.
        assert_eq!(wanted_open_file_limit(256, 1_024), 1_024);
        // A shell that already raised it further is left alone.
        assert_eq!(wanted_open_file_limit(65_536, u64::MAX), 65_536);
        assert_eq!(
            wanted_open_file_limit(OPEN_FILE_LIMIT, u64::MAX),
            OPEN_FILE_LIMIT
        );
    }

    #[test]
    fn a_root_that_cannot_be_created_is_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("a-file");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let _logging = init_file_and_stderr(&blocked, "koru-test.log", "warn");
    }
}
