use super::PendingUpload;
use crate::core::message::{Message, Role};

/// 按消息顺序收集内联图片与远程引用；下载和上传由选号后的调度器执行。
/// Wire indices match `build_messages` output positionally (one canonical
/// message in, one wire message out). Each attachment becomes its own
/// `PendingUpload`; the dispatcher appends the file id to the message's
/// `attachments` array as uploads complete.
///
/// Aligns with the real client 2.15.1 (`rjt` + `h6t`): the replay selection is
/// shared with [`super::messages::build_messages`] through [`ReplayPlan`] so both agree exactly
/// on which attachments survive and which degrade.
pub(super) fn pending_uploads(messages: &[Message], plan: &ReplayPlan) -> Vec<PendingUpload> {
    let mut uploads = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if message.role != Role::User {
            continue;
        }
        for (position, attachment) in message.attachments.iter().enumerate() {
            if plan.kept.contains(&(index, position)) {
                uploads.push(PendingUpload {
                    message_index: index,
                    attachment: attachment.clone(),
                });
            }
        }
    }
    // Oldest-first (wire order); stable per message position.
    uploads
}

// --- Replay selection (client 2.15.1 `rjt` alignment) ----------------------

/// Stable identity of inline attachment **bytes** across turns. The real
/// client dedupes by its server-assigned attachment `id` (`rjt`'s
/// `r.has(e.id)`); a stateless gateway re-derives the identity from content —
/// the same image re-sent on a later turn hashes to the same identity, so the
/// dedupe and count semantics match the client. The media type is
/// deliberately not part of the hash (it never varies for the same bytes in
/// practice, and excluding it keeps the dispatcher's cache key computable
/// before download sniffing).
pub fn inline_identity(data: &[u8]) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"inline:");
    hasher.update(data);
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

/// Stable identity of a remote image **URL**. Caveat (divergence from the
/// inline scheme, documented here for the next reader): the dispatcher's
/// fileId cache keys on the *downloaded bytes*, so the same image delivered as
/// a URL on one turn and inline bytes on another is one cache entry but two
/// replay identities — a rotating signed URL likewise counts each rotation
/// against the replay budget. The real client never faces this (its
/// attachments carry stable server ids); OpenAI-protocol clients send URLs
/// only for remote-hosted images, so the gateway treats URL identity as the
/// best available stand-in, matching the wire-shape fidelity the URL itself
/// preserves.
pub fn remote_identity(url: &str) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"remote:");
    hasher.update(url.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

/// Identity of any attachment form; thin dispatcher-facing wrapper over
/// [`inline_identity`] / [`remote_identity`].
pub fn attachment_identity(attachment: &crate::core::message::Attachment) -> String {
    match attachment {
        crate::core::message::Attachment::Inline { data, .. } => inline_identity(data),
        crate::core::message::Attachment::Remote { url } => remote_identity(url),
    }
}

/// How many image attachments a request replays — the real client's default
/// (`rjt(e, 20)`), shrunk to `floor(limit/4)` when the upstream rejects an
/// oversized request with 413 (see the client's retry loop). The gateway keeps
/// the default; the 413 path is not implemented (the upstream has not produced
/// it for the gateway's shapes).
pub(super) const IMAGE_REPLAY_LIMIT: usize = 20;

/// Which attachments survive the replay limit. Mirrors the client's `rjt`:
/// newest-first unique identities fill a budget of `IMAGE_REPLAY_LIMIT` **ids**
/// (not messages); when overflow exists, the oldest overflowed ids degrade in
/// whole batches of `max(1, ceil(limit / 2))`, so a 25-image history drops the
/// oldest 10 (not 5) — exactly the client's batch shape.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayPlan {
    /// (message_index, attachment_position) pairs that stay visible.
    pub kept: std::collections::BTreeSet<(usize, usize)>,
    /// (message_index, attachment_position) pairs degraded to placeholders,
    /// in wire order (oldest-first) — `build_messages` iterates it to place
    /// one sentence per degraded attachment.
    pub dropped: Vec<(usize, usize)>,
}

/// Compute the replay plan for a message list (client `rjt` + `h6t` behavior).
///
/// Client algorithm, verbatim in spirit:
/// 1. walk messages newest-first, attachments within a message newest-first,
///    collecting **unique** attachment identities (the budget counts distinct
///    ids — the same image attached to several turns replays everywhere but
///    counts once);
/// 2. if the unique count fits the limit, everything replays;
/// 3. otherwise the oldest `ceil(overflow / batch)`-batches worth of
///    identities degrade, where `batch = max(1, ceil(limit / 2))`.
pub fn replay_plan(messages: &[Message], limit: usize) -> ReplayPlan {
    let mut positions: Vec<(usize, usize, String)> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        // The canonical contract (core/message.rs) keeps attachments on User
        // messages only; an Assistant/Tool attachment would be silently
        // dropped here — the debug_assert makes the invariant cheap to catch
        // in tests instead of losing images without a trace.
        debug_assert!(
            message.attachments.is_empty() || message.role == Role::User,
            "only User messages carry attachments (canonical contract)"
        );
        if message.role != Role::User {
            continue;
        }
        for (position, attachment) in message.attachments.iter().enumerate() {
            let identity = attachment_identity(attachment);
            positions.push((index, position, identity));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut order = Vec::new();
    for (_, _, id) in positions.iter().rev() {
        if seen.insert(id) {
            order.push(id);
        }
    }
    let unique = order.len();
    let mut plan = ReplayPlan::default();
    if unique <= limit {
        plan.kept = positions
            .into_iter()
            .map(|(index, position, _)| (index, position))
            .collect();
        return plan;
    }
    // 2. Batch degradation of the oldest overflow identities (client:
    //    batch = max(1, ceil(limit/2)), dropped = ceil(overflow/batch) * batch
    //    capped at the unique count — `o = min(n, ceil((n - i) / a) * a)`).
    let batch = limit.div_ceil(2).max(1);
    let overflow = unique - limit;
    let dropped_ids = (overflow.div_ceil(batch) * batch).min(unique);
    let degrade: std::collections::HashSet<_> = order.into_iter().rev().take(dropped_ids).collect();
    for (index, position, identity) in &positions {
        if degrade.contains(identity) {
            plan.dropped.push((*index, *position));
        } else {
            plan.kept.insert((*index, *position));
        }
    }
    plan
}
