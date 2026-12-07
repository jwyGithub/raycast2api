//! Canonical token-usage accounting, provider- and protocol-agnostic.
//!
//! Raycast reports `input_tokens` / `output_tokens` / `cached_tokens`; outbound
//! adapters (⑤) translate these into each protocol's field names (Anthropic
//! keeps the names; the OpenAI families rename to `prompt_tokens` /
//! `completion_tokens` with `prompt_tokens_details.cached_tokens`).

/// Token counts for one completion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Prompt/input tokens consumed.
    pub input_tokens: u32,
    /// Completion/output tokens produced.
    pub output_tokens: u32,
    /// Portion of the input that hit the provider cache.
    pub cached_tokens: u32,
}

impl Usage {
    /// True when every count is zero — a finish frame that arrived without
    /// token accounting (usage may ride on a later frame; see the stream
    /// layer's held-finish logic).
    pub fn is_empty(&self) -> bool {
        self.input_tokens == 0 && self.output_tokens == 0 && self.cached_tokens == 0
    }
}
