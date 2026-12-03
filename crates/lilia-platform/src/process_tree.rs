use std::process::{Child, Command};

/// Cross-platform guard ensuring a spawned child process and its descendants are terminated
/// cleanly as a process tree (Win32 JobObject on Windows; process group on Unix).
pub struct ProcessTreeGuard {
    #[cfg(windows)]
    job_handle: *mut core::ffi::c_void,
    #[cfg(unix)]
    pgid: i32,
    terminated: bool,
}

#[cfg(windows)]
unsafe impl Send for ProcessTreeGuard {}
#[cfg(windows)]
unsafe impl Sync for ProcessTreeGuard {}

#[cfg(windows)]
mod win_job {
    use core::ffi::c_void;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::ptr::null_mut;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn TerminateJobObject(h_job: *mut c_void, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub fn create_kill_on_close_job() -> io::Result<*mut c_void> {
        let job = unsafe { CreateJobObjectW(null_mut(), null_mut()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut info: JobObjectExtendedLimitInformation = unsafe { zeroed() };
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            unsafe {
                CloseHandle(job);
            }
            return Err(err);
        }
        Ok(job)
    }

    pub fn assign_process(job: *mut c_void, process_handle: *mut c_void) -> io::Result<()> {
        let ok = unsafe { AssignProcessToJobObject(job, process_handle) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn terminate_and_close(job: *mut c_void) {
        if !job.is_null() {
            unsafe {
                TerminateJobObject(job, 1);
                CloseHandle(job);
            }
        }
    }

    pub fn close_only(job: *mut c_void) {
        if !job.is_null() {
            unsafe {
                CloseHandle(job);
            }
        }
    }
}

impl ProcessTreeGuard {
    /// Configures `cmd` for process-tree isolation (`process_group(0)` on Unix; optional
    /// `CREATE_NO_WINDOW` on Windows).
    pub fn configure_command(cmd: &mut Command, hide_window: bool) {
        #[cfg(windows)]
        if hide_window {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(unix)]
        {
            let _ = hide_window;
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
    }

    /// Attaches a newly spawned `child` to a JobObject (Windows) or records its process group (Unix).
    pub fn attach(child: &Child) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;

            let Ok(job_handle) = win_job::create_kill_on_close_job() else {
                return Self {
                    job_handle: std::ptr::null_mut(),
                    terminated: false,
                };
            };
            let process_handle = child.as_raw_handle().cast::<core::ffi::c_void>();
            if win_job::assign_process(job_handle, process_handle).is_err() {
                win_job::close_only(job_handle);
                return Self {
                    job_handle: std::ptr::null_mut(),
                    terminated: false,
                };
            }
            Self {
                job_handle,
                terminated: false,
            }
        }
        #[cfg(unix)]
        {
            Self {
                pgid: i32::try_from(child.id()).unwrap_or(0),
                terminated: false,
            }
        }
    }

    /// Terminates the entire child process tree and releases OS handles.
    pub fn terminate(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        #[cfg(windows)]
        {
            let job = self.job_handle;
            self.job_handle = std::ptr::null_mut();
            win_job::terminate_and_close(job);
        }
        #[cfg(unix)]
        {
            if self.pgid > 1 {
                unsafe extern "C" {
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                const SIGKILL: i32 = 9;
                unsafe {
                    kill(-self.pgid, SIGKILL);
                }
            }
        }
    }
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}
