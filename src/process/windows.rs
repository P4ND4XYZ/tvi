//! Private Windows job objects for supervising child processes.

use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::Child,
    ptr,
};

use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
};

pub(crate) struct Job(OwnedHandle);

impl Job {
    #[allow(unsafe_code, reason = "Windows job limits have no std equivalent")]
    pub(crate) fn new(memory_limit: Option<usize>) -> io::Result<Self> {
        // SAFETY: null arguments create a private, unnamed, non-inheritable job.
        let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful call returned a newly owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if let Some(bytes) = memory_limit {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            limits.BasicLimitInformation.ActiveProcessLimit = 1;
            limits.ProcessMemoryLimit = bytes;
        }
        // SAFETY: the structure and its length match the class, and the handle is live.
        if unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .map_err(io::Error::other)?,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    #[allow(
        unsafe_code,
        reason = "Windows job limit queries have no std equivalent"
    )]
    pub(crate) fn current_is_limited(memory_limit: usize) -> bool {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let Ok(size) = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()) else {
            return false;
        };
        // SAFETY: a null job handle queries the caller's job; the output buffer
        // and its size match this information class.
        let ok = unsafe {
            QueryInformationJobObject(
                ptr::null_mut(),
                JobObjectExtendedLimitInformation,
                ptr::from_mut(&mut limits).cast(),
                size,
                ptr::null_mut(),
            )
        } != 0;
        let required = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        ok && limits.BasicLimitInformation.LimitFlags & required == required
            && limits.BasicLimitInformation.ActiveProcessLimit == 1
            && (1..=memory_limit).contains(&limits.ProcessMemoryLimit)
    }

    #[allow(unsafe_code, reason = "job attachment has no std equivalent")]
    pub(crate) fn attach(&self, child: &Child) -> io::Result<()> {
        // SAFETY: both handles refer to live objects and remain owned by their callers.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Start with the primary thread suspended so no descendants can escape the
/// job between `CreateProcess` and `AssignProcessToJobObject`.
pub(crate) mod managed {
    #![allow(
        unsafe_code,
        reason = "suspended job startup and pipe readiness have no std equivalents"
    )]

    use std::{
        io::{self, Read},
        mem::size_of,
        os::windows::{
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
        process::{Child, ChildStderr, ChildStdout, Command, ExitStatus},
        ptr,
        thread::JoinHandle,
    };

    use windows_sys::Win32::{
        Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            IO::CancelSynchronousIo,
            Pipes::PeekNamedPipe,
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, GetProcessIdOfThread, OpenThread, ResumeThread,
                THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
            },
        },
    };

    use super::Job;

    pub(crate) struct Running {
        pub child: Child,
        job: Option<Job>,
        reaped: bool,
    }

    impl Running {
        pub(crate) fn spawn(command: &mut Command) -> io::Result<Self> {
            let job = Job::new(None)?;
            let child = command
                .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
                .spawn()?;
            let running = Self {
                child,
                job: Some(job),
                reaped: false,
            };
            if let Some(job) = &running.job {
                job.attach(&running.child)?;
            }
            resume_primary_thread(running.child.id())?;
            Ok(running)
        }

        pub(crate) fn stop_tree(&mut self) {
            // The sole job handle kills all attached processes on close.
            drop(self.job.take());
            if !self.reaped {
                // Also cleans up a suspended child if attachment failed.
                drop(self.child.kill());
            }
        }

        pub(crate) fn poll_exit(&mut self) -> io::Result<Option<ExitStatus>> {
            let exit = self.child.try_wait()?;
            if exit.is_some() {
                self.reaped = true;
                self.stop_tree();
            }
            Ok(exit)
        }

        pub(crate) fn reap(&mut self) -> io::Result<ExitStatus> {
            let exit = self.child.wait()?;
            self.reaped = true;
            Ok(exit)
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.stop_tree();
            if !self.reaped {
                drop(self.reap());
            }
        }
    }

    fn resume_primary_thread(pid: u32) -> io::Result<()> {
        // SAFETY: this obtains an owned thread-list snapshot. No threads are
        // opened or modified unless the recorded and verified owner is pid.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful call returned a newly owned handle.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let size = u32::try_from(size_of::<THREADENTRY32>()).map_err(io::Error::other)?;
        let mut info = THREADENTRY32 {
            dwSize: size,
            ..THREADENTRY32::default()
        };
        // SAFETY: snapshot and info are live and dwSize matches THREADENTRY32.
        if unsafe { Thread32First(snapshot.as_raw_handle(), &raw mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        loop {
            if info.th32OwnerProcessID == pid {
                break;
            }
            info.dwSize = size;
            // SAFETY: as for Thread32First, using the same owned snapshot.
            if unsafe { Thread32Next(snapshot.as_raw_handle(), &raw mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        // SAFETY: opening a handle does not change the thread. Only the
        // suspended child's thread ID is selected from the snapshot.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                0,
                info.th32ThreadID,
            )
        };
        if thread.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful call returned a newly owned handle.
        let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
        // SAFETY: the handle remains live; verify ownership before resuming.
        if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } != pid {
            return Err(io::Error::other(
                "cannot verify suspended child thread owner",
            ));
        }
        // SAFETY: the target is the verified primary thread of our suspended child.
        let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
        match previous {
            1 => Ok(()),
            u32::MAX => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("unexpected child thread suspend count")),
        }
    }

    pub(crate) trait ReadPipe: Read + AsRawHandle {
        fn read_available(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let mut available = 0;
            // SAFETY: the pipe and output variable are live. There is no
            // competing reader; the subsequent read cannot consume more than
            // the available bytes even if the remote writer closes.
            let ok = unsafe {
                PeekNamedPipe(
                    self.as_raw_handle(),
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    &raw mut available,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                let error = io::Error::last_os_error();
                return match error
                    .raw_os_error()
                    .and_then(|code| u32::try_from(code).ok())
                {
                    Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
                    _ => Err(error),
                };
            }
            if available == 0 {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            let size = out
                .len()
                .min(usize::try_from(available).unwrap_or(usize::MAX));
            self.read(&mut out[..size])
        }
    }

    impl ReadPipe for ChildStdout {}
    impl ReadPipe for ChildStderr {}

    pub(crate) fn cancel_write<T>(writer: &JoinHandle<T>) {
        // SAFETY: this is the worker's own live thread handle. The worker
        // performs no I/O other than writes to the private child's stdin.
        unsafe { CancelSynchronousIo(writer.as_raw_handle()) };
    }
}
