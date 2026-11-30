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
