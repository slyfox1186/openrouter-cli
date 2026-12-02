//! Named conversations kept under `state_dir/sessions/<name>.json`, one process at a time.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::account::parse_json;
use crate::error::{Error, Exit, Result, fail, os_message};
use crate::fsutil::{
    FileLock, atomic_write, check_private_file, ensure_private_dir, random_hex,
    read_private_regular_file,
};
use crate::types::Message;

const MAX_SESSION_NAME_LENGTH: usize = 64;
const UUID_BYTES: usize = 16;
const SESSION_FORMAT_VERSION: i64 = 1;
const MAX_SESSION_BYTES: usize = 128 * 1024 * 1024;

/// `[A-Za-z0-9._-]{1,64}`, not "." or "..".
#[must_use]
pub fn valid_session_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_SESSION_NAME_LENGTH || name == "." || name == ".." {
        return false;
    }
    name.bytes()
        .all(|letter| letter.is_ascii_alphanumeric() || b"._-".contains(&letter))
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionData {
    /// Pinned at creation.
    pub model_id: String,
    /// Pinned at creation.
    pub system_prompt: String,
    /// Sent as session_id for sticky routing.
    pub session_uuid: String,
    pub history: Vec<Message>,
}

/// An open session. The lock on `state_dir/locks/session-<name>.lock` is held until the value
/// is dropped.
#[derive(Debug)]
pub struct Session {
    _lock: FileLock,
    file: PathBuf,
    exists: bool,
    data: SessionData,
}

fn string_at(object: &Value, key: &str) -> Option<String> {
    object.get(key)?.as_str().map(str::to_owned)
}

/// The file holds prompt text and model output, so errors name the path but never echo
/// content.
fn corrupt(file: &Path) -> Error {
    Error::new(
        Exit::Config,
        format!(
            "session file {} is corrupt; move it aside to start the session again",
            file.display()
        ),
    )
}

fn parse_history(root: &Value) -> Option<Vec<Message>> {
    let entries = root.get("history")?.as_array()?;
    if entries.len() % 2 != 0 {
        return None;
    }
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let role = string_at(entry, "role")?;
            let content = string_at(entry, "content")?;
            let expected = if index % 2 == 0 { "user" } else { "assistant" };
            (role == expected).then_some(Message { role, content })
        })
        .collect()
}

fn lowercase_hex(text: &str) -> bool {
    text.bytes()
        .all(|letter| letter.is_ascii_digit() || (b'a'..=b'f').contains(&letter))
}

fn parse_session(text: &[u8]) -> Option<SessionData> {
    let root = parse_json(text)?;
    let version = root.as_object()?.get("v")?;
    if !(version.is_i64() || version.is_u64()) || version.as_i64() != Some(SESSION_FORMAT_VERSION) {
        return None;
    }
    let model_id = string_at(&root, "model_id").filter(|model_id| !model_id.is_empty())?;
    let system_prompt = string_at(&root, "system_prompt")?;
    let session_uuid = string_at(&root, "session_uuid")
        .filter(|uuid| uuid.len() == UUID_BYTES * 2 && lowercase_hex(uuid))?;
    let history = parse_history(&root)?;
    Some(SessionData {
        model_id,
        system_prompt,
        session_uuid,
        history,
    })
}

fn serialize(data: &SessionData) -> String {
    let history: Vec<Value> = data
        .history
        .iter()
        .map(|message| json!({"role": message.role, "content": message.content}))
        .collect();
    let root = json!({
        "v": SESSION_FORMAT_VERSION,
        "model_id": data.model_id,
        "system_prompt": data.system_prompt,
        "session_uuid": data.session_uuid,
        "history": history,
    });
    let mut text = serde_json::to_string_pretty(&root).unwrap_or_default();
    text.push('\n');
    text
}

fn load_session(file: &Path) -> Result<SessionData> {
    check_private_file(file)?;
    let text = read_private_regular_file(file, MAX_SESSION_BYTES, false)?;
    parse_session(&text).ok_or_else(|| corrupt(file))
}

impl Session {
    /// Validates the name (`Exit::Usage`), takes `state_dir/locks/session-<name>.lock` without
    /// blocking (`Exit::Refused` when another process holds it) and loads
    /// `state_dir/sessions/<name>.json` if present.
    pub fn open(state_dir: &Path, name: &str) -> Result<Self> {
        if !valid_session_name(name) {
            return fail(
                Exit::Usage,
                "invalid session name; use 1 to 64 letters, digits, '.', '_' or '-' (not \".\" \
                 or \"..\")",
            );
        }
        let locks = state_dir.join("locks");
        let sessions = state_dir.join("sessions");
        for dir in [state_dir, &locks, &sessions] {
            ensure_private_dir(dir)?;
        }
        let lock = FileLock::acquire(&locks.join(format!("session-{name}.lock")), false, None)
            .map_err(|error| {
                if error.code == Exit::Refused {
                    Error::new(
                        Exit::Refused,
                        format!("session {name} is in use by another openrouter-cli process"),
                    )
                } else {
                    error
                }
            })?;
        let file = sessions.join(format!("{name}.json"));
        let present = match std::fs::symlink_metadata(&file) {
            Ok(_) => true,
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => {
                return fail(
                    Exit::Config,
                    format!(
                        "cannot inspect session file {}: {}",
                        file.display(),
                        os_message(&error)
                    ),
                );
            }
        };
        let data = if present {
            load_session(&file)?
        } else {
            SessionData::default()
        };
        Ok(Self {
            _lock: lock,
            file,
            exists: present,
            data,
        })
    }

    #[must_use]
    pub const fn exists(&self) -> bool {
        self.exists
    }

    #[must_use]
    pub const fn data(&self) -> &SessionData {
        &self.data
    }

    /// For a new session: pins model, system prompt and a fresh uuid. `Exit::Usage` if it
    /// exists.
    pub fn create(&mut self, model_id: &str, system_prompt: &str) -> Result<()> {
        if self.exists {
            return fail(
                Exit::Usage,
                "the session already exists; its model and system prompt are fixed at creation",
            );
        }
        if model_id.is_empty() {
            return fail(Exit::Usage, "the session model must not be empty");
        }
        self.data = SessionData {
            model_id: model_id.to_owned(),
            system_prompt: system_prompt.to_owned(),
            session_uuid: random_hex(UUID_BYTES),
            history: Vec::new(),
        };
        Ok(())
    }

    /// Appends one completed exchange and atomically rewrites the session file. On any error
    /// the session, in memory and on disk, is unchanged.
    pub fn commit(&mut self, user: &Message, assistant: &Message) -> Result<()> {
        if self.data.session_uuid.is_empty() {
            return fail(
                Exit::Usage,
                "internal error: a new session was committed before create",
            );
        }
        if user.role != "user" || assistant.role != "assistant" {
            return fail(
                Exit::Usage,
                "a session exchange must contain one user and one assistant message",
            );
        }
        let mut updated = self.data.clone();
        updated.history.push(user.clone());
        updated.history.push(assistant.clone());
        let serialized = serialize(&updated);
        if serialized.len() > MAX_SESSION_BYTES {
            return fail(
                Exit::Config,
                "session exceeds the 128 MiB serialized limit; the previous session is unchanged",
            );
        }
        atomic_write(&self.file, serialized.as_bytes())?;
        self.data = updated;
        self.exists = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
