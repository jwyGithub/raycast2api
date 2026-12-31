use super::{
    CallContext, CallType,
    store::{StatisticsStore, Terminal},
};
use crate::{
    key::{Accounting, wire::usage_units},
    util::new_ulid,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// Owned by the response, then its decoder. Dropping either also records cancellation.
pub(crate) struct Attempt {
    store: Arc<StatisticsStore>,
    id: String,
    accounting: Option<Accounting>,
    state: Mutex<AttemptState>,
}

#[derive(Default)]
struct AttemptState {
    finished: bool,
    // None until a reserved attempt binds to an account.
    started: Option<std::time::Instant>,
    http_status: Option<i32>,
    usage: Option<Value>,
    terminal: Option<Terminal>,
}

impl Attempt {
    /// An unbound attempt reserves a record before streaming response headers are sent.
    pub(crate) fn start(
        store: Arc<StatisticsStore>,
        call: &CallContext,
        email: Option<&str>,
    ) -> Option<Arc<Self>> {
        let id = new_ulid();
        if let Err(error) = store.start(&id, call, email) {
            crate::trace_error!(
                "statistics",
                "insert failed key={:?} error={}",
                call.request
                    .managed_key_id
                    .as_ref()
                    .map(|id| id.0.as_str())
                    .unwrap_or("-"),
                error
            );
            return None;
        }
        Some(Arc::new(Self {
            store,
            id,
            accounting: call
                .accounting
                .clone()
                .filter(|_| call.call_type == CallType::Inference),
            state: Mutex::new(AttemptState {
                started: email.map(|_| std::time::Instant::now()),
                ..Default::default()
            }),
        }))
    }

    pub(crate) fn bind_account(
        &self,
        email: &str,
        region: Option<&crate::geo::Region>,
    ) -> Result<(), crate::error::GatewayError> {
        self.store
            .bind_account(&self.id, email, region)
            .map_err(|error| {
                crate::trace_error!(
                    "statistics",
                    "failed to activate reserved record id={} error={}",
                    self.id,
                    error
                );
                crate::error::GatewayError::UsageTrackingUnavailable
            })?;
        self.state.lock().unwrap().started = Some(std::time::Instant::now());
        Ok(())
    }

    pub(crate) fn set_http_status(&self, status: u16) {
        self.state.lock().unwrap().http_status = Some(i32::from(status));
    }

    pub(crate) fn observe_payload(&self, payload: &str) {
        if let Ok(mut value) = serde_json::from_str::<Value>(payload)
            && let Some(usage) = value.get_mut("usage").filter(|usage| usage.is_object())
        {
            self.observe_usage(usage.take());
        }
    }

    pub(crate) fn observe_usage(&self, usage: Value) {
        self.state.lock().unwrap().usage = Some(usage);
    }

    pub(crate) fn fail(&self, error: &crate::error::GatewayError) {
        self.finish("failed", Some(&error.to_string()));
    }

    pub(crate) fn finish(&self, status: &str, error: Option<&str>) {
        let mut state = self.state.lock().unwrap();
        if state.finished {
            return;
        }
        if state.terminal.is_none() {
            let usage = state.usage.take();
            let amounts = (status == "completed" && self.accounting.is_some()).then(|| {
                let amount = |field| {
                    usage
                        .as_ref()
                        .and_then(|usage| usage.get(field))
                        .and_then(usage_units)
                        .unwrap_or_else(|| {
                            crate::trace_warn!(
                                "statistics",
                                "missing or invalid managed API key usage id={} field={}",
                                self.id,
                                field
                            );
                            0
                        })
                };
                (amount("total_credits"), amount("total_cost"))
            });
            state.terminal = Some(Terminal {
                status: status.into(),
                error: error.map(str::to_owned),
                usage,
                http_status: state.http_status,
                amounts,
            });
        }
        let terminal = state.terminal.as_ref().unwrap();
        let settlement = self.accounting.as_ref().zip(terminal.amounts);
        match self.store.finish(&self.id, terminal, settlement) {
            Ok(_) => {
                if let Some(started) = state.started {
                    crate::trace_debug!(
                        "statistics",
                        "attempt={} status={} elapsed_us={}",
                        self.id,
                        terminal.status,
                        started.elapsed().as_micros()
                    );
                }
                state.finished = true;
            }
            Err(error) => {
                crate::trace_error!("statistics", "finish failed id={} error={}", self.id, error)
            }
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if self.state.get_mut().unwrap().started.is_none() {
            if let Err(error) = self.store.discard_reservation(&self.id) {
                crate::trace_error!(
                    "statistics",
                    "could not discard unused reservation id={} error={}",
                    self.id,
                    error
                );
            }
            return;
        }
        self.finish(
            "cancelled",
            Some("upstream attempt dropped before a terminal event"),
        );
    }
}

#[cfg(test)]
#[path = "../../tests/unit/statistics/attempt.rs"]
mod tests;
