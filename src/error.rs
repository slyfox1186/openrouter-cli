//! Exit codes and the error type every fallible function returns.

use std::fmt;

/// Process exit codes. README.md and the agent skill document them, so the values are a public
/// contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Exit {
    Ok = 0,
    Usage = 2,
    Refused = 3,
    Model = 4,
    Api = 5,
    Incomplete = 6,
    Config = 7,
    Interrupted = 8,
    /// The request completed and may have been billed, but the answer, cost record or session
    /// could not be saved. Callers must not retry automatically.
    Persist = 9,
}

impl Exit {
    #[must_use]
    pub const fn code(self) -> i32 {
        self as i32
    }
}

/// The exit status of a failure nothing else explains.
pub const EXIT_INTERNAL: i32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: Exit,
    pub message: String,
}

impl Error {
    pub fn new(code: Exit, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub fn fail<T>(code: Exit, message: impl Into<String>) -> Result<T> {
    Err(Error::new(code, message))
}

/// The text `strerror` gives for an I/O error, without Rust's " (os error N)" suffix, so
/// messages read the same whichever call failed.
#[must_use]
pub fn os_message(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(number) => nix::errno::Errno::from_raw(number).desc().to_owned(),
        None => error.to_string(),
    }
}
