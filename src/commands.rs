//! Helpers shared by every command: where the inference key comes from and the guard against
//! keys left in the settings file.

use std::os::unix::ffi::OsStringExt;

use zeroize::Zeroizing;

use crate::config::Config;
use crate::credentials::{KeyKind, find_creds_tool, key_stored, load_key};
use crate::error::{Exit, Result, fail};
use crate::secret::{SecretString, looks_like_openrouter_key, valid_key_text};
use crate::term::diagnostic;

/// Read only when no API key is stored, so a stored key always wins.
pub const API_KEY_VARIABLE: &str = "OPENROUTER_API_KEY";

pub fn load_stored_key(config: &Config, kind: KeyKind) -> Result<SecretString> {
    load_key(&find_creds_tool()?, &config.state_dir, kind)
}

/// True when questions use the key in the environment: no API key is stored and the variable
/// is set.
pub fn uses_environment_key(config: &Config) -> Result<bool> {
    let stored = key_stored(&config.state_dir, KeyKind::Inference)?;
    Ok(!stored && !environment_key().is_empty())
}

/// The key in the environment, empty when the variable is unset. The copy read from the
/// environment is wiped; bytes that are not UTF-8 become U+FFFD, so a malformed key is
/// refused as one instead of being ignored.
fn environment_key() -> SecretString {
    let Some(value) = std::env::var_os(API_KEY_VARIABLE) else {
        return SecretString::default();
    };
    let bytes = Zeroizing::new(value.into_vec());
    SecretString::new(String::from_utf8_lossy(&bytes).into_owned())
}

/// The stored API key, or the environment's when none is stored.
pub fn load_inference_key(config: &Config) -> Result<SecretString> {
    if !uses_environment_key(config)? {
        return load_stored_key(config, KeyKind::Inference);
    }
    let key = environment_key();
    if !looks_like_openrouter_key(key.expose()) || !valid_key_text(key.expose()) {
        return fail(
            Exit::Config,
            format!(
                "{API_KEY_VARIABLE} is not an OpenRouter key; it must start with sk-or- and \
                 contain no spaces or control characters"
            ),
        );
    }
    Ok(key)
}

/// Names each plaintext key line in the settings file; true when there is at least one.
pub fn warn_plaintext_keys(config: &Config) -> bool {
    for found in &config.plaintext_keys {
        let management = found.name == "OPENROUTER_MANAGEMENT_KEY";
        diagnostic(&format!(
            "openrouter-cli: {} line {} still holds {} in plain text; store it with \
             `openrouter-cli auth set{}` and then delete that line",
            config.env_file.display(),
            found.line,
            found.name,
            if management { " --management" } else { "" }
        ));
    }
    !config.plaintext_keys.is_empty()
}
