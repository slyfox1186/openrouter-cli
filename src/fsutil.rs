//! Owner-only files and directories, advisory locks, atomic replacement and bounded reads.
//! Every file the CLI keeps goes through this module.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nix::libc::{O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};
use nix::poll::{PollFd, PollFlags, PollTimeout};
use zeroize::Zeroize;

use crate::error::{Error, Exit, Result, fail, os_message};
use crate::signals::interrupt_requested;

const PRIVATE_DIR_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;
const GROUP_OTHER_BITS: u32 = 0o077;
const TEMP_SUFFIX_BYTES: usize = 8;
const READ_CHUNK_SIZE: usize = 65_536;
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(20);
const INPUT_POLL_MILLISECONDS: u8 = 100;
const INPUT_CHUNK_SIZE: usize = 4_096;

/// When a lock wait gives up. `None` waits until the lock is free or a stop signal arrives.
pub type LockDeadline = Option<Instant>;

fn sys_fail(action: &str, path: &Path, error: &std::io::Error) -> Error {
    Error::new(
        Exit::Config,
        format!("cannot {action} {}: {}", path.display(), os_message(error)),
    )
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn check_private(path: &Path, info: &Metadata, fix: &str) -> Result<()> {
    if info.uid() != nix::unistd::geteuid().as_raw() {
        return fail(
            Exit::Config,
            format!(
                "{} is owned by another user; it must belong to the user running openrouter-cli",
                path.display()
            ),
        );
    }
    if info.mode() & GROUP_OTHER_BITS != 0 {
        return fail(
            Exit::Config,
            format!(
                "{} grants group or other permissions; fix with: {fix} {}",
                path.display(),
                path.display()
            ),
        );
    }
    Ok(())
}

fn make_directory(dir: &Path) -> Result<()> {
    match DirBuilder::new().mode(PRIVATE_DIR_MODE).create(dir) {
        // The umask may have cleared owner bits, so the mode is set explicitly.
        Ok(()) => fs::set_permissions(dir, Permissions::from_mode(PRIVATE_DIR_MODE))
            .map_err(|error| sys_fail("chmod", dir, &error)),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(sys_fail("create directory", dir, &error)),
    }
}

/// Creates the directory (and parents) with mode 0700 when missing. `Exit::Config` when it is
/// a symlink, not a directory, not owned by the user, or grants group or other permissions.
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    let mut prefix = PathBuf::new();
    for part in dir.components() {
        prefix.push(part);
        make_directory(&prefix)?;
    }
    let info = fs::symlink_metadata(dir).map_err(|error| sys_fail("inspect", dir, &error))?;
    if info.file_type().is_symlink() {
        return fail(
            Exit::Config,
            format!(
                "{} is a symlink; it must be a real directory",
                dir.display()
            ),
        );
    }
    if !info.is_dir() {
        return fail(
            Exit::Config,
            format!("{} exists but is not a directory", dir.display()),
        );
    }
    check_private(dir, &info, "chmod 700")
}

/// `Exit::Config` when an existing file is not regular, not owned by the user, or grants group
/// or other permissions. A missing file is fine.
pub fn check_private_file(file: &Path) -> Result<()> {
    let info = match fs::symlink_metadata(file) {
        Ok(info) => info,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(sys_fail("inspect", file, &error)),
    };
    if !info.is_file() {
        return fail(
            Exit::Config,
            format!("{} is not a regular file", file.display()),
        );
    }
    check_private(file, &info, "chmod 600")
}

/// True when anything (even a broken symlink) is at the path; `Exit::Config` when it cannot be
/// inspected.
pub fn file_present(file: &Path) -> Result<bool> {
    match fs::symlink_metadata(file) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(sys_fail("inspect", file, &error)),
    }
}

/// `check_private_file`, then the whole file.
pub fn read_private_file(file: &Path) -> Result<Vec<u8>> {
    check_private_file(file)?;
    read_private_regular_file(file, usize::MAX, false)
}

/// flock(2) on a dedicated lock file that is never renamed or replaced. Dropping the value
/// closes the descriptor, which releases the lock; the file stays for the next holder.
#[derive(Debug)]
pub struct FileLock {
    file: File,
}

impl Drop for FileLock {
    /// Unlocks before the descriptor closes. Closing alone releases the lock only once every
    /// copy of the descriptor is closed, and a child process that has been forked but has not
    /// yet replaced itself still holds one.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

impl FileLock {
    /// `blocking == false` gives `Exit::Refused` when another process holds the lock. A wait
    /// without a deadline ends with `Exit::Interrupted` on a stop signal. A deadline lets
    /// accounting that follows an interrupt keep waiting until that time; callers reuse one
    /// deadline across all outstanding records.
    pub fn acquire(lock_file: &Path, blocking: bool, deadline: LockDeadline) -> Result<Self> {
        check_private_file(lock_file)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(PRIVATE_FILE_MODE)
            .custom_flags(O_NOFOLLOW | O_NONBLOCK)
            .open(lock_file)
            .map_err(|error| sys_fail("open", lock_file, &error))?;
        let info = file
            .metadata()
            .map_err(|error| sys_fail("inspect", lock_file, &error))?;
        if !info.is_file() || info.nlink() != 1 {
            return fail(Exit::Config, "lock must be a regular file with one link");
        }
        check_private(lock_file, &info, "chmod 600")?;
        loop {
            let expired = match deadline {
                None => interrupt_requested(),
                Some(deadline) => Instant::now() >= deadline,
            };
            if expired {
                return fail(
                    Exit::Interrupted,
                    "interrupted while waiting for a file lock",
                );
            }
            match file.try_lock() {
                Ok(()) => return Ok(Self { file }),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) if error.kind() == ErrorKind::Interrupted => {
                    continue;
                }
                Err(TryLockError::Error(error)) => {
                    return Err(sys_fail("lock", lock_file, &error));
                }
            }
            if !blocking {
                return fail(Exit::Refused, format!("{} is busy", lock_file.display()));
            }
            let wait = match deadline {
                None => LOCK_POLL_INTERVAL,
                Some(deadline) => {
                    LOCK_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now()))
                }
            };
            std::thread::sleep(wait);
        }
    }
}

/// Lock on `state_dir/locks/<lock_name>`, creating both directories privately. Every
/// read-modify-write of a state registry (models.json, providers.json, groups.json) holds one.
pub fn lock_state_file(state_dir: &Path, lock_name: &str, blocking: bool) -> Result<FileLock> {
    ensure_private_dir(state_dir)?;
    let locks = state_dir.join("locks");
    ensure_private_dir(&locks)?;
    FileLock::acquire(&locks.join(lock_name), blocking, None)
}

/// Lowercase hex of `bytes` random bytes from the operating system. The one helper for
/// temp-file suffixes, session ids and call ids.
///
/// # Panics
/// When the operating system cannot supply random bytes, which leaves nothing safe to do.
#[must_use]
pub fn random_hex(bytes: usize) -> String {
    use ring::rand::SecureRandom;
    use std::fmt::Write;

    let mut raw = vec![0_u8; bytes];
    ring::rand::SystemRandom::new()
        .fill(&mut raw)
        .expect("the operating system must supply random bytes");
    raw.iter()
        .fold(String::with_capacity(bytes * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn sync_directory(dir: &Path) -> Result<()> {
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(O_DIRECTORY)
        .open(dir)
        .map_err(|error| sys_fail("open", dir, &error))?;
    handle
        .sync_all()
        .map_err(|error| sys_fail("fsync", dir, &error))?;
    close_checked(handle, dir)
}

/// A failed close can report a lost write (NFS, quota), so files that were written are closed
/// here instead of by `Drop`, which cannot report it.
pub(crate) fn close_checked(file: File, path: &Path) -> Result<()> {
    nix::unistd::close(file).map_err(|errno| sys_fail("close", path, &errno.into()))
}

fn write_and_sync(mut file: File, data: &[u8], path: &Path) -> Result<()> {
    file.write_all(data)
        .map_err(|error| sys_fail("write", path, &error))?;
    file.sync_all()
        .map_err(|error| sys_fail("fsync", path, &error))?;
    close_checked(file, path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replaced {
    /// False when the rename succeeded but the directory fsync failed: the new content is in
    /// place, but its survival across a power loss is unconfirmed.
    pub durable: bool,
}

/// Writes a uniquely named exclusive temp file (0600) beside `target`, fsyncs it, renames it
/// over `target` and fsyncs the directory. The rename is the commit point: an error means
/// `target` was not replaced (the temp file is removed); a value means it was.
pub fn atomic_replace(target: &Path, data: &[u8]) -> Result<Replaced> {
    let mut temp = target.as_os_str().to_owned();
    temp.push(format!(
        ".tmp.{}.{}",
        std::process::id(),
        random_hex(TEMP_SUFFIX_BYTES)
    ));
    let temp = PathBuf::from(temp);
    let file = create_exclusive(&temp)?;
    let published = write_and_sync(file, data, &temp).and_then(|()| {
        fs::rename(&temp, target).map_err(|error| sys_fail("rename into place", target, &error))
    });
    if let Err(error) = published {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    // Past the rename the new content is visible, so reporting an error would make callers
    // believe the old content survived.
    Ok(Replaced {
        durable: sync_directory(parent_dir(target)).is_ok(),
    })
}

/// `atomic_replace` for callers that need durability: `durable == false` becomes an error.
pub fn atomic_write(target: &Path, data: &[u8]) -> Result<()> {
    if atomic_replace(target, data)?.durable {
        return Ok(());
    }
    fail(
        Exit::Config,
        format!(
            "replaced {} but could not sync its directory, so the change may not survive a power \
             loss",
            target.display()
        ),
    )
}

/// Creates a new file, never following a symlink, with mode 0600.
pub fn create_exclusive(file: &Path) -> Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE_FILE_MODE)
        .custom_flags(O_NOFOLLOW)
        .open(file)
        .map_err(|error| sys_fail("open", file, &error))
}

#[derive(Debug, Clone)]
pub struct AppendPaths {
    pub file: PathBuf,
    pub lock_file: PathBuf,
    /// False makes one attempt at the lock; a busy lock is then `Exit::Refused`.
    pub wait: bool,
}

/// A record appended after a crash mid-write would otherwise join the partial line.
fn repair_trailing_newline(file: &mut File, path: &Path, size: u64) -> Result<()> {
    if size == 0 {
        return Ok(());
    }
    let mut last = [0_u8; 1];
    match file.read_at(&mut last, size - 1) {
        Ok(1) => {}
        Ok(_) => {
            return fail(
                Exit::Config,
                format!("cannot read the last byte of {}", path.display()),
            );
        }
        Err(error) => return Err(sys_fail("read", path, &error)),
    }
    if last[0] == b'\n' {
        return Ok(());
    }
    file.write_all(b"\n")
        .map_err(|error| sys_fail("write", path, &error))
}

/// Appends `data` (which must end in a newline) under `lock_file`. If the file does not end
/// with a newline, one is written first. Every write is checked and the file is fsynced before
/// the lock is released. Creates the file 0600 when missing.
pub fn append_record(paths: &AppendPaths, data: &[u8], deadline: LockDeadline) -> Result<()> {
    if data.last() != Some(&b'\n') {
        return fail(
            Exit::Usage,
            "internal error: an appended record must end with a newline",
        );
    }
    let _lock = FileLock::acquire(&paths.lock_file, paths.wait, deadline)?;
    check_private_file(&paths.file)?;
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(PRIVATE_FILE_MODE)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(&paths.file)
        .map_err(|error| sys_fail("open", &paths.file, &error))?;
    let info = file
        .metadata()
        .map_err(|error| sys_fail("inspect", &paths.file, &error))?;
    if !info.is_file() {
        return fail(Exit::Config, "accounting file must be a regular file");
    }
    check_private(&paths.file, &info, "chmod 600")?;
    repair_trailing_newline(&mut file, &paths.file, info.len())?;
    write_and_sync(file, data, &paths.file)?;
    sync_directory(parent_dir(&paths.file))
}

/// Synchronizes a completed file's contents and the publication of its directory entry.
pub fn sync_file(file: &File, path: &Path) -> Result<()> {
    file.sync_all()
        .map_err(|error| sys_fail("fsync", path, &error))?;
    sync_directory(parent_dir(path))
}

fn over_limit(file: &Path, max_bytes: usize) -> Error {
    Error::new(
        Exit::Refused,
        format!("{} exceeds the {max_bytes}-byte limit", file.display()),
    )
}

fn read_file(
    file: &Path,
    max_bytes: usize,
    absent_empty: bool,
    require_private: bool,
) -> Result<Vec<u8>> {
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(file);
    let mut handle = match opened {
        Ok(handle) => handle,
        Err(error) if absent_empty && error.kind() == ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(sys_fail("open", file, &error)),
    };
    let info = handle
        .metadata()
        .map_err(|error| sys_fail("inspect", file, &error))?;
    if !info.is_file() {
        return fail(
            Exit::Config,
            format!("{} is not a regular file", file.display()),
        );
    }
    if require_private {
        check_private(file, &info, "chmod 600")?;
    }
    let size = usize::try_from(info.len()).unwrap_or(usize::MAX);
    if size > max_bytes {
        return Err(over_limit(file, max_bytes));
    }
    // The size was checked against the limit above; the loop still enforces the limit, because
    // the file can grow while it is read.
    // A sparse file can report a size that cannot be allocated; reserving it must not panic,
    // so the buffer then grows as data actually arrives.
    let mut content = Vec::new();
    let _ = content.try_reserve_exact(size);
    let mut buffer = vec![0_u8; READ_CHUNK_SIZE];
    loop {
        if interrupt_requested() {
            return fail(Exit::Interrupted, "interrupted while reading a file");
        }
        match handle.read(&mut buffer) {
            Ok(0) => return Ok(content),
            Ok(count) => {
                if count > max_bytes - content.len() {
                    return Err(over_limit(file, max_bytes));
                }
                content.extend_from_slice(&buffer[..count]);
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(sys_fail("read", file, &error)),
        }
    }
}

/// Reads only regular files, with the bound enforced while reading.
pub fn read_regular_file(file: &Path, max_bytes: usize, absent_empty: bool) -> Result<Vec<u8>> {
    read_file(file, max_bytes, absent_empty, false)
}

/// `read_regular_file` that also checks ownership and mode on the descriptor it reads, so a
/// file swapped after a path check cannot be read in its place.
pub fn read_private_regular_file(
    file: &Path,
    max_bytes: usize,
    absent_empty: bool,
) -> Result<Vec<u8>> {
    read_file(file, max_bytes, absent_empty, true)
}

/// Reads standard input to its end, or to the first newline when `stop_at_newline` (reading
/// byte by byte, so nothing after the newline is consumed). It polls so a stop signal ends the
/// wait, never changes the descriptor's flags, and wipes what it read when it fails, because
/// the input may be a key. The buffer is reserved up front so a key is never left behind in a
/// reallocated copy.
pub fn read_input(max_bytes: usize, stop_at_newline: bool) -> Result<Vec<u8>> {
    let stdin = std::io::stdin();
    let mut text = Vec::with_capacity(max_bytes.min(INPUT_CHUNK_SIZE));
    let mut buffer = [0_u8; INPUT_CHUNK_SIZE];
    let outcome = read_input_into(&stdin, &mut text, &mut buffer, max_bytes, stop_at_newline);
    buffer.zeroize();
    match outcome {
        Ok(()) => Ok(text),
        Err(error) => {
            text.zeroize();
            Err(error)
        }
    }
}

fn read_input_into(
    stdin: &std::io::Stdin,
    text: &mut Vec<u8>,
    buffer: &mut [u8; INPUT_CHUNK_SIZE],
    max_bytes: usize,
    stop_at_newline: bool,
) -> Result<()> {
    let unreadable = || Error::new(Exit::Config, "cannot read standard input");
    loop {
        if interrupt_requested() {
            return fail(
                Exit::Interrupted,
                "interrupted while reading standard input",
            );
        }
        let mut input = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
        match nix::poll::poll(&mut input, PollTimeout::from(INPUT_POLL_MILLISECONDS)) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
            Ok(_) => {}
            Err(_) => return Err(unreadable()),
        }
        let wanted = if stop_at_newline { 1 } else { buffer.len() };
        let count = match nix::unistd::read(stdin.as_fd(), &mut buffer[..wanted]) {
            Ok(count) => count,
            Err(nix::errno::Errno::EINTR | nix::errno::Errno::EAGAIN) => continue,
            Err(_) => return Err(unreadable()),
        };
        if count == 0 || (stop_at_newline && buffer[0] == b'\n') {
            return Ok(());
        }
        if count > max_bytes - text.len() {
            return fail(
                Exit::Usage,
                format!("standard input exceeds the {max_bytes}-byte limit"),
            );
        }
        text.extend_from_slice(&buffer[..count]);
        buffer.zeroize();
    }
}

#[cfg(test)]
mod tests;
