//! 会话标题请求的构造与后台发送(`source:"ai_chat_title"`)。
//!
//! 真实 Raycast 客户端在首轮对话流结束后会异步补发一条标题生成请求
//! (2026-12-07 抓包:非流式,`model:"gpt-6-luna"`、`temperature:0`、
//! 单条 `<user_message>` 包裹的用户消息 + 标题指令,`provider:"openai"`,
//! 15s 超时、1 次重试)。网关不发这条请求时,上游看到的行为节奏是
//! "每轮对话恰好 1 次 chat_completions",与真客户端的 2 次不符 ——
//! 这是指纹缺口。本模块按抓包逐字段复刻该请求,后台发送、丢弃响应,
//! 失败静默(标题对网关用户毫无价值,仅为行为对齐)。
pub(crate) use super::constants::TITLE_MODEL;

use super::wire::{RaycastChatRequest, RaycastMessage};
use crate::filter::Scope;
use serde::Serialize;

/// 标题生成指令,逐字节取自真客户端 bundle(`L_a`,2026-12-07 2.15.1)。
pub(crate) const TITLE_PROMPT: &str = "Generate a specific, descriptive title for this chat in 3-6 words. Return only the final title on a single line, with no surrounding quotes, markdown, or punctuation wrapping. Keep it close to the user's original request and use concrete nouns and actions. Keep the concrete identifiers the request or context names, such as pull request and issue numbers (#1234, XRAY-123), channel names, and repository names, instead of generic words like \"inquiry\", \"investigation\", or \"request\". Write it in the same language as the user message when that language can be identified confidently. Otherwise, use English. Do not infer a non-English language from a single ambiguous or misspelled word.";

/// 判断这轮请求是否是"会话首轮"——真客户端只对首轮生成标题(已有
/// 标题就跳过;标题 refine 是另一条链路,涉及链接语境,网关不模拟)。
/// 网关没有会话标题状态,按保守近似:没有任何 assistant/tool 历史且
/// 不含压缩摘要即视为首轮(agent 流量把 AGENTS.md 指令作为额外 user
/// 消息前置,首轮往往是 `[user, user]`,恰好一条 user 的旧判定在
/// 生产流量上永远不触发)。压缩摘要(服务端 auto-compact 或 codex
/// 客户端压缩回放)同样以 user 消息回放且无 assistant 历史,那不是
/// 新会话——排除,否则压缩后的第一次推理会多发一条 title。
pub(crate) fn is_first_turn(request: &RaycastChatRequest) -> bool {
    !request.messages.is_empty()
        && !request.messages.iter().any(|message| {
            message.role == "assistant" || message.role == "tool" || is_compaction_summary(message)
        })
}

/// 网关/codex 压缩摘要回放识别:摘要以固定前缀开头(`compact::SUMMARY_PREFIX`,
/// 服务端 rebuild 与客户端 compaction 回放共用该前缀约定)。
fn is_compaction_summary(message: &RaycastMessage) -> bool {
    message.role == "user"
        && message
            .content
            .text
            .starts_with(crate::server::compact::SUMMARY_PREFIX)
}

/// 提取标题要用的用户消息纯文本(标题请求只带这一条)。
/// 附件消息取 text 字段;非文本内容照客户端行为截断为短文本。
/// agent 流量把 AGENTS.md 指令作为第一条 user 消息前置,真实
/// 用户消息是**最后**一条 user——真客户端标题请求拿的也是用户
/// 真正敲的那条,不是前置指令。
fn first_user_text(request: &RaycastChatRequest) -> Option<String> {
    let message = request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "user")?;
    Some(message.content.text.clone())
}

/// 标题请求体的 wire 形状(2026-12-07 抓包 2-req.json):
/// 键序 locale → additional_system_instructions → messages → source →
/// temperature → model → provider → buffer_id。与主对话请求不同,它不带
/// tools/system_instructions/thread_id/message_id/current_date/mid_conversation。
#[derive(Serialize)]
struct TitleRequest<'a> {
    locale: &'a str,
    additional_system_instructions: &'a str,
    messages: [TitleMessage; 1],
    source: &'static str,
    temperature: f64,
    model: &'static str,
    provider: &'static str,
    buffer_id: String,
}

#[derive(Serialize)]
struct TitleMessage {
    role: &'static str,
    content: TitleContent,
}

#[derive(Serialize)]
struct TitleContent {
    text: String,
}

/// 构造标题请求体(已序列化的 JSON,直接作为签名输入)。
///
/// 标题指令在真客户端里同时出现在 `additional_system_instructions` 和
/// user 消息文本的尾部(抓包两处都有),照抄。
pub(crate) fn build_title_body(request: &RaycastChatRequest) -> Option<super::FilteredBody> {
    let text = first_user_text(request)?;
    if text.trim().is_empty() {
        return None;
    }
    let mut prompt = TITLE_PROMPT.to_owned();
    let mut message = format!("<user_message>\n{text}\n</user_message>\n\n{TITLE_PROMPT}");
    let hits = match &request.filters {
        Some(filters) => filters
            .apply([
                (Scope::Instructions, &mut prompt),
                (Scope::User, &mut message),
            ])
            .ok()?,
        None => Vec::new(),
    };
    let body = TitleRequest {
        locale: &request.locale,
        additional_system_instructions: &prompt,
        messages: [TitleMessage {
            role: "user",
            content: TitleContent { text: message },
        }],
        source: "ai_chat_title",
        temperature: 0.0,
        model: TITLE_MODEL,
        provider: "openai",
        buffer_id: crate::util::new_uuid(),
    };
    Some(super::FilteredBody {
        json: serde_json::to_string(&body).ok()?,
        hits,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/raycast/title.rs"]
mod tests;
