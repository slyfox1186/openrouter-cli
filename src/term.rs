//! Terminal output: writes that never panic, color decisions and text made safe to display.

use std::io::{IsTerminal, Write};
use std::os::fd::{AsFd, BorrowedFd};

use crate::error::Error;

/// Writes and flushes; false when either failed. A closed or full stream therefore cannot
/// replace an exit code or stop the work that follows a message.
pub fn write_stdout(text: &str) -> bool {
    let mut stream = std::io::stdout().lock();
    stream.write_all(text.as_bytes()).is_ok() && stream.flush().is_ok()
}

pub fn write_stderr(text: &str) -> bool {
    let mut stream = std::io::stderr().lock();
    stream.write_all(text.as_bytes()).is_ok() && stream.flush().is_ok()
}

/// Command output on stdout.
pub fn out(text: &str) -> bool {
    write_stdout(text)
}

pub fn out_line(text: &str) -> bool {
    let mut line = String::with_capacity(text.len() + 1);
    line.push_str(text);
    line.push('\n');
    write_stdout(&line)
}

/// One stderr line with terminal controls neutralized, newlines included: multi-line text goes
/// through `write_stderr` instead.
pub fn diagnostic(text: &str) -> bool {
    let mut line = display_metadata(text);
    line.push('\n');
    write_stderr(&line)
}

/// Prints "openrouter-cli: <message>" to stderr and returns the error's exit code.
pub fn report(error: &Error) -> i32 {
    diagnostic(&format!("openrouter-cli: {}", error.message));
    error.code.code()
}

/// An environment variable's value as text, for settings that are words or numbers; empty when
/// it is unset. Bytes that are not UTF-8 become U+FFFD, so a variable that is set never reads
/// as empty.
#[must_use]
pub fn environment(name: &str) -> String {
    std::env::var_os(name)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Copy)]
pub enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    #[must_use]
    pub fn is_terminal(self) -> bool {
        match self {
            Self::Stdout => std::io::stdout().is_terminal(),
            Self::Stderr => std::io::stderr().is_terminal(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ColorInputs<'a> {
    /// NO_COLOR
    pub no_color: &'a str,
    /// CLICOLOR_FORCE
    pub force: &'a str,
    /// TERM
    pub term: &'a str,
    /// The stream is a terminal.
    pub terminal: bool,
}

/// A non-empty NO_COLOR turns color off (no-color.org). Otherwise CLICOLOR_FORCE other than
/// empty or "0" turns it on, so pagers such as `less -R` can opt in. Otherwise color needs a
/// terminal whose TERM is set and is not "dumb".
#[must_use]
pub fn color_enabled(inputs: &ColorInputs<'_>) -> bool {
    if !inputs.no_color.is_empty() {
        return false;
    }
    if !inputs.force.is_empty() && inputs.force != "0" {
        return true;
    }
    inputs.terminal && !inputs.term.is_empty() && inputs.term != "dumb"
}

/// `color_enabled` applied to the environment and one stream, so stdout and stderr are decided
/// separately when only one of them is redirected.
#[must_use]
pub fn stream_color(stream: Stream) -> bool {
    color_enabled(&ColorInputs {
        no_color: &environment("NO_COLOR"),
        force: &environment("CLICOLOR_FORCE"),
        term: &environment("TERM"),
        terminal: stream.is_terminal(),
    })
}

/// True when text written to one descriptor lands among text written to the other: both are
/// open on the same pipe or file, or both are terminals. Two terminals count without comparing
/// them because one terminal has several names (/dev/tty, /dev/pts/N) with different inodes.
#[must_use]
pub fn same_destination(first: BorrowedFd<'_>, second: BorrowedFd<'_>) -> bool {
    if first.is_terminal() && second.is_terminal() {
        return true;
    }
    match (nix::sys::stat::fstat(first), nix::sys::stat::fstat(second)) {
        (Ok(first), Ok(second)) => first.st_dev == second.st_dev && first.st_ino == second.st_ino,
        _ => false,
    }
}

/// `same_destination` for stdout and stderr.
#[must_use]
pub fn output_streams_share_destination() -> bool {
    same_destination(std::io::stdout().as_fd(), std::io::stderr().as_fd())
}

/// The text inside one SGR sequence (codes from the terminal's own 16-color palette, so they
/// follow its light or dark theme), or the text unchanged when color is off. The text must
/// already be free of terminal controls.
#[must_use]
pub fn paint(sgr: &str, text: &str, color: bool) -> String {
    if !color || sgr.is_empty() || text.is_empty() {
        return text.to_owned();
    }
    format!("\x1b[{sgr}m{text}\x1b[0m")
}

/// C0 controls (newline and tab included), DEL and C1 controls.
fn is_terminal_control(symbol: char) -> bool {
    symbol < ' ' || ('\u{7f}'..='\u{9f}').contains(&symbol)
}

/// Provider error and reasoning text prepared for stderr: terminal controls other than newline
/// and tab replaced with spaces, and the result cut to `max_bytes` with a trailing "...".
#[must_use]
pub fn sanitize_for_display(text: &str, max_bytes: usize) -> String {
    let mut clean: String = text
        .chars()
        .map(|symbol| {
            let layout = symbol == '\n' || symbol == '\t';
            if is_terminal_control(symbol) && !layout {
                ' '
            } else {
                symbol
            }
        })
        .collect();
    if clean.len() > max_bytes {
        // Index 0 is always a boundary, so the search ends there at the latest.
        let cut = (0..=max_bytes)
            .rev()
            .find(|&index| clean.is_char_boundary(index))
            .unwrap_or(0);
        clean.truncate(cut);
        clean.push_str("...");
    }
    clean
}

/// Terminal-safe metadata: C0 controls (newline and tab included), DEL and C1 controls become
/// spaces, and ordinary Unicode is preserved. Never apply to answer content.
#[must_use]
pub fn display_metadata(text: &str) -> String {
    text.chars()
        .map(|symbol| {
            if is_terminal_control(symbol) {
                ' '
            } else {
                symbol
            }
        })
        .collect()
}

pub(crate) fn render_table<const COLUMNS: usize>(rows: &[[String; COLUMNS]]) -> String {
    const COLUMN_GAP: usize = 2;
    let mut widths = [0; COLUMNS];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            // Each control becomes one space, so sanitizing preserves the character count.
            *width = (*width).max(cell.chars().count());
        }
    }

    let mut table = String::new();
    for row in rows {
        for (cell, width) in row.iter().zip(&widths) {
            let text = display_metadata(cell);
            table.push_str(&text);
            let padding = width - text.chars().count() + COLUMN_GAP;
            table.extend(std::iter::repeat_n(' ', padding));
        }
        table.truncate(table.trim_end_matches(' ').len());
        table.push('\n');
    }
    table
}

pub(crate) fn render_fields(fields: &[(&str, String)]) -> String {
    const LABEL_WIDTH: usize = 20;
    fields
        .iter()
        .map(|(label, value)| {
            let label = format!("{label}:");
            format!("{label:<LABEL_WIDTH$}{}\n", display_metadata(value))
        })
        .collect()
}

/// `display_metadata` for bytes that may not be UTF-8: each invalid byte becomes a space.
#[must_use]
pub fn display_metadata_bytes(bytes: &[u8]) -> String {
    let mut clean = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        clean.push_str(&display_metadata(chunk.valid()));
        clean.extend(std::iter::repeat_n(' ', chunk.invalid().len()));
    }
    clean
}

/// This PC's host name, or "this PC" when it cannot be read.
#[must_use]
pub fn host_name() -> String {
    nix::unistd::gethostname()
        .ok()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "this PC".to_owned())
}

#[cfg(test)]
mod tests;
