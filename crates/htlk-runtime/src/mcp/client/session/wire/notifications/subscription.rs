//! Keep overlapping subscription acknowledgements uncertain.
use super::*;

impl Wire {
    pub(in crate::mcp::client::session::wire) fn begin_subscription(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<Option<SubscriptionRequest>, RuntimeFailure> {
        if !matches!(method, "resources/subscribe" | "resources/unsubscribe") {
            return Ok(None);
        }
        let uri = as_text(get(as_map(params)?, "uri")?)?;
        let mut subscriptions = self
            .subscriptions
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        if !subscriptions.contains_key(uri) {
            if subscriptions.len() >= self.config.limits.requests_per_session {
                return Err(fail(FailureCode::Budget));
            }
            let memory = self.reserve(
                uri.len()
                    .checked_add(128)
                    .ok_or_else(FailureCode::Budget.on_missing())?,
            )?;
            subscriptions.insert(
                uri.into(),
                SubscriptionObservation {
                    state: McpResourceUpdateState::Unknown,
                    inflight: 0,
                    conflicted: false,
                    _memory: memory,
                },
            );
        }
        let state = subscriptions.get_mut(uri).expect("inserted");
        Ok(Some(state.begin(uri, method == "resources/subscribe")))
    }

    pub(in crate::mcp::client::session::wire) fn finish_subscription(
        &self,
        request: Option<SubscriptionRequest>,
        result: Option<&Result<JsonDocument, McpRpcError>>,
        sent: bool,
    ) {
        let Some(request) = request else {
            return;
        };
        if let Ok(mut subscriptions) = self.subscriptions.lock()
            && let Some(state) = subscriptions.get_mut(&request.uri)
        {
            state.inflight = state.inflight.saturating_sub(1);
            state.state = state.resolve(request, result, sent);
        }
    }
}

impl SubscriptionObservation {
    fn begin(&mut self, uri: &str, subscribing: bool) -> SubscriptionRequest {
        let previous = self.state;
        if self.inflight > 0 {
            self.conflicted = true;
            self.state = McpResourceUpdateState::Uncertain;
        } else {
            self.conflicted = false;
            self.state = if subscribing {
                McpResourceUpdateState::Subscribing
            } else {
                McpResourceUpdateState::Unsubscribing
            };
        }
        self.inflight += 1;
        SubscriptionRequest {
            uri: uri.into(),
            subscribing,
            previous,
        }
    }

    fn resolve(
        &self,
        request: SubscriptionRequest,
        result: Option<&Result<JsonDocument, McpRpcError>>,
        sent: bool,
    ) -> McpResourceUpdateState {
        let acknowledged = matches!(result,Some(Ok(document)) if as_map(document.value()).is_ok_and(|fields|fields.get("_meta").is_none_or(|v|matches!(v,Value::Map(_)))));
        if self.conflicted {
            McpResourceUpdateState::Uncertain
        } else if acknowledged {
            if request.subscribing {
                McpResourceUpdateState::Subscribed
            } else {
                McpResourceUpdateState::Unsubscribed
            }
        } else if !sent {
            request.previous
        } else {
            McpResourceUpdateState::Uncertain
        }
    }
}
