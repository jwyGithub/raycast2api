//! 一次请求（包括压缩和重试）共用一份有序的内容过滤规则。
mod store;
#[cfg(test)]
#[path = "../../tests/unit/filter.rs"]
mod tests;

use crate::error::GatewayError;
use sha2::{Digest, Sha256};
use std::sync::Arc;
pub(crate) use store::{CreateRule, FilterStore, Rule, UpdateRule};

pub(crate) type Snapshot = Option<Arc<Filters>>;

#[derive(Debug)]
pub(crate) struct Filters {
    rules: Vec<(String, String)>,
    pub fingerprint: [u8; 32],
}

impl Filters {
    fn snapshot(rows: &[Rule]) -> Snapshot {
        let rules: Vec<_> = rows
            .iter()
            .filter(|r| r.enabled)
            .map(|r| (r.match_text.clone(), r.replace_text.clone()))
            .collect();
        if rules.is_empty() {
            return None;
        }
        let mut hash = Sha256::new();
        for (from, to) in &rules {
            for text in [from, to] {
                hash.update((text.len() as u64).to_le_bytes());
                hash.update(text.as_bytes());
            }
        }
        Some(Arc::new(Self {
            rules,
            fingerprint: hash.finalize().into(),
        }))
    }

    pub fn apply<'a>(
        &self,
        fields: impl IntoIterator<Item = &'a mut String>,
    ) -> Result<(), GatewayError> {
        // 先计算增量再分配，限制连锁替换造成的内存放大，不限制原文长度。
        let mut growth_left = 8 * 1024 * 1024usize;
        for text in fields {
            for (from, to) in &self.rules {
                if from == to || !text.contains(from) {
                    continue;
                }
                if to.len() > from.len() {
                    let growth = text
                        .matches(from)
                        .count()
                        .saturating_mul(to.len() - from.len());
                    growth_left = growth_left.checked_sub(growth).ok_or_else(|| {
                        GatewayError::BadRequest(
                            "内容过滤累计扩展超过 8 MiB，请检查替换规则".into(),
                        )
                    })?;
                }
                *text = text.replace(from, to);
            }
        }
        Ok(())
    }
}
