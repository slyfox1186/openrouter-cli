use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;
use crate::error::Exit;
use crate::fsutil::{atomic_write, ensure_private_dir, read_regular_file};
use crate::types::Message;

const UUID_LENGTH: usize = 32;
const LONGEST_NAME: usize = 64;
const PRIVATE_FILE_MODE: u32 = 0o600;

struct TempState {
    dir: tempfile::TempDir,
}

impl TempState {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("a temporary directory"),
        }
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }
}

fn message(role: &str, content: &str) -> Message {
    Message {
        role: role.to_owned(),
        content: content.to_owned(),
    }
}

#[test]
fn valid_session_name_accepts_the_documented_character_set_only() {
    assert!(valid_session_name("a"));
    assert!(valid_session_name("review-1.2_final"));
    assert!(valid_session_name("..."));
    assert!(valid_session_name(&"n".repeat(LONGEST_NAME)));
    assert!(!valid_session_name(""));
    assert!(!valid_session_name("."));
    assert!(!valid_session_name(".."));
    assert!(!valid_session_name(&"n".repeat(LONGEST_NAME + 1)));
    assert!(!valid_session_name("a/b"));
    assert!(!valid_session_name("a b"));
    assert!(!valid_session_name("caf\u{e9}"));
}

#[test]
fn session_open_rejects_an_invalid_name() {
    let temp = TempState::new();
    let error = Session::open(&temp.state(), "../escape").expect_err("invalid");
    assert_eq!(error.code, Exit::Usage);
}

#[test]
fn a_session_in_use_by_another_holder_is_refused() {
    let temp = TempState::new();
    let _first = Session::open(&temp.state(), "review").expect("first");
    let second = Session::open(&temp.state(), "review").expect_err("busy");
    assert_eq!(second.code, Exit::Refused);
    assert!(second.message.contains("review"));
    assert!(Session::open(&temp.state(), "other").is_ok());
}

#[test]
fn create_commit_and_reopen_round_trip_the_session() {
    let temp = TempState::new();
    let uuid;
    {
        let mut session = Session::open(&temp.state(), "review").expect("open");
        assert!(!session.exists());
        session
            .create("vendor/model-a", "Be terse.")
            .expect("create");
        uuid = session.data().session_uuid.clone();
        assert_eq!(uuid.len(), UUID_LENGTH);
        assert!(
            uuid.bytes()
                .all(|letter| matches!(letter, b'0'..=b'9' | b'a'..=b'f'))
        );
        session
            .commit(
                &message("user", "question"),
                &message("assistant", "answer"),
            )
            .expect("commit");
        assert!(session.exists());
    }
    let file = temp.state().join("sessions").join("review.json");
    let mode = std::fs::symlink_metadata(&file)
        .expect("file")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, PRIVATE_FILE_MODE);

    let mut reopened = Session::open(&temp.state(), "review").expect("reopen");
    assert!(reopened.exists());
    let data = reopened.data();
    assert_eq!(data.model_id, "vendor/model-a");
    assert_eq!(data.system_prompt, "Be terse.");
    assert_eq!(data.session_uuid, uuid);
    assert_eq!(
        data.history,
        [message("user", "question"), message("assistant", "answer")]
    );

    let recreated = reopened
        .create("vendor/model-b", "Other.")
        .expect_err("exists");
    assert_eq!(recreated.code, Exit::Usage);
    assert_eq!(reopened.data().model_id, "vendor/model-a");
}

#[test]
fn the_session_file_is_pretty_printed_with_sorted_keys_and_a_trailing_newline() {
    let temp = TempState::new();
    let mut session = Session::open(&temp.state(), "format").expect("open");
    session.create("vendor/model", "").expect("create");
    session
        .commit(&message("user", "q"), &message("assistant", "a"))
        .expect("commit");
    let uuid = session.data().session_uuid.clone();
    let text = std::fs::read_to_string(temp.state().join("sessions").join("format.json"))
        .expect("session file");
    assert_eq!(
        text,
        format!(
            "{{\n  \"history\": [\n    {{\n      \"content\": \"q\",\n      \
             \"role\": \"user\"\n    }},\n    {{\n      \"content\": \"a\",\n      \
             \"role\": \"assistant\"\n    }}\n  ],\n  \"model_id\": \"vendor/model\",\n  \
             \"session_uuid\": \"{uuid}\",\n  \"system_prompt\": \"\",\n  \"v\": 1\n}}\n"
        )
    );
}

#[test]
fn commit_appends_exactly_the_exchange_it_is_given() {
    let temp = TempState::new();
    let mut session = Session::open(&temp.state(), "chat").expect("open");
    session.create("vendor/model", "").expect("create");
    session
        .commit(&message("user", "one"), &message("assistant", "reply one"))
        .expect("one");
    session
        .commit(&message("user", "two"), &message("assistant", "reply two"))
        .expect("two");
    let contents: Vec<&str> = session
        .data()
        .history
        .iter()
        .map(|entry| entry.content.as_str())
        .collect();
    assert_eq!(contents, ["one", "reply one", "two", "reply two"]);
}

#[test]
fn commit_before_create_is_refused() {
    let temp = TempState::new();
    let mut session = Session::open(&temp.state(), "early").expect("open");
    let error = session
        .commit(&message("user", "q"), &message("assistant", "a"))
        .expect_err("no create");
    assert_eq!(error.code, Exit::Usage);
    assert!(!temp.state().join("sessions").join("early.json").exists());
}

#[test]
fn a_corrupt_session_file_is_reported_without_echoing_its_content() {
    let temp = TempState::new();
    ensure_private_dir(&temp.state().join("sessions")).expect("sessions");
    let file = temp.state().join("sessions").join("broken.json");
    atomic_write(&file, b"{\"v\":1,\"model_id\":\"secret prompt text").expect("write");
    let error = Session::open(&temp.state(), "broken").expect_err("corrupt");
    assert_eq!(error.code, Exit::Config);
    assert!(error.message.contains(&file.display().to_string()));
    assert!(!error.message.contains("secret"));
}

#[test]
fn a_session_file_with_the_wrong_shape_is_corrupt() {
    let temp = TempState::new();
    ensure_private_dir(&temp.state().join("sessions")).expect("sessions");
    let file = temp.state().join("sessions").join("shape.json");
    atomic_write(
        &file,
        concat!(
            r#"{"v":1,"model_id":"m","system_prompt":"s","#,
            r#""session_uuid":"u","history":[{"role":"user"}]}"#
        )
        .as_bytes(),
    )
    .expect("write");
    let error = Session::open(&temp.state(), "shape").expect_err("corrupt");
    assert_eq!(error.code, Exit::Config);
}

#[test]
fn a_session_holding_text_that_was_not_utf8_is_saved_and_reopened() {
    let temp = TempState::new();
    {
        let mut session = Session::open(&temp.state(), "bytes").expect("open");
        let prompt = String::from_utf8_lossy(b"prompt \xff");
        session.create("vendor/model", &prompt).expect("create");
        let question = String::from_utf8_lossy(b"from a file \xfe\xff");
        session
            .commit(&message("user", &question), &message("assistant", "reply"))
            .expect("commit");
    }
    let reopened = Session::open(&temp.state(), "bytes").expect("reopen");
    assert!(reopened.exists());
    assert_eq!(reopened.data().history.len(), 2);
    assert_eq!(reopened.data().history[1].content, "reply");
    assert_eq!(reopened.data().system_prompt, "prompt \u{fffd}");
    assert_eq!(
        reopened.data().history[0].content,
        "from a file \u{fffd}\u{fffd}"
    );
}

#[test]
fn a_session_file_holding_invalid_utf8_is_corrupt() {
    let temp = TempState::new();
    ensure_private_dir(&temp.state().join("sessions")).expect("sessions");
    let uuid = "a".repeat(UUID_LENGTH);
    let mut text = br#"{"v":1,"model_id":"m","system_prompt":""#.to_vec();
    text.push(0xff);
    text.extend_from_slice(format!(r#"","session_uuid":"{uuid}","history":[]}}"#).as_bytes());
    atomic_write(&temp.state().join("sessions").join("raw.json"), &text).expect("write");
    let error = Session::open(&temp.state(), "raw").expect_err("corrupt");
    assert_eq!(error.code, Exit::Config);
}

#[test]
fn session_validation_rejects_incomplete_histories_and_invalid_identity() {
    let valid = json!({
        "v": 1,
        "model_id": "vendor/model",
        "system_prompt": "",
        "session_uuid": "a".repeat(UUID_LENGTH),
        "history": [
            {"role": "user", "content": "question"},
            {"role": "assistant", "content": "answer"},
        ],
    });
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 7] = [
        ("unknown version", |root| root["v"] = json!(2)),
        ("float version", |root| root["v"] = json!(1.0)),
        ("empty model", |root| root["model_id"] = json!("")),
        ("invalid uuid", |root| {
            root["session_uuid"] = json!("invalid")
        }),
        ("uppercase uuid", |root| {
            root["session_uuid"] = json!("A".repeat(UUID_LENGTH))
        }),
        ("incomplete exchange", |root| {
            if let Some(history) = root["history"].as_array_mut() {
                history.remove(1);
            }
        }),
        ("wrong role order", |root| {
            root["history"][0]["role"] = json!("assistant")
        }),
    ];
    let temp = TempState::new();
    ensure_private_dir(&temp.state().join("sessions")).expect("sessions");
    let path = temp.state().join("sessions").join("bad.json");
    atomic_write(&path, valid.to_string().as_bytes()).expect("write");
    assert!(Session::open(&temp.state(), "bad").is_ok());
    for (label, edit) in edits {
        let mut invalid = valid.clone();
        edit(&mut invalid);
        atomic_write(&path, invalid.to_string().as_bytes()).expect("write");
        assert!(Session::open(&temp.state(), "bad").is_err(), "{label}");
    }
}

#[test]
fn commit_refuses_a_nonalternating_exchange_without_changing_history() {
    let temp = TempState::new();
    let mut session = Session::open(&temp.state(), "roles").expect("open");
    session.create("vendor/model", "").expect("create");
    assert!(
        session
            .commit(&message("assistant", "wrong"), &message("user", "wrong"))
            .is_err()
    );
    assert!(session.data().history.is_empty());
    assert!(!session.exists());
}

#[test]
fn oversized_serialized_session_files_are_refused_before_parsing() {
    let temp = TempState::new();
    ensure_private_dir(&temp.state().join("sessions")).expect("sessions");
    let path = temp.state().join("sessions").join("large.json");
    atomic_write(&path, b"{}").expect("write");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open");
    file.set_len(128 * 1024 * 1024 + 1).expect("grow");
    let error = Session::open(&temp.state(), "large").expect_err("too large");
    assert!(error.message.contains("byte limit"));
}

#[test]
fn serialized_session_write_limit_preserves_the_previous_exchange() {
    const MAX_SESSION_BYTES: usize = 128 * 1024 * 1024;
    const ESCAPED_CONTROL_BYTES: usize = 6;
    let temp = TempState::new();
    let mut session = Session::open(&temp.state(), "size").expect("open");
    session.create("vendor/model", "").expect("create");
    session
        .commit(
            &message("user", "original"),
            &message("assistant", "retained"),
        )
        .expect("commit");
    let path = temp.state().join("sessions").join("size.json");
    let before = read_regular_file(&path, MAX_SESSION_BYTES, false).expect("before");
    let large = message(
        "user",
        &"\u{1}".repeat(MAX_SESSION_BYTES / ESCAPED_CONTROL_BYTES + 1),
    );
    let error = session
        .commit(&large, &message("assistant", "new answer"))
        .expect_err("limit");
    assert_eq!(error.code, Exit::Config);
    assert!(error.message.contains("previous session is unchanged"));
    assert_eq!(session.data().history.len(), 2);
    let after = read_regular_file(&path, MAX_SESSION_BYTES, false).expect("after");
    assert_eq!(after, before);
}
