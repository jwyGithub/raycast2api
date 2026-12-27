use super::*;

#[test]
fn a_summary_is_the_prefix_followed_by_a_newline_and_a_body() {
    assert!(is_summary_text(&format!(
        "{SUMMARY_PREFIX}\nthe summary body"
    )));
    // The prefix alone is not a summary, and neither is text that merely
    // contains it or starts with something else.
    assert!(!is_summary_text(SUMMARY_PREFIX));
    assert!(!is_summary_text(&format!("quote: {SUMMARY_PREFIX}\nbody")));
    assert!(!is_summary_text("Another language model started to solve"));
}
