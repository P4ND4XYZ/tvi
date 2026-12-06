use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use signal_hook::{
    SigId,
    consts::{SIGHUP, SIGTERM},
    flag, low_level,
};

#[allow(
    unsafe_code,
    reason = "zero-time readiness probe for raw terminal input"
)]
pub(super) fn input_pending() -> io::Result<bool> {
    let mut stdin = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one writable pollfd; stdin is the interactive terminal checked at startup.
    let result = unsafe { libc::poll(&raw mut stdin, 1, 0) };
    if result < 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(true); // An interrupted check is not evidence of an empty queue.
        }
        return Err(err);
    }
    Ok(stdin.revents & libc::POLLIN != 0)
}

/// Keep registration live until after the screen and its raw mode are restored.
pub(super) struct ShutdownSignals {
    requested: Arc<AtomicBool>,
    registrations: Vec<SigId>,
}

impl ShutdownSignals {
    pub(super) fn install() -> io::Result<Self> {
        let mut signals = Self {
            requested: Arc::default(),
            registrations: Vec::with_capacity(2),
        };
        for signal in [SIGHUP, SIGTERM] {
            let id = flag::register(signal, Arc::clone(&signals.requested))?;
            signals.registrations.push(id);
        }
        Ok(signals)
    }

    pub(super) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.requested)
    }

    pub(super) fn requested(&self) -> bool {
        self.requested.load(Ordering::Relaxed)
    }
}

impl Drop for ShutdownSignals {
    fn drop(&mut self) {
        for registration in self.registrations.drain(..) {
            low_level::unregister(registration);
        }
    }
}
