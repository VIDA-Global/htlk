//! Drive request and response concurrently, retaining observed evidence across timeouts.
use super::*;
#[cfg(test)]
mod tests;
use tokio::time::Instant;
type Outcome = Result<McpClientReply, RuntimeFailure>;

pub(super) struct Exchange {
    pub(super) key: McpRequestId,
    pub(super) bytes: Vec<u8>,
    pub(super) sent: Arc<AtomicBool>,
    pub(super) receive: oneshot::Receiver<McpClientReply>,
    pub(super) observed: Option<McpClientReply>,
    pub(super) deadline: Instant,
}

impl Exchange {
    pub(super) async fn run(mut self, wire: &Arc<Wire>, request: &McpRequest) -> McpClientReply {
        let until = self.deadline + Duration::from_millis(request.cancellation_grace_ms);
        let result = tokio::time::timeout_at(until, self.drive(wire, request, until))
            .await
            .unwrap_or_else(|_| Err(fail(FailureCode::McpTimeout)));
        if let Ok(mut pending) = wire.pending.lock()
            && let Some(request) = pending.remove(&self.key)
        {
            wire.finish_subscription(
                request.subscription,
                None,
                self.sent.load(Ordering::Acquire),
            );
        }
        self.finish(wire, result)
    }

    fn finish(&mut self, wire: &Wire, result: Outcome) -> McpClientReply {
        match result {
            Ok(reply) => reply,
            Err(error) => {
                if let Some(reply) = self
                    .observed
                    .take()
                    .or_else(|| self.receive.try_recv().ok())
                {
                    wire.end(if error.code() == FailureCode::Cancelled {
                        McpSessionEnd::Cancelled
                    } else {
                        McpSessionEnd::Transport
                    });
                    return reply;
                }
                // Poison independently of a caller still awaiting this outcome.
                if self.sent.load(Ordering::Acquire)
                    && matches!(wire.owner.scope(), McpOwnerScope::Run(_))
                {
                    wire.end(McpSessionEnd::Transport);
                }
                McpClientReply::error(
                    if self.sent.load(Ordering::Acquire) {
                        McpDelivery::PossiblySent
                    } else {
                        McpDelivery::NotSent
                    },
                    error,
                )
            },
        }
    }

    async fn drive(&mut self, wire: &Arc<Wire>, request: &McpRequest, until: Instant) -> Outcome {
        let Self {
            key,
            bytes,
            sent: sent_state,
            receive,
            observed,
            deadline,
        } = self;
        let deadline = *deadline;
        let cancellation = &request.cancellation;
        let exchange = send_request(
            wire,
            bytes,
            key,
            request.idempotency_key.as_deref(),
            sent_state,
        );
        tokio::pin!(exchange);
        let completion = async {
            let mut sent = false;
            loop {
                tokio::select! {
                    biased;
                    result = &mut *receive, if observed.is_none() => {
                        let reply = result.map_err(FailureCode::McpTransport.redact())?;
                        if sent { return Ok(reply); }
                        *observed = Some(reply);
                    },
                    result = exchange.as_mut(), if !sent => {
                        sent = true;
                        if let Err(error) = result {
                            return trailing_error(wire, error, observed.take(), receive);
                        }
                        if let Some(reply) = observed.take() { return Ok(reply); }
                    },
                }
            }
        };
        tokio::pin!(completion);
        tokio::select! {
            biased;
            result = completion.as_mut() => result,
            code = async {
                tokio::select! {
                    _ = wire.stop.cancelled() => FailureCode::Cancelled,
                    _ = cancellation.cancelled() => FailureCode::Cancelled,
                    _ = tokio::time::sleep_until(deadline) => FailureCode::McpTimeout,
                }
            } => {
                let cancel = obj([
                    ("jsonrpc", Value::Text("2.0".into())),
                    ("method", Value::Text("notifications/cancelled".into())),
                    ("params", obj([("requestId", key.to_value())])?),
                ])?;
                let grace = Instant::now() + Duration::from_millis(request.cancellation_grace_ms);
                tokio::time::timeout_at(grace.min(until), async {
                    let notification = wire.send(cancel);
                    tokio::pin!(notification);
                    // Keep reading the HTTP request stream while its cancellation POST runs.
                    tokio::select! {
                        result = completion.as_mut() => result,
                        result = notification.as_mut() => {
                            result?;
                            completion.as_mut().await
                        }
                    }
                }).await.map_err(|_| fail(code))?
            }
        }
    }
}

async fn send_request(
    wire: &Arc<Wire>,
    bytes: &[u8],
    key: &McpRequestId,
    idempotency_key: Option<&str>,
    sent: &AtomicBool,
) -> Result<(), RuntimeFailure> {
    match &wire.transport {
        Transport::Stdio { .. } => wire.send_bytes(bytes, Some(sent)).await,
        Transport::Http(http) => http.exchange(bytes, key, wire, idempotency_key, sent).await,
    }
}

fn trailing_error(
    wire: &Wire,
    error: RuntimeFailure,
    observed: Option<McpClientReply>,
    receive: &mut oneshot::Receiver<McpClientReply>,
) -> Outcome {
    if let Some(reply) = observed {
        wire.end(if error.code() == FailureCode::McpProtocol {
            McpSessionEnd::Protocol
        } else {
            McpSessionEnd::Transport
        });
        return Ok(reply);
    }
    // A reply sent by the exchange immediately before a
    // trailing-frame error is still an observed outcome.
    if let Ok(reply) = receive.try_recv() {
        wire.end(McpSessionEnd::Protocol);
        return Ok(reply);
    }
    Err(error)
}
