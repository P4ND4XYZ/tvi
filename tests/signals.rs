#![cfg(target_os = "linux")]
#![allow(
    unsafe_code,
    reason = "test uses a private PTY and signals only the tvi process it spawned"
)]

#[path = "../src/session/tests/process_fixture.rs"]
mod process_fixture;

use std::{
    error::Error,
    ffi::{CStr, OsStr},
    fs::{self, File},
    io::{self, Read},
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

fn pty() -> io::Result<(File, File)> {
    // SAFETY: a successful open returns a newly owned PTY master fd.
    let fd = unsafe {
        libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NONBLOCK)
    };
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is owned by this test, not shared with another session.
    let master = unsafe { File::from_raw_fd(fd) };
    // SAFETY: fd is the live, private PTY master owned by master above.
    if unsafe { libc::grantpt(fd) } == -1 || unsafe { libc::unlockpt(fd) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let mut name = [0; 128];
    // SAFETY: name is writable for its specified length, and fd is live.
    let error = unsafe { libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error));
    }
    // SAFETY: successful ptsname_r wrote a NUL-terminated pathname.
    let name = unsafe { CStr::from_ptr(name.as_ptr()) };
    let slave = File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(OsStr::from_bytes(name.to_bytes()))?;
    let size = libc::winsize {
        ws_row: 12,
        ws_col: 60,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the live slave is our own PTY and size matches TIOCSWINSZ.
    if unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &raw const size) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok((master, slave))
}

fn flags(tty: &File) -> io::Result<libc::tcflag_t> {
    let mut state = MaybeUninit::<libc::termios>::uninit();
    // SAFETY: valid tty fd and pointer to writable termios storage.
    if unsafe { libc::tcgetattr(tty.as_raw_fd(), state.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful tcgetattr initialized state.
    Ok(unsafe { state.assume_init() }.c_lflag)
}

fn drain(master: &mut File) -> io::Result<()> {
    let mut buf = [0; 4096];
    for _ in 0..16 {
        match master.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn unlocked(work: &Path, name: &str) -> io::Result<bool> {
    match File::open(work.join(format!("{name}.lock")))?.try_lock() {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

fn wait(
    timeout: Duration,
    problem: &'static str,
    mut ready: impl FnMut() -> io::Result<bool>,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if ready()? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, problem));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

struct Viewer {
    child: Child,
    work: PathBuf,
    finished: bool,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        drop(self.child.kill());
        drop(self.child.wait());
        // Failure cleanup for this exact fixture only, even if tvi's group cleanup regressed.
        for name in ["root", "descendant"] {
            drop(fs::write(
                self.work.join(format!("{name}.release")),
                b"release",
            ));
        }
        drop(wait(
            Duration::from_secs(12),
            "fixture did not stop",
            || {
                Ok(["root", "descendant"].into_iter().all(|name| {
                    !self.work.join(format!("{name}.ready")).exists()
                        || unlocked(&self.work, name).is_ok_and(|released| released)
                }))
            },
        ));
    }
}

fn check_shutdown(work: &Path, program: &Path, signal: libc::c_int) -> Result<(), Box<dyn Error>> {
    let config = work.join("config");
    fs::create_dir_all(config.join("tvi"))?;
    fs::write(
        config.join("tvi/init.lua"),
        format!(
            r#"assert(tvi.process.spawn([=[{}]=], {{cwd = [=[{}]=], args = {{"tree"}}}}))"#,
            program.display(),
            work.display()
        ),
    )?;
    let doc = work.join("screen.md");
    fs::write(&doc, "signal test")?;
    let (mut master, slave) = pty()?;
    let initial = flags(&slave)?;
    let mut viewer = Viewer {
        child: Command::new(env!("CARGO_BIN_EXE_tvi"))
            .arg(doc)
            .current_dir(work)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_STATE_HOME", work.join("state"))
            .env("HOME", work)
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave.try_clone()?)
            .process_group(0)
            .spawn()?,
        work: work.to_owned(),
        finished: false,
    };
    wait(Duration::from_secs(5), "tree not started", || {
        drain(&mut master)?;
        if viewer.child.try_wait()?.is_some() {
            return Err(io::Error::other("tvi exited before signalling"));
        }
        Ok(work.join("descendant.ready").is_file())
    })?;
    assert!(!unlocked(work, "root")? && !unlocked(work, "descendant")?);
    assert_eq!(flags(&slave)? & libc::ICANON, 0);
    let pid = libc::pid_t::try_from(viewer.child.id())?;
    // SAFETY: send to our positive, unreaped viewer PID only (never a group).
    if unsafe { libc::kill(pid, signal) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    wait(
        Duration::from_secs(4),
        "tvi did not exit after signal",
        || {
            drain(&mut master)?;
            if let Some(status) = viewer.child.try_wait()? {
                if !status.success() {
                    return Err(io::Error::other(format!("tvi exit: {status}")));
                }
                return Ok(true);
            }
            Ok(false)
        },
    )?;
    assert_eq!(
        flags(&slave)?,
        initial,
        "tvi must restore the original termios"
    );
    wait(Duration::from_secs(2), "managed tree stayed alive", || {
        Ok(unlocked(work, "root")? && unlocked(work, "descendant")?)
    })?;
    viewer.finished = true;
    Ok(())
}

#[test]
fn unix_termination_signals_restore_the_terminal_and_stop_managed_descendants()
-> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let program = process_fixture::compile(root.path())?;
    for (name, signal) in [("hup", libc::SIGHUP), ("term", libc::SIGTERM)] {
        let work = root.path().join(name);
        fs::create_dir(&work)?;
        check_shutdown(&work, &program, signal)?;
    }
    Ok(())
}
