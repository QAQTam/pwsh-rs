//! Child & grandchild process tree lifecycle management and Ctrl+C signal handling.
//!
//! On Windows:
//! - Every spawned external child process is attached to an anonymous Win32 Job Object
//!   configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. This guarantees that all
//!   descendants (children, grandchildren, etc.) are atomically terminated when a command
//!   is cancelled, finishes, or if `pwsh-rs` exits unexpectedly — preventing orphan leaks.
//! - A console control handler (`SetConsoleCtrlHandler`) intercepts `CTRL_C_EVENT` and
//!   `CTRL_BREAK_EVENT`:
//!   - Active foreground child/grandchild trees are terminated via `TerminateJobObject`.
//!   - In interactive REPL mode, `pwsh-rs` itself stays alive and returns to the prompt
//!     instead of being killed by the broadcast console signal.
//!   - In non-interactive `-Command`/`-File` mode, the process cleans up its entire
//!     descendant tree before exiting.

use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

static INTERACTIVE_MODE: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static HANDLER_INSTALLED: AtomicBool = AtomicBool::new(false);

fn active_jobs() -> &'static Mutex<Vec<usize>> {
    static JOBS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Enable or disable interactive REPL survival on Ctrl+C.
pub fn set_interactive_mode(interactive: bool) {
    INTERACTIVE_MODE.store(interactive, Ordering::SeqCst);
}

/// Check whether a Ctrl+C / Ctrl+Break interrupt is currently pending.
pub fn is_interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Clear the pending interrupt flag and return whether it was set.
pub fn take_interrupted() -> bool {
    INTERRUPTED.swap(false, Ordering::SeqCst)
}

/// Reset the interrupt flag before starting a new top-level command in REPL.
pub fn clear_interrupted() {
    INTERRUPTED.store(false, Ordering::SeqCst);
}

/// Manually trigger an interrupt (terminates all active child/grandchild Job Objects).
pub fn trigger_interrupt() {
    INTERRUPTED.store(true, Ordering::SeqCst);
    terminate_all_active_jobs();
}

/// Install the OS Ctrl+C / Console control handler (idempotent).
pub fn install_ctrl_handler(interactive: bool) {
    set_interactive_mode(interactive);
    if HANDLER_INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    install_os_ctrl_handler();
}

#[cfg(windows)]
fn install_os_ctrl_handler() {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(win32_ctrl_handler), 1);
    }
}

#[cfg(not(windows))]
fn install_os_ctrl_handler() {}

#[cfg(windows)]
unsafe extern "system" fn win32_ctrl_handler(ctrl_type: u32) -> i32 {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    };

    match ctrl_type {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => {
            INTERRUPTED.store(true, Ordering::SeqCst);
            terminate_all_active_jobs();
            if INTERACTIVE_MODE.load(Ordering::SeqCst) {
                // Keep pwsh-rs alive in REPL mode; active child/grandchild trees have been killed.
                1
            } else {
                // Non-interactive mode: descendants are already cleaned up; allow exit.
                0
            }
        }
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => {
            INTERRUPTED.store(true, Ordering::SeqCst);
            terminate_all_active_jobs();
            0
        }
        _ => 0,
    }
}

/// Terminate every currently active Job Object (killing all child and grandchild processes).
#[cfg(windows)]
pub fn terminate_all_active_jobs() {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::TerminateJobObject;

    // Use try_lock so calling from a Win32 Ctrl handler thread can never deadlock.
    if let Ok(jobs) = active_jobs().try_lock() {
        for &raw in jobs.iter() {
            if raw != 0 {
                unsafe {
                    // 0xC000013A = STATUS_CONTROL_C_EXIT
                    let _ = TerminateJobObject(raw as HANDLE, 0xC000_013A);
                }
            }
        }
    }
}

#[cfg(not(windows))]
pub fn terminate_all_active_jobs() {}

/// RAII guard binding a spawned `Child` and its entire descendant tree (grandchildren, etc.)
/// to a Windows Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
///
/// Dropping this guard closes the Job handle, which causes the Windows kernel to
/// atomically terminate any lingering descendants (orphan grandchildren).
pub struct ChildJobGuard {
    #[cfg(windows)]
    job_handle: usize,
}

impl ChildJobGuard {
    /// Attach a spawned `Child` to a fresh Job Object and register it for Ctrl+C cancellation.
    #[cfg(windows)]
    pub fn attach(child: &Child) -> Self {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        unsafe {
            let job: HANDLE = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Self { job_handle: 0 };
            }

            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            let ok_info = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok_info == 0 {
                CloseHandle(job);
                return Self { job_handle: 0 };
            }

            let proc_handle = child.as_raw_handle() as HANDLE;
            if AssignProcessToJobObject(job, proc_handle) == 0 {
                // Can fail on legacy Windows < 8 nested jobs or if child already exited;
                // degrade gracefully without breaking command execution.
                CloseHandle(job);
                return Self { job_handle: 0 };
            }

            let raw = job as usize;
            if let Ok(mut list) = active_jobs().lock() {
                list.push(raw);
            }

            // If Ctrl+C arrived in the tiny window between spawn() and attach(), terminate now!
            if is_interrupted() {
                use windows_sys::Win32::System::JobObjects::TerminateJobObject;
                let _ = TerminateJobObject(job, 0xC000_013A);
            }

            Self { job_handle: raw }
        }
    }

    #[cfg(not(windows))]
    pub fn attach(_child: &Child) -> Self {
        Self {}
    }

    /// Explicitly terminate the entire process tree (child + all grandchildren).
    #[cfg(windows)]
    pub fn terminate_tree(&self, exit_code: u32) {
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;

        if self.job_handle != 0 {
            unsafe {
                let _ = TerminateJobObject(self.job_handle as HANDLE, exit_code);
            }
        }
    }

    #[cfg(not(windows))]
    pub fn terminate_tree(&self, _exit_code: u32) {}

    /// Returns whether this process is successfully bound to an OS Job Object.
    #[cfg(windows)]
    pub fn is_attached(&self) -> bool {
        self.job_handle != 0
    }

    #[cfg(not(windows))]
    pub fn is_attached(&self) -> bool {
        false
    }
}

impl Drop for ChildJobGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.job_handle != 0 {
            use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
            if let Ok(mut list) = active_jobs().lock() {
                if let Some(pos) = list.iter().rposition(|&h| h == self.job_handle) {
                    list.remove(pos);
                }
            }
            unsafe {
                // Closing the last handle to a KILL_ON_JOB_CLOSE job atomically kills any
                // surviving descendant (grandchild) processes!
                CloseHandle(self.job_handle as HANDLE);
            }
            self.job_handle = 0;
        }
    }
}

/// Check whether a process with the given OS PID is currently alive (Windows test/diagnostic helper).
#[cfg(windows)]
pub fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        ok != 0 && code == STILL_ACTIVE as u32
    }
}

#[cfg(not(windows))]
pub fn is_pid_alive(_pid: u32) -> bool {
    false
}
