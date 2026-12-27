use super::*;

fn pair(a: &str, b: &str) -> [String; 2] {
    [a.to_owned(), b.to_owned()]
}

#[test]
fn body_rules_replace_matches_in_order_inside_string_values() {
    let rules = vec![
        pair("You are Claude Code", "You are Raycast Agent"),
        // 规则按文本本身匹配:换行、引号不用写成 JSON 转义的形式。
        pair("line\nbreak \"quoted\"", "one line"),
    ];
    let body = r#"{"a":"You are Claude Code","b":"line\nbreak \"quoted\"","c":"x"}"#;
    assert_eq!(
        rewrite_body(&rules, body),
        r#"{"a":"You are Raycast Agent","b":"one line","c":"x"}"#
    );
    // 规则按顺序依次生效:前一条替换出的内容会被后一条继续替换。
    assert_eq!(
        rewrite_body(&[pair("A", "B"), pair("B", "C")], r#"{"a":"A B"}"#),
        r#"{"a":"C C"}"#
    );
    // 替换内容留空表示删除命中的内容;没有填写请求体内容的规则不生效。
    let rules = vec![pair("", "never used"), pair("Raycast ", "")];
    assert_eq!(
        rewrite_body(&rules, r#"{"a":"Keep Raycast Agent"}"#),
        r#"{"a":"Keep Agent"}"#
    );
    // 没有规则时,请求体原样返回,不复制。
    assert!(matches!(
        rewrite_body(&[], body),
        std::borrow::Cow::Borrowed(_)
    ));
    assert_eq!(rewrite_body(&[], body), body);
}

#[test]
fn body_rules_leave_keys_and_non_string_values_alone_and_never_break_the_json() {
    use std::borrow::Cow;

    // 只替换字符串值:键名、数字、布尔值不会被改写。
    let rules = vec![pair("user", "customer"), pair("1", "2")];
    assert_eq!(
        rewrite_body(&rules, r#"{"user":{"role":"user"},"n":11,"b":true}"#),
        r#"{"user":{"role":"customer"},"n":11,"b":true}"#
    );
    // 匹配内容恰好是转义序列的一部分时,不会把请求体改坏:换行的转义是 `\n`,其中
    // 的 `n` 不算文本里的 `n`。没有被改动的字符串保持原来的写法。
    let rules = vec![pair("n", "N"), pair("é", "e")];
    let body = r#"{"a":"first\nextra","b":"caf\u00e9","c":"ne","d":"\u0041"}"#;
    assert_eq!(
        rewrite_body(&rules, body),
        r#"{"a":"first\nextra","b":"cafe","c":"Ne","d":"\u0041"}"#
    );
    // 替换内容里的引号和换行按 JSON 重新转义。
    assert_eq!(
        rewrite_body(&[pair("x", "\"q\"\n")], r#"{"a":"x"}"#),
        "{\"a\":\"\\\"q\\\"\\n\"}"
    );
    // 没有命中任何内容,或者请求体不是 JSON:原样返回。
    assert!(matches!(
        rewrite_body(&[pair("nothing", "something")], body),
        Cow::Borrowed(_)
    ));
    assert!(matches!(rewrite_body(&rules, "not json"), Cow::Borrowed(_)));
}

#[test]
fn body_rules_that_would_blow_up_the_body_are_skipped_as_a_whole() {
    use std::borrow::Cow;

    // 规则依次叠加会成倍放大请求体(`a` → `aa`):超过上限时一条也不应用。
    let rules = vec![pair("a", "aa"); 16];
    let body = format!(r#"{{"a":"{}"}}"#, "a".repeat(1024));
    assert!(matches!(rewrite_body(&rules, &body), Cow::Borrowed(_)));
    // 没有超过上限时照常替换(这里是原来的 2 倍)。
    let rewritten = rewrite_body(&[pair("a", "aa")], &body);
    assert_eq!(rewritten.len(), body.len() + 1024);
    // 放大没有超过上限的规则照常生效;小请求体另有 64 KiB 的余量。
    let rules = vec![pair("a", "aaaa"); 3];
    assert_eq!(
        rewrite_body(&rules, r#"{"a":"a"}"#),
        format!(r#"{{"a":"{}"}}"#, "a".repeat(64))
    );
}
