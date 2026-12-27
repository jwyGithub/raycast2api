//! The marker that identifies a compaction summary in a conversation.
//!
//! Compaction replaces part of the history with a summary message that starts
//! with a fixed prefix. Two otherwise unrelated places need to recognise such
//! a message, which is why the prefix lives in the protocol- and
//! provider-agnostic core rather than with either of them:
//!
//! * the server's auto-compaction, which produces summaries and must tell
//!   them apart from ordinary user messages;
//! * the Raycast layer, which must not generate a chat title from a summary.
//!
//! The wording follows Codex's `SUMMARY_PREFIX`, so summaries a client
//! produced itself are recognised as well.

/// The fixed prefix marking a compaction summary.
pub const SUMMARY_PREFIX: &str = "Another language model started to solve this problem and produced a summary of its thinking process. You also have access to the state of the tools that were used by that language model. Use this to build on the work that has already been done and avoid duplicating work. Here is the summary produced by the other language model, use the information in this summary to assist with your own analysis:";

/// Whether `text` is the body of a compaction summary.
///
/// A summary is the prefix followed by a newline and the summary itself, so a
/// message that is only the prefix does not count.
pub fn is_summary_text(text: &str) -> bool {
    text.strip_prefix(SUMMARY_PREFIX)
        .is_some_and(|rest| rest.starts_with('\n'))
}

#[cfg(test)]
#[path = "../../tests/unit/core/compact.rs"]
mod tests;
