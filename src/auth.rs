//! OAuth PKCE for OpenRouter's headless flow
//! (<https://openrouter.ai/docs/guides/overview/auth/oauth>, "Headless Apps").

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;
use zeroize::Zeroize;

use crate::account::parse_json;
use crate::error::{Exit, Result, fail};
use crate::secret::{SecretString, looks_like_openrouter_key, valid_key_text};

// 64 bytes encode to an 86-character verifier, inside RFC 7636's 43 to 128.
const VERIFIER_BYTES: usize = 64;
const LABEL_SUFFIX_LENGTH: usize = 8;
const EXCHANGE_ERROR: &str = "unexpected response from POST /auth/keys";
const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// RFC 4648 section 5 alphabet, no padding.
#[must_use]
pub fn base64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// RFC 3986 percent-encoding: unreserved characters (A-Z a-z 0-9 - . _ ~) kept, every other
/// byte encoded as %XX with uppercase hex.
#[must_use]
pub fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

/// base64url(SHA-256(ASCII bytes of verifier)).
pub fn pkce_challenge(verifier: &str) -> Result<String> {
    Ok(base64url(
        ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref(),
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkce {
    /// base64url of 64 random bytes: 86 characters (RFC 7636: 43 to 128).
    pub verifier: String,
    /// S256
    pub challenge: String,
}

/// A fresh pair for each login attempt; fails closed (`Exit::Config`) when the operating
/// system cannot supply random bytes.
pub fn new_pkce() -> Result<Pkce> {
    let mut random = [0_u8; VERIFIER_BYTES];
    if SystemRandom::new().fill(&mut random).is_err() {
        return fail(Exit::Config, "could not generate random bytes");
    }
    let verifier = base64url(&random);
    random.zeroize();
    let challenge = pkce_challenge(&verifier)?;
    Ok(Pkce {
        verifier,
        challenge,
    })
}

/// "openrouter-cli-on-HOST-XXXXXXXX": the name OpenRouter gives the key this login creates.
/// The suffix is the start of this attempt's PKCE challenge, so a hint to revoke a key that a
/// failed login may have created can only ever match that attempt's key, never an older
/// working one. Whitespace in the host name becomes a dash, so the label is one word wherever
/// OpenRouter lists it.
#[must_use]
pub fn login_key_label(host: &str, challenge: &str) -> String {
    let suffix = &challenge[..challenge.floor_char_boundary(LABEL_SUFFIX_LENGTH)];
    let whitespace = [' ', '\t', '\n', '\r', '\x0c', '\x0b'];
    format!("openrouter-cli-on-{host}-{suffix}").replace(whitespace, "-")
}

/// https://openrouter.ai/auth?code_challenge=C&code_challenge_method=S256&key_label=L with
/// every query value percent-encoded and no callback_url, so the page shows the code to paste
/// back.
#[must_use]
pub fn authorization_url(challenge: &str, key_label: &str) -> String {
    format!(
        "https://openrouter.ai/auth?code_challenge={}&code_challenge_method=S256&key_label={}",
        percent_encode(challenge),
        percent_encode(key_label)
    )
}

/// JSON body for POST /auth/keys: code, code_verifier, code_challenge_method "S256".
#[must_use]
pub fn exchange_body(code: &str, verifier: &str) -> String {
    serde_json::json!({
        "code": code,
        "code_verifier": verifier,
        "code_challenge_method": "S256",
    })
    .to_string()
}

/// Parses the exchange response {"key": "...", "user_id": "..."}; `Exit::Api` when the key is
/// missing, not a string, or not a usable OpenRouter key. Error messages never contain the
/// response text.
pub fn parse_exchange(json_text: impl AsRef<[u8]>) -> Result<SecretString> {
    let Some(Value::Object(mut document)) = parse_json(json_text.as_ref()) else {
        return fail(Exit::Api, EXCHANGE_ERROR);
    };
    // Taking the string out of the document hands its buffer to the `SecretString`, so the
    // parsed document keeps no copy of the key.
    let Some(Value::String(mut key)) = document.remove("key") else {
        return fail(Exit::Api, EXCHANGE_ERROR);
    };
    if !looks_like_openrouter_key(&key) || !valid_key_text(&key) {
        key.zeroize();
        return fail(Exit::Api, EXCHANGE_ERROR);
    }
    Ok(SecretString::new(key))
}

#[cfg(test)]
mod tests;
