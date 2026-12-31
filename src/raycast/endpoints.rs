//! Fixed endpoints and HTTP identities of the upstream protocol.

/// Endpoint that streams AI chat completions as Server-Sent Events.
pub const RAYCAST_API_URL: &str = "https://backend.raycast.com/api/v1/ai/chat_completions";

/// Endpoint listing the models available to the account.
pub const RAYCAST_MODELS_URL: &str = "https://backend.raycast.com/api/v1/ai/models";

/// Endpoint that registers an attachment upload and returns a presigned
/// direct-upload target (Rails ActiveStorage style, reverse-engineered from
/// the client bundle's `ai/files` module).
pub const RAYCAST_FILES_URL: &str = "https://backend.raycast.com/api/v1/ai/files";

/// Endpoint returning the authenticated account's profile + subscription.
pub const RAYCAST_ME_URL: &str = "https://backend.raycast.com/api/v1/me";

/// Endpoint returning the account's AI credit balance.
pub const RAYCAST_AI_CREDITS_URL: &str = "https://backend.raycast.com/api/v1/ai/credits";

/// Endpoint returning credit usage details (buckets + grants) for a time range.
pub const RAYCAST_AI_CREDITS_DETAILS_URL: &str =
    "https://backend.raycast.com/api/v1/ai/credits/details";

/// Endpoint returning trial status (limits/organizations) for trial accounts.
pub const RAYCAST_TRIAL_STATUS_URL: &str = "https://backend.raycast.com/api/v1/me/trial_status";

/// Endpoint issuing/refreshing OAuth tokens (access_token 换新).
pub const OAUTH_TOKEN_URL: &str = "https://backend.raycast.com/oauth/token";

/// Raycast 桌面客户端的公开 OAuth client id(逆向自 backend/index.mjs;
/// 与 scripts/ 下的注册/刷新脚本硬编码值一致 —— 上游变更时同改)。
pub const OAUTH_CLIENT_ID: &str = "FRsHICIAlyPB_v2m4tfVqHtVUS40Ieco_da0Y6zBwgA";

/// User-Agent sent on the `got` transport ([`crate::proxies::Transport::Got`]): all GETs plus
/// the signed `ai/files` POST — the `x-Windows-amd64` variant the real
/// client's got stack uses for them (captures 2026-11-13/20; re-derived
/// 2026-12-16 from backend/index.mjs of Raycast 2.17.1.0 and 2026-12-21
/// from 2.18.1.0 (template unchanged), where the real
/// client derives the OS build tail from its own runtime env
/// `RAYCAST_OS_VERSION` — the gateway hardcodes it, it reads no env).
/// 必须是近期真实客户端版本: 上游按客户端版本判定 Better AI 资格,过老的 UA
/// (如 1.94.2) 会让所有 Advanced AI 档模型被降级(见 doc/model-degradation.md
/// 的隔离测试)。OS build 尾号随本机 Windows 补丁更新(26100.10251),跟网关
/// 作者本机真实客户端保持同一 build,避免同账号两侧版本不一致。
/// 与 [`STREAM_USER_AGENT`] 必须同版本同 build(见 tests/unit/raycast/client.rs
/// 的 user_agent_constants_share_version_and_build drift guard)。
/// 2026-12-21 重推导自 2.18.1.0(运行中 node 后端 PEB 环境变量
/// RAYCAST_VERSION/RAYCAST_OS_ARCH/RAYCAST_OS_VERSION,bundle 模板未变)。
pub const API_USER_AGENT: &str = "Raycast/2.18.1.0 (x-Windows-amd64 10.0.26100.10251)";

/// User-Agent sent on the `fetch` chat transport ([`crate::proxies::Transport::ChatFetch`]):
/// the signed chat_completions and ai_chat_title POSTs — the real client
/// swaps in the `x-Windows Version` variant there (captures 2026-11-13/20,
/// re-confirmed 2026-12-07; 2026-12-16 from 2.17.1.0 bundle, 2026-12-21 from
/// 2.18.1.0 bundle: template
/// `Raycast/${appVersion} (x-${platform} Version ${platformVersion})` with
/// hardcoded `platform: "Windows"`). Both the main chat and the title POST
/// carry it. 与 [`API_USER_AGENT`] 必须同版本同 build(见 drift guard 测试)。
pub const STREAM_USER_AGENT: &str = "Raycast/2.18.1.0 (x-Windows Version 10.0.26100.10251)";
