//! Continuously receiving native transports with bounded pending correlation.
use super::*;
mod startup;

mod admission;
mod exchange;
mod routing;
#[cfg(test)]
mod tests;
use crate::mcp::{as_map, as_text, get};
use htlk_executable::McpTransport;
use std::{
    process::Stdio,
    sync::{OnceLock, atomic::AtomicBool},
};

mod callbacks;
mod http;
mod notifications;
mod payload;
mod sse;
mod tasks;
use crate::mcp::client::notifications::{ProgressCursor, request_token};
use notifications::{
    CallbackProgress, ControlCommand, SubscriptionObservation, SubscriptionRequest, TaskProgress,
};

enum Transport {
    Stdio {
        child: tokio::sync::Mutex<tokio::process::Child>,
        input: tokio::sync::Mutex<tokio::process::ChildStdin>,
    },
    Http(http::Http),
}

struct PendingRequest {
    parent: Option<Arc<McpHostWorkReceipt>>,
    task_creation: bool,
    task_target: Option<(String, bool)>,
    progress: Option<(McpProgressToken, ProgressCursor)>,
    subscription: Option<SubscriptionRequest>,
    task_key: Option<Digest>,
    reply: oneshot::Sender<McpClientReply>,
    limits: Limits,
    sent: Arc<AtomicBool>,
    cancellation: Arc<McpCancellation>,
    deadline: tokio::time::Instant,
    context: Option<McpAttemptContext>,
}

type Pending = BTreeMap<McpRequestId, PendingRequest>;
type QueuedEvent = (
    String,
    JsonDocument,
    Option<McpNotification>,
    tokio::sync::OwnedSemaphorePermit,
);

// Once a correlated outcome is admitted, cancellation of independent URL storage
// must not downgrade it to a transport failure or discard its protected bytes.
struct ObservedReply {
    sender: Option<oneshot::Sender<McpClientReply>>,
    reply: Option<McpClientReply>,
    registering_urls: bool,
    registering_tasks: bool,
}

impl Drop for ObservedReply {
    fn drop(&mut self) {
        if let (Some(sender), Some(mut reply)) = (self.sender.take(), self.reply.take()) {
            if self.registering_urls && reply.url_interactions.is_none() {
                reply.url_interactions = Some(Err(fail(FailureCode::Cancelled)));
            }
            if self.registering_tasks && reply.task_registration.is_none() {
                reply.task_registration = Some(Err(fail(FailureCode::Cancelled)));
            }
            let _ = sender.send(reply);
        }
    }
}

pub(super) struct Wire {
    dispatcher: mpsc::Sender<Command>,
    pub owner: McpOwner,
    pub server: ServerIdentity,
    pub epoch: u64,
    pub initialization: OnceLock<JsonDocument>,
    pub stop: Arc<McpCancellation>,
    pub closed: tokio::sync::watch::Sender<bool>,
    pub ended: tokio::sync::watch::Sender<Option<McpSessionEnd>>,
    pub server_events: tokio::sync::watch::Sender<Option<bool>>,
    pub stored_session: Option<crate::store::McpStoredSession>,
    config: Arc<McpClientConfig>,
    limits: Limits,
    transport: Transport,
    pending: Mutex<Pending>,
    next: AtomicU64,
    task_sequence: AtomicU64,
    events: mpsc::Sender<QueuedEvent>,
    event_sequence: AtomicU64,
    received: AtomicU64,
    memory: Arc<tokio::sync::Semaphore>,
    cleanup: tokio::sync::Mutex<()>,
    executors: workers::Executors,
    incoming: Mutex<BTreeMap<McpRequestId, (Digest, Arc<McpCancellation>)>>,
    task_controls: Arc<tokio::sync::Semaphore>,
    task_cancel_controls: Arc<tokio::sync::Semaphore>,
    _task_cancel_memory: Option<tokio::sync::OwnedSemaphorePermit>,
    accepted_callbacks: Mutex<std::collections::BTreeSet<McpRequestId>>,
    task_waits: Mutex<BTreeMap<McpRequestId, (Digest, Arc<McpCancellation>)>>,
    used_progress: Mutex<BTreeMap<Digest, tokio::sync::OwnedSemaphorePermit>>,
    subscriptions: Mutex<BTreeMap<String, SubscriptionObservation>>,
    callback_progress: Mutex<BTreeMap<McpRequestId, CallbackProgress>>,
    task_progress: Mutex<BTreeMap<McpProgressToken, TaskProgress>>,
    controls: mpsc::Sender<ControlCommand>,
    control_sequence: AtomicU64,
}

pub(in crate::mcp::client) fn outcome_value(
    reply: &McpClientReply,
) -> Result<Value, RuntimeFailure> {
    let mut fields = vec![(
        "delivery".into(),
        Value::Text(reply.delivery.as_str().into()),
    )];
    match &reply.result {
        Ok(Ok(result)) => {
            let raw = reply.raw_result.as_deref().unwrap_or(result.as_bytes());
            fields.push(("raw".into(), Value::Bytes(raw.to_vec())));
            fields.push((
                "raw_digest".into(),
                Value::Text(htlk_executable::digest::hash_bytes(raw).to_string()),
            ));
        },
        Ok(Err(error)) => {
            fields.push((
                "protocol_error".into(),
                Value::Bytes(error.as_bytes().to_vec()),
            ));
            fields.push((
                "protocol_error_digest".into(),
                Value::Text(htlk_executable::digest::hash_bytes(error.as_bytes()).to_string()),
            ));
        },
        Err(error) => fields.push((
            "observed_failure_code".into(),
            Value::Text(error.code().as_str().into()),
        )),
    }
    Map::try_from_entries(fields)
        .map(Value::Map)
        .map_err(FailureCode::McpProtocol.redact())
}

impl Wire {
    pub(super) async fn hand_off(
        &self,
        sender: oneshot::Sender<Handoff>,
        context: Option<&McpAttemptContext>,
        outcome: McpClientReply,
    ) {
        let mut queued = Handoff::local(outcome);
        if context.is_none() || self.config.persistence.is_none() {
            let _ = sender.send(queued);
            return;
        }
        let (abandoned, returned) = oneshot::channel();
        queued.abandoned = Some(abandoned);
        // Both an already dropped receiver and a queued but unconsumed reply
        // return the original to this tracked job. Taking it closes the channel.
        drop(sender.send(queued));
        if let Ok(outcome) = returned.await {
            self.retain_abandoned_outcome(context, &outcome).await;
        }
    }

    pub fn session(self: &Arc<Self>) -> McpClientSession {
        McpClientSession {
            sender: self.dispatcher.clone(),
            wire: self.clone(),
        }
    }

    pub async fn retain_abandoned_outcome(
        &self,
        context: Option<&McpAttemptContext>,
        reply: &McpClientReply,
    ) {
        let (Some(persistence), Some(context)) = (&self.config.persistence, context) else {
            return;
        };
        let payload = outcome_value(reply);
        if let Ok(payload) = payload {
            let labels = match persistence
                .store
                .run_client_metadata(
                    &context.origin.run_id,
                    None,
                    Some(context.origin.attempt_id),
                )
                .await
            {
                Ok((_, labels)) => match context.labels.union(&labels, &self.limits) {
                    Ok(labels) => labels,
                    Err(_) => {
                        self.end(McpSessionEnd::Protocol);
                        return;
                    },
                },
                Err(_) => {
                    self.end(McpSessionEnd::Transport);
                    return;
                },
            };
            if persistence
                .store
                .save_late_response(
                    &context.origin.run_id,
                    &context.origin.attempt_id.to_string(),
                    &payload,
                    &labels,
                )
                .await
                .is_err()
            {
                self.end(McpSessionEnd::Transport);
            }
        }
    }

    pub fn persistence(&self) -> Option<&McpClientPersistence> {
        self.config.persistence.as_ref()
    }

    pub fn fresh_task_key(&self) -> Digest {
        htlk_executable::digest::hash_bytes(
            format!(
                "htlk.remote-task/1:{}:{}:{}:{}",
                self.owner.key(),
                self.epoch,
                self.server
                    .digest(&self.limits)
                    .expect("initialized server identity"),
                self.task_sequence.fetch_add(1, Ordering::Relaxed)
            )
            .as_bytes(),
        )
    }

    pub fn representation_limits(&self) -> &Limits {
        &self.limits
    }

    pub fn client_options(&self) -> &McpClientOptions {
        self.config.options()
    }

    pub fn client_limits(&self) -> &McpClientLimits {
        &self.config.limits
    }

    pub async fn initialize(self: &Arc<Self>) -> Result<(), RuntimeFailure> {
        let params = obj([
            ("protocolVersion", Value::Text(MCP_VERSION.into())),
            ("capabilities", self.config.capabilities.value().clone()),
            (
                "clientInfo",
                obj([
                    ("name", Value::Text("htlk".into())),
                    ("version", Value::Text(env!("CARGO_PKG_VERSION").into())),
                ])?,
            ),
        ])?;
        let request = self.default_request("initialize", params, self.stop.clone());
        let _reservation = self.reserve_request(&request)?;
        let reply = self.invoke(request).await;
        let result = reply.result?.map_err(FailureCode::McpProtocol.redact())?;
        self.accept_identity(result)?;
        self.send(obj([
            ("jsonrpc", Value::Text("2.0".into())),
            ("method", Value::Text("notifications/initialized".into())),
        ])?)
        .await?;
        self.listen();
        Ok(())
    }

    fn accept_identity(&self, result: JsonDocument) -> Result<(), RuntimeFailure> {
        let fields = as_map(result.value())?;
        if as_text(get(fields, "protocolVersion")?)? != MCP_VERSION {
            return Err(fail(FailureCode::McpIdentity));
        }
        self.check_implementation(as_map(get(fields, "serverInfo")?)?)?;
        as_map(get(fields, "capabilities")?)?;
        self.initialization
            .set(result)
            .map_err(FailureCode::Invariant.redact())
    }

    fn check_implementation(&self, info: &Map) -> Result<(), RuntimeFailure> {
        if as_text(get(info, "name")?)? != self.server.implementation_name()
            || as_text(get(info, "version")?)? != self.server.implementation_version()
        {
            return Err(fail(FailureCode::McpIdentity));
        }
        Ok(())
    }

    fn listen(self: &Arc<Self>) {
        if matches!(self.transport, Transport::Http(_)) && self.config.listen_for_events {
            let wire = self.clone();
            tokio::spawn(async move {
                let Transport::Http(http) = &wire.transport else {
                    return;
                };
                let result = tokio::select! {
                    biased;
                    _ = wire.stop.cancelled() => return,
                    result = http.events(&wire) => result,
                };
                if let Err(error) = result {
                    wire.end(if error.code() == FailureCode::Policy {
                        McpSessionEnd::Authentication
                    } else if error.code() == FailureCode::McpProtocol {
                        McpSessionEnd::Protocol
                    } else {
                        McpSessionEnd::Transport
                    });
                }
            });
        }
    }

    pub fn default_request(
        &self,
        method: &str,
        params: Value,
        cancellation: Arc<McpCancellation>,
    ) -> McpRequest {
        McpRequest {
            response_limits: self.limits.clone(),
            cancellation,
            cancellation_grace_ms: self.config.limits.cancellation_grace_ms,
            method: method.into(),
            params,
            timeout_ms: self.config.limits.timeout_ms,
            max_response_bytes: self.limits.max_document_bytes,
            idempotency_key: None,
        }
    }

    pub async fn invoke(self: &Arc<Self>, request: McpRequest) -> McpClientReply {
        self.invoke_context(request, None).await
    }

    pub async fn invoke_context(
        self: &Arc<Self>,
        request: McpRequest,
        context: Option<McpAttemptContext>,
    ) -> McpClientReply {
        self.invoke_scoped(request, context, None).await
    }

    pub async fn invoke_scoped(
        self: &Arc<Self>,
        request: McpRequest,
        context: Option<McpAttemptContext>,
        task_key: Option<Digest>,
    ) -> McpClientReply {
        self.invoke_parent(request, context, task_key, None).await
    }

    pub fn reserve_request(
        &self,
        request: &McpRequest,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, RuntimeFailure> {
        request
            .response_limits
            .validate()
            .map_err(FailureCode::Profile.redact())?;
        let params = JsonDocument::from_value(&request.params, &self.limits)
            .map_err(FailureCode::Input.redact())?;
        let bytes = params
            .as_bytes()
            .len()
            .checked_add(request.method.len())
            .and_then(|n| n.checked_add(256))
            .filter(|n| *n <= self.limits.max_document_bytes)
            .ok_or_else(FailureCode::Input.on_missing())?;
        let response = request
            .max_response_bytes
            .min(request.response_limits.max_document_bytes)
            .min(self.limits.max_document_bytes);
        let reserved = response
            .checked_mul(2)
            .and_then(|n| n.checked_add(bytes))
            .ok_or_else(FailureCode::McpTransport.on_missing())?;
        self.reserve(reserved)
    }

    fn reserve(&self, bytes: usize) -> Result<tokio::sync::OwnedSemaphorePermit, RuntimeFailure> {
        let bytes = u32::try_from(bytes).map_err(FailureCode::McpTransport.redact())?;
        self.memory
            .clone()
            .try_acquire_many_owned(bytes)
            .map_err(FailureCode::McpTransport.redact())
    }

    fn end(&self, reason: McpSessionEnd) {
        self.ended.send_if_modified(|end| {
            if end.is_none() {
                *end = Some(reason);
                true
            } else {
                false
            }
        });
        self.stop.cancel();
    }

    async fn check_owner(&self) -> Result<(), RuntimeFailure> {
        match &self.config.persistence {
            Some(persistence) => persistence.validate(&self.owner).await,
            None => Ok(()),
        }
    }

    async fn send(&self, message: Value) -> Result<(), RuntimeFailure> {
        let message = JsonDocument::from_value(&message, &self.limits)
            .map_err(FailureCode::McpProtocol.redact())?;
        self.send_bytes(message.as_bytes(), None).await
    }

    async fn send_bytes(
        &self,
        bytes: &[u8],
        sent: Option<&AtomicBool>,
    ) -> Result<(), RuntimeFailure> {
        tokio::time::timeout(
            Duration::from_millis(self.config.limits.timeout_ms),
            async {
                let Transport::Stdio { input, .. } = &self.transport else {
                    let Transport::Http(http) = &self.transport else {
                        unreachable!()
                    };
                    return http.control(bytes, self).await;
                };
                let mut input = input.lock().await;
                if let Some(sent) = sent {
                    if self.stop.is_cancelled() {
                        return Err(fail(FailureCode::Cancelled));
                    }
                    sent.store(true, Ordering::Release);
                }
                input
                    .write_all(bytes)
                    .await
                    .map_err(FailureCode::McpTransport.redact())?;
                input
                    .write_all(b"\n")
                    .await
                    .map_err(FailureCode::McpTransport.redact())?;
                input
                    .flush()
                    .await
                    .map_err(FailureCode::McpTransport.redact())
            },
        )
        .await
        .map_err(FailureCode::McpTimeout.redact())?
    }

    async fn read(
        self: &Arc<Self>,
        mut output: tokio::process::ChildStdout,
    ) -> Result<(), RuntimeFailure> {
        let mut chunk = [0u8; 4096];
        let mut frame = Vec::new();
        loop {
            let count = output
                .read(&mut chunk)
                .await
                .map_err(FailureCode::McpTransport.redact())?;
            if count == 0 {
                return Err(fail(FailureCode::McpTransport));
            }
            for byte in &chunk[..count] {
                if *byte == b'\n' {
                    self.route(&frame, None, true).await?;
                    frame.clear();
                } else {
                    if frame.len() >= self.limits.max_document_bytes {
                        return Err(fail(FailureCode::McpProtocol));
                    }
                    frame.push(*byte);
                }
            }
        }
    }

    fn url_event(&self, method: &str, id: Digest) -> Result<(), RuntimeFailure> {
        self.local_event(
            method,
            obj([("interaction_id", Value::Text(id.to_string()))])?,
        )
    }

    fn local_event(&self, method: &str, params: Value) -> Result<(), RuntimeFailure> {
        if self.config.events.is_none() {
            return Ok(());
        }
        let params = JsonDocument::from_value(&params, &self.limits)
            .map_err(FailureCode::McpProtocol.redact())?;
        let reservation = self.reserve(params.as_bytes().len())?;
        self.events
            .try_send((method.into(), params, None, reservation))
            .map_err(|_| {
                self.end(McpSessionEnd::EventOverflow);
                fail(FailureCode::Budget)
            })
    }

    async fn deliver_events(&self, mut receiver: mpsc::Receiver<QueuedEvent>) {
        loop {
            let event = tokio::select! {
                biased;
                _ = self.stop.cancelled() => break,
                event = receiver.recv() => match event { Some(event) => event, None => break },
            };
            let Some(handler) = &self.config.events else {
                continue;
            };
            if self.check_owner().await.is_err() {
                self.end(McpSessionEnd::Cancelled);
                break;
            }
            let _reservation = event.3;
            let sequence = self.event_sequence.fetch_add(1, Ordering::Relaxed);
            let identity = Value::Array(vec![
                Value::Text("htlk.mcp-event/1".into()),
                Value::Text(self.owner.key().to_string()),
                Value::Integer(self.owner.generation()),
                self.stored_session
                    .as_ref()
                    .map_or(Value::Null, |session| Value::Text(session.id.to_string())),
                Value::Integer(self.epoch as i64),
                Value::Integer(sequence as i64),
            ]);
            let Ok(identity) = JsonDocument::from_value(&identity, &self.limits) else {
                self.stop.cancel();
                break;
            };
            let event = McpClientEvent {
                notification: event.2,
                owner: self.owner.clone(),
                server: self.server.clone(),
                epoch: self.epoch,
                session_id: self.stored_session.as_ref().map(|session| session.id),
                event_id: identity.digest(),
                method: event.0,
                params: event.1,
            };
            let handler = handler.clone();
            let Some(workers) = &self.executors.events else {
                self.end(McpSessionEnd::EventHandler);
                break;
            };
            let receive = match workers.submit(async move { handler.receive(event).await }) {
                Ok(receive) => receive,
                Err(_) => {
                    self.end(McpSessionEnd::EventOverflow);
                    break;
                },
            };
            let result = tokio::select! {
                biased;
                _ = self.stop.cancelled() => break,
                result = tokio::time::timeout(Duration::from_millis(self.config.limits.timeout_ms), receive) => result,
            };
            if !matches!(result, Ok(Ok(Ok(())))) {
                self.end(McpSessionEnd::EventHandler);
                break;
            }
        }
    }

    fn fail_pending(&self, code: FailureCode) {
        if let Ok(mut pending) = self.pending.lock() {
            for (_, request) in std::mem::take(&mut *pending) {
                self.finish_subscription(
                    request.subscription,
                    None,
                    request.sent.load(Ordering::Acquire),
                );
                let delivery = if request.sent.load(Ordering::Acquire) {
                    McpDelivery::PossiblySent
                } else {
                    McpDelivery::NotSent
                };
                let _ = request.reply.send(McpClientReply::failed(delivery, code));
            }
        }
    }

    pub async fn close(&self) {
        let _cleanup = self.cleanup.lock().await;
        if *self.closed.borrow() {
            return;
        }
        self.end(McpSessionEnd::Cancelled);
        self.fail_pending(FailureCode::McpTransport);
        let _ = tokio::time::timeout(self.config.options.timing.transport_close, async {
            match &self.transport {
                Transport::Stdio { input, child } => {
                    let _ = tokio::time::timeout(self.config.options.timing.stdin_close, async {
                        let _ = input.lock().await.shutdown().await;
                    })
                    .await;
                    let _ = child.lock().await.kill().await;
                },
                Transport::Http(http) => http.close(self).await,
            }
        })
        .await;
        if let (Some(persistence), Some(session)) = (&self.config.persistence, &self.stored_session)
            && let Ok(now) = persistence.clock.now_ms()
        {
            let _ = tokio::time::timeout(
                self.config.options.timing.epoch_close,
                persistence
                    .store
                    .close_mcp_epoch(&self.owner, session.id, now),
            )
            .await;
        }
        self.closed.send_replace(true);
    }
}
