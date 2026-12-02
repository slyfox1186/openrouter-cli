use std::collections::BTreeSet;
use std::fs::{self, Permissions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::signals::set_interrupt_for_test;

const PRIVATE_DIR: u32 = 0o700;
const PRIVATE_FILE: u32 = 0o600;
const SHARED_DIR: u32 = 0o755;
const SHARED_FILE: u32 = 0o644;
const READ_ONLY_DIR: u32 = 0o500;
const SAMPLE_HEX_BYTES: usize = 16;
const WRITER_THREADS: usize = 8;
const RECORDS_PER_THREAD: usize = 50;
const RECORD_PADDING: usize = 300;

fn temp_dir() -> TempDir {
    let dir = tempfile::tempdir().expect("temporary directory");
    set_mode(dir.path(), PRIVATE_DIR);
    dir
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).expect("set mode");
}

fn mode_of(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("inspect")
        .permissions()
        .mode()
        & 0o7777
}

fn entry_names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .expect("list directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn contents(file: &Path) -> Vec<u8> {
    fs::read(file).expect("read file")
}

fn paths(dir: &Path) -> AppendPaths {
    AppendPaths {
        file: dir.join("costs.jsonl"),
        lock_file: dir.join("costs.lock"),
        wait: true,
    }
}

/// Restores a directory's mode so the temporary directory can be removed even when a check
/// fails first.
struct RestoreMode<'a> {
    dir: &'a Path,
    mode: u32,
}

impl Drop for RestoreMode<'_> {
    fn drop(&mut self) {
        let _ = fs::set_permissions(self.dir, Permissions::from_mode(self.mode));
    }
}

/// Clears the per-thread interrupt even when an assertion fails first.
struct InterruptRaised;

impl InterruptRaised {
    fn new() -> Self {
        set_interrupt_for_test(true);
        Self
    }
}

impl Drop for InterruptRaised {
    fn drop(&mut self) {
        set_interrupt_for_test(false);
    }
}

#[test]
fn ensure_private_dir_creates_missing_directories_with_mode_0700() {
    let temp = temp_dir();
    let nested = temp.path().join("state").join("locks");
    ensure_private_dir(&nested).expect("create");
    assert!(nested.is_dir());
    assert_eq!(mode_of(&nested), PRIVATE_DIR);
    assert_eq!(mode_of(&temp.path().join("state")), PRIVATE_DIR);
    ensure_private_dir(&nested).expect("already there");
}

#[test]
fn ensure_private_dir_rejects_a_directory_readable_by_others() {
    let temp = temp_dir();
    let dir = temp.path().join("shared");
    fs::create_dir(&dir).expect("create");
    set_mode(&dir, SHARED_DIR);
    let error = ensure_private_dir(&dir).expect_err("shared directory");
    assert_eq!(error.code, Exit::Config);
    assert_eq!(
        error.message,
        format!(
            "{} grants group or other permissions; fix with: chmod 700 {}",
            dir.display(),
            dir.display()
        )
    );
    assert_eq!(mode_of(&dir), SHARED_DIR);
}

#[test]
fn ensure_private_dir_rejects_a_symlink_and_a_regular_file() {
    let temp = temp_dir();
    let real = temp.path().join("real");
    ensure_private_dir(&real).expect("create");
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    let through_link = ensure_private_dir(&link).expect_err("symlink");
    assert_eq!(through_link.code, Exit::Config);
    assert_eq!(
        through_link.message,
        format!(
            "{} is a symlink; it must be a real directory",
            link.display()
        )
    );

    let file = temp.path().join("file");
    atomic_write(&file, b"x").expect("write");
    let on_file = ensure_private_dir(&file).expect_err("regular file");
    assert_eq!(on_file.code, Exit::Config);
    assert_eq!(
        on_file.message,
        format!("{} exists but is not a directory", file.display())
    );
}

#[test]
fn check_private_file_accepts_missing_and_private_files_only() {
    let temp = temp_dir();
    check_private_file(&temp.path().join("missing")).expect("missing is fine");

    let file = temp.path().join("file");
    atomic_write(&file, b"data").expect("write");
    check_private_file(&file).expect("private file");

    set_mode(&file, SHARED_FILE);
    let shared = check_private_file(&file).expect_err("shared file");
    assert_eq!(shared.code, Exit::Config);
    assert!(shared.message.contains("chmod 600"), "{}", shared.message);

    let link = temp.path().join("link");
    set_mode(&file, PRIVATE_FILE);
    std::os::unix::fs::symlink(&file, &link).expect("symlink");
    let linked = check_private_file(&link).expect_err("symlink");
    assert_eq!(linked.code, Exit::Config);
    assert_eq!(
        linked.message,
        format!("{} is not a regular file", link.display())
    );
}

#[test]
fn a_non_blocking_lock_is_refused_while_another_file_lock_holds_it() {
    let temp = temp_dir();
    let lock_file = temp.path().join("test.lock");
    {
        let _holder = FileLock::acquire(&lock_file, false, None).expect("first holder");
        let contender = FileLock::acquire(&lock_file, false, None).expect_err("held");
        assert_eq!(contender.code, Exit::Refused);
        assert_eq!(
            contender.message,
            format!("{} is busy", lock_file.display())
        );
    }
    FileLock::acquire(&lock_file, false, None).expect("released");
    assert!(lock_file.exists());
    assert_eq!(mode_of(&lock_file), PRIVATE_FILE);
}

#[test]
fn a_moved_file_lock_keeps_the_lock_until_the_new_owner_is_dropped() {
    let temp = temp_dir();
    let lock_file = temp.path().join("test.lock");
    let other = temp.path().join("other.lock");
    let second_lock = temp.path().join("second.lock");
    {
        let original = FileLock::acquire(&lock_file, true, None).expect("original");
        let _moved = original;
        assert!(FileLock::acquire(&lock_file, false, None).is_err());

        let mut assigned = FileLock::acquire(&other, false, None).expect("other");
        assert!(FileLock::acquire(&other, false, None).is_err());
        let second = FileLock::acquire(&second_lock, false, None).expect("second");
        // Replacing the value drops the lock it held, as an assignment would.
        drop(std::mem::replace(&mut assigned, second));
        assert!(FileLock::acquire(&other, false, None).is_ok());
        assert!(FileLock::acquire(&second_lock, false, None).is_err());
        drop(assigned);
    }
    assert!(FileLock::acquire(&lock_file, false, None).is_ok());
}

#[test]
fn a_blocking_lock_waits_for_the_holder_to_release_it() {
    let temp = temp_dir();
    let lock_file = temp.path().join("test.lock");
    let holder = FileLock::acquire(&lock_file, false, None).expect("holder");
    let (started, waiting) = mpsc::channel();
    let contender = thread::spawn({
        let lock_file = lock_file.clone();
        move || {
            started.send(()).expect("signal");
            FileLock::acquire(&lock_file, true, None).map(|_| Instant::now())
        }
    });
    waiting.recv().expect("contender started");
    thread::sleep(Duration::from_millis(100));
    let released = Instant::now();
    drop(holder);
    let acquired = contender
        .join()
        .expect("contender thread")
        .expect("acquired after release");
    assert!(acquired >= released);
}

#[test]
fn a_stop_signal_ends_a_blocking_lock_wait() {
    let temp = temp_dir();
    let lock_file = temp.path().join("test.lock");
    let _holder = FileLock::acquire(&lock_file, false, None).expect("holder");
    let error = {
        let _interrupt = InterruptRaised::new();
        FileLock::acquire(&lock_file, true, None).expect_err("interrupted")
    };
    assert_eq!(error.code, Exit::Interrupted);
    assert_eq!(error.message, "interrupted while waiting for a file lock");
}

#[test]
fn a_stop_signal_ends_the_wait_even_for_a_free_lock() {
    let temp = temp_dir();
    let _interrupt = InterruptRaised::new();
    let error = FileLock::acquire(&temp.path().join("free.lock"), true, None).expect_err("stop");
    assert_eq!(error.code, Exit::Interrupted);
}

#[test]
fn a_deadline_keeps_waiting_through_a_stop_signal_until_it_expires() {
    let temp = temp_dir();
    let lock_file = temp.path().join("test.lock");
    let _holder = FileLock::acquire(&lock_file, false, None).expect("holder");
    let _interrupt = InterruptRaised::new();
    let wait = Duration::from_millis(80);
    let started = Instant::now();
    let error = FileLock::acquire(&lock_file, true, Some(started + wait)).expect_err("expired");
    assert_eq!(error.code, Exit::Interrupted);
    assert!(started.elapsed() >= wait);
}

#[test]
fn a_deadline_still_takes_a_free_lock_after_a_stop_signal() {
    let temp = temp_dir();
    let _interrupt = InterruptRaised::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    FileLock::acquire(&temp.path().join("free.lock"), true, Some(deadline)).expect("free lock");
}

#[test]
fn lock_cleanup_uses_a_caller_supplied_absolute_deadline() {
    let temp = temp_dir();
    let path = temp.path().join("lock");
    let _held = FileLock::acquire(&path, false, None).expect("holder");
    let error = FileLock::acquire(&path, true, Some(Instant::now())).expect_err("expired");
    assert_eq!(error.code, Exit::Interrupted);
}

#[test]
fn lock_state_file_creates_private_directories_and_refuses_a_busy_lock() {
    let temp = temp_dir();
    let state = temp.path().join("state");
    let _held = lock_state_file(&state, "models.lock", true).expect("lock");
    assert_eq!(mode_of(&state), PRIVATE_DIR);
    assert_eq!(mode_of(&state.join("locks")), PRIVATE_DIR);
    assert_eq!(mode_of(&state.join("locks/models.lock")), PRIVATE_FILE);
    let busy = lock_state_file(&state, "models.lock", false).expect_err("busy");
    assert_eq!(busy.code, Exit::Refused);
}

#[test]
fn atomic_write_replaces_content_and_leaves_no_temporary_files() {
    let temp = temp_dir();
    let target = temp.path().join("registry.json");
    atomic_write(&target, b"first").expect("first");
    assert_eq!(contents(&target), b"first");
    atomic_write(&target, b"second").expect("second");
    assert_eq!(contents(&target), b"second");
    assert_eq!(mode_of(&target), PRIVATE_FILE);
    assert_eq!(
        entry_names(temp.path()),
        BTreeSet::from(["registry.json".to_owned()])
    );
}

#[test]
fn random_hex_returns_two_lowercase_hex_characters_per_byte() {
    let first = random_hex(SAMPLE_HEX_BYTES);
    assert_eq!(first.len(), SAMPLE_HEX_BYTES * 2);
    assert!(
        first
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "{first}"
    );
    assert_ne!(first, random_hex(SAMPLE_HEX_BYTES));
    assert!(random_hex(0).is_empty());
}

#[test]
fn atomic_replace_reports_a_durable_replacement() {
    let temp = temp_dir();
    let target = temp.path().join("catalog.json");
    assert!(atomic_replace(&target, b"first").expect("create").durable);
    assert!(atomic_replace(&target, b"second").expect("replace").durable);
    assert_eq!(contents(&target), b"second");
    assert_eq!(mode_of(&target), PRIVATE_FILE);
    assert_eq!(
        entry_names(temp.path()),
        BTreeSet::from(["catalog.json".to_owned()])
    );
}

#[test]
fn atomic_replace_that_fails_before_the_rename_leaves_the_target_untouched() {
    let temp = temp_dir();
    let dir = temp.path().join("locked");
    ensure_private_dir(&dir).expect("create");
    let target = dir.join("registry.json");
    atomic_write(&target, b"old").expect("old");
    let _restore = RestoreMode {
        dir: &dir,
        mode: PRIVATE_DIR,
    };
    set_mode(&dir, READ_ONLY_DIR);

    let replaced = atomic_replace(&target, b"new").expect_err("read-only directory");
    assert_eq!(replaced.code, Exit::Config);
    assert!(
        replaced.message.starts_with("cannot open "),
        "{}",
        replaced.message
    );
    assert!(
        replaced.message.ends_with(": Permission denied"),
        "{}",
        replaced.message
    );
    assert_eq!(contents(&target), b"old");
    assert_eq!(
        entry_names(&dir),
        BTreeSet::from(["registry.json".to_owned()])
    );

    assert!(atomic_write(&target, b"new").is_err());
    assert_eq!(contents(&target), b"old");
}

#[test]
fn atomic_replace_removes_its_temporary_file_when_the_rename_fails() {
    let temp = temp_dir();
    let target = temp.path().join("occupied");
    fs::create_dir(&target).expect("directory");
    fs::write(target.join("inside"), b"keep").expect("write");

    let error = atomic_replace(&target, b"new").expect_err("rename over a directory");
    assert_eq!(error.code, Exit::Config);
    assert!(
        error
            .message
            .starts_with(&format!("cannot rename into place {}: ", target.display())),
        "{}",
        error.message
    );
    assert_eq!(
        entry_names(temp.path()),
        BTreeSet::from(["occupied".to_owned()])
    );
    assert_eq!(contents(&target.join("inside")), b"keep");
}

#[test]
fn atomic_replace_does_not_follow_a_symlinked_target() {
    let temp = temp_dir();
    let real = temp.path().join("real");
    atomic_write(&real, b"real").expect("real");
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    atomic_write(&link, b"new").expect("replace the link itself");
    assert_eq!(contents(&real), b"real");
    assert!(fs::symlink_metadata(&link).expect("inspect").is_file());
    assert_eq!(contents(&link), b"new");
}

#[test]
fn create_exclusive_creates_a_private_file_and_refuses_an_existing_one() {
    let temp = temp_dir();
    let file = temp.path().join("answer.md");
    drop(create_exclusive(&file).expect("create"));
    assert_eq!(mode_of(&file), PRIVATE_FILE);

    let again = create_exclusive(&file).expect_err("exists");
    assert_eq!(again.code, Exit::Config);
    assert_eq!(
        again.message,
        format!("cannot open {}: File exists", file.display())
    );
}

#[test]
fn create_exclusive_refuses_a_dangling_symlink() {
    let temp = temp_dir();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(temp.path().join("absent"), &link).expect("symlink");
    assert_eq!(
        create_exclusive(&link).expect_err("symlink").code,
        Exit::Config
    );
    assert!(!temp.path().join("absent").exists());
}

#[test]
fn sync_file_flushes_a_written_file_and_its_directory() {
    let temp = temp_dir();
    let path = temp.path().join("answer.md");
    let mut file = create_exclusive(&path).expect("create");
    file.write_all(b"answer").expect("write");
    sync_file(&file, &path).expect("sync");
    assert_eq!(contents(&path), b"answer");
}

#[test]
fn append_record_creates_the_file_and_repairs_a_partial_last_line() {
    let temp = temp_dir();
    let paths = paths(temp.path());

    append_record(&paths, b"first\n", None).expect("first");
    assert_eq!(contents(&paths.file), b"first\n");
    assert_eq!(mode_of(&paths.file), PRIVATE_FILE);

    atomic_write(&paths.file, b"first\n{\"partial").expect("partial");
    append_record(&paths, b"second\n", None).expect("second");
    assert_eq!(contents(&paths.file), b"first\n{\"partial\nsecond\n");

    let unterminated = append_record(&paths, b"third", None).expect_err("unterminated");
    assert_eq!(unterminated.code, Exit::Usage);
    assert_eq!(
        unterminated.message,
        "internal error: an appended record must end with a newline"
    );
    assert!(append_record(&paths, b"", None).is_err());
}

#[test]
fn append_record_adds_a_missing_newline_to_a_file_of_one_partial_line() {
    let temp = temp_dir();
    let paths = paths(temp.path());
    atomic_write(&paths.file, b"x").expect("partial");
    append_record(&paths, b"next\n", None).expect("append");
    assert_eq!(contents(&paths.file), b"x\nnext\n");
    atomic_write(&paths.file, b"").expect("empty");
    append_record(&paths, b"only\n", None).expect("append to empty");
    assert_eq!(contents(&paths.file), b"only\n");
}

#[test]
fn append_record_rejects_a_log_file_readable_by_others() {
    let temp = temp_dir();
    let paths = paths(temp.path());
    atomic_write(&paths.file, b"first\n").expect("first");
    set_mode(&paths.file, SHARED_FILE);
    let error = append_record(&paths, b"second\n", None).expect_err("shared log");
    assert_eq!(error.code, Exit::Config);
    assert_eq!(contents(&paths.file), b"first\n");
}

#[test]
fn append_record_refuses_a_symlinked_log_file() {
    let temp = temp_dir();
    let paths = paths(temp.path());
    let real = temp.path().join("real.jsonl");
    atomic_write(&real, b"first\n").expect("real");
    std::os::unix::fs::symlink(&real, &paths.file).expect("symlink");
    let error = append_record(&paths, b"second\n", None).expect_err("symlink");
    assert_eq!(error.code, Exit::Config);
    assert_eq!(contents(&real), b"first\n");
}

#[test]
fn append_record_without_waiting_is_refused_while_the_lock_is_held() {
    let temp = temp_dir();
    let paths = AppendPaths {
        wait: false,
        ..paths(temp.path())
    };
    let _held = FileLock::acquire(&paths.lock_file, false, None).expect("holder");
    let error = append_record(&paths, b"record\n", None).expect_err("busy");
    assert_eq!(error.code, Exit::Refused);
    assert!(!paths.file.exists());
}

#[test]
fn concurrent_append_record_calls_keep_every_line_intact() {
    let temp = temp_dir();
    let paths = paths(temp.path());
    let padding = "x".repeat(RECORD_PADDING);
    let expected: BTreeSet<String> = (0..WRITER_THREADS)
        .flat_map(|writer| {
            let padding = &padding;
            (0..RECORDS_PER_THREAD)
                .map(move |record| format!("writer {writer} record {record} {padding}"))
        })
        .collect();
    let failures: usize = thread::scope(|scope| {
        let workers: Vec<_> = (0..WRITER_THREADS)
            .map(|writer| {
                let paths = &paths;
                let padding = &padding;
                scope.spawn(move || {
                    (0..RECORDS_PER_THREAD)
                        .filter(|record| {
                            let line = format!("writer {writer} record {record} {padding}\n");
                            append_record(paths, line.as_bytes(), None).is_err()
                        })
                        .count()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().expect("writer thread"))
            .sum()
    });
    assert_eq!(failures, 0);
    let text = String::from_utf8(contents(&paths.file)).expect("UTF-8");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), expected.len());
    let seen: BTreeSet<String> = lines.iter().map(|&line| line.to_owned()).collect();
    assert_eq!(seen, expected);
}

#[test]
fn private_files_and_locks_reject_nonregular_objects() {
    let temp = temp_dir();
    let fifo = temp.path().join("pipe");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).expect("fifo");
    assert!(check_private_file(&fifo).is_err());
    assert!(FileLock::acquire(&fifo, false, None).is_err());
    assert!(check_private_file(temp.path()).is_err());
    assert!(FileLock::acquire(temp.path(), false, None).is_err());
}

#[test]
fn regular_reads_enforce_bounds_and_do_not_treat_inspection_errors_as_absence() {
    let temp = temp_dir();
    let file = temp.path().join("data");
    atomic_write(&file, b"abcd").expect("write");
    assert_eq!(read_regular_file(&file, 4, false).expect("exact"), b"abcd");
    let over = read_regular_file(&file, 3, false).expect_err("over the limit");
    assert_eq!(over.code, Exit::Refused);
    assert_eq!(
        over.message,
        format!("{} exceeds the 3-byte limit", file.display())
    );
    assert!(read_regular_file(&file.join("child"), 4, true).is_err());
    let directory = read_regular_file(temp.path(), 4, true).expect_err("directory");
    assert_eq!(
        directory.message,
        format!("{} is not a regular file", temp.path().display())
    );
    assert!(
        read_regular_file(&temp.path().join("absent"), 4, true)
            .expect("absent")
            .is_empty()
    );
    assert!(read_regular_file(&temp.path().join("absent"), 4, false).is_err());
}

#[test]
fn the_read_limit_holds_for_a_file_larger_than_its_reported_size() {
    // Files under /proc report size zero, like a file that grows after it was inspected, so
    // only the limit inside the read loop can stop them.
    let status = Path::new("/proc/self/status");
    let whole = read_regular_file(status, usize::MAX, false).expect("whole file");
    assert!(whole.len() > 16);
    let error = read_regular_file(status, 16, false).expect_err("over the limit");
    assert_eq!(error.code, Exit::Refused);
    assert_eq!(error.message, "/proc/self/status exceeds the 16-byte limit");
}

#[test]
fn a_stop_signal_ends_a_file_read() {
    let temp = temp_dir();
    let file = temp.path().join("data");
    atomic_write(&file, b"abcd").expect("write");
    let _interrupt = InterruptRaised::new();
    let error = read_regular_file(&file, 4, false).expect_err("interrupted");
    assert_eq!(error.code, Exit::Interrupted);
    assert_eq!(error.message, "interrupted while reading a file");
}

#[test]
fn private_reads_refuse_shared_modes_and_symlinks() {
    let temp = temp_dir();
    let file = temp.path().join("settings");
    atomic_write(&file, b"value").expect("write");
    assert_eq!(
        read_private_regular_file(&file, 16, false).expect("private"),
        b"value"
    );
    assert_eq!(read_private_file(&file).expect("private"), b"value");

    set_mode(&file, 0o640);
    assert_eq!(
        read_regular_file(&file, 16, false).expect("any mode"),
        b"value"
    );
    let shared = read_private_regular_file(&file, 16, false).expect_err("group bits");
    assert_eq!(shared.code, Exit::Config);
    assert_eq!(
        shared.message,
        format!(
            "{} grants group or other permissions; fix with: chmod 600 {}",
            file.display(),
            file.display()
        )
    );
    assert!(read_private_file(&file).is_err());

    set_mode(&file, PRIVATE_FILE);
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&file, &link).expect("symlink");
    for result in [read_regular_file(&link, 16, true), read_private_file(&link)] {
        assert_eq!(result.expect_err("symlink").code, Exit::Config);
    }
    assert!(read_private_file(&temp.path().join("absent")).is_err());
}

#[test]
fn file_present_sees_broken_symlinks_and_reports_inspection_errors() {
    let temp = temp_dir();
    assert!(!file_present(&temp.path().join("absent")).expect("absent"));
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(temp.path().join("absent"), &link).expect("symlink");
    assert!(file_present(&link).expect("broken symlink"));
    let file = temp.path().join("file");
    atomic_write(&file, b"x").expect("write");
    assert!(file_present(&file).expect("file"));
    let error = file_present(&file.join("child")).expect_err("not a directory");
    let child = file.join("child");
    assert_eq!(
        error.message,
        format!("cannot inspect {}: Not a directory", child.display())
    );
}

#[test]
fn unsafe_lock_links_and_shared_permissions_are_rejected() {
    let temp = temp_dir();
    let lock = temp.path().join("lock");
    atomic_write(&lock, b"").expect("write");
    fs::hard_link(&lock, temp.path().join("alias")).expect("hard link");
    let linked = FileLock::acquire(&lock, false, None).expect_err("two links");
    assert_eq!(linked.message, "lock must be a regular file with one link");
    fs::remove_file(temp.path().join("alias")).expect("remove");
    set_mode(&lock, SHARED_FILE);
    assert!(FileLock::acquire(&lock, false, None).is_err());
    set_mode(&lock, 0o660);
    assert!(FileLock::acquire(&lock, false, None).is_err());
}

#[test]
fn a_symlinked_lock_file_is_refused() {
    let temp = temp_dir();
    let real = temp.path().join("real.lock");
    atomic_write(&real, b"").expect("write");
    let link = temp.path().join("link.lock");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    assert_eq!(
        FileLock::acquire(&link, false, None)
            .expect_err("symlink")
            .code,
        Exit::Config
    );
}
