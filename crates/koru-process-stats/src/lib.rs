// SPDX-License-Identifier: MPL-2.0

//! What this process is using, read from the operating system.
//!
//! Three questions a report from the field could not answer: how much memory
//! a Koru process held, how hard it was working, and which of its threads was
//! doing the work. [`process`] answers the first two and counts the threads;
//! [`threads`] names each one with the processor time it has used.
//!
//! Everything here is about **this** process. Each Koru executable asks for
//! itself and writes its own log, so nothing needs the right to look at
//! another process.
//!
//! Numbers are totals since the process started. A rate (how busy it is now)
//! is the difference between two readings over the time between them, which
//! is the caller's to take; [`busy_percent`] does the arithmetic.
//!
//! A platform that cannot answer a question answers `None` or an empty list.
//! Nothing here fails: these are diagnostics, and a diagnostic that can stop
//! the program is worse than none.

use std::time::Duration;

/// One reading of this process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Process {
    /// Memory held in RAM now (resident set, working set), in bytes.
    pub resident_bytes: Option<u64>,
    /// Processor time used since the process started, on every core, in
    /// user and system mode together.
    pub cpu: Option<Duration>,
    /// How many threads the process has.
    pub threads: Option<u32>,
}

/// One thread of this process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    /// The operating system's identifier for the thread; stable while the
    /// thread lives, and what two readings are matched by.
    pub id: u64,
    /// The name the thread was given, or empty when it has none.
    pub name: String,
    /// Processor time the thread has used since it started.
    pub cpu: Duration,
}

/// How busy something was between two readings, as a percentage of one core:
/// 100 is one core fully used, 400 is four.
pub fn busy_percent(before: Duration, after: Duration, elapsed: Duration) -> u32 {
    if elapsed.is_zero() {
        return 0;
    }
    let used = after.saturating_sub(before).as_secs_f64();
    (used / elapsed.as_secs_f64() * 100.0).round() as u32
}

/// This process, now.
pub fn process() -> Process {
    platform::process()
}

/// Every thread of this process, now. Empty where the platform does not say.
pub fn threads() -> Vec<Thread> {
    platform::threads()
}

#[cfg(unix)]
fn rusage_cpu() -> Option<Duration> {
    // SAFETY: `usage` is a valid, writable `rusage` for the call, and all
    // zeroes is a valid value of it.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) != 0 {
            return None;
        }
        usage
    };
    let time = |value: libc::timeval| {
        Duration::new(value.tv_sec.max(0) as u64, 0)
            + Duration::from_micros(value.tv_usec.max(0) as u64)
    };
    Some(time(usage.ru_utime) + time(usage.ru_stime))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod platform {
    use super::{Process, Thread};
    use std::time::Duration;

    pub fn process() -> Process {
        Process {
            resident_bytes: resident(),
            cpu: super::rusage_cpu(),
            threads: std::fs::read_dir("/proc/self/task")
                .ok()
                .map(|tasks| tasks.count() as u32),
        }
    }

    fn resident() -> Option<u64> {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        // SAFETY: `sysconf` reads a constant of the system.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        (page > 0).then(|| pages * page as u64)
    }

    pub fn threads() -> Vec<Thread> {
        // SAFETY: `sysconf` reads a constant of the system.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks <= 0 {
            return Vec::new();
        }
        let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
            return Vec::new();
        };
        tasks
            .filter_map(|task| {
                let task = task.ok()?;
                let id: u64 = task.file_name().to_str()?.parse().ok()?;
                let stat = std::fs::read_to_string(task.path().join("stat")).ok()?;
                let cpu = stat_cpu_ticks(&stat)?;
                let name = std::fs::read_to_string(task.path().join("comm"))
                    .map(|name| name.trim().to_owned())
                    .unwrap_or_default();
                Some(Thread {
                    id,
                    name,
                    cpu: Duration::from_secs_f64(cpu as f64 / ticks as f64),
                })
            })
            .collect()
    }

    /// User plus system ticks from one `stat` line. The name is in brackets
    /// and may hold spaces or brackets of its own, so fields are counted from
    /// the last closing one: state is the first after it, `utime` and `stime`
    /// the twelfth and thirteenth.
    pub(super) fn stat_cpu_ticks(stat: &str) -> Option<u64> {
        let after_name = &stat[stat.rfind(')')? + 1..];
        let mut fields = after_name.split_whitespace();
        let user: u64 = fields.nth(11)?.parse().ok()?;
        let system: u64 = fields.next()?.parse().ok()?;
        Some(user + system)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Process, Thread};
    use std::time::Duration;

    /// `PROC_PIDLISTTHREADS` of `<sys/proc_info.h>`, which `libc` does not
    /// carry: the list of this process's thread handles.
    const PROC_PIDLISTTHREADS: libc::c_int = 6;

    pub fn process() -> Process {
        let task = task_info();
        Process {
            resident_bytes: task.as_ref().map(|task| task.pti_resident_size),
            // Not the task's own totals: on Apple silicon those are in the
            // machine's clock units, not nanoseconds.
            cpu: super::rusage_cpu(),
            threads: task.map(|task| task.pti_threadnum.max(0) as u32),
        }
    }

    fn task_info() -> Option<libc::proc_taskinfo> {
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: the buffer is a writable `proc_taskinfo` of the size given,
        // all zeroes is a valid value of it, and the call writes at most
        // that many bytes.
        unsafe {
            let mut info: libc::proc_taskinfo = std::mem::zeroed();
            let written = libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                size,
            );
            (written == size).then_some(info)
        }
    }

    pub fn threads() -> Vec<Thread> {
        // Room for more threads than a Koru process has; one that has more
        // is listed up to here.
        let mut handles = [0u64; 1024];
        let size = std::mem::size_of_val(&handles) as libc::c_int;
        // SAFETY: the buffer is writable and of the size given; the call
        // writes whole `u64` handles and returns how many bytes it wrote.
        let written = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                PROC_PIDLISTTHREADS,
                0,
                handles.as_mut_ptr().cast(),
                size,
            )
        };
        if written <= 0 {
            return Vec::new();
        }
        let count = written as usize / std::mem::size_of::<u64>();
        handles[..count.min(handles.len())]
            .iter()
            .filter_map(|handle| thread_info(*handle))
            .collect()
    }

    fn thread_info(handle: u64) -> Option<Thread> {
        let size = std::mem::size_of::<libc::proc_threadinfo>() as libc::c_int;
        // SAFETY: as `task_info`: a writable, zeroed structure of the size
        // given. A thread that ended since it was listed makes the call
        // write nothing, which is the `None` below.
        let info = unsafe {
            let mut info: libc::proc_threadinfo = std::mem::zeroed();
            let written = libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTHREADINFO,
                handle,
                (&mut info as *mut libc::proc_threadinfo).cast(),
                size,
            );
            if written != size {
                return None;
            }
            info
        };
        let name: Vec<u8> = info
            .pth_name
            .iter()
            .take_while(|byte| **byte != 0)
            .map(|byte| *byte as u8)
            .collect();
        Some(Thread {
            id: handle,
            name: String::from_utf8_lossy(&name).into_owned(),
            // Per thread these are nanoseconds on every Mac.
            cpu: Duration::from_nanos(info.pth_user_time.saturating_add(info.pth_system_time)),
        })
    }
}

#[cfg(windows)]
mod platform {
    use super::{Process, Thread};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, GetThreadDescription,
        GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };

    const EMPTY: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };

    /// A `FILETIME` used as a length of time: hundreds of nanoseconds.
    fn length(time: FILETIME) -> Duration {
        let hundreds = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        Duration::from_nanos(hundreds.saturating_mul(100))
    }

    pub fn process() -> Process {
        Process {
            resident_bytes: resident(),
            cpu: cpu(),
            threads: Some(thread_ids().len() as u32),
        }
    }

    fn resident() -> Option<u64> {
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: the pseudo-handle of this process needs no closing; the
        // counters are a writable, zeroed structure of the size given.
        unsafe {
            let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            counters.cb = size;
            (K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) != 0)
                .then_some(counters.WorkingSetSize as u64)
        }
    }

    fn cpu() -> Option<Duration> {
        let (mut created, mut exited, mut kernel, mut user) = (EMPTY, EMPTY, EMPTY, EMPTY);
        // SAFETY: four writable `FILETIME`s and this process's pseudo-handle.
        let read = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };
        (read != 0).then(|| length(kernel) + length(user))
    }

    /// The identifiers of this process's threads. The snapshot lists every
    /// thread on the machine; the ones kept are this process's.
    fn thread_ids() -> Vec<u32> {
        let mut ids = Vec::new();
        // SAFETY: the snapshot handle is checked, used only here and closed;
        // the entry is a writable structure whose size field is set, as the
        // calls require.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return ids;
            }
            let process = GetCurrentProcessId();
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == process {
                    ids.push(entry.th32ThreadID);
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        ids
    }

    pub fn threads() -> Vec<Thread> {
        thread_ids().into_iter().filter_map(thread).collect()
    }

    fn thread(id: u32) -> Option<Thread> {
        // SAFETY: the handle is checked and closed; the times are writable;
        // the description is the system's allocation, read up to its
        // terminator and freed with `LocalFree` as its contract says.
        unsafe {
            let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
            if handle.is_null() {
                return None;
            }
            let (mut created, mut exited, mut kernel, mut user) = (EMPTY, EMPTY, EMPTY, EMPTY);
            let timed =
                GetThreadTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0;
            let mut name = String::new();
            let mut description: *mut u16 = std::ptr::null_mut();
            if GetThreadDescription(handle, &mut description) >= 0 && !description.is_null() {
                let mut length_of = 0;
                while *description.add(length_of) != 0 && length_of < 256 {
                    length_of += 1;
                }
                name = String::from_utf16_lossy(std::slice::from_raw_parts(description, length_of));
                LocalFree(description.cast());
            }
            CloseHandle(handle);
            timed.then(|| Thread {
                id: u64::from(id),
                name,
                cpu: length(kernel) + length(user),
            })
        }
    }
}

/// Anywhere else (iOS, the web): processor time where the system offers it,
/// and no more. A phone's sandbox does not let an app list its threads this
/// way, and nothing there reads these numbers yet.
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    windows
)))]
mod platform {
    use super::{Process, Thread};

    pub fn process() -> Process {
        Process {
            resident_bytes: None,
            #[cfg(unix)]
            cpu: super::rusage_cpu(),
            #[cfg(not(unix))]
            cpu: None,
            threads: None,
        }
    }

    pub fn threads() -> Vec<Thread> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reading of this test process says something real: it holds memory,
    /// it has used processor time, and it has at least this thread.
    #[test]
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        windows
    ))]
    fn this_process_can_be_read() {
        let reading = process();
        assert!(reading.resident_bytes.is_some_and(|bytes| bytes > 100_000));
        assert!(reading.cpu.is_some());
        assert!(reading.threads.is_some_and(|threads| threads >= 1));
    }

    /// A thread that works is listed by name with the time it used.
    #[test]
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        windows
    ))]
    fn a_working_thread_is_listed_by_name_with_its_time() {
        let (ready, wait) = std::sync::mpsc::channel();
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::Builder::new()
            .name("stats-busy".into())
            .spawn(move || {
                let started = std::time::Instant::now();
                let mut spin = 0u64;
                while started.elapsed() < Duration::from_millis(150) {
                    spin = std::hint::black_box(spin.wrapping_add(1));
                }
                ready.send(()).unwrap();
                let _ = hold.recv();
            })
            .unwrap();
        wait.recv().unwrap();

        let listed = threads();
        let busy = listed
            .iter()
            .find(|thread| thread.name == "stats-busy")
            .unwrap_or_else(|| panic!("the thread is listed: {listed:?}"));
        assert!(busy.cpu >= Duration::from_millis(50), "{busy:?}");

        drop(release);
        worker.join().unwrap();
    }

    #[test]
    fn busy_is_a_percentage_of_one_core() {
        let second = Duration::from_secs(1);
        assert_eq!(busy_percent(Duration::ZERO, second, second), 100);
        assert_eq!(busy_percent(second, second * 3, second), 200);
        assert_eq!(busy_percent(second, second, second), 0);
        assert_eq!(busy_percent(second, Duration::ZERO, second), 0);
        assert_eq!(busy_percent(Duration::ZERO, second, Duration::ZERO), 0);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn a_stat_line_is_read_past_a_name_with_spaces_and_brackets() {
        let stat = "42 (a (odd) name) S 1 1 1 0 -1 0 0 0 0 0 7 5 0 0 20 0 1 0";
        assert_eq!(platform::stat_cpu_ticks(stat), Some(12));
    }
}
