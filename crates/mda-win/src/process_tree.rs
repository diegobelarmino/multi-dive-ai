//! Best-effort Windows Job Object guard for terminating a child process tree
//! (for example a `.cmd` shim plus its `node.exe`/`opencode.exe` descendants)
//! on cancel/timeout, with a portable fallback.

/// Guard attached to a spawned child process.
///
/// On Windows the child is assigned to a Job Object configured with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Calling [`ProcessTreeGuard::terminate`]
/// terminates every process in the job, and dropping the guard closes the job
/// handle, which also kills any remaining descendants. When job assignment is
/// unavailable (non-Windows or a refused `AssignProcessToJobObject`),
/// [`ProcessTreeGuard::terminate`] falls back to terminating the direct child
/// PID. The guard is best-effort and never panics.
pub struct ProcessTreeGuard {
    pid: u32,
    #[cfg(windows)]
    job: Option<windows::Win32::Foundation::HANDLE>,
}

impl ProcessTreeGuard {
    /// Attach the freshly spawned child to a Job Object. Never fails: on any
    /// error the guard keeps the child PID for the fallback path.
    pub fn attach(child: &std::process::Child) -> Self {
        let pid = child.id();
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let process = windows::Win32::Foundation::HANDLE(child.as_raw_handle());
            let job = unsafe { create_job_for_child(process) };
            Self { pid, job }
        }
        #[cfg(not(windows))]
        {
            let _ = child;
            Self { pid }
        }
    }

    /// Whether the guard is backed by a Windows Job Object.
    pub fn is_job_attached(&self) -> bool {
        #[cfg(windows)]
        {
            self.job.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Terminate the child process tree. Returns `true` when a termination
    /// call succeeded. Safe to call before dropping the guard.
    pub fn terminate(&self) -> bool {
        #[cfg(windows)]
        {
            if let Some(job) = self.job {
                if unsafe { windows::Win32::System::JobObjects::TerminateJobObject(job, 1) }.is_ok()
                {
                    return true;
                }
            }
            terminate_pid(self.pid)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    #[cfg(test)]
    fn without_job(pid: u32) -> Self {
        #[cfg(windows)]
        {
            Self { pid, job: None }
        }
        #[cfg(not(windows))]
        {
            Self { pid }
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            // Closing the last handle to a KILL_ON_JOB_CLOSE job terminates
            // any processes still assigned to it.
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(job);
            }
        }
    }
}

#[cfg(not(windows))]
impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {}
}

#[cfg(windows)]
unsafe fn create_job_for_child(
    process: windows::Win32::Foundation::HANDLE,
) -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let set_info = SetInformationJobObject(
        job,
        JobObjectExtendedLimitInformation,
        &limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const core::ffi::c_void,
        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    );
    if set_info.is_err() {
        let _ = CloseHandle(job);
        return None;
    }
    if AssignProcessToJobObject(job, process).is_err() {
        let _ = CloseHandle(job);
        return None;
    }
    Some(job)
}

#[cfg(windows)]
fn terminate_pid(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    if pid == 0 {
        return false;
    }
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ok = TerminateProcess(process, 1).is_ok();
        let _ = CloseHandle(process);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_fallback_is_best_effort_and_never_panics() {
        let guard = ProcessTreeGuard::without_job(u32::MAX);
        assert!(!guard.is_job_attached());
        // Nonexistent PID: termination is best-effort and returns false.
        let _ = guard.terminate();
        drop(guard);
    }

    #[test]
    fn detached_zero_pid_is_safe() {
        let guard = ProcessTreeGuard::without_job(0);
        assert!(!guard.is_job_attached());
        assert!(!guard.terminate());
    }
}
