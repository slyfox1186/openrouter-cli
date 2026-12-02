//! Key storage. Keys are kept only as `systemd-creds --user` ciphertext; the plaintext exists
//! in memory just long enough to be used, and is wiped when released.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, PollTimeout};
use nix::unistd::AccessFlags;
use zeroize::{Zeroize, Zeroizing};

use crate::error::{Error, Exit, Result, fail, os_message};
use crate::fsutil::{
    FileLock, atomic_replace, check_private_file, ensure_private_dir, read_private_regular_file,
};
use crate::secret::{SecretString, valid_key_text};
use crate::signals::interrupt_requested;

const CREDS_PROGRAM: &str = "systemd-creds";
const CREDENTIALS_DIR_NAME: &str = "credentials";
const LOCKS_DIR_NAME: &str = "locks";
const LOCK_FILE_NAME: &str = "credentials.lock";
const MAX_OUTPUT_KIB: usize = 64;
const MAX_OUTPUT_BYTES: usize = MAX_OUTPUT_KIB * 1024;
const READ_CHUNK_BYTES: usize = 4_096;
/// `_POSIX_PIPE_BUF`: a pipe write no larger than this never blocks once poll reports POLLOUT.
const PIPE_WRITE_BYTES: usize = 512;
/// Bounds how long a signal that lands just before `poll` can go unnoticed.
const POLL_SLICE: Duration = Duration::from_millis(100);
const REAP_SLICE: Duration = Duration::from_millis(10);

pub const DEFAULT_CREDS_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// A normal API key: chat completions, /key, /generation.
    Inference,
    /// A Management key: /keys, /credits, /activity. It cannot call completions.
    Management,
}

impl KeyKind {
    const fn noun(self) -> &'static str {
        match self {
            Self::Inference => "API key",
            Self::Management => "Management key",
        }
    }

    const fn with_article(self) -> &'static str {
        match self {
            Self::Inference => "an API key",
            Self::Management => "a Management key",
        }
    }

    const fn store_hint(self) -> &'static str {
        match self {
            Self::Inference => {
                "run `openrouter-cli login` (or `openrouter-cli auth set`), or set \
                 OPENROUTER_API_KEY"
            }
            Self::Management => "run `openrouter-cli auth set --management`",
        }
    }
}

/// The command that replaces a stored key of this kind without touching the other one.
#[must_use]
pub const fn replace_command(kind: KeyKind) -> &'static str {
    match kind {
        KeyKind::Inference => "openrouter-cli login --replace",
        KeyKind::Management => "openrouter-cli auth set --management --replace",
    }
}

/// Embedded with `--name` so a credential file swapped for the other kind fails to decrypt.
#[must_use]
pub const fn credential_name(kind: KeyKind) -> &'static str {
    match kind {
        KeyKind::Inference => "openrouter-cli-api-key",
        KeyKind::Management => "openrouter-cli-management-key",
    }
}

#[must_use]
pub fn credential_file(state_dir: &Path, kind: KeyKind) -> PathBuf {
    state_dir.join(CREDENTIALS_DIR_NAME).join(match kind {
        KeyKind::Inference => "api-key.cred",
        KeyKind::Management => "management-key.cred",
    })
}

/// The program used for encryption.
#[derive(Debug, Clone)]
pub struct CredsTool {
    pub program: PathBuf,
    pub timeout: Duration,
}

/// Finds `systemd-creds` on PATH and returns its absolute path.
pub fn find_creds_tool() -> Result<CredsTool> {
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&search_path)
        // A relative entry (an empty one means the current directory) would let whatever
        // directory the command runs from supply the program.
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(CREDS_PROGRAM))
        .find(|candidate| {
            candidate.metadata().is_ok_and(|info| info.is_file())
                && nix::unistd::access(candidate, AccessFlags::X_OK).is_ok()
        })
        .map(|program| CredsTool {
            program,
            timeout: DEFAULT_CREDS_TIMEOUT,
        })
        .ok_or_else(|| {
            Error::new(
                Exit::Config,
                "systemd-creds was not found on PATH; openrouter-cli stores keys only encrypted, \
                 with systemd-creds --user (systemd 256 or newer); without it, set \
                 OPENROUTER_API_KEY",
            )
        })
}

struct Run<'a> {
    /// "encrypt" or "decrypt", for messages.
    action: &'a str,
    timeout: Duration,
    deadline: Instant,
}

impl Run<'_> {
    fn still_running(&self) -> Result<()> {
        if interrupt_requested() {
            return fail(
                Exit::Interrupted,
                format!(
                    "interrupted while systemd-creds {} was running",
                    self.action
                ),
            );
        }
        if Instant::now() >= self.deadline {
            return fail(
                Exit::Config,
                format!(
                    "systemd-creds {} did not finish within {} s",
                    self.action,
                    self.timeout.as_secs()
                ),
            );
        }
        Ok(())
    }
}

/// A child that was not waited for is killed and reaped, so no early return leaves a process
/// behind.
struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    fn wait(&mut self, run: &Run<'_>) -> Result<ExitStatus> {
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    self.reaped = true;
                    return Ok(status);
                }
                Ok(None) => {}
                Err(error) => {
                    return fail(
                        Exit::Config,
                        format!("cannot wait for systemd-creds: {}", os_message(&error)),
                    );
                }
            }
            run.still_running()?;
            std::thread::sleep(REAP_SLICE);
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Writes the next piece of input once the child's stdin can take it; `false` once stdin is
/// finished. A child that closed its stdin early is not an error here: its exit status reports
/// what went wrong.
fn feed(to_child: &mut ChildStdin, ready: PollFlags, pending: &mut &[u8]) -> Result<bool> {
    if ready.is_empty() {
        return Ok(true);
    }
    if ready.intersects(PollFlags::POLLERR | PollFlags::POLLHUP) {
        return Ok(false);
    }
    let piece = &pending[..pending.len().min(PIPE_WRITE_BYTES)];
    match to_child.write(piece) {
        Ok(written) => {
            *pending = &pending[written..];
            Ok(!pending.is_empty())
        }
        Err(error) if error.kind() == ErrorKind::Interrupted => Ok(true),
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(false),
        Err(error) => fail(
            Exit::Config,
            format!("cannot write to systemd-creds: {}", os_message(&error)),
        ),
    }
}

/// One read from the child's stdout into `output`; `false` at end of file. `output` was
/// reserved in full, so appending never reallocates and leaves an unwiped copy behind.
fn drain(from_child: &mut ChildStdout, action: &str, output: &mut Vec<u8>) -> Result<bool> {
    let mut chunk = Zeroizing::new([0_u8; READ_CHUNK_BYTES]);
    let count = match from_child.read(chunk.as_mut_slice()) {
        Ok(count) => count,
        Err(error) if error.kind() == ErrorKind::Interrupted => return Ok(true),
        Err(error) => {
            return fail(
                Exit::Config,
                format!("cannot read from systemd-creds: {}", os_message(&error)),
            );
        }
    };
    output.extend_from_slice(&chunk[..count]);
    if output.len() > MAX_OUTPUT_BYTES {
        return fail(
            Exit::Config,
            format!("systemd-creds {action} produced more than {MAX_OUTPUT_KIB} KiB of output"),
        );
    }
    Ok(count > 0)
}

/// Feeds `input` to the child and collects its stdout until end of file, within the deadline.
fn communicate(
    run: &Run<'_>,
    mut to_child: Option<ChildStdin>,
    mut from_child: ChildStdout,
    input: &[u8],
    output: &mut Vec<u8>,
) -> Result<()> {
    let mut pending = input;
    if pending.is_empty() {
        to_child = None;
    }
    loop {
        run.still_running()?;
        let remaining = run.deadline.saturating_duration_since(Instant::now());
        let slice = u16::try_from(remaining.min(POLL_SLICE).as_millis().max(1)).unwrap_or(100);
        let (output_ready, input_ready) = {
            let mut slots = vec![PollFd::new(from_child.as_fd(), PollFlags::POLLIN)];
            if let Some(stdin) = &to_child {
                slots.push(PollFd::new(stdin.as_fd(), PollFlags::POLLOUT));
            }
            match nix::poll::poll(&mut slots, PollTimeout::from(slice)) {
                Ok(_) => {}
                Err(nix::errno::Errno::EINTR) => continue,
                Err(errno) => {
                    return fail(
                        Exit::Config,
                        format!("cannot wait for systemd-creds: {}", errno.desc()),
                    );
                }
            }
            let ready = |slot: Option<&PollFd<'_>>| {
                slot.and_then(PollFd::revents)
                    .unwrap_or_else(PollFlags::empty)
            };
            (ready(slots.first()), ready(slots.get(1)))
        };
        if let Some(stdin) = &mut to_child
            && !feed(stdin, input_ready, &mut pending)?
        {
            // Dropping the handle closes the pipe, which is the child's end of input.
            to_child = None;
        }
        if output_ready.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
            && !drain(&mut from_child, run.action, output)?
        {
            return Ok(());
        }
    }
}

/// Runs the credential tool without a shell: input on its stdin, output from its stdout. Its
/// stderr goes to /dev/null, so systemd-creds messages are never shown or logged.
fn run_tool(
    tool: &CredsTool,
    action: &str,
    args: &[&str],
    input: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    let mut child = Command::new(&tool.program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            Error::new(
                Exit::Config,
                format!(
                    "cannot start {}: {}",
                    tool.program.display(),
                    os_message(&error)
                ),
            )
        })?;
    let to_child = child.stdin.take();
    let from_child = child.stdout.take();
    let mut child = ChildGuard {
        child,
        reaped: false,
    };
    let Some(from_child) = from_child else {
        return fail(Exit::Config, "cannot prepare to start systemd-creds");
    };
    let run = Run {
        action,
        timeout: tool.timeout,
        deadline: Instant::now() + tool.timeout,
    };
    let mut output = Zeroizing::new(Vec::with_capacity(MAX_OUTPUT_BYTES + READ_CHUNK_BYTES));
    communicate(&run, to_child, from_child, input, &mut output)?;
    let status = child.wait(&run)?;
    match (status.code(), status.signal()) {
        (Some(0), _) => Ok(output),
        (Some(code), _) => fail(
            Exit::Config,
            format!("systemd-creds {action} failed (exit {code})"),
        ),
        (None, signal) => fail(
            Exit::Config,
            format!(
                "systemd-creds {action} was stopped by signal {}",
                signal.unwrap_or_default()
            ),
        ),
    }
}

/// `systemd-creds --user --no-ask-password --name=N encrypt - -`: plaintext on stdin,
/// ciphertext from stdout. `Exit::Config` on spawn failure, non-zero exit, timeout or oversize
/// output; messages are our own text plus the exit status.
pub fn encrypt_key(tool: &CredsTool, kind: KeyKind, key: &SecretString) -> Result<Vec<u8>> {
    let name_option = format!("--name={}", credential_name(kind));
    let args = [
        "--user",
        "--no-ask-password",
        &name_option,
        "encrypt",
        "-",
        "-",
    ];
    let mut ciphertext = run_tool(tool, "encrypt", &args, key.expose().as_bytes())?;
    Ok(std::mem::take(&mut *ciphertext))
}

fn decrypt_bytes(tool: &CredsTool, kind: KeyKind, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let name_option = format!("--name={}", credential_name(kind));
    let args = [
        "--user",
        "--no-ask-password",
        "--newline=no",
        &name_option,
        "decrypt",
        "-",
        "-",
    ];
    run_tool(tool, "decrypt", &args, ciphertext)
}

/// The plaintext as text, without copying it; `None` (and wiped) when it is not UTF-8.
fn into_secret(mut plaintext: Zeroizing<Vec<u8>>) -> Option<SecretString> {
    match String::from_utf8(std::mem::take(&mut *plaintext)) {
        Ok(text) => Some(SecretString::new(text)),
        Err(error) => {
            error.into_bytes().zeroize();
            None
        }
    }
}

/// `systemd-creds --user --no-ask-password --newline=no --name=N decrypt - -`.
pub fn decrypt_key(tool: &CredsTool, kind: KeyKind, ciphertext: &[u8]) -> Result<SecretString> {
    into_secret(decrypt_bytes(tool, kind, ciphertext)?).ok_or_else(|| {
        Error::new(
            Exit::Config,
            format!("the decrypted {} is not text", kind.noun()),
        )
    })
}

/// False only when no credential file exists. `Exit::Config` when the path is a symlink,
/// directory or anything else that is not a regular file, or when it cannot be inspected (for
/// example a permission error), so a broken state directory is never mistaken for "not
/// stored".
pub fn key_stored(state_dir: &Path, kind: KeyKind) -> Result<bool> {
    let file = credential_file(state_dir, kind);
    match std::fs::symlink_metadata(&file) {
        Ok(info) if info.is_file() => Ok(true),
        Ok(_) => fail(
            Exit::Config,
            format!("{} is not a regular file", file.display()),
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => fail(
            Exit::Config,
            format!("cannot inspect {}: {}", file.display(), os_message(&error)),
        ),
    }
}

/// Reads and decrypts the stored key. `Exit::Config` when none is stored (the message names
/// `openrouter-cli login` or `auth set`), when the file is not private, or when decryption
/// fails.
pub fn load_key(tool: &CredsTool, state_dir: &Path, kind: KeyKind) -> Result<SecretString> {
    if !key_stored(state_dir, kind)? {
        return fail(
            Exit::Config,
            format!("no {} is stored; {}", kind.noun(), kind.store_hint()),
        );
    }
    let file = credential_file(state_dir, kind);
    check_private_file(&file)?;
    let ciphertext = read_private_regular_file(&file, MAX_OUTPUT_BYTES, false)?;
    let plaintext = decrypt_bytes(tool, kind, &ciphertext).map_err(|error| {
        if error.code == Exit::Interrupted {
            return error;
        }
        // The failure can be temporary (a timeout, a busy user manager), so the advice retries
        // first and never suggests logout, which would delete the other key too.
        Error::new(
            Exit::Config,
            format!(
                "could not decrypt the stored {} ({}): {}; run the free `openrouter-cli status` \
                 again, and if it fails the same way, replace this key with `{}`",
                kind.noun(),
                file.display(),
                error.message,
                replace_command(kind)
            ),
        )
    })?;
    into_secret(plaintext)
        .filter(|key| valid_key_text(key.expose()))
        .ok_or_else(|| {
            Error::new(
                Exit::Config,
                format!(
                    "the stored {} ({}) is malformed; replace it with `{}`",
                    kind.noun(),
                    file.display(),
                    replace_command(kind)
                ),
            )
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreOutcome {
    /// False when the new file was renamed into place but the directory fsync failed: the key
    /// is stored and in use, but its survival across a power loss is unconfirmed.
    pub durable: bool,
}

fn lock_credentials(state_dir: &Path) -> Result<FileLock> {
    FileLock::acquire(
        &state_dir.join(LOCKS_DIR_NAME).join(LOCK_FILE_NAME),
        true,
        None,
    )
}

/// Under `state_dir/locks/credentials.lock`: `Exit::Refused` when a key of this kind is stored
/// and `replace` is false; encrypts; decrypts the ciphertext again and compares; calls `verify`
/// with the plaintext; only then replaces the credential file. Every error before the rename
/// leaves any existing credential file untouched.
pub fn store_key(
    tool: &CredsTool,
    state_dir: &Path,
    kind: KeyKind,
    key: &SecretString,
    replace: bool,
    verify: &dyn Fn(&SecretString) -> Result<()>,
) -> Result<StoreOutcome> {
    for dir in [
        state_dir.to_owned(),
        state_dir.join(CREDENTIALS_DIR_NAME),
        state_dir.join(LOCKS_DIR_NAME),
    ] {
        ensure_private_dir(&dir)?;
    }
    let _lock = lock_credentials(state_dir)?;
    if key_stored(state_dir, kind)? && !replace {
        return fail(
            Exit::Refused,
            format!(
                "{} is already stored; pass --replace to change it",
                kind.with_article()
            ),
        );
    }
    let ciphertext = encrypt_key(tool, kind, key)?;
    let round_trip = decrypt_bytes(tool, kind, &ciphertext)?;
    if round_trip.as_slice() != key.expose().as_bytes() {
        return fail(
            Exit::Config,
            "encryption round-trip check failed; the key was not stored",
        );
    }
    drop(round_trip);
    verify(key)?;
    let replaced = atomic_replace(&credential_file(state_dir, kind), &ciphertext)?;
    Ok(StoreOutcome {
        durable: replaced.durable,
    })
}

/// Deletes the Management key and, when `include_inference` is true, the API key, all under
/// one acquisition of the credentials lock. Returns the kinds actually removed (empty when
/// none was stored; a missing credentials directory creates nothing). Never decrypts and never
/// needs the credential tool. `Exit::Config` when the directory cannot be inspected or a file
/// cannot be removed; the message then also names any key already removed.
pub fn remove_keys(state_dir: &Path, include_inference: bool) -> Result<Vec<KeyKind>> {
    let credentials_dir = state_dir.join(CREDENTIALS_DIR_NAME);
    match std::fs::symlink_metadata(&credentials_dir) {
        Ok(info) if info.is_dir() => {}
        Ok(_) => {
            return fail(
                Exit::Config,
                format!("{} is not a directory", credentials_dir.display()),
            );
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return fail(
                Exit::Config,
                format!(
                    "cannot inspect {}: {}",
                    credentials_dir.display(),
                    os_message(&error)
                ),
            );
        }
    }
    ensure_private_dir(&state_dir.join(LOCKS_DIR_NAME))?;
    let _lock = lock_credentials(state_dir)?;
    let mut kinds = vec![KeyKind::Management];
    if include_inference {
        kinds.push(KeyKind::Inference);
    }
    let mut removed = Vec::new();
    for kind in kinds {
        let file = credential_file(state_dir, kind);
        match std::fs::remove_file(&file) {
            Ok(()) => removed.push(kind),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                // The caller reports only this error, so it must say what is already gone.
                let already = removed.first().map_or_else(String::new, |gone: &KeyKind| {
                    format!("; the {} was removed", gone.noun())
                });
                return fail(
                    Exit::Config,
                    format!(
                        "cannot remove {}: {}{already}",
                        file.display(),
                        os_message(&error)
                    ),
                );
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests;
