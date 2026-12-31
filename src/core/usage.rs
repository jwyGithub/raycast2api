//! Canonical token-usage accounting, provider- and protocol-agnostic.
//!
//! Input includes both cache reads and writes. Messages splits these out,
//! while the OpenAI adapters report the inclusive count.

/// Token counts for one completion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Prompt/input tokens consumed.
    pub input_tokens: u32,
    /// Completion/output tokens produced.
    pub output_tokens: u32,
    /// Portion of the input that hit the provider cache.
    pub cached_tokens: u32,
    /// Cache writes inferred from the input bill, zero when unknown.
    pub cache_write_tokens: u32,
}

impl Usage {
    /// True when every count is zero — a finish frame that arrived without
    /// token accounting (usage may ride on a later frame; see the stream
    /// layer's held-finish logic).
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}
