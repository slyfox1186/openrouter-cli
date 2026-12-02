//! Plaintext key material that is wiped when it is released.

use zeroize::Zeroize;

/// Owns a key and overwrites it on drop, so no key outlives its use in freed heap memory.
/// Not `Clone`: `duplicate` makes the one explicit copy. `Debug` never prints the value.
#[derive(Default)]
pub struct SecretString {
    value: String,
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

impl SecretString {
    #[must_use]
    pub const fn new(value: String) -> Self {
        Self { value }
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.value
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    #[must_use]
    pub fn duplicate(&self) -> Self {
        Self {
            value: self.value.clone(),
        }
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretString(..)")
    }
}

/// A key goes into an Authorization header, so it must be printable ASCII with no spaces: a
/// CR, LF or NUL would split or cut the header.
#[must_use]
pub fn valid_key_text(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

/// OpenRouter keys start with `sk-or-`; anything else is not a key OpenRouter issued.
#[must_use]
pub fn looks_like_openrouter_key(text: &str) -> bool {
    text.starts_with("sk-or-")
}
