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

/// User-Agent sent with GET requests — the `x-Windows-amd64` variant the real
/// client uses for them (captures 2026-11-13/20). 必须是近期真实客户端版本:
/// 上游按客户端版本判定 Better AI 资格,过老的 UA(如 1.94.2)会让所有
/// Advanced AI 档模型被降级(见 doc/model-degradation.md 的隔离测试)。
pub const USER_AGENT: &str = "Raycast/2.15.1.0 (x-Windows-amd64 10.0.26100.9974)";

/// User-Agent sent with signed POSTs (chat_completions) — the real client
/// swaps in the `x-Windows Version` variant there (captures 2026-11-13/20,
/// re-confirmed 2026-12-07: both the main chat and the title POST carry it).
pub const USER_AGENT_POST: &str = "Raycast/2.15.1.0 (x-Windows Version 10.0.26100.9974)";
