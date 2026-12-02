use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::*;
use crate::error::{Exit, fail};
use crate::fsutil::{atomic_write, ensure_private_dir};

struct TempState {
    dir: tempfile::TempDir,
}

impl TempState {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let state = Self { dir };
        std::fs::create_dir(state.state()).expect("the state directory");
        std::fs::set_permissions(state.state(), std::fs::Permissions::from_mode(0o700))
            .expect("private state");
        state
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }
}

fn write_private(file: &Path, text: &str) {
    std::fs::write(file, text).expect("write");
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).expect("private");
}

fn read_all(file: &Path) -> String {
    std::fs::read_to_string(file).expect("read")
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn saved_providers_round_trip_replace_and_remove_by_model_id() {
    let dir = TempState::new();
    assert!(load_providers(&dir.state()).expect("empty").is_empty());

    let first = save_provider(&dir.state(), "a/b", &strings(&["one", "two/global"])).expect("1");
    assert!(first.is_empty());
    let replaced = save_provider(&dir.state(), "a/b", &strings(&["three"])).expect("replaced");
    assert_eq!(replaced, ["one", "two/global"]);
    save_provider(&dir.state(), "c/d:free", &strings(&["x"])).expect("second model");

    let loaded = load_providers(&dir.state()).expect("loaded");
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded["a/b"].tags, ["three"]);
    assert!(loaded["a/b"].saved.ends_with('Z'));

    let removed = remove_provider(&dir.state(), "a/b")
        .expect("removed")
        .expect("an entry");
    assert_eq!(removed.tags, ["three"]);
    assert_eq!(remove_provider(&dir.state(), "a/b").expect("again"), None);
    assert_eq!(load_providers(&dir.state()).expect("one left").len(), 1);
}

#[test]
fn the_provider_file_is_pretty_printed_with_sorted_keys_and_a_trailing_newline() {
    let dir = TempState::new();
    save_provider(&dir.state(), "a/b", &strings(&["one", "two"])).expect("save");
    let saved = load_providers(&dir.state()).expect("loaded")["a/b"]
        .saved
        .clone();
    assert_eq!(
        read_all(&dir.state().join("providers.json")),
        format!(
            "{{\n  \"providers\": {{\n    \"a/b\": {{\n      \"saved\": \"{saved}\",\n      \
             \"tags\": [\n        \"one\",\n        \"two\"\n      ]\n    }}\n  }}\n}}\n"
        )
    );
    remove_provider(&dir.state(), "a/b").expect("remove");
    assert_eq!(
        read_all(&dir.state().join("providers.json")),
        "{\n  \"providers\": {}\n}\n"
    );
}

#[test]
fn a_malformed_saved_provider_file_is_a_configuration_error_naming_the_entry() {
    for text in [
        "not json",
        "[]",
        r#"{"providers": []}"#,
        r#"{"providers": {"a/b": {"tags": [], "saved": "t"}}}"#,
        r#"{"providers": {"a/b": {"tags": [""], "saved": "t"}}}"#,
        r#"{"providers": {"a/b": {"tags": [1], "saved": "t"}}}"#,
        r#"{"providers": {"a/b": {"tags": ["x"]}}}"#,
        r#"{"providers": {"a/b": "x"}}"#,
        r#"{"providers": {"a/b": {"tags": ["a b"], "saved": "t"}}}"#,
        r#"{"providers": {"a/b": {"tags": ["x:y"], "saved": "t"}}}"#,
        r#"{"providers": {"": {"tags": ["x"], "saved": "t"}}}"#,
    ] {
        let dir = TempState::new();
        let file = dir.state().join("providers.json");
        write_private(&file, text);
        let error = load_providers(&dir.state()).expect_err(text);
        assert_eq!(error.code, Exit::Config, "{text}");
        assert!(
            error.message.contains(&file.display().to_string()),
            "{text}"
        );
        // The file is shared by list, show, pin and questions; only a question takes the option.
        assert!(!error.message.contains("--any-provider"), "{text}");
        assert!(
            save_provider(&dir.state(), "c/d", &strings(&["x"])).is_err(),
            "{text}"
        );
        assert_eq!(read_all(&file), text);
    }
    let dir = TempState::new();
    write_private(
        &dir.state().join("providers.json"),
        r#"{"providers": {"a/b": {"tags": [], "saved": "t"}}}"#,
    );
    let error = load_providers(&dir.state()).expect_err("corrupt");
    assert!(error.message.contains("(model a/b)"));
    assert!(
        error
            .message
            .ends_with("is corrupt (model a/b); fix or remove that entry")
    );
}

#[test]
fn groups_are_edited_under_the_lock_and_a_failed_edit_writes_nothing() {
    let dir = TempState::new();
    assert!(load_groups(&dir.state()).expect("empty").is_empty());
    update_groups(&dir.state(), |groups| {
        groups.insert(
            "coding".to_owned(),
            Group {
                members: strings(&["a/b", "c/d:tag"]),
                saved: "t".to_owned(),
            },
        );
        Ok(())
    })
    .expect("created");
    let file = dir.state().join("groups.json");
    let before = read_all(&file);
    assert_eq!(
        before,
        "{\n  \"groups\": {\n    \"coding\": {\n      \"members\": [\n        \"a/b\",\n        \
         \"c/d:tag\"\n      ],\n      \"saved\": \"t\"\n    }\n  }\n}\n"
    );

    let refused = update_groups(&dir.state(), |groups| {
        if let Some(group) = groups.get_mut("coding") {
            group.members.push("e/f".to_owned());
        }
        fail(Exit::Usage, "no")
    });
    assert_eq!(refused.expect_err("refused").code, Exit::Usage);
    assert_eq!(read_all(&file), before);
    let loaded = load_groups(&dir.state()).expect("loaded");
    assert_eq!(loaded["coding"].members, ["a/b", "c/d:tag"]);
}

#[test]
fn a_malformed_group_file_is_a_configuration_error() {
    for text in [
        r#"{"groups": {"g": {"members": [], "saved": "t"}}}"#,
        r#"{"groups": {"g": {"members": ["a","b","c","d","e","f","g","h","i"], "saved": "t"}}}"#,
        r#"{"groups": {"g": {"members": ["a"]}}}"#,
        r#"{"groups": 1}"#,
    ] {
        let dir = TempState::new();
        write_private(&dir.state().join("groups.json"), text);
        let error = load_groups(&dir.state()).expect_err(text);
        assert_eq!(error.code, Exit::Config, "{text}");
        assert!(error.message.contains("groups.json is corrupt"), "{text}");
    }
}

#[test]
fn a_group_of_the_maximum_size_loads() {
    let dir = TempState::new();
    write_private(
        &dir.state().join("groups.json"),
        r#"{"groups": {"g": {"members": ["a","b","c","d","e","f","g","h"], "saved": "t"}}}"#,
    );
    assert_eq!(
        load_groups(&dir.state()).expect("loaded")["g"]
            .members
            .len(),
        MAX_GROUP_MEMBERS
    );
}

#[test]
fn a_group_session_marker_lives_apart_from_the_session_files_and_names_its_owner() {
    let dir = TempState::new();
    assert_eq!(
        read_group_marker(&dir.state(), "review").expect("none"),
        None
    );
    mark_group_session(&dir.state(), "review", &strings(&["a/b", "c/d"]), "coding")
        .expect("marked");
    let marker = read_group_marker(&dir.state(), "review")
        .expect("read")
        .expect("a marker");
    assert_eq!(marker.group, "coding");
    assert_eq!(marker.models, ["a/b", "c/d"]);
    assert!(
        dir.state()
            .join("group-sessions")
            .join("review.json")
            .exists()
    );
    assert!(
        !dir.state()
            .join("sessions")
            .join("review.group.json")
            .exists()
    );
    assert_eq!(
        read_group_marker(&dir.state(), "a/b")
            .expect_err("invalid")
            .code,
        Exit::Usage
    );
    assert_eq!(
        mark_group_session(&dir.state(), "..", &strings(&["a/b"]), "coding")
            .expect_err("invalid")
            .code,
        Exit::Usage
    );
}

#[test]
fn a_malformed_group_session_marker_is_a_configuration_error() {
    let dir = TempState::new();
    let markers = dir.state().join("group-sessions");
    ensure_private_dir(&dir.state()).expect("state");
    ensure_private_dir(&markers).expect("markers");
    for body in [
        "not json",
        r#"{"models":["a/b"]}"#,
        r#"{"group":"coding"}"#,
        r#"{"group":"","models":["a/b"]}"#,
        r#"{"group":"coding","models":[]}"#,
    ] {
        atomic_write(&markers.join("review.json"), body.as_bytes()).expect("write");
        let error = read_group_marker(&dir.state(), "review").expect_err(body);
        assert_eq!(error.code, Exit::Config, "{body}");
    }
}
