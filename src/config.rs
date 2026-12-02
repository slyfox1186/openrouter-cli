//! Settings: the `KEY=VALUE` file, its defaults and where state is kept.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::error::{Error, Exit, Result, fail, os_message};
use crate::fsutil::read_private_regular_file;
use crate::types::Privacy;

/// Output budget, reasoning included, when neither OPENROUTER_CLI_MAX_OUTPUT_TOKENS nor
/// --max-output-tokens is given. Fixed rather than each model's catalog maximum: that figure
/// is often a placeholder, and a budget above a provider's per-request limit can switch it
/// into continuation modes this client does not drive.
pub const DEFAULT_MAX_OUTPUT_TOKENS: i64 = 64_000;
pub const DEFAULT_EFFORT: &str = "high";
pub const DEFAULT_PRIVACY: &str = "zdr";

const BASE_URL_KEY: &str = "OPENROUTER_CLI_BASE_URL";
const PRIVACY_KEY: &str = "OPENROUTER_CLI_PRIVACY";
const PLAINTEXT_KEY_NAMES: [&str; 2] = ["OPENROUTER_API_KEY", "OPENROUTER_MANAGEMENT_KEY"];
const BLANK_CHARS: [char; 3] = [' ', '\t', '\r'];

/// A non-empty OPENROUTER_API_KEY or OPENROUTER_MANAGEMENT_KEY assignment found in the settings
/// file. Keys are stored encrypted; this records where a plaintext one still sits so the
/// command can refuse to run. It never holds the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaintextKey {
    pub name: String,
    /// 1-based.
    pub line: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    /// The OPENROUTER_CLI_HOME override; `None` for XDG storage.
    pub home: Option<PathBuf>,
    pub env_file: PathBuf,
    pub state_dir: PathBuf,
    /// `$XDG_STATE_HOME` or `~/.local/state`, then `openrouter-cli/costs.jsonl`.
    pub cost_log: PathBuf,
    pub base_url: String,
    pub app_referer: String,
    pub app_title: String,
    pub app_categories: String,
    pub default_effort: String,
    pub max_output_tokens: i64,
    pub privacy: Privacy,
    pub catalog_ttl_hours: u32,
    pub idle_timeout_seconds: u32,
    pub total_timeout_seconds: u32,
    pub max_file_bytes: usize,
    pub max_input_bytes: usize,
    /// Every plaintext key assignment, duplicates included.
    pub plaintext_keys: Vec<PlaintextKey>,
}

pub type EnvMap = BTreeMap<String, String>;

fn unquote(value: &str) -> &str {
    let bytes = value.as_bytes();
    let quoted = bytes.len() >= 2
        && bytes[0] == bytes[bytes.len() - 1]
        && (bytes[0] == b'"' || bytes[0] == b'\'');
    if quoted {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

fn is_valid_key(key: &str) -> bool {
    let start = |byte: u8| byte.is_ascii_uppercase() || byte == b'_';
    key.bytes().next().is_some_and(start)
        && key.bytes().all(|byte| start(byte) || byte.is_ascii_digit())
}

enum EnvLine<'a> {
    Skip,
    Assignment { key: &'a str, value: &'a str },
    MissingEquals,
    BadKey,
}

fn classify_line(raw: &str) -> EnvLine<'_> {
    let line = raw.trim_matches(BLANK_CHARS);
    if line.is_empty() || line.starts_with('#') {
        return EnvLine::Skip;
    }
    let Some((key, value)) = line.split_once('=') else {
        return EnvLine::MissingEquals;
    };
    let key = key.trim_matches(BLANK_CHARS);
    if !is_valid_key(key) {
        return EnvLine::BadKey;
    }
    EnvLine::Assignment {
        key,
        value: unquote(value.trim_matches(BLANK_CHARS)),
    }
}

/// Parses `KEY=VALUE` lines. Blank lines and lines starting with `#` are ignored; one pair of
/// matching single or double quotes around a value is removed. A malformed line is an error
/// naming the line number, never the value.
pub fn parse_env(text: &str) -> Result<EnvMap> {
    let mut values = EnvMap::new();
    for (index, raw) in text.split('\n').enumerate() {
        match classify_line(raw) {
            EnvLine::Skip => {}
            EnvLine::MissingEquals => {
                return fail(
                    Exit::Config,
                    format!("line {}: expected KEY=VALUE", index + 1),
                );
            }
            EnvLine::BadKey => {
                return fail(
                    Exit::Config,
                    format!("line {}: a key must match [A-Z_][A-Z0-9_]*", index + 1),
                );
            }
            EnvLine::Assignment { key, value } => {
                values.insert(key.to_owned(), value.to_owned());
            }
        }
    }
    Ok(values)
}

/// Every line assigning a non-empty value (after unquoting) to OPENROUTER_API_KEY or
/// OPENROUTER_MANAGEMENT_KEY, in file order. Checked line by line because `parse_env` keeps
/// only the last of duplicate keys, which would hide a plaintext key followed by an empty
/// duplicate.
#[must_use]
pub fn find_plaintext_keys(env_text: &str) -> Vec<PlaintextKey> {
    env_text
        .split('\n')
        .enumerate()
        .filter_map(|(index, raw)| match classify_line(raw) {
            EnvLine::Assignment { key, value }
                if !value.is_empty() && PLAINTEXT_KEY_NAMES.contains(&key) =>
            {
                Some(PlaintextKey {
                    name: key.to_owned(),
                    line: index + 1,
                })
            }
            _ => None,
        })
        .collect()
}

/// A missing key reads as empty, so a copied example file with a blank setting behaves like
/// one without the line.
fn text_setting(env: &EnvMap, key: &str, fallback: &str) -> String {
    match env.get(key) {
        Some(value) if !value.is_empty() => value.clone(),
        _ => fallback.to_owned(),
    }
}

fn positive_setting<T>(env: &EnvMap, key: &str, fallback: T) -> Result<T>
where
    T: FromStr + PartialOrd + From<u8>,
{
    let Some(text) = env.get(key).filter(|text| !text.is_empty()) else {
        return Ok(fallback);
    };
    // `parse` alone would accept a leading plus sign.
    let digits_only = text.bytes().all(|byte| byte.is_ascii_digit());
    match text.parse::<T>() {
        Ok(value) if digits_only && value >= T::from(1) => Ok(value),
        _ => fail(
            Exit::Config,
            format!("{key} must be a positive whole number"),
        ),
    }
}

fn has_control(text: &str) -> bool {
    text.bytes().any(|byte| byte < 32 || byte == 127)
}

/// The host as written and the port text after its colon, if there is a colon. `None` when
/// something other than a port follows the host.
fn split_authority(authority: &str) -> Option<(&str, Option<&str>)> {
    let host_end = if authority.starts_with('[') {
        authority.find(']')? + 1
    } else {
        authority.find(':').unwrap_or(authority.len())
    };
    let (host, rest) = authority.split_at(host_end);
    match rest.strip_prefix(':') {
        Some(port) => Some((host, Some(port))),
        None if rest.is_empty() => Some((host, None)),
        None => None,
    }
}

/// A label that URL parsers read as part of a number: decimal digits, or hexadecimal after
/// "0x".
fn numeric_label(label: &str) -> bool {
    let hex = label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"));
    match hex {
        Some(digits) => digits.bytes().all(|byte| byte.is_ascii_hexdigit()),
        None => !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_digit()),
    }
}

/// The host as the stored URL spells it: a name keeps the case it was written in, an IPv4
/// address must be dotted decimal, and an IPv6 address takes its RFC 5952 form. `None` for a
/// host this client does not accept.
fn canonical_host(host: &str) -> Option<String> {
    if let Some(inner) = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        let address = inner.parse::<Ipv6Addr>().ok()?;
        // Libraries disagree on how to spell a deprecated IPv4-compatible address (::a.b.c.d),
        // so no stored form of one is certain to match what other tools print.
        let segments = address.segments();
        let compatible = segments[..6].iter().all(|&segment| segment == 0) && segments[6] != 0;
        return (!compatible).then(|| format!("[{address}]"));
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return Some(host.to_owned());
    }
    // A name is kept as written, so it may hold only the characters every URL parser leaves
    // alone; percent escapes and other symbols would be decoded or refused differently.
    let plain =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
    // URL parsers read a name ending in a numeric label as an IPv4 address in one of its
    // short or hexadecimal spellings (127.1, 0x7f.1) and disagree on the result.
    let last_label = host
        .trim_end_matches('.')
        .rsplit('.')
        .next()
        .unwrap_or_default();
    let usable = !host.is_empty() && host.bytes().all(plain) && !numeric_label(last_label);
    usable.then(|| host.to_owned())
}

/// True for a path that reaches the server exactly as written: every percent sign starts an
/// escape, and no segment is "." or "..", plain or escaped, which clients resolve differently.
fn stable_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let escapes_complete = bytes.iter().enumerate().all(|(index, byte)| {
        *byte != b'%'
            || bytes
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
    });
    let dot_segment = |segment: &str| {
        let plain = segment.to_ascii_lowercase().replace("%2e", ".");
        plain == "." || plain == ".."
    };
    escapes_complete && !path.split('/').any(dot_segment)
}

/// Plain HTTP is allowed only for the exact loopback hosts used by offline tests. The stored
/// URL is the one written, apart from a lowercase scheme, a plain decimal port, the standard
/// form of an IPv6 address and no trailing slash; anything a client could read in two ways is
/// refused instead of being rewritten.
fn parse_base_url(text: &str) -> Result<String> {
    let invalid = || {
        Error::new(
            Exit::Config,
            format!(
                "{BASE_URL_KEY} requires an HTTPS URL (or exact HTTP localhost/127.0.0.1), \
                 without user information, query or fragment"
            ),
        )
    };
    let rewritten =
        !text.is_ascii() || text.contains([' ', '"', '<', '>', '\\', '^', '`', '{', '}']);
    if has_control(text) || rewritten || text.contains(['?', '#']) {
        return Err(invalid());
    }
    let (scheme, rest) = text.split_once("://").ok_or_else(invalid)?;
    let scheme = scheme.to_ascii_lowercase();
    let (authority, path) = match rest.find('/') {
        Some(0) => return Err(invalid()),
        Some(slash) => rest.split_at(slash),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return Err(invalid());
    }
    let (written_host, written_port) = split_authority(authority).ok_or_else(invalid)?;
    let host = canonical_host(written_host).ok_or_else(invalid)?;
    match scheme.as_str() {
        "https" => {}
        "http" if host == "localhost" || host == "127.0.0.1" => {}
        _ => return Err(invalid()),
    }
    // A port that was written stays, even the scheme's default, in its plain decimal form.
    let port = match written_port {
        None | Some("") => String::new(),
        Some(digits) if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            format!(":{}", digits.parse::<u16>().map_err(|_| invalid())?)
        }
        Some(_) => return Err(invalid()),
    };
    if !stable_path(path) {
        return Err(invalid());
    }
    let normalized = format!("{scheme}://{host}{port}{path}");
    Ok(normalized.trim_end_matches('/').to_owned())
}

fn parse_privacy(value: &str) -> Result<Privacy> {
    match value {
        "zdr" => Ok(Privacy::Zdr),
        "no-training" => Ok(Privacy::NoTraining),
        _ => fail(
            Exit::Config,
            format!(r#"{PRIVACY_KEY} must be "zdr" or "no-training""#),
        ),
    }
}

fn config_from_env(env: &EnvMap) -> Result<Config> {
    let base_url = parse_base_url(&text_setting(
        env,
        BASE_URL_KEY,
        "https://openrouter.ai/api/v1",
    ))?;
    let privacy = parse_privacy(&text_setting(env, PRIVACY_KEY, DEFAULT_PRIVACY))?;
    let app_referer = text_setting(env, "OPENROUTER_CLI_APP_REFERER", "");
    let app_title = text_setting(env, "OPENROUTER_CLI_APP_TITLE", "openrouter-cli");
    let app_categories = text_setting(env, "OPENROUTER_CLI_APP_CATEGORIES", "cli-agent");
    if has_control(&app_referer) || has_control(&app_title) || has_control(&app_categories) {
        return fail(
            Exit::Config,
            "configured HTTP headers must not contain control characters",
        );
    }
    Ok(Config {
        base_url,
        privacy,
        app_referer,
        app_title,
        app_categories,
        default_effort: text_setting(env, "OPENROUTER_CLI_DEFAULT_EFFORT", DEFAULT_EFFORT),
        max_output_tokens: positive_setting(
            env,
            "OPENROUTER_CLI_MAX_OUTPUT_TOKENS",
            DEFAULT_MAX_OUTPUT_TOKENS,
        )?,
        catalog_ttl_hours: positive_setting::<i32>(env, "OPENROUTER_CLI_CATALOG_TTL_HOURS", 24)?
            .unsigned_abs(),
        idle_timeout_seconds: positive_setting::<i32>(
            env,
            "OPENROUTER_CLI_IDLE_TIMEOUT_SECONDS",
            300,
        )?
        .unsigned_abs(),
        total_timeout_seconds: positive_setting::<i32>(
            env,
            "OPENROUTER_CLI_TOTAL_TIMEOUT_SECONDS",
            3_600,
        )?
        .unsigned_abs(),
        max_file_bytes: positive_setting(env, "OPENROUTER_CLI_MAX_FILE_BYTES", 1_048_576_usize)?,
        max_input_bytes: positive_setting(env, "OPENROUTER_CLI_MAX_INPUT_BYTES", 4_194_304_usize)?,
        ..Config::default()
    })
}

/// Swapping the file between these checks and the read needs write access to its directory,
/// which already gives control of this configuration; the read still rechecks ownership and
/// mode on the descriptor. A missing file reads as empty, so every setting takes its default.
fn read_settings_file(path: &Path) -> Result<String> {
    let shown = path.display();
    let info = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => {
            return fail(
                Exit::Config,
                format!("cannot inspect {shown}: {}", os_message(&error)),
            );
        }
    };
    if info.file_type().is_symlink() {
        return fail(
            Exit::Config,
            format!("{shown} is a symlink; replace it with a regular file (mode 600)"),
        );
    }
    if !info.is_file() {
        return fail(Exit::Config, format!("{shown} is not a regular file"));
    }
    if info.permissions().mode() & 0o077 != 0 {
        return fail(
            Exit::Config,
            format!("{shown} is accessible to group or others; run `chmod 600 {shown}`"),
        );
    }
    if info.uid() != nix::unistd::geteuid().as_raw() {
        return fail(
            Exit::Config,
            format!(
                "{shown} is not owned by the current user; recreate it as yourself with mode 600"
            ),
        );
    }
    let bytes = read_private_regular_file(path, usize::MAX, false)?;
    String::from_utf8(bytes)
        .map_err(|_| Error::new(Exit::Config, format!("{shown} is not valid UTF-8 text")))
}

/// The OPENROUTER_CLI_HOME override, or `None` for XDG defaults.
#[must_use]
pub fn default_home() -> Option<PathBuf> {
    std::env::var_os("OPENROUTER_CLI_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Loads the XDG `config.env`, or `home/.env` for the legacy override. Missing settings use
/// defaults without creating directories. An existing file must be owned by the user with no
/// group or other permission bits, and every setting must be valid (`Exit::Config` naming the
/// path otherwise). Plaintext key assignments are reported in `Config::plaintext_keys`, not
/// rejected here; the caller decides which credential-recovery commands may proceed.
/// `user_home` is HOME; a relative or empty XDG path uses the corresponding HOME fallback.
pub fn load_config(
    home: Option<&Path>,
    user_home: &Path,
    xdg_state_home: &Path,
    xdg_config_home: &Path,
) -> Result<Config> {
    // An empty override means none, as an unset variable does.
    let home = home.filter(|home| !home.as_os_str().is_empty());
    if home.is_some_and(Path::is_relative) {
        return fail(Exit::Config, "OPENROUTER_CLI_HOME must be an absolute path");
    }
    let state_root = if xdg_state_home.is_absolute() {
        xdg_state_home.to_owned()
    } else {
        user_home.join(".local").join("state")
    };
    let config_root = if xdg_config_home.is_absolute() {
        xdg_config_home.to_owned()
    } else {
        user_home.join(".config")
    };
    if !state_root.is_absolute() || (home.is_none() && !config_root.is_absolute()) {
        return fail(
            Exit::Config,
            "HOME must be an absolute path when XDG storage needs a fallback",
        );
    }
    let env_file = match home {
        Some(home) => home.join(".env"),
        None => config_root.join("openrouter-cli").join("config.env"),
    };
    let text = read_settings_file(&env_file)?;
    let mut config = parse_env(&text)
        .and_then(|env| config_from_env(&env))
        .map_err(|error| {
            Error::new(
                error.code,
                format!("{}: {}", env_file.display(), error.message),
            )
        })?;
    config.state_dir = match home {
        Some(home) => home.join("state"),
        None => state_root.join("openrouter-cli"),
    };
    config.cost_log = state_root.join("openrouter-cli").join("costs.jsonl");
    config.home = home.map(Path::to_owned);
    config.plaintext_keys = find_plaintext_keys(&text);
    config.env_file = env_file;
    Ok(config)
}

#[cfg(test)]
mod tests;
