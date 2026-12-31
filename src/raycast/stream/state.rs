//! 一次上游尝试的跨帧状态。重试时重新创建，避免沿用上次的搜索或用量。

use crate::core::event::{CanonicalEvent, WebSearch};
use crate::core::response::FinishReason;
use crate::raycast::parser::{Frame, late_usage};

#[derive(Default)]
pub(super) struct StreamState {
    search: WebSearch,
    pending_finish: Option<FinishReason>,
}

impl StreamState {
    pub(super) fn process(&mut self, frame: &mut Frame) {
        self.merge_search(frame);
        if let Some(index) = frame
            .events
            .iter()
            .position(|e| matches!(e, CanonicalEvent::Error { .. }))
        {
            // 工具别名还原失败时，同一帧可能还有后续工具和 Finish。
            frame.events.truncate(index + 1);
            self.pending_finish = None;
        } else {
            self.merge_finish(frame);
        }
        if matches!(
            frame.events.last(),
            Some(CanonicalEvent::Finish { .. } | CanonicalEvent::Error { .. })
        ) && let Some(search) = self.take_search()
        {
            frame.events.insert(frame.events.len() - 1, search);
        }
    }

    fn merge_search(&mut self, frame: &mut Frame) {
        // tool_completed 没有调用 ID。下一次调用开始前，先交付上一次的引用。
        let mut ready = None;
        if let Some(call) = frame.web_search_call.take() {
            ready = self.take_search();
            self.search.call = Some(call);
            self.search.raw_result = None;
        } else if frame.tool_failed.is_some() && self.search.references.is_empty() {
            self.search = WebSearch::default();
        } else if let Some(raw) = frame.web_search_result.take()
            && (self.search.call.is_some() || !self.search.references.is_empty())
        {
            self.search.raw_result = Some(raw);
            ready = self.take_search();
        }

        // 空引用是搜索开始标记。非空引用与原始结果到齐后，按帧内顺序立即发出。
        frame.events.retain_mut(|event| {
            let CanonicalEvent::WebSearchReferences(search) = event else {
                return true;
            };
            if search.references.is_empty() {
                return true;
            }
            if !self.search.references.is_empty() {
                // 连续收到两组引用时，发出上一组，等待当前组的结果。
                std::mem::swap(search, &mut self.search);
                return true;
            }
            search.call = self.search.call.take();
            search.raw_result = self.search.raw_result.take();
            if search.raw_result.is_some() {
                return true;
            }
            self.search = std::mem::take(search);
            false
        });
        if let Some(search) = ready {
            frame.events.insert(0, search);
        }
    }

    fn merge_finish(&mut self, frame: &mut Frame) {
        // parser 只在帧末生成一个 Finish。后续哨兵可以补用量，但要保留最初的原因。
        if let Some(CanonicalEvent::Finish { reason, usage }) = frame.events.last_mut() {
            if usage.is_empty() {
                self.pending_finish.get_or_insert(*reason);
                frame.events.pop();
            } else if let Some(original) = self.pending_finish.take() {
                *reason = original;
            }
        } else if let Some(reason) = self.pending_finish
            && let Some(usage) = frame.raw_usage.as_ref().and_then(late_usage)
        {
            self.pending_finish = None;
            frame.events.push(CanonicalEvent::Finish { reason, usage });
        }
    }

    pub(super) fn take_search(&mut self) -> Option<CanonicalEvent> {
        (!self.search.references.is_empty())
            .then(|| CanonicalEvent::WebSearchReferences(std::mem::take(&mut self.search)))
    }

    pub(super) fn take_finish(&mut self) -> Option<CanonicalEvent> {
        self.pending_finish
            .take()
            .map(|reason| CanonicalEvent::Finish {
                reason,
                usage: Default::default(),
            })
    }
}
