//! "规则替换":发往 Raycast 之前,对请求体里命中的内容做文本替换。
//!
//! 规则由控制台的系统设置页管理(见 `crate::settings`),默认一条也
//! 没有。每条规则是 [请求体内容, 替换内容],按顺序依次生效:请求体内容为空
//! 的规则不生效;替换内容为空表示删除命中的内容。请求体内容按文本本身
//! 填写,含换行、引号的内容同样有效。
//!
//! 替换在请求签名之前完成,所以签名和实际发出的正文是同一份内容。

use std::borrow::Cow;

/// 对发往 Raycast 的请求体应用"规则替换",按规则顺序依次替换。
///
/// 替换只在 JSON 的字符串值里进行:键名、数字、布尔值,以及请求体其余的写法
/// (键的顺序、转义的形式)都原样保留。查找和替换按文本本身进行,不涉及 JSON
/// 转义,所以替换之后请求体仍然是合法的 JSON。规则依次叠加可能让请求体越来越
/// 大(例如 `a` → `aa`):替换后的文本总量超过原来的 4 倍加 64 KiB 时放弃全部
/// 替换,`body` 原样发出。
///
/// 没有任何生效的规则、`body` 不是 JSON、或者没有任何内容被替换时,返回的仍是
/// 原来的 `body`,不复制。
pub(crate) fn rewrite_body<'a>(rules: &[[String; 2]], body: &'a str) -> Cow<'a, str> {
    if !rules.iter().any(|[match_, _]| !match_.is_empty()) {
        return Cow::Borrowed(body);
    }
    // 只有合法的 JSON 才能按下面的方式找到各个字符串。
    if serde_json::from_str::<serde::de::IgnoredAny>(body).is_err() {
        return Cow::Borrowed(body);
    }
    let limit = body.len().saturating_mul(REWRITE_GROWTH_LIMIT) + REWRITE_SLACK_BYTES;
    match rewrite_json_strings(body, rules, limit) {
        Outcome::Rewritten(rewritten) => Cow::Owned(rewritten),
        Outcome::TooLarge => {
            crate::trace_error!(
                "settings",
                "body rules would grow the request body too much; sending it unchanged"
            );
            Cow::Borrowed(body)
        }
        Outcome::Unchanged => Cow::Borrowed(body),
    }
}

/// 规则替换之后,请求体里所有字符串的总长度最多是原来的多少倍。
const REWRITE_GROWTH_LIMIT: usize = 4;
/// 规则替换之后,请求体里所有字符串的总长度还可以额外多出多少字节。
const REWRITE_SLACK_BYTES: usize = 64 * 1024;

enum Outcome {
    /// 没有任何内容被替换。
    Unchanged,
    Rewritten(String),
    /// 替换后的文本总量超过了上限。
    TooLarge,
}

/// 把 `body`(合法的 JSON)里所有字符串值按 `rules` 依次替换,返回新的请求体。
/// 除被替换的字符串值之外,其余字节原样复制;没有改动的字符串值也保持原来的
/// 写法。替换后的字符串值总量超过 `limit` 字节时返回 [`Outcome::TooLarge`]。
fn rewrite_json_strings(body: &str, rules: &[[String; 2]], limit: usize) -> Outcome {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    let mut changed = false;
    let mut size = 0;
    while let Some(start) = rest.find('"') {
        out.push_str(&rest[..start]);
        // 找到这个字符串的结束引号:反斜杠后面的一个字符不可能是结束引号。
        let token = &rest[start..];
        let mut end = 1;
        loop {
            match token[end..].find(['"', '\\']) {
                Some(offset) if token.as_bytes()[end + offset] == b'"' => {
                    end += offset + 1;
                    break;
                }
                Some(offset) => end += offset + 2,
                None => return Outcome::Unchanged,
            }
        }
        let token = &token[..end];
        rest = &rest[start + end..];
        // 字符串后面(可以隔着空白)紧跟冒号的是键名,不改写。
        if rest.trim_start().starts_with(':') {
            out.push_str(token);
            continue;
        }
        let Ok(mut text) = serde_json::from_str::<String>(token) else {
            out.push_str(token);
            continue;
        };
        let mut matched = false;
        for [match_, replacement] in rules {
            if !match_.is_empty() && text.contains(match_.as_str()) {
                text = text.replace(match_.as_str(), replacement);
                matched = true;
            }
        }
        size += text.len();
        if size > limit {
            return Outcome::TooLarge;
        }
        // 有改动的字符串值按 JSON 重新转义;没有改动的保持原来的写法。
        if matched {
            changed = true;
            out.push_str(&serde_json::Value::String(text).to_string());
        } else {
            out.push_str(token);
        }
    }
    if changed {
        out.push_str(rest);
        Outcome::Rewritten(out)
    } else {
        Outcome::Unchanged
    }
}

#[cfg(test)]
#[path = "../../tests/unit/raycast/body_rules.rs"]
mod tests;
