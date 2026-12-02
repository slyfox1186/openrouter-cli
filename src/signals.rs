//! Stop signals. SIGINT, SIGTERM and SIGHUP set one flag that every long wait checks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use nix::sys::signal::{SigSet, Signal};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM, SIGXFSZ};

use crate::error::{Error, Exit, Result};

static INTERRUPTED: LazyLock<Arc<AtomicBool>> = LazyLock::new(|| Arc::new(AtomicBool::new(false)));
static FILE_LIMIT_HIT: LazyLock<Arc<AtomicBool>> =
    LazyLock::new(|| Arc::new(AtomicBool::new(false)));

/// The signals that ask the process to stop.
pub const STOP_SIGNALS: [Signal; 3] = [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP];

/// Installs the handlers and unblocks the stop signals, which a parent may have left blocked.
/// The Rust runtime already ignores SIGPIPE, so a closed pipe is a write error. SIGXFSZ gets a
/// handler because its default action kills the process; with one, a write past RLIMIT_FSIZE
/// fails with EFBIG instead.
pub fn install() -> Result<()> {
    let failed = |error: std::io::Error| {
        Error::new(
            Exit::Config,
            format!("cannot install signal handlers: {error}"),
        )
    };
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        signal_hook::flag::register(signal, Arc::clone(&INTERRUPTED)).map_err(failed)?;
    }
    signal_hook::flag::register(SIGXFSZ, Arc::clone(&FILE_LIMIT_HIT)).map_err(failed)?;
    let mut stop = SigSet::empty();
    for signal in STOP_SIGNALS {
        stop.add(signal);
    }
    stop.thread_unblock()
        .map_err(|errno| Error::new(Exit::Config, format!("cannot unblock signals: {errno}")))
}

// Each test runs on its own thread, so a per-thread flag lets a test of an interruptible wait
// raise the interrupt without stopping the tests running beside it.
#[cfg(test)]
thread_local! {
    static TEST_INTERRUPT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[must_use]
pub fn interrupt_requested() -> bool {
    #[cfg(test)]
    if TEST_INTERRUPT.get() {
        return true;
    }
    INTERRUPTED.load(Ordering::Relaxed)
}

/// Raises or clears the interrupt for the calling test thread only.
#[cfg(test)]
pub fn set_interrupt_for_test(value: bool) {
    TEST_INTERRUPT.set(value);
}
