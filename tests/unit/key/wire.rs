use super::*;

#[test]
fn quota_units_are_exact_and_upstream_units_round_without_overflow() {
    assert_eq!(parse_units("9223372036.854775807"), Some(i64::MAX));
    assert_eq!(format_units(i64::MAX), "9223372036.854775807");
    for invalid in [
        "9223372036.854775808",
        "0.1234567890",
        "1e-1",
        "1.",
        "-0",
        " 1",
    ] {
        assert_eq!(parse_units(invalid), None, "{invalid}");
    }
    let usage = |number: &str| usage_units(&serde_json::from_str(number).unwrap());
    assert_eq!(usage("9223372036.854775807"), Some(i64::MAX));
    assert_eq!(usage("9223372036.854775808"), None);
    assert_eq!(usage("9.1105e-3"), Some(9_110_500));
    assert_eq!(usage("4.99e-10"), Some(0));
    assert_eq!(usage("5e-10"), Some(1));
    assert_eq!(usage("-0.001"), None);
    assert_eq!(usage("1e1000"), None);
}
