#![allow(
    unsafe_code,
    reason = "POSIX process groups, nonblocking pipes and waitid have no std equivalents"
)]

use std::{
    io::{self, Read},
    os::unix::{io::AsRawFd, process::CommandExt},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus},
    thread::JoinHandle,
};

pub(super) struct Running {
    pub child: Child,
    reaped: bool,
    stopping: bool,
}

impl Running {
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = command.process_group(0).spawn()?;
        Ok(Self {
            child,
            reaped: false,
            stopping: false,
        })
    }

    pub(super) fn stop_tree(&mut self) {
        if self.reaped || self.stopping {
            return;
        }
        self.stopping = true;
        if let Ok(pid) = libc::pid_t::try_from(self.child.id()) {
            // SAFETY: the group leader has this PID and has not been reaped.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        drop(self.child.kill());
    }

    pub(super) fn poll_exit(&mut self) -> io::Result<Option<ExitStatus>> {
        #[allow(clippy::useless_conversion, reason = "the libc id_t type varies by OS")]
        let id = libc::id_t::try_from(self.child.id()).map_err(io::Error::other)?;
        // WNOWAIT keeps the PID reserved until after its process group is
        // stopped, including when the leader exited before its descendants.
        // SAFETY: siginfo_t is a C output structure; zero is its WNOHANG default.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: valid output pointer, child PID and flags. No other waiter
        // reaps this child, which has not yet been reaped by this supervisor.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                id,
                &raw mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ECHILD) {
                // If this process was reaped elsewhere, never signal its PID.
                self.reaped = true;
            }
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(None)
            } else {
                Err(error)
            };
        }
        // SAFETY: with waitid/WEXITED this field is the zero sentinel or child PID.
        if unsafe { info.si_pid() } == 0 {
            return Ok(None);
        }
        self.stop_tree();
        self.reap().map(Some)
    }

    pub(super) fn reap(&mut self) -> io::Result<ExitStatus> {
        let result = self.child.wait();
        if result.is_ok()
            || result
                .as_ref()
                .is_err_and(|error| error.raw_os_error() == Some(libc::ECHILD))
        {
            self.reaped = true;
        }
        result
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.reaped {
            self.stop_tree();
            drop(self.reap());
        }
    }
}

pub(super) fn prepare(
    stdin: &ChildStdin,
    stdout: &ChildStdout,
    stderr: &ChildStderr,
) -> io::Result<()> {
    for fd in [stdin.as_raw_fd(), stdout.as_raw_fd(), stderr.as_raw_fd()] {
        // SAFETY: fd belongs to a live pipe; the commands take these argument types.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        // SAFETY: same live fd, and only the numeric flags are passed to F_SETFL.
        if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(super) trait ReadPipe: Read {
    fn read_available(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.read(out)
    }
}

impl ReadPipe for ChildStdout {}
impl ReadPipe for ChildStderr {}

pub(super) fn cancel_write<T>(_writer: &JoinHandle<T>) {
    // The Unix writer uses O_NONBLOCK and checks the stop flag.
}
