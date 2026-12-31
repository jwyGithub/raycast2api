//! 一次请求（包括压缩和重试）共用一份有序的内容过滤规则。
mod store;
mod tools;
pub(crate) use tools::ToolAliases;
#[cfg(test)]
#[path = "../../tests/unit/filter.rs"]
mod tests;

use crate::error::GatewayError;
use regex_automata::{PatternID, meta::Regex, util::captures::Captures};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, ops::Range, sync::Arc};
pub(crate) use store::{CreateRule, FilterStore, Rule, UpdateRule};

pub(crate) type Snapshot = Option<Arc<Filters>>;
pub(crate) const MAX_GROWTH: usize = 8 * 1024 * 1024;

/// 日志中按位置统计过滤命中次数时使用的键。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Instructions,
    User,
    Assistant,
    Tool,
    ToolDescription,
    ToolParameters,
    ToolArguments,
    ToolName,
}

/// 仅保存规则元数据，避免将匹配到的原文写入日志列表。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FilterHit {
    pub id: i64,
    pub name: String,
    pub match_mode: String,
    pub count: usize,
    pub scopes: BTreeMap<Scope, usize>,
}

#[derive(Debug)]
struct ActiveRule {
    rule: Rule,
    regex: Option<Regex>,
    references: Vec<(Range<usize>, Option<usize>)>,
}

#[derive(Debug)]
pub(crate) struct Filters {
    rules: Vec<ActiveRule>,
    pub fingerprint: [u8; 32],
}

fn compile(pattern: &str) -> Result<Regex, String> {
    if pattern.len() > 4096 {
        return Err("正则表达式不能超过 4096 字节".into());
    }
    let hir = regex_syntax::parse(pattern).map_err(|e| format!("无效的正则表达式：{e}"))?;
    if hir.properties().minimum_len() == Some(0) {
        return Err("正则表达式不能匹配空文本或零宽位置".into());
    }
    Regex::builder()
        .configure(Regex::config().nfa_size_limit(Some(1024 * 1024)))
        .build_from_hir(&hir)
        .map_err(|e| format!("正则表达式过于复杂：{e}"))
}

impl Filters {
    fn snapshot(rows: &[Rule]) -> Result<Snapshot, String> {
        let mut rules = Vec::new();
        let mut hash = Sha256::new();
        for rule in rows {
            if rule.scopes.0.is_empty() {
                return Err("请至少选择一个作用范围".into());
            }
            // 禁用的规则也必须能通过保存校验。
            let regex = match rule.match_mode.as_str() {
                "literal" => None,
                "regex" => Some(compile(&rule.match_text)?),
                _ => return Err("不支持的匹配模式".into()),
            };
            if !rule.enabled {
                continue;
            }
            for text in [&rule.match_mode, &rule.match_text, &rule.replace_text] {
                hash.update((text.len() as u64).to_le_bytes());
                hash.update(text.as_bytes());
            }
            hash.update(serde_json::to_vec(&rule.scopes).unwrap());
            rules.push(ActiveRule {
                references: regex
                    .as_ref()
                    .map(|re| references(re, &rule.replace_text))
                    .unwrap_or_default(),
                rule: rule.clone(),
                regex,
            });
        }
        Ok((!rules.is_empty()).then(|| {
            Arc::new(Self {
                rules,
                fingerprint: hash.finalize().into(),
            })
        }))
    }

    pub(crate) fn run(&self) -> FilterRun<'_> {
        FilterRun {
            rules: &self.rules,
            hits: vec![None; self.rules.len()],
            growth_left: MAX_GROWTH,
        }
    }

    pub(crate) fn apply<'a>(
        &self,
        fields: impl IntoIterator<Item = (Scope, &'a mut String)>,
    ) -> Result<Vec<FilterHit>, GatewayError> {
        let mut run = self.run();
        for (scope, text) in fields {
            run.text(scope, text)?;
        }
        Ok(run.finish())
    }
}

/// 同一次发送中的所有字段共享命中统计和扩展额度。
pub(crate) struct FilterRun<'a> {
    rules: &'a [ActiveRule],
    hits: Vec<Option<FilterHit>>,
    growth_left: usize,
}

impl FilterRun<'_> {
    fn includes(&self, scope: Scope) -> bool {
        self.rules.iter().any(|r| r.rule.scopes.0.contains(&scope))
    }

    pub(crate) fn finish(self) -> Vec<FilterHit> {
        self.hits.into_iter().flatten().collect()
    }

    pub(crate) fn text(&mut self, scope: Scope, text: &mut String) -> Result<bool, GatewayError> {
        let mut matched = false;
        for (active, hit) in self.rules.iter().zip(&mut self.hits) {
            let rule = &active.rule;
            if !rule.scopes.0.contains(&scope) {
                continue;
            }
            let count = active.replace(text, &mut self.growth_left)?;
            if count == 0 {
                continue;
            }
            matched = true;
            let hit = hit.get_or_insert_with(|| FilterHit {
                id: rule.id,
                name: rule.name.clone(),
                match_mode: rule.match_mode.clone(),
                count: 0,
                scopes: BTreeMap::new(),
            });
            hit.count += count;
            *hit.scopes.entry(scope).or_default() += count;
        }
        Ok(matched)
    }
}

// 保存规则时解析引用。未知引用保留原文，避免把环境变量等误删。
fn references(re: &Regex, replacement: &str) -> Vec<(Range<usize>, Option<usize>)> {
    static TOKEN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\$(?:\$|[0-9]+|[A-Za-z_][A-Za-z_0-9]*|\{[^}]+\})").unwrap()
    });
    TOKEN
        .find_iter(replacement)
        .filter_map(|m| {
            let token = &replacement[m.start() + 1..m.end()];
            if token == "$" {
                return Some((m.range(), None));
            }
            let name = token
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .unwrap_or(token);
            let index = name
                .parse::<usize>()
                .ok()
                .filter(|i| *i < re.captures_len())
                .or_else(|| re.group_info().to_index(PatternID::ZERO, name))?;
            Some((m.range(), Some(index)))
        })
        .collect()
}

fn growth_error() -> GatewayError {
    GatewayError::BadRequest("内容过滤累计扩展超过 8 MiB，请检查替换规则".into())
}

impl ActiveRule {
    fn replace(&self, text: &mut String, growth_left: &mut usize) -> Result<usize, GatewayError> {
        let mut output = String::new();
        let mut last = 0;
        let mut count = 0;
        let mut write =
            |range: Range<usize>, captures: Option<&Captures>| -> Result<(), GatewayError> {
                output.push_str(&text[last..range.start]);
                let replacement = &self.rule.replace_text;
                let mut available = *growth_left + range.len();
                let mut append = |part: &str| -> Result<(), GatewayError> {
                    available = available.checked_sub(part.len()).ok_or_else(growth_error)?;
                    output.push_str(part);
                    Ok(())
                };
                let mut start = 0;
                for (token, group) in &self.references {
                    append(&replacement[start..token.start])?;
                    match group {
                        None => append("$")?,
                        Some(index) => {
                            if let Some(span) = captures.and_then(|c| c.get_group(*index)) {
                                append(&text[span.start..span.end])?;
                            }
                        }
                    }
                    start = token.end;
                }
                append(&replacement[start..])?;
                *growth_left = (*growth_left).min(available);
                last = range.end;
                count += 1;
                Ok(())
            };
        match &self.regex {
            Some(re) if !self.references.is_empty() => {
                for caps in re.captures_iter(text.as_str()) {
                    write(caps.get_match().unwrap().range(), Some(&caps))?;
                }
            }
            Some(re) => {
                for m in re.find_iter(text.as_str()) {
                    write(m.range(), None)?;
                }
            }
            None => {
                for (i, s) in text.match_indices(&self.rule.match_text) {
                    write(i..i + s.len(), None)?;
                }
            }
        }
        if count > 0 {
            output.push_str(&text[last..]);
            *text = output;
        }
        Ok(count)
    }
}
