//! `login`, `auth set` and `logout`: the only commands that create or remove a stored key.

use std::io::IsTerminal;

use nix::sys::termios::{LocalFlags, SetArg, Termios, tcgetattr, tcsetattr};
use zeroize::{Zeroize, Zeroizing};

use crate::account::{parse_key_status, provider_reason};
use crate::auth::{authorization_url, exchange_body, login_key_label, new_pkce, parse_exchange};
use crate::commands::warn_plaintext_keys;
use crate::config::Config;
use crate::credentials::{
    CredsTool, KeyKind, StoreOutcome, credential_file, encrypt_key, find_creds_tool, key_stored,
    remove_keys, store_key,
};
use crate::error::{Error, Exit, Result, fail};
use crate::fsutil::read_input;
use crate::http::{Auth, GetOptions, Http, HttpKeys, http_success};
use crate::secret::{SecretString, looks_like_openrouter_key, valid_key_text};
use crate::term::{
    Stream, diagnostic, display_metadata, host_name, paint, report, stream_color, write_stderr,
    write_stdout,
};

const HTTP_UNAUTHORIZED: u16 = 401;
const MAX_KEY_INPUT_BYTES: usize = 4096;
const BLANK: &[u8] = b" \t\r\n";
const REVOKE_HINT: &str =
    "the key stays valid at OpenRouter until you revoke it at https://openrouter.ai/settings/keys";

// The help pages use the same codes for the same roles.
const SGR_STRONG: &str = "1";
const SGR_LITERAL: &str = "1;36";
const SGR_LABEL: &str = "36";
const SGR_QUIET: &str = "2";
const SGR_SUCCESS: &str = "1;32";

const fn kind_label(kind: KeyKind) -> &'static str {
    match kind {
        KeyKind::Management => "Management key",
        KeyKind::Inference => "API key",
    }
}

const fn set_command(kind: KeyKind) -> &'static str {
    match kind {
        KeyKind::Management => "openrouter-cli auth set --management",
        KeyKind::Inference => "openrouter-cli auth set",
    }
}

/// Trimming in place keeps the key in one buffer, which is wiped in full (up to its capacity)
/// when released, so no stray copy is left in freed memory.
fn trim_in_place(text: &mut Vec<u8>) {
    let end = text
        .iter()
        .rposition(|byte| !BLANK.contains(byte))
        .map_or(0, |last| last + 1);
    text.truncate(end);
    let start = text
        .iter()
        .position(|byte| !BLANK.contains(byte))
        .unwrap_or(0);
    text.drain(..start);
}

/// Asks OpenRouter what kind of key this is; a readable /credits reply would not prove the
/// key type, so the key's own record decides.
fn verify_key(config: &Config, kind: KeyKind, key: &SecretString) -> Result<()> {
    let (keys, auth) = match kind {
        KeyKind::Inference => (
            HttpKeys {
                inference: key.duplicate(),
                ..HttpKeys::default()
            },
            Auth::Inference,
        ),
        KeyKind::Management => (
            HttpKeys {
                management: key.duplicate(),
                ..HttpKeys::default()
            },
            Auth::Management,
        ),
    };
    let response = Http::new(config, keys).fetch("/key", GetOptions::with_auth(auth))?;
    if !http_success(response.status) {
        let status = match provider_reason(&response.body) {
            Some(reason) => format!("HTTP {}: {reason}", response.status),
            None => format!("HTTP {}", response.status),
        };
        let label = kind_label(kind);
        return fail(
            Exit::Api,
            if response.status == HTTP_UNAUTHORIZED {
                format!("OpenRouter rejected this {label} ({status}); nothing was stored")
            } else {
                format!(
                    "OpenRouter answered {status} while checking the {label}; nothing was stored"
                )
            },
        );
    }
    let is_management = parse_key_status(&response.body)?.is_management_key;
    match (kind, is_management) {
        (KeyKind::Inference, true) => fail(
            Exit::Usage,
            "this is a Management key; store it with `openrouter-cli auth set --management`",
        ),
        (KeyKind::Management, false) => fail(
            Exit::Usage,
            "this is an API key, not a Management key; store it with `openrouter-cli auth set`",
        ),
        _ => Ok(()),
    }
}

fn warn_if_not_durable(kind: KeyKind, outcome: StoreOutcome, repeat_command: &str) {
    if !outcome.durable {
        diagnostic(&format!(
            "openrouter-cli: warning: the {} is stored and working, but the directory sync \
             failed, so its survival of a power loss is unconfirmed; after a restart run \
             `openrouter-cli status` and repeat `{repeat_command}` if it is gone",
            kind_label(kind)
        ));
    }
}

/// Clears ECHO for its lifetime so a pasted key never appears on screen; TCSAFLUSH also
/// discards anything typed before the prompt.
struct HiddenTerminal {
    saved: Termios,
}

impl HiddenTerminal {
    fn new() -> Option<Self> {
        let stdin = std::io::stdin();
        let saved = tcgetattr(&stdin).ok()?;
        let mut hidden = saved.clone();
        hidden.local_flags.remove(LocalFlags::ECHO);
        tcsetattr(&stdin, SetArg::TCSAFLUSH, &hidden).ok()?;
        Some(Self { saved })
    }
}

impl Drop for HiddenTerminal {
    fn drop(&mut self) {
        let _ = tcsetattr(std::io::stdin(), SetArg::TCSAFLUSH, &self.saved);
    }
}

/// Echo goes off before the prompt appears, so a key pasted the moment the prompt shows is
/// never echoed.
fn read_hidden_line(kind: KeyKind) -> Result<Vec<u8>> {
    let Some(_hidden) = HiddenTerminal::new() else {
        return fail(
            Exit::Config,
            "cannot turn off terminal echo; pipe the key on standard input instead",
        );
    };
    let prompt = format!(
        "Paste the OpenRouter {} (input is hidden): ",
        kind_label(kind)
    );
    if !write_stderr(&prompt) {
        return fail(Exit::Config, "cannot write the key prompt");
    }
    let read = read_input(MAX_KEY_INPUT_BYTES, true);
    write_stderr("\n");
    read
}

fn read_key(kind: KeyKind) -> Result<SecretString> {
    let mut text = if std::io::stdin().is_terminal() {
        read_hidden_line(kind)?
    } else {
        read_input(MAX_KEY_INPUT_BYTES, false)?
    };
    trim_in_place(&mut text);
    // The conversion keeps the buffer, so the key still exists only once.
    let text = match String::from_utf8(text) {
        Ok(text) => SecretString::new(text),
        Err(error) => {
            error.into_bytes().zeroize();
            return fail(Exit::Usage, "the key contains spaces or control characters");
        }
    };
    if text.is_empty() {
        return fail(Exit::Usage, "no key was given");
    }
    if !looks_like_openrouter_key(text.expose()) {
        return fail(Exit::Usage, "an OpenRouter key starts with sk-or-");
    }
    if !valid_key_text(text.expose()) {
        return fail(Exit::Usage, "the key contains spaces or control characters");
    }
    Ok(text)
}

/// The text of a pasted code, with a replacement character for each run of bytes that is not
/// UTF-8. Valid input keeps its buffer; otherwise the text gets room for the longest possible
/// result up front and the bytes are wiped, so no stray copy of the code is left behind.
fn code_text(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            let bytes = Zeroizing::new(error.into_bytes());
            let longest = bytes.len() * char::REPLACEMENT_CHARACTER.len_utf8();
            let mut text = String::with_capacity(longest);
            for chunk in bytes.utf8_chunks() {
                text.push_str(chunk.valid());
                if !chunk.invalid().is_empty() {
                    text.push(char::REPLACEMENT_CHARACTER);
                }
            }
            text
        }
    }
}

fn read_code() -> Result<SecretString> {
    let mut code = read_input(MAX_KEY_INPUT_BYTES, true)?;
    trim_in_place(&mut code);
    let code = SecretString::new(code_text(code));
    if code.is_empty() {
        return fail(
            Exit::Usage,
            "no code was pasted; run `openrouter-cli login` again",
        );
    }
    Ok(code)
}

fn login_heading(color: bool) -> String {
    format!(
        "{}\n\n  {} Open this link in a browser. Over SSH, a browser on any computer works.\n\n",
        paint(SGR_STRONG, "Sign in to OpenRouter", color),
        paint(SGR_STRONG, "1.", color)
    )
}

/// Ends with the prompt, without a newline, so the pasted code lands on the prompt's line.
fn login_steps_and_prompt(color: bool) -> String {
    format!(
        "\n  {} Sign in to your OpenRouter account and approve access.\n  {} Copy the code the \
         browser shows you, then come back to this terminal.\n\n{} ",
        paint(SGR_STRONG, "2.", color),
        paint(SGR_STRONG, "3.", color),
        paint(SGR_STRONG, "Paste the code here, then press Enter:", color)
    )
}

/// The key name and the path are shown on their own short rows so neither wraps mid-sentence.
fn login_success(label: &str, file: &str, color: bool) -> String {
    format!(
        "\n{} Your new API key is stored encrypted.\n\n  {}  {}\n  {}  {}\n\nNext: {}\n",
        paint(SGR_SUCCESS, "Signed in to OpenRouter.", color),
        paint(SGR_LABEL, "Name", color),
        display_metadata(label),
        paint(SGR_LABEL, "File", color),
        display_metadata(file),
        paint(SGR_LITERAL, "openrouter-cli status", color)
    )
}

/// After the exchange request is sent, OpenRouter may hold a key this process never stored.
fn print_minted_key_hint(label: &str, certainly_created: bool) {
    diagnostic(&format!(
        "openrouter-cli: OpenRouter {} the key '{label}'; if https://openrouter.ai/settings/keys \
         lists it, revoke it",
        if certainly_created {
            "created"
        } else {
            "may have created"
        }
    ));
}

/// Checks that run before any input is read, so nobody pastes a key or signs in only to be
/// told it cannot be stored. `store_key` repeats the stored-key check under its lock.
fn precheck_store(config: &Config, kind: KeyKind, replace: bool) -> Result<CredsTool> {
    let tool = find_creds_tool()?;
    if key_stored(&config.state_dir, kind)? && !replace {
        let what = match kind {
            KeyKind::Management => "a Management key",
            KeyKind::Inference => "an API key",
        };
        return fail(
            Exit::Refused,
            format!("{what} is already stored; pass --replace"),
        );
    }
    Ok(tool)
}

pub fn cmd_login(config: &Config, replace: bool) -> i32 {
    let tool = match precheck_store(config, KeyKind::Inference, replace) {
        Ok(tool) => tool,
        Err(error) => return report(&error),
    };
    // Signing in creates a key at OpenRouter, so a system that cannot encrypt it stops here.
    let probe = SecretString::new("probe".to_owned());
    if let Err(mut error) = encrypt_key(&tool, KeyKind::Inference, &probe) {
        if error.code != Exit::Interrupted {
            error.message.push_str(
                "; login needs systemd 256 or newer to save a key; without it, set \
                 OPENROUTER_API_KEY instead",
            );
        }
        return report(&error);
    }
    let pkce = match new_pkce() {
        Ok(pkce) => pkce,
        Err(error) => return report(&error),
    };
    let label = login_key_label(&host_name(), &pkce.challenge);
    let color = stream_color(Stream::Stderr);
    write_stderr(&login_heading(color));
    // The link is the only thing on stdout, so a script can capture it.
    let link = paint(
        SGR_LITERAL,
        &authorization_url(&pkce.challenge, &label),
        stream_color(Stream::Stdout),
    );
    if !write_stdout(&format!("{link}\n")) {
        return report(&Error::new(Exit::Config, "cannot write to standard output"));
    }
    if !write_stderr(&login_steps_and_prompt(color)) {
        return report(&Error::new(Exit::Config, "cannot write the login prompt"));
    }

    let code = read_code();
    write_stderr("\n");
    let code = match code {
        Ok(code) => code,
        Err(error) => return report(&error),
    };
    write_stderr(&format!(
        "{}\n",
        paint(SGR_QUIET, "Completing sign-in with OpenRouter...", color)
    ));
    // OpenRouter's OAuth guide sends the exchange without an Authorization header, while the
    // generated API reference lists bearer security for it; this follows the guide.
    let http = Http::new(config, HttpKeys::default());
    let response = http.post_json(
        "/auth/keys",
        exchange_body(code.expose(), &pkce.verifier),
        Auth::None,
    );
    drop(code);
    let key = match response {
        Ok(body) => parse_exchange(&body),
        Err(error) => {
            let status = report(&error);
            // Exit::Config here means the request was never sent (no usable configuration);
            // every other failure, interruption included, may have happened after OpenRouter
            // minted a key.
            if error.code != Exit::Config {
                print_minted_key_hint(&label, false);
            }
            return status;
        }
    };
    let key = match key {
        Ok(key) => key,
        Err(error) => {
            let status = report(&error);
            print_minted_key_hint(&label, false);
            return status;
        }
    };

    let verify = |key: &SecretString| verify_key(config, KeyKind::Inference, key);
    match store_key(
        &tool,
        &config.state_dir,
        KeyKind::Inference,
        &key,
        replace,
        &verify,
    ) {
        Ok(stored) => warn_if_not_durable(KeyKind::Inference, stored, "openrouter-cli login"),
        Err(error) => {
            let status = report(&error);
            print_minted_key_hint(&label, true);
            return status;
        }
    }
    let file = credential_file(&config.state_dir, KeyKind::Inference);
    write_stderr(&login_success(&label, &file.display().to_string(), color));
    warn_plaintext_keys(config);
    Exit::Ok.code()
}

pub fn cmd_auth_set(config: &Config, management: bool, replace: bool) -> i32 {
    let kind = if management {
        KeyKind::Management
    } else {
        KeyKind::Inference
    };
    let stored = precheck_store(config, kind, replace).and_then(|tool| {
        let key = read_key(kind)?;
        let verify = |key: &SecretString| verify_key(config, kind, key);
        store_key(&tool, &config.state_dir, kind, &key, replace, &verify)
    });
    match stored {
        Ok(stored) => warn_if_not_durable(kind, stored, set_command(kind)),
        Err(error) => return report(&error),
    }
    diagnostic(&format!(
        "openrouter-cli: the {} is stored encrypted in {}",
        kind_label(kind),
        credential_file(&config.state_dir, kind).display()
    ));
    warn_plaintext_keys(config);
    Exit::Ok.code()
}

pub fn cmd_logout(config: &Config, management_only: bool) -> i32 {
    let removed = match remove_keys(&config.state_dir, !management_only) {
        Ok(removed) => removed,
        Err(error) => return report(&error),
    };
    for kind in &removed {
        diagnostic(&format!(
            "openrouter-cli: removed the stored {}",
            kind_label(*kind)
        ));
    }
    if removed.is_empty() {
        diagnostic("openrouter-cli: already logged out");
    }
    diagnostic(&format!("openrouter-cli: {REVOKE_HINT}"));
    warn_plaintext_keys(config);
    Exit::Ok.code()
}

#[cfg(test)]
mod tests;
