use std::cell::Cell;
use std::fs::{self, OpenOptions, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::fsutil::atomic_write;
use crate::secret::looks_like_openrouter_key;
use crate::signals::set_interrupt_for_test;

const FAKE_CREDS_TOOL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_systemd_creds.sh");
const SHORT_TIMEOUT: Duration = Duration::from_secs(2);
/// Generous next to `SHORT_TIMEOUT`: the check is that a hung tool is abandoned, not how
/// quickly.
const HANG_LIMIT: Duration = Duration::from_secs(10);
const PRIVATE_DIR: u32 = 0o700;
const PRIVATE_FILE: u32 = 0o600;
const NO_ACCESS: u32 = 0o000;
const BOTH_KINDS: [KeyKind; 2] = [KeyKind::Management, KeyKind::Inference];
const FIRST_KEY: &str = "sk-or-v1-first-0123456789abcdef0123456789abcdef0123456789";
const SECOND_KEY: &str = "sk-or-v1-second-fedcba9876543210fedcba9876543210fedcba98";
const MAX_CIPHERTEXT_BYTES: u64 = 64 * 1024;

struct Temp {
    dir: TempDir,
}

impl Temp {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        set_mode(dir.path(), PRIVATE_DIR);
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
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

fn fake_tool() -> CredsTool {
    CredsTool {
        program: PathBuf::from(FAKE_CREDS_TOOL),
        timeout: SHORT_TIMEOUT,
    }
}

/// A wrapper that turns on one FAKE_CREDS_* switch for the fake tool only, so tests never
/// change this process's environment. A shell writes it: a write descriptor held by this
/// process could leak into a child another test thread is forking at that moment, and running
/// the wrapper would then fail with "Text file busy".
fn fake_tool_with(temp: &Temp, setting: &str) -> CredsTool {
    let wrapper = temp.path().join(format!("fake-{setting}.sh"));
    let script =
        format!("#!/bin/sh\n{setting}=1\nexport {setting}\nexec '{FAKE_CREDS_TOOL}' \"$@\"\n");
    let status = Command::new("/bin/sh")
        .args([
            "-c",
            "printf '%s' \"$1\" > \"$2\" && chmod 700 \"$2\"",
            "sh",
            &script,
        ])
        .arg(&wrapper)
        .status()
        .expect("run /bin/sh");
    assert!(status.success());
    CredsTool {
        program: wrapper,
        timeout: SHORT_TIMEOUT,
    }
}

fn secret(text: &str) -> SecretString {
    SecretString::new(text.to_owned())
}

fn accept_key(_key: &SecretString) -> Result<()> {
    Ok(())
}

/// Whether `key_stored` succeeded and gave `expected`.
fn stored_state_is(state: &Path, kind: KeyKind, expected: bool) -> bool {
    key_stored(state, kind) == Ok(expected)
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

fn store(tool: &CredsTool, state: &Path, kind: KeyKind, key: &str, replace: bool) {
    store_key(tool, state, kind, &secret(key), replace, &accept_key).expect("store key");
}

#[test]
fn encrypt_and_decrypt_round_trip_through_the_credential_tool() {
    let ciphertext =
        encrypt_key(&fake_tool(), KeyKind::Inference, &secret(FIRST_KEY)).expect("encrypt");
    assert!(ciphertext.starts_with(b"FAKECRED:openrouter-cli-api-key:"));
    assert!(!contains(&ciphertext, FIRST_KEY));

    let plain = decrypt_key(&fake_tool(), KeyKind::Inference, &ciphertext).expect("decrypt");
    assert_eq!(plain.expose(), FIRST_KEY);
}

#[test]
fn a_credential_for_one_kind_does_not_decrypt_as_the_other() {
    let ciphertext =
        encrypt_key(&fake_tool(), KeyKind::Inference, &secret(FIRST_KEY)).expect("encrypt");
    let error = decrypt_key(&fake_tool(), KeyKind::Management, &ciphertext).expect_err("refused");
    assert_eq!(error.code, Exit::Config);
    assert_eq!(error.message, "systemd-creds decrypt failed (exit 1)");
}

#[test]
fn a_failing_credential_tool_reports_its_exit_status() {
    let temp = Temp::new();
    let tool = fake_tool_with(&temp, "FAKE_CREDS_FAIL");
    let error = encrypt_key(&tool, KeyKind::Inference, &secret(FIRST_KEY)).expect_err("fails");
    assert_eq!(error.code, Exit::Config);
    assert_eq!(error.message, "systemd-creds encrypt failed (exit 3)");
}

#[test]
fn oversized_credential_tool_output_is_refused() {
    let temp = Temp::new();
    let tool = fake_tool_with(&temp, "FAKE_CREDS_HUGE");
    let error = encrypt_key(&tool, KeyKind::Inference, &secret(FIRST_KEY)).expect_err("refused");
    assert_eq!(error.code, Exit::Config);
    assert!(
        error.message.contains("more than 64 KiB"),
        "{}",
        error.message
    );
}

#[test]
fn a_hung_credential_tool_is_killed_at_the_timeout() {
    let temp = Temp::new();
    let tool = fake_tool_with(&temp, "FAKE_CREDS_HANG");
    let started = Instant::now();
    let error = encrypt_key(&tool, KeyKind::Inference, &secret(FIRST_KEY)).expect_err("timeout");
    let elapsed = started.elapsed();
    assert_eq!(error.code, Exit::Config);
    assert_eq!(
        error.message,
        "systemd-creds encrypt did not finish within 2 s"
    );
    assert!(elapsed >= SHORT_TIMEOUT, "{elapsed:?}");
    assert!(elapsed < HANG_LIMIT, "{elapsed:?}");
}

#[test]
fn a_missing_credential_tool_is_a_configuration_error() {
    let temp = Temp::new();
    let missing = CredsTool {
        program: temp.path().join("no-such-tool"),
        timeout: SHORT_TIMEOUT,
    };
    let error = encrypt_key(&missing, KeyKind::Inference, &secret(FIRST_KEY)).expect_err("fails");
    assert_eq!(error.code, Exit::Config);
}

#[test]
fn store_key_writes_a_private_credential_file_that_load_key_decrypts() {
    let temp = Temp::new();
    let verified = Cell::new(false);
    let verify = |candidate: &SecretString| -> Result<()> {
        verified.set(candidate.expose() == FIRST_KEY);
        Ok(())
    };
    let key = secret(FIRST_KEY);
    let stored = store_key(
        &fake_tool(),
        &temp.state(),
        KeyKind::Inference,
        &key,
        false,
        &verify,
    )
    .expect("store");
    assert!(stored.durable);
    assert!(verified.get());

    let file = credential_file(&temp.state(), KeyKind::Inference);
    assert_eq!(file, temp.state().join("credentials").join("api-key.cred"));
    assert!(stored_state_is(&temp.state(), KeyKind::Inference, true));
    assert!(stored_state_is(&temp.state(), KeyKind::Management, false));
    assert_eq!(mode_of(&file), PRIVATE_FILE);
    assert_eq!(mode_of(&temp.state()), PRIVATE_DIR);
    assert_eq!(mode_of(&temp.state().join("credentials")), PRIVATE_DIR);
    assert_eq!(mode_of(&temp.state().join("locks")), PRIVATE_DIR);
    assert!(!contains(&fs::read(&file).expect("read"), FIRST_KEY));

    let loaded = load_key(&fake_tool(), &temp.state(), KeyKind::Inference).expect("load");
    assert_eq!(loaded.expose(), FIRST_KEY);
}

#[test]
fn store_key_refuses_to_replace_a_stored_key_unless_asked() {
    let temp = Temp::new();
    store(
        &fake_tool(),
        &temp.state(),
        KeyKind::Management,
        FIRST_KEY,
        false,
    );
    let file = credential_file(&temp.state(), KeyKind::Management);
    assert_eq!(
        file.file_name().and_then(|name| name.to_str()),
        Some("management-key.cred")
    );
    let before = fs::read(&file).expect("read");

    let refused = store_key(
        &fake_tool(),
        &temp.state(),
        KeyKind::Management,
        &secret(SECOND_KEY),
        false,
        &accept_key,
    )
    .expect_err("refused");
    assert_eq!(refused.code, Exit::Refused);
    assert_eq!(
        refused.message,
        "a Management key is already stored; pass --replace to change it"
    );
    assert_eq!(fs::read(&file).expect("read"), before);

    store(
        &fake_tool(),
        &temp.state(),
        KeyKind::Management,
        SECOND_KEY,
        true,
    );
    let loaded = load_key(&fake_tool(), &temp.state(), KeyKind::Management).expect("load");
    assert_eq!(loaded.expose(), SECOND_KEY);
}

#[test]
fn a_verification_failure_leaves_the_stored_key_untouched() {
    let temp = Temp::new();
    store(
        &fake_tool(),
        &temp.state(),
        KeyKind::Inference,
        FIRST_KEY,
        false,
    );
    let file = credential_file(&temp.state(), KeyKind::Inference);
    let before = fs::read(&file).expect("read");

    let reject = |_key: &SecretString| -> Result<()> { fail(Exit::Api, "the key was rejected") };
    let key = secret(SECOND_KEY);
    let error = store_key(
        &fake_tool(),
        &temp.state(),
        KeyKind::Inference,
        &key,
        true,
        &reject,
    )
    .expect_err("rejected");
    assert_eq!(error.code, Exit::Api);
    assert_eq!(error.message, "the key was rejected");
    assert_eq!(fs::read(&file).expect("read"), before);
}

#[test]
fn a_failed_round_trip_leaves_the_stored_key_untouched_and_skips_verification() {
    let temp = Temp::new();
    store(
        &fake_tool(),
        &temp.state(),
        KeyKind::Inference,
        FIRST_KEY,
        false,
    );
    let file = credential_file(&temp.state(), KeyKind::Inference);
    let before = fs::read(&file).expect("read");

    let verify_called = Cell::new(false);
    let verify = |_key: &SecretString| -> Result<()> {
        verify_called.set(true);
        Ok(())
    };
    let corrupt = fake_tool_with(&temp, "FAKE_CREDS_CORRUPT");
    let error = store_key(
        &corrupt,
        &temp.state(),
        KeyKind::Inference,
        &secret(SECOND_KEY),
        true,
        &verify,
    )
    .expect_err("round trip fails");
    assert_eq!(error.code, Exit::Config);
    assert!(error.message.contains("round-trip"), "{}", error.message);
    assert!(!verify_called.get());
    assert_eq!(fs::read(&file).expect("read"), before);
}

#[test]
fn load_key_without_a_stored_key_names_the_command_that_stores_one() {
    let temp = Temp::new();
    let inference =
        load_key(&fake_tool(), &temp.state(), KeyKind::Inference).expect_err("nothing stored");
    assert_eq!(inference.code, Exit::Config);
    assert!(
        inference.message.contains("openrouter-cli login"),
        "{}",
        inference.message
    );

    let management =
        load_key(&fake_tool(), &temp.state(), KeyKind::Management).expect_err("nothing stored");
    assert_eq!(management.code, Exit::Config);
    assert!(
        management
            .message
            .contains("openrouter-cli auth set --management"),
        "{}",
        management.message
    );
}

#[test]
fn load_key_reports_a_credential_file_that_does_not_decrypt() {
    let temp = Temp::new();
    let dir = temp.state().join("credentials");
    ensure_private_dir(&dir).expect("credentials directory");
    atomic_write(&dir.join("api-key.cred"), b"not a credential").expect("write");
    let error =
        load_key(&fake_tool(), &temp.state(), KeyKind::Inference).expect_err("undecryptable");
    assert_eq!(error.code, Exit::Config);
    assert!(
        error
            .message
            .starts_with("could not decrypt the stored API key"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("openrouter-cli status"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("openrouter-cli login --replace"),
        "{}",
        error.message
    );
    // logout deletes both keys, so a possibly temporary failure must never advise it.
    assert!(!error.message.contains("logout"), "{}", error.message);
}

#[test]
fn load_key_passes_an_interrupt_through_unchanged() {
    let temp = Temp::new();
    store(
        &fake_tool(),
        &temp.state(),
        KeyKind::Inference,
        FIRST_KEY,
        false,
    );
    set_interrupt_for_test(true);
    let result = load_key(&fake_tool(), &temp.state(), KeyKind::Inference);
    set_interrupt_for_test(false);
    let error = result.expect_err("interrupted");
    assert_eq!(error.code, Exit::Interrupted);
    assert!(
        !error.message.contains("could not decrypt"),
        "{}",
        error.message
    );
}

#[test]
fn a_broken_credentials_path_is_an_error_not_a_missing_key() {
    let temp = Temp::new();
    ensure_private_dir(&temp.state()).expect("state directory");
    atomic_write(&temp.state().join("credentials"), b"a file, not a folder").expect("write");
    for kind in [KeyKind::Inference, KeyKind::Management] {
        let stored = key_stored(&temp.state(), kind).expect_err("broken path");
        assert_eq!(stored.code, Exit::Config);
        let loaded = load_key(&fake_tool(), &temp.state(), kind).expect_err("broken path");
        assert_eq!(loaded.code, Exit::Config);
    }
    let missing = Temp::new();
    assert_eq!(key_stored(&missing.state(), KeyKind::Inference), Ok(false));
}

#[test]
fn remove_keys_reports_a_state_folder_that_is_a_file() {
    let temp = Temp::new();
    atomic_write(&temp.state(), b"a file, not a folder").expect("write");
    let error = remove_keys(&temp.state(), true).expect_err("not a folder");
    assert_eq!(error.code, Exit::Config);
}

#[test]
fn key_text_must_be_printable_ascii_without_spaces() {
    assert!(valid_key_text("sk-or-v1-abc"));
    assert!(!valid_key_text(""));
    assert!(!valid_key_text("sk-or-v1-a b"));
    assert!(!valid_key_text("sk-or-v1-a\r\nX: y"));
    assert!(!valid_key_text("sk-or\0v1"));
    assert!(!valid_key_text("sk-or-v1-\x7f"));
    assert!(!valid_key_text("sk-or-v1-\u{e9}"));
    assert!(looks_like_openrouter_key("sk-or-v1-abc"));
    assert!(!looks_like_openrouter_key("pending"));
}

#[test]
fn remove_keys_removes_the_requested_keys_once() {
    let temp = Temp::new();
    assert_eq!(remove_keys(&temp.state(), true), Ok(Vec::new()));
    assert!(!temp.state().exists());

    for kind in BOTH_KINDS {
        store(&fake_tool(), &temp.state(), kind, FIRST_KEY, false);
    }
    assert_eq!(
        remove_keys(&temp.state(), false),
        Ok(vec![KeyKind::Management])
    );
    assert!(stored_state_is(&temp.state(), KeyKind::Management, false));
    assert!(stored_state_is(&temp.state(), KeyKind::Inference, true));

    assert_eq!(
        remove_keys(&temp.state(), true),
        Ok(vec![KeyKind::Inference])
    );
    assert_eq!(remove_keys(&temp.state(), true), Ok(Vec::new()));
}

#[test]
fn remove_keys_works_on_corrupt_credentials_without_the_credential_tool() {
    let temp = Temp::new();
    let dir = temp.state().join("credentials");
    ensure_private_dir(&dir).expect("credentials directory");
    atomic_write(&dir.join("management-key.cred"), b"garbage").expect("write");
    atomic_write(&dir.join("api-key.cred"), b"garbage").expect("write");
    assert_eq!(
        remove_keys(&temp.state(), true),
        Ok(vec![KeyKind::Management, KeyKind::Inference])
    );
    assert!(!dir.join("management-key.cred").exists());
    assert!(!dir.join("api-key.cred").exists());
}

#[test]
fn an_inaccessible_credentials_directory_is_an_error_not_an_absent_key() {
    let temp = Temp::new();
    let dir = temp.state().join("credentials");
    ensure_private_dir(&dir).expect("credentials directory");
    atomic_write(&dir.join("api-key.cred"), b"garbage").expect("write");
    {
        let _restore = RestoreMode {
            dir: &dir,
            mode: PRIVATE_DIR,
        };
        set_mode(&dir, NO_ACCESS);

        let stored = key_stored(&temp.state(), KeyKind::Inference).expect_err("inaccessible");
        assert_eq!(stored.code, Exit::Config);
        assert!(
            stored.message.starts_with("cannot inspect"),
            "{}",
            stored.message
        );

        let removed = remove_keys(&temp.state(), true).expect_err("inaccessible");
        assert_eq!(removed.code, Exit::Config);
        assert!(
            removed.message.starts_with("cannot remove"),
            "{}",
            removed.message
        );
    }
    assert!(dir.join("api-key.cred").exists());
}

#[test]
fn a_credential_path_that_is_not_a_regular_file_is_an_error() {
    let temp = Temp::new();
    let dir = temp.state().join("credentials");
    ensure_private_dir(&dir.join("api-key.cred").join("inner")).expect("directories");
    atomic_write(&dir.join("real"), b"x").expect("write");
    std::os::unix::fs::symlink(dir.join("real"), dir.join("management-key.cred")).expect("symlink");

    for kind in BOTH_KINDS {
        let stored = key_stored(&temp.state(), kind).expect_err("not regular");
        assert_eq!(stored.code, Exit::Config);
        assert!(
            stored.message.ends_with("is not a regular file"),
            "{}",
            stored.message
        );
        let loaded = load_key(&fake_tool(), &temp.state(), kind).expect_err("not regular");
        assert_eq!(loaded.code, Exit::Config);
    }

    let key = secret(FIRST_KEY);
    let refused = store_key(
        &fake_tool(),
        &temp.state(),
        KeyKind::Inference,
        &key,
        true,
        &accept_key,
    )
    .expect_err("not regular");
    assert_eq!(refused.code, Exit::Config);
    assert!(dir.join("api-key.cred").join("inner").is_dir());
}

#[test]
fn a_failed_removal_names_the_key_already_removed() {
    let temp = Temp::new();
    let dir = temp.state().join("credentials");
    ensure_private_dir(&dir.join("api-key.cred").join("inner")).expect("directories");
    atomic_write(&dir.join("management-key.cred"), b"garbage").expect("write");
    let error = remove_keys(&temp.state(), true).expect_err("cannot remove a directory");
    assert_eq!(error.code, Exit::Config);
    assert!(
        error.message.ends_with("; the Management key was removed"),
        "{}",
        error.message
    );
    assert!(!dir.join("management-key.cred").exists());
}

#[test]
fn a_credentials_path_that_is_not_a_directory_is_an_error() {
    let temp = Temp::new();
    ensure_private_dir(&temp.state()).expect("state directory");
    atomic_write(&temp.state().join("credentials"), b"x").expect("write");
    let error = remove_keys(&temp.state(), true).expect_err("not a directory");
    assert_eq!(error.code, Exit::Config);
    assert!(
        error.message.ends_with("is not a directory"),
        "{}",
        error.message
    );
}

#[test]
fn secret_string_take_leaves_the_source_empty_and_duplicate_copies() {
    let mut sources = [secret(FIRST_KEY), secret(SECOND_KEY)];
    let mut moved = std::mem::take(&mut sources[0]);
    assert_eq!(moved.expose(), FIRST_KEY);
    assert!(sources[0].is_empty());

    moved = std::mem::take(&mut sources[1]);
    assert_eq!(moved.expose(), SECOND_KEY);
    assert!(sources[1].is_empty());

    let copy = moved.duplicate();
    assert_eq!(copy.expose(), SECOND_KEY);
    assert_eq!(moved.expose(), SECOND_KEY);
}

#[test]
fn credential_names_differ_per_kind() {
    assert_eq!(
        credential_name(KeyKind::Inference),
        "openrouter-cli-api-key"
    );
    assert_eq!(
        credential_name(KeyKind::Management),
        "openrouter-cli-management-key"
    );
}

#[test]
fn stored_ciphertext_is_bounded_before_invoking_the_credential_tool() {
    let temp = Temp::new();
    let dir = temp.state().join("credentials");
    ensure_private_dir(&dir).expect("credentials directory");
    let path = dir.join("api-key.cred");
    atomic_write(&path, b"ciphertext").expect("write");
    OpenOptions::new()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_len(MAX_CIPHERTEXT_BYTES + 1))
        .expect("resize");
    let error = load_key(&fake_tool(), &temp.state(), KeyKind::Inference).expect_err("too large");
    assert!(error.message.contains("byte limit"), "{}", error.message);
}
