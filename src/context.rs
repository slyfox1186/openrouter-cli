//! Files attached to a question: wildcard expansion, one bounded read per file, and packing
//! with line numbers so a reviewer can cite file:line. File content is bytes throughout; the
//! request builder decides how to carry bytes that are not UTF-8.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use nix::libc::{ENOENT, ENOTDIR};

use crate::error::{Error, Exit, Result, fail, os_message};
use crate::fsutil::read_regular_file;
use crate::signals::interrupt_requested;
use crate::term::display_metadata;

const BINARY_PROBE_BYTES: usize = 8192;
const MIN_FENCE_LENGTH: usize = 3;
// "File: " and "\n" around the path, "\n" after each fence.
const HEADING_OVERHEAD: usize = 9;
// " | " after each line number.
const LINE_PREFIX_OVERHEAD: usize = 3;
const WILDCARDS: &[u8] = b"*?[";
const PATTERN_CHARACTERS: &[u8] = b"*?[\\";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    /// As given on the command line.
    pub display_path: String,
    pub resolved: PathBuf,
    pub content: Vec<u8>,
}

fn count_lines(content: &[u8]) -> usize {
    let newlines = content.iter().filter(|byte| **byte == b'\n').count();
    if content.is_empty() || content.ends_with(b"\n") {
        newlines
    } else {
        newlines + 1
    }
}

fn append_numbered_lines(out: &mut Vec<u8>, content: &[u8]) {
    if content.is_empty() {
        return;
    }
    let width = count_lines(content).to_string().len();
    let body = content.strip_suffix(b"\n").unwrap_or(content);
    for (index, line) in body.split(|byte| *byte == b'\n').enumerate() {
        out.extend_from_slice(format!("{:>width$} | ", index + 1).as_bytes());
        out.extend_from_slice(line);
        out.push(b'\n');
    }
}

fn missing_path(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(ENOENT | ENOTDIR))
}

fn shown(path: &Path) -> String {
    display_metadata(&path.to_string_lossy())
}

fn match_directory_entries(directories: &[PathBuf], pattern: &[u8]) -> Result<Vec<PathBuf>> {
    let mut matches = Vec::new();
    for directory in directories {
        let scan = if directory.as_os_str().is_empty() {
            Path::new(".")
        } else {
            directory
        };
        let scan_failed = |error: &std::io::Error| {
            Error::new(
                Exit::Usage,
                format!("cannot scan {}: {}", shown(scan), os_message(error)),
            )
        };
        let entries = match fs::read_dir(scan) {
            Ok(entries) => entries,
            Err(error) if missing_path(&error) => continue,
            Err(error) => return Err(scan_failed(&error)),
        };
        // fnmatch(3) in glibc reads a leading `^` in a bracket as negation unless
        // POSIXLY_CORRECT is set, and 0.1.14 selected files with that function.
        let caret_negates = std::env::var_os("POSIXLY_CORRECT").is_none();
        for entry in entries {
            if interrupt_requested() {
                return fail(Exit::Interrupted, "interrupted while selecting files");
            }
            let name = entry.map_err(|error| scan_failed(&error))?.file_name();
            if (Matcher {
                pattern,
                caret_negates,
            })
            .matches(0, name.as_bytes(), true)
                == Outcome::Match
            {
                matches.push(directory.join(name));
            }
        }
    }
    Ok(matches)
}

// The pieces of a pattern after its root: repeated separators count once, "." pieces stay so
// matches keep the spelling given, and a trailing separator leaves one empty last piece, which
// keeps "dir/*/" from matching files.
fn relative_pieces(relative: &[u8]) -> Vec<&[u8]> {
    let mut pieces: Vec<&[u8]> = relative
        .split(|byte| *byte == b'/')
        .filter(|piece| !piece.is_empty())
        .collect();
    if relative.ends_with(b"/") {
        pieces.push(b"");
    }
    pieces
}

fn append_pattern_matches(pattern: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    let bytes = pattern.as_os_str().as_bytes();
    let root_length = bytes
        .iter()
        .position(|byte| *byte != b'/')
        .unwrap_or(bytes.len());
    let root = if root_length > 0 {
        PathBuf::from("/")
    } else {
        PathBuf::new()
    };
    let mut matches = vec![root];
    let mut enumerated = false;
    for piece in relative_pieces(&bytes[root_length..]) {
        enumerated = piece.iter().any(|byte| PATTERN_CHARACTERS.contains(byte));
        if enumerated {
            matches = match_directory_entries(&matches, piece)?;
        } else {
            for path in &mut matches {
                path.push(OsStr::from_bytes(piece));
            }
        }
    }
    let start = paths.len();
    for path in matches {
        // A literal suffix such as */notes.txt may be absent in some matched directories.
        // For names seen during enumeration, a disappearance is a snapshot error.
        if !enumerated {
            match fs::symlink_metadata(&path) {
                Ok(_) => {}
                Err(error) if missing_path(&error) => continue,
                Err(error) => {
                    return fail(
                        Exit::Usage,
                        format!("cannot inspect {}: {}", shown(&path), os_message(&error)),
                    );
                }
            }
        }
        if !fs::metadata(&path).is_ok_and(|info| info.is_dir()) {
            paths.push(path);
        }
    }
    if paths.len() == start {
        return fail(Exit::Usage, format!("no files match {}", shown(pattern)));
    }
    // Byte order, like the string sort the paths would get as text; `Path`'s own order
    // compares components and would differ.
    paths[start..].sort_by(|left, right| {
        left.as_os_str()
            .as_bytes()
            .cmp(right.as_os_str().as_bytes())
    });
    Ok(())
}

/// Each literal or pattern occupies one -f argument. Matches keep their spelling, so they
/// display as the user would write them.
pub fn expand_file_arguments(arguments: &[String]) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for argument in arguments {
        if argument.bytes().any(|byte| WILDCARDS.contains(&byte)) {
            // A literal entry, including a dangling symlink, takes precedence over expansion.
            match fs::symlink_metadata(argument) {
                Ok(_) => {}
                Err(error) if missing_path(&error) => {
                    append_pattern_matches(Path::new(argument), &mut paths)?;
                    continue;
                }
                Err(error) => {
                    return fail(
                        Exit::Usage,
                        format!(
                            "cannot inspect {}: {}",
                            display_metadata(argument),
                            os_message(&error)
                        ),
                    );
                }
            }
        }
        paths.push(PathBuf::from(argument));
    }
    Ok(paths)
}

/// Reads a file once. `Exit::Refused` when the resolved path is not a regular file, holds a
/// NUL byte in its first 8 KiB, or exceeds `max_bytes`.
pub fn read_snapshot(path: &Path, max_bytes: usize) -> Result<FileSnapshot> {
    let display_path = path.to_string_lossy().into_owned();
    let unreadable = |error: &std::io::Error| {
        Error::new(
            Exit::Usage,
            format!("cannot read {display_path}: {}", os_message(error)),
        )
    };
    let resolved = fs::canonicalize(path).map_err(|error| unreadable(&error))?;
    let info = fs::metadata(&resolved).map_err(|error| unreadable(&error))?;
    if !info.is_file() {
        return fail(
            Exit::Refused,
            format!("{display_path} is not a regular file"),
        );
    }
    let size = info.len();
    if !usize::try_from(size).is_ok_and(|size| size <= max_bytes) {
        return fail(
            Exit::Refused,
            format!("{display_path} is {size} bytes, over the {max_bytes}-byte limit"),
        );
    }
    let content = read_regular_file(&resolved, max_bytes, false).map_err(|error| {
        // The reader's message already names the file; an unreadable attachment is a usage
        // problem, while an interrupt or the size limit keep their own codes.
        let code = match error.code {
            Exit::Interrupted | Exit::Refused => error.code,
            _ => Exit::Usage,
        };
        Error::new(code, error.message)
    })?;
    let probe = &content[..content.len().min(BINARY_PROBE_BYTES)];
    if probe.contains(&0) {
        return fail(
            Exit::Refused,
            format!(
                "{display_path} looks binary (NUL byte in its first {BINARY_PROBE_BYTES} bytes)"
            ),
        );
    }
    Ok(FileSnapshot {
        display_path,
        resolved,
        content,
    })
}

/// Shortest backtick fence (at least three) longer than any backtick run in `content`.
#[must_use]
pub fn fence_for(content: impl AsRef<[u8]>) -> String {
    let longest = content
        .as_ref()
        .split(|byte| *byte != b'`')
        .map(<[u8]>::len)
        .max()
        .unwrap_or(0);
    "`".repeat(MIN_FENCE_LENGTH.max(longest + 1))
}

fn append_file(out: &mut Vec<u8>, file: &FileSnapshot, fence: &str) {
    if !out.is_empty() {
        out.push(b'\n');
    }
    out.extend_from_slice(format!("File: {}\n{fence}\n", file.display_path).as_bytes());
    append_numbered_lines(out, &file.content);
    out.extend_from_slice(fence.as_bytes());
    out.push(b'\n');
}

// The exact size `append_file` adds, or `None` when it does not fit in `remaining`.
fn packed_size(
    file: &FileSnapshot,
    fence: &str,
    separator: usize,
    remaining: usize,
) -> Option<usize> {
    let lines = count_lines(&file.content);
    let width = lines.to_string().len();
    let unterminated = usize::from(!file.content.is_empty() && !file.content.ends_with(b"\n"));
    let numbering = lines.checked_mul(width + LINE_PREFIX_OVERHEAD)?;
    [
        separator,
        HEADING_OVERHEAD,
        file.display_path.len(),
        fence.len(),
        fence.len(),
        file.content.len(),
        unterminated,
        numbering,
    ]
    .into_iter()
    .try_fold(0_usize, usize::checked_add)
    .filter(|total| *total <= remaining)
}

/// Each file as a heading with its path, then a fenced block whose lines are prefixed with
/// right-aligned line numbers and " | ". `Exit::Refused` when the result would exceed
/// `max_bytes`.
pub fn pack_files(files: &[FileSnapshot], max_bytes: usize) -> Result<Vec<u8>> {
    let content_bytes = files.iter().fold(0_usize, |total, file| {
        total.saturating_add(file.content.len())
    });
    // A lower bound of the packed size (headings and line numbers come on top), never above
    // the limit that the loop enforces.
    let mut out = Vec::with_capacity(content_bytes.min(max_bytes));
    for file in files {
        let fence = fence_for(&file.content);
        let separator = usize::from(!out.is_empty());
        if packed_size(file, &fence, separator, max_bytes - out.len()).is_none() {
            return fail(
                Exit::Refused,
                "packed file context exceeds the aggregate input limit",
            );
        }
        append_file(&mut out, file, &fence);
    }
    Ok(out)
}

/// `pack_files` without a limit.
#[must_use]
pub fn pack_files_unbounded(files: &[FileSnapshot]) -> Vec<u8> {
    let mut out = Vec::new();
    for file in files {
        append_file(&mut out, file, &fence_for(&file.content));
    }
    out
}

// -------------------------------------------------------------------------------------------
// Shell-style matching of one file name, as fnmatch(3) does it with FNM_PERIOD in the "C"
// locale: bytes, not characters; `*`, `?` and bracket expressions; `\` escapes; and a leading
// period that only a literal period matches. Malformed patterns behave as that implementation
// does: an unclosed `[` is a literal, a trailing `\` matches nothing, and an unknown character
// class name makes the whole pattern fail.
// -------------------------------------------------------------------------------------------

// The longest character class name the scanner accepts before giving up on the pattern.
const CHAR_CLASS_MAX_LENGTH: usize = 256;

/// True when `name` matches `pattern` under fnmatch(3) with `FNM_PERIOD`, as glibc matches when
/// POSIXLY_CORRECT is not set.
#[cfg(test)]
pub(crate) fn fnmatch_period(pattern: &[u8], name: &[u8]) -> bool {
    Matcher {
        pattern,
        caret_negates: true,
    }
    .matches(0, name, true)
        == Outcome::Match
}

fn class_contains(name: &[u8], byte: u8) -> Option<bool> {
    let contains = match name {
        b"alnum" => byte.is_ascii_alphanumeric(),
        b"alpha" => byte.is_ascii_alphabetic(),
        b"blank" => byte == b' ' || byte == b'\t',
        b"cntrl" => byte.is_ascii_control(),
        b"digit" => byte.is_ascii_digit(),
        b"graph" => byte.is_ascii_graphic(),
        b"lower" => byte.is_ascii_lowercase(),
        b"print" => byte.is_ascii_graphic() || byte == b' ',
        b"punct" => byte.is_ascii_punctuation(),
        b"space" => matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'),
        b"upper" => byte.is_ascii_uppercase(),
        b"xdigit" => byte.is_ascii_hexdigit(),
        _ => return None,
    };
    Some(contains)
}

enum Membership {
    Contains,
    Lacks,
    /// An unknown class name, which fails the whole pattern.
    Invalid,
    /// The text after `[` is not this kind of expression, so the `[` is an ordinary member.
    NotThisForm,
}

enum Step {
    Found,
    Failed,
    /// The next unread byte of the bracket.
    Next(u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Match,
    /// Failed before reaching a `*`: an earlier `*` may still match by taking more of the name.
    Mismatch,
    /// Failed at or after a later `*`. That `*` already tried every way to take more of the name,
    /// so an earlier `*` taking more cannot help. Without this, a pattern with several stars
    /// takes time exponential in their number on a name that almost matches.
    MismatchPastStar,
}

enum Bracket {
    /// The bracket matched one byte; matching continues after it at this pattern offset.
    Matched(usize),
    /// No `]` closes the bracket, so its `[` is an ordinary byte.
    Literal,
    /// The pattern cannot match.
    Failed,
}

struct Matcher<'a> {
    pattern: &'a [u8],
    /// Whether `[^...]` negates like `[!...]`; false under POSIXLY_CORRECT.
    caret_negates: bool,
}

impl Matcher<'_> {
    // The pattern byte at `index`, with the end reading as NUL like the C string it mirrors.
    fn at(&self, index: usize) -> u8 {
        self.pattern.get(index).copied().unwrap_or(0)
    }

    fn matches(&self, mut p: usize, string: &[u8], mut no_leading_period: bool) -> Outcome {
        let mut n = 0;
        loop {
            let c = self.at(p);
            if c == 0 {
                return if n == string.len() {
                    Outcome::Match
                } else {
                    Outcome::Mismatch
                };
            }
            p += 1;
            let current = string.get(n).copied();
            match c {
                b'?' => {
                    if current.is_none() || (current == Some(b'.') && no_leading_period) {
                        return Outcome::Mismatch;
                    }
                }
                b'\\' => {
                    let escaped = self.at(p);
                    p += 1;
                    if escaped == 0 || current != Some(escaped) {
                        return Outcome::Mismatch;
                    }
                }
                b'*' => {
                    return if self.star(p, string, n, no_leading_period) {
                        Outcome::Match
                    } else {
                        Outcome::MismatchPastStar
                    };
                }
                b'[' => {
                    let Some(byte) = current else {
                        return Outcome::Mismatch;
                    };
                    if byte == b'.' && no_leading_period {
                        return Outcome::Mismatch;
                    }
                    match self.bracket(p, byte) {
                        Bracket::Matched(after) => p = after,
                        Bracket::Literal if byte == b'[' => {}
                        Bracket::Literal | Bracket::Failed => return Outcome::Mismatch,
                    }
                }
                _ => {
                    if current != Some(c) {
                        return Outcome::Mismatch;
                    }
                }
            }
            no_leading_period = false;
            n += 1;
        }
    }

    // `p` is just past a `*` at string offset `n`.
    fn star(&self, mut p: usize, string: &[u8], mut n: usize, no_leading_period: bool) -> bool {
        if string.get(n) == Some(&b'.') && no_leading_period {
            return false;
        }
        let mut c = self.at(p);
        p += 1;
        while c == b'?' || c == b'*' {
            if c == b'?' {
                if n == string.len() {
                    return false;
                }
                n += 1;
            }
            c = self.at(p);
            p += 1;
        }
        if c == 0 {
            return true;
        }
        let rest = p - 1;
        let wanted = if c == b'\\' {
            Some(self.at(p))
        } else if c == b'[' {
            None
        } else {
            Some(c)
        };
        let mut leading = no_leading_period;
        for start in n..string.len() {
            let candidate = wanted.is_none_or(|wanted| string.get(start) == Some(&wanted));
            if candidate {
                match self.matches(rest, &string[start..], leading) {
                    Outcome::Match => return true,
                    Outcome::MismatchPastStar => return false,
                    Outcome::Mismatch => {}
                }
            }
            leading = false;
        }
        false
    }

    // Reads the bracket expression whose `[` is just before `p` against `byte`.
    fn bracket(&self, mut p: usize, byte: u8) -> Bracket {
        let negated = self.at(p) == b'!' || (self.at(p) == b'^' && self.caret_negates);
        if negated {
            p += 1;
        }
        let mut c = self.at(p);
        p += 1;
        let found = loop {
            // An ordinary member: an escaped byte, a byte, or a `[` that starts nothing.
            let mut member = None;
            if c == b'\\' {
                let escaped = self.at(p);
                if escaped == 0 {
                    return Bracket::Failed;
                }
                p += 1;
                member = Some(escaped);
            } else if c == b'[' && self.at(p) == b':' {
                match self.class(&mut p, byte) {
                    Membership::Contains => break true,
                    Membership::Lacks => {
                        c = self.at(p);
                        p += 1;
                    }
                    Membership::Invalid => return Bracket::Failed,
                    Membership::NotThisForm => member = Some(b'['),
                }
            } else if c == b'[' && self.at(p) == b'=' {
                match self.equivalence(&mut p, byte) {
                    Membership::Contains => break true,
                    Membership::Lacks => {
                        c = self.at(p);
                        p += 1;
                    }
                    Membership::Invalid | Membership::NotThisForm => member = Some(b'['),
                }
            } else if c == 0 {
                return Bracket::Literal;
            } else if c == b'[' && self.at(p) == b'.' {
                let Some(symbol) = self.collating_symbol(&mut p) else {
                    return Bracket::Failed;
                };
                let is_range = self.at(p) == b'-' && self.at(p + 1) != 0;
                if !is_range && byte == symbol {
                    break true;
                }
                match self.after_low_end(symbol, byte, &mut p) {
                    Step::Found => break true,
                    Step::Failed => return Bracket::Failed,
                    Step::Next(next) => c = next,
                }
            } else {
                member = Some(c);
            }
            if let Some(low) = member {
                let is_range = self.at(p) == b'-' && self.at(p + 1) != 0 && self.at(p + 1) != b']';
                if !is_range && low == byte {
                    break true;
                }
                match self.after_low_end(low, byte, &mut p) {
                    Step::Found => break true,
                    Step::Failed => return Bracket::Failed,
                    Step::Next(next) => c = next,
                }
            }
            if c == b']' {
                break false;
            }
        };
        if found == negated {
            return Bracket::Failed;
        }
        if !found {
            return Bracket::Matched(p);
        }
        self.skip_bracket_rest(p)
    }

    // `p` is just past a member that may start a range. Reads the next byte, and the range's
    // high end when that byte is a `-` that does not close the bracket.
    fn after_low_end(&self, low: u8, byte: u8, p: &mut usize) -> Step {
        let c = self.at(*p);
        *p += 1;
        if c != b'-' || self.at(*p) == b']' {
            return Step::Next(c);
        }
        let mut high = self.at(*p);
        *p += 1;
        if high == b'[' && self.at(*p) == b'.' {
            match self.collating_symbol(p) {
                Some(symbol) => high = symbol,
                None => return Step::Failed,
            }
        } else {
            if high == b'\\' {
                high = self.at(*p);
                *p += 1;
            }
            if high == 0 {
                return Step::Failed;
            }
        }
        if (low..=high).contains(&byte) {
            return Step::Found;
        }
        let next = self.at(*p);
        *p += 1;
        Step::Next(next)
    }

    // `p` is at the `:` of "[:". Leaves `p` past ":]" for a class, or unchanged when the text
    // cannot be a class name.
    fn class(&self, p: &mut usize, byte: u8) -> Membership {
        let start = *p;
        let mut name = Vec::new();
        loop {
            if name.len() == CHAR_CLASS_MAX_LENGTH {
                return Membership::Invalid;
            }
            *p += 1;
            let letter = self.at(*p);
            if letter == b':' && self.at(*p + 1) == b']' {
                *p += 2;
                break;
            }
            if !(b'a'..=b'y').contains(&letter) {
                *p = start;
                return Membership::NotThisForm;
            }
            name.push(letter);
        }
        match class_contains(&name, byte) {
            None => Membership::Invalid,
            Some(true) => Membership::Contains,
            Some(false) => Membership::Lacks,
        }
    }

    // `p` is at the first `=` of "[=". In the "C" locale a byte is equivalent only to itself.
    fn equivalence(&self, p: &mut usize, byte: u8) -> Membership {
        let symbol = self.at(*p + 1);
        if symbol == 0 || self.at(*p + 2) != b'=' || self.at(*p + 3) != b']' {
            return Membership::NotThisForm;
        }
        *p += 4;
        if byte == symbol {
            Membership::Contains
        } else {
            Membership::Lacks
        }
    }

    // `p` is at the `.` of "[.". Reads the symbol up to ".]" and leaves `p` after it. In the
    // "C" locale only a single byte names a collating element.
    fn collating_symbol(&self, p: &mut usize) -> Option<u8> {
        let start = *p;
        let mut length = 0;
        loop {
            *p += 1;
            let symbol = self.at(*p);
            if symbol == b'.' && self.at(*p + 1) == b']' {
                *p += 2;
                break;
            }
            if symbol == 0 {
                return None;
            }
            length += 1;
        }
        (length == 1).then(|| self.at(start + 1))
    }

    // After a byte matched inside a bracket, skips to just past its closing `]`. Running off
    // the end of the pattern makes the opening `[` an ordinary byte after all, while a
    // malformed "[=" fails the pattern.
    fn skip_bracket_rest(&self, mut p: usize) -> Bracket {
        loop {
            let c = self.at(p);
            p += 1;
            match c {
                b']' => return Bracket::Matched(p),
                0 => return Bracket::Literal,
                b'\\' => {
                    if self.at(p) == 0 {
                        return Bracket::Failed;
                    }
                    p += 1;
                }
                b'[' if self.at(p) == b':' => {
                    let start = p;
                    let mut length = 0;
                    loop {
                        p += 1;
                        length += 1;
                        if length == CHAR_CLASS_MAX_LENGTH {
                            return Bracket::Failed;
                        }
                        if self.at(p) == b':' && self.at(p + 1) == b']' {
                            p += 2;
                            break;
                        }
                        let letter = self.at(p);
                        if !(b'a'..=b'y').contains(&letter) {
                            p = start;
                            break;
                        }
                    }
                }
                b'[' if self.at(p) == b'=' => {
                    if self.at(p + 1) == 0 || self.at(p + 2) != b'=' || self.at(p + 3) != b']' {
                        return Bracket::Failed;
                    }
                    p += 4;
                }
                b'[' if self.at(p) == b'.' => loop {
                    p += 1;
                    let symbol = self.at(p);
                    if symbol == 0 {
                        return Bracket::Failed;
                    }
                    if symbol == b'.' && self.at(p + 1) == b']' {
                        p += 2;
                        break;
                    }
                },
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests;
