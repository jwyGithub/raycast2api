//! Recover Anthropic cache writes from the resolved model's prices and the upstream bill.
use super::wire::RaycastRawModel;
use crate::core::usage::Usage;
use crate::key::wire::{parse_units, usage_units};
use serde_json::Value;

pub(super) fn usd_nanos(value: &Value) -> Option<i64> {
    match value.as_str() {
        Some(s) => parse_units(s),
        None => usage_units(value),
    }
}

/// Nanodollars per million tokens, as quoted by the Raycast model catalog.
#[derive(Clone, Copy)]
pub(crate) struct CachePricing {
    input: i64,
    read: Option<i64>,
}

impl CachePricing {
    pub(crate) fn from_model(model: &RaycastRawModel) -> Option<Self> {
        if model.provider != "anthropic" {
            return None;
        }
        let pricing = model.extra.get("pricing")?;
        let input = usd_nanos(pricing.get("input_per_million_usd")?)?;
        let read = pricing
            .get("cached_input_per_million_usd")
            .and_then(usd_nanos)
            .filter(|&price| price > 0 && price < input);
        (input > 0).then_some(Self { input, read })
    }

    pub(super) fn write_tokens(self, usage: &Usage, cost: i64) -> Option<u32> {
        let uncached = usage.input_tokens.checked_sub(usage.cached_tokens)?;
        let read = if usage.cached_tokens == 0 {
            0
        } else {
            self.read?
        };
        let input = i128::from(self.input);
        let baseline =
            i128::from(uncached) * input + i128::from(usage.cached_tokens) * i128::from(read);
        // shortcut: assume the default 5-minute premium of 1/4 until Raycast reports TTLs or writes.
        let premium = (i128::from(cost) * 1_000_000 - baseline) * 4;
        if premium % input != 0 {
            return None;
        }
        let writes = u32::try_from(premium / input).ok()?;
        (writes <= uncached).then_some(writes)
    }
}
