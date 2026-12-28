//! 入站协议校验和推理预算映射。

pub(super) const MAX_IMAGE_PROMPT_CHARS: usize = 32_000;

pub(super) const MEDIUM_THINKING_BUDGET: u32 = 4_000;
pub(super) const HIGH_THINKING_BUDGET: u32 = 16_000;
pub(super) const XHIGH_THINKING_BUDGET: u32 = 32_000;
