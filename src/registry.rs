//! Saved providers (`providers.json`), saved groups (`groups.json`) and the markers of group
//! conversations (`group-sessions/<name>.json`) under the state directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::account::parse_json;
use crate::error::{Error, Exit, Result, fail};
use crate::fsutil::{
    atomic_write, ensure_private_dir, file_present, lock_state_file, read_private_file,
};
use crate::models::check_provider_tag;
use crate::session::valid_session_name;
use crate::time::utc_now_iso;

const PROVIDERS_FILE_NAME: &str = "providers.json";
const PROVIDERS_LOCK_NAME: &str = "providers.lock";
const GROUPS_FILE_NAME: &str = "groups.json";
const GROUPS_LOCK_NAME: &str = "groups.lock";
const GROUP_SESSIONS_DIR_NAME: &str = "group-sessions";

// ----- saved providers (providers.json) ---------------------------------------------------

/// The tags `pin` saved for one concrete model id, sent as provider.only when a question names
/// no provider of its own.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SavedProvider {
    pub tags: Vec<String>,
    /// ISO 8601 UTC
    pub saved: String,
}

// ----- groups (groups.json) ---------------------------------------------------------------

pub const MAX_GROUP_MEMBERS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Group {
    /// As typed, trimmed; 1 to `MAX_GROUP_MEMBERS`.
    pub members: Vec<String>,
    /// ISO 8601 UTC
    pub saved: String,
}

pub type Groups = BTreeMap<String, Group>;

// ----- group sessions (group-sessions/NAME.json) ------------------------------------------

/// The marker that a group conversation named `name` has started: which group owns it and the
/// concrete models its first round asked. It is written before any member is asked and never
/// changed, so a later round can insist on the same group, those models, and their history.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupMarker {
    pub group: String,
    pub models: Vec<String>,
}

fn encode(document: &Value) -> String {
    let mut text = serde_json::to_string_pretty(document).unwrap_or_default();
    text.push('\n');
    text
}

/// The bytes of a registry file, or nothing when it does not exist.
fn read_registry(file: &Path) -> Result<Option<Vec<u8>>> {
    if !file_present(file)? {
        return Ok(None);
    }
    read_private_file(file).map(Some)
}

/// A non-empty array of non-empty strings, or nothing.
fn string_list(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array().filter(|items| !items.is_empty())?;
    items
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn saved_time(entry: &Value) -> Option<String> {
    entry.get("saved")?.as_str().map(str::to_owned)
}

/// The object stored under `key` in a registry document, or nothing when the text is not JSON
/// or has no such object.
fn registry_entries(text: &[u8], key: &str) -> Option<Map<String, Value>> {
    match parse_json(text)? {
        Value::Object(mut document) => match document.remove(key)? {
            Value::Object(entries) => Some(entries),
            _ => None,
        },
        _ => None,
    }
}

// ----- providers ----------------------------------------------------------------------------

fn corrupt_providers(file: &Path, model_id: &str) -> Error {
    let which = if model_id.is_empty() {
        String::new()
    } else {
        format!(" (model {model_id})")
    };
    Error::new(
        Exit::Config,
        format!(
            "saved provider file {} is corrupt{which}; fix or remove that entry",
            file.display()
        ),
    )
}

fn decode_providers(text: &[u8], file: &Path) -> Result<BTreeMap<String, SavedProvider>> {
    let entries = registry_entries(text, "providers").ok_or_else(|| corrupt_providers(file, ""))?;
    entries
        .into_iter()
        .map(|(model_id, entry)| {
            let tags = entry
                .get("tags")
                .filter(|_| !model_id.is_empty())
                .and_then(string_list);
            // A saved tag must pass the same check as one given to pin or -p.
            let tags = tags.filter(|tags| tags.iter().all(|tag| check_provider_tag(tag).is_ok()));
            match (tags, saved_time(&entry)) {
                (Some(tags), Some(saved)) => Ok((model_id, SavedProvider { tags, saved })),
                _ => Err(corrupt_providers(file, &model_id)),
            }
        })
        .collect()
}

fn encode_providers(providers: &BTreeMap<String, SavedProvider>) -> String {
    let entries: Map<String, Value> = providers
        .iter()
        .map(|(model_id, entry)| {
            (
                model_id.clone(),
                json!({"tags": entry.tags, "saved": entry.saved}),
            )
        })
        .collect();
    encode(&json!({ "providers": entries }))
}

fn write_providers(state_dir: &Path, providers: &BTreeMap<String, SavedProvider>) -> Result<()> {
    atomic_write(
        &state_dir.join(PROVIDERS_FILE_NAME),
        encode_providers(providers).as_bytes(),
    )
}

// ----- groups -------------------------------------------------------------------------------

fn corrupt_groups(file: &Path, name: &str) -> Error {
    let which = if name.is_empty() {
        String::new()
    } else {
        format!(" (group {name})")
    };
    Error::new(
        Exit::Config,
        format!(
            "group file {} is corrupt{which}; fix or remove that entry",
            file.display()
        ),
    )
}

fn decode_groups(text: &[u8], file: &Path) -> Result<Groups> {
    let entries = registry_entries(text, "groups").ok_or_else(|| corrupt_groups(file, ""))?;
    entries
        .into_iter()
        .map(|(name, entry)| {
            let members = entry
                .get("members")
                .filter(|_| !name.is_empty())
                .and_then(string_list)
                .filter(|members| members.len() <= MAX_GROUP_MEMBERS);
            match (members, saved_time(&entry)) {
                (Some(members), Some(saved)) => Ok((name, Group { members, saved })),
                _ => Err(corrupt_groups(file, &name)),
            }
        })
        .collect()
}

fn encode_groups(groups: &Groups) -> String {
    let entries: Map<String, Value> = groups
        .iter()
        .map(|(name, group)| {
            (
                name.clone(),
                json!({"members": group.members, "saved": group.saved}),
            )
        })
        .collect();
    encode(&json!({ "groups": entries }))
}

fn marker_file(state_dir: &Path, name: &str) -> Result<PathBuf> {
    if !valid_session_name(name) {
        return fail(
            Exit::Usage,
            "invalid session name; use 1 to 64 letters, digits, '.', '_' or '-'",
        );
    }
    Ok(state_dir
        .join(GROUP_SESSIONS_DIR_NAME)
        .join(format!("{name}.json")))
}

// ----- public functions ---------------------------------------------------------------------

/// Empty when providers.json does not exist; `Exit::Config` when it is malformed in any way,
/// so a broken entry never silently drops a saved restriction.
pub fn load_providers(state_dir: &Path) -> Result<BTreeMap<String, SavedProvider>> {
    let file = state_dir.join(PROVIDERS_FILE_NAME);
    match read_registry(&file)? {
        Some(text) => decode_providers(&text, &file),
        None => Ok(BTreeMap::new()),
    }
}

/// Replaces the tags saved for `model_id` and returns the ones it replaced.
pub fn save_provider(state_dir: &Path, model_id: &str, tags: &[String]) -> Result<Vec<String>> {
    let _lock = lock_state_file(state_dir, PROVIDERS_LOCK_NAME, true)?;
    let mut providers = load_providers(state_dir)?;
    let saved = SavedProvider {
        tags: tags.to_vec(),
        saved: utc_now_iso(),
    };
    let replaced = providers
        .insert(model_id.to_owned(), saved)
        .map(|old| old.tags);
    write_providers(state_dir, &providers)?;
    Ok(replaced.unwrap_or_default())
}

/// Removes the entry for `model_id` and returns it, or nothing when none was saved.
pub fn remove_provider(state_dir: &Path, model_id: &str) -> Result<Option<SavedProvider>> {
    let _lock = lock_state_file(state_dir, PROVIDERS_LOCK_NAME, true)?;
    let mut providers = load_providers(state_dir)?;
    let Some(removed) = providers.remove(model_id) else {
        return Ok(None);
    };
    write_providers(state_dir, &providers)?;
    Ok(Some(removed))
}

pub fn load_groups(state_dir: &Path) -> Result<Groups> {
    let file = state_dir.join(GROUPS_FILE_NAME);
    match read_registry(&file)? {
        Some(text) => decode_groups(&text, &file),
        None => Ok(Groups::new()),
    }
}

/// Runs `edit` on the current groups under locks/groups.lock and writes the result atomically
/// when `edit` succeeds; an error from `edit` leaves the file unchanged. Returns the written
/// state.
pub fn update_groups(
    state_dir: &Path,
    edit: impl FnOnce(&mut Groups) -> Result<()>,
) -> Result<Groups> {
    let _lock = lock_state_file(state_dir, GROUPS_LOCK_NAME, true)?;
    let mut groups = load_groups(state_dir)?;
    edit(&mut groups)?;
    atomic_write(
        &state_dir.join(GROUPS_FILE_NAME),
        encode_groups(&groups).as_bytes(),
    )?;
    Ok(groups)
}

/// Nothing when no marker exists; `Exit::Config` when the marker is malformed.
pub fn read_group_marker(state_dir: &Path, name: &str) -> Result<Option<GroupMarker>> {
    let file = marker_file(state_dir, name)?;
    let Some(text) = read_registry(&file)? else {
        return Ok(None);
    };
    let document = parse_json(&text);
    let marker = document.as_ref().and_then(|document| {
        let group = document
            .get("group")?
            .as_str()
            .filter(|group| !group.is_empty())?;
        let models = string_list(document.get("models")?)?;
        Some(GroupMarker {
            group: group.to_owned(),
            models,
        })
    });
    match marker {
        Some(marker) => Ok(Some(marker)),
        None => fail(
            Exit::Config,
            format!(
                "group session marker {} is corrupt; start a new session name",
                file.display()
            ),
        ),
    }
}

pub fn mark_group_session(
    state_dir: &Path,
    name: &str,
    model_ids: &[String],
    group: &str,
) -> Result<()> {
    let file = marker_file(state_dir, name)?;
    ensure_private_dir(&state_dir.join(GROUP_SESSIONS_DIR_NAME))?;
    let marker = json!({"group": group, "models": model_ids, "started": utc_now_iso()});
    atomic_write(&file, encode(&marker).as_bytes())
}

#[cfg(test)]
mod tests;
