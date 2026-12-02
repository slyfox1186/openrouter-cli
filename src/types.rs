//! Small value types shared across modules.

/// How strictly a request limits what providers may keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Privacy {
    #[default]
    Zdr,
    NoTraining,
}

impl Privacy {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zdr => "zdr",
            Self::NoTraining => "no-training",
        }
    }
}

/// One chat message as it is sent and as a session stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: String,
    pub content: String,
}

/// Token counts and charge reported by OpenRouter. Every field is optional because the API
/// marks them nullable or omits them; an absent cost means unknown, never zero.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Usage {
    pub prompt_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub cost: Option<f64>,
}

/// The same recovery identifier is accepted from headers, stream chunks and stored records.
#[must_use]
pub fn valid_generation_id(value: &str) -> bool {
    const MAX_ID_LENGTH: usize = 256;
    !value.is_empty()
        && value.len() <= MAX_ID_LENGTH
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}
