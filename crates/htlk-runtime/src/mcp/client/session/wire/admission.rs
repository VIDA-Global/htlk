//! Check dispatch authority and reserve correlation state before transport I/O.
use super::*;
use exchange::Exchange;
use tokio::time::Instant;
#[cfg(test)]
mod tests;

struct Authority {
    context: Option<McpAttemptContext>,
    task_key: Option<Digest>,
    parent: Option<Arc<McpHostWorkReceipt>>,
}

impl Wire {
    pub async fn invoke_parent(
        self: &Arc<Self>,
        request: McpRequest,
        context: Option<McpAttemptContext>,
        task_key: Option<Digest>,
        parent: Option<Arc<McpHostWorkReceipt>>,
    ) -> McpClientReply {
        let authority = Authority {
            context,
            task_key,
            parent,
        };
        match self.admit(&request, authority).await {
            Err(error) => McpClientReply::error(McpDelivery::NotSent, error),
            Ok(exchange) => exchange.run(self, &request).await,
        }
    }

    async fn admit(
        &self,
        request: &McpRequest,
        authority: Authority,
    ) -> Result<Exchange, RuntimeFailure> {
        self.authorize(request, &authority).await?;
        let limits = response_limits(request)?;
        self.check_method(request, authority.task_key)?;
        let deadline = self.deadline(request, authority.context.as_ref())?;
        let cancellation = &request.cancellation;
        let checked = tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(fail(FailureCode::Cancelled)),
            _ = self.stop.cancelled() => Err(fail(FailureCode::Cancelled)),
            result = tokio::time::timeout_at(deadline, self.check_owner()) => result.unwrap_or_else(|_| Err(fail(FailureCode::McpTimeout))),
        };
        if let Err(error) = checked {
            self.end(McpSessionEnd::Cancelled);
            return Err(error);
        }
        let (key, bytes) = self.encode(request, &limits)?;
        let (reply, receive) = oneshot::channel();
        let sent = Arc::new(AtomicBool::new(false));
        let exchange = Exchange {
            key,
            bytes,
            receive,
            sent: sent.clone(),
            deadline,
            observed: None,
        };
        self.register(request, authority, &exchange, reply, limits)?;
        Ok(exchange)
    }

    async fn authorize(
        &self,
        request: &McpRequest,
        authority: &Authority,
    ) -> Result<(), RuntimeFailure> {
        if let Some(context) = &authority.context
            && (self.server.digest(&self.limits).ok() != Some(context.server)
                || !matches!(self.owner.scope(), McpOwnerScope::Run(run) if run == &context.origin.run_id))
        {
            return Err(fail(FailureCode::McpIdentity));
        }
        if request.cancellation.is_cancelled() || self.stop.is_cancelled() {
            return Err(fail(FailureCode::Cancelled));
        }
        if let Some(parent) = &authority.parent {
            parent.claim_native_dispatch().await?;
        }
        Ok(())
    }

    fn check_method(
        &self,
        request: &McpRequest,
        task_key: Option<Digest>,
    ) -> Result<(), RuntimeFailure> {
        let method = request.method.as_str();
        if method.is_empty() || !matches!(request.params, Value::Map(_)) {
            return Err(fail(FailureCode::Input));
        }
        if method == "tools/call"
            && self.config.persistence.is_some()
            && as_map(&request.params).is_ok_and(|params| params.get("task").is_some())
            && task_key.is_none()
        {
            // A raw request cannot bypass durable task intent/descriptor admission.
            return Err(fail(FailureCode::Profile));
        }
        if self.initialization.get().is_some() && method == "initialize"
            || method.starts_with("notifications/")
        {
            return Err(fail(FailureCode::Input));
        }
        Ok(())
    }

    fn deadline(
        &self,
        request: &McpRequest,
        context: Option<&McpAttemptContext>,
    ) -> Result<Instant, RuntimeFailure> {
        let mut deadline = Instant::now() + Duration::from_millis(request.timeout_ms);
        if let (Some(context), Some(persistence)) = (&context, &self.config.persistence) {
            let now = persistence.clock.now_ms()?;
            let remaining = context.deadline_ms.saturating_sub(now);
            if remaining <= 0 {
                return Err(fail(FailureCode::McpTimeout));
            }
            deadline = deadline.min(Instant::now() + Duration::from_millis(remaining as u64));
        }
        Ok(deadline)
    }

    fn encode(
        &self,
        request: &McpRequest,
        limits: &Limits,
    ) -> Result<(McpRequestId, Vec<u8>), RuntimeFailure> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if id > self.config.limits.requests_per_session as u64 || id > i64::MAX as u64 {
            return Err(fail(FailureCode::McpTransport));
        }
        let key = McpRequestId::Integer(id as i64);
        let message = obj([
            ("jsonrpc", Value::Text("2.0".into())),
            ("id", key.to_value()),
            ("method", Value::Text(request.method.clone())),
            ("params", request.params.clone()),
        ])?;
        let document =
            JsonDocument::from_value(&message, limits).map_err(FailureCode::Input.redact())?;
        Ok((key, document.as_bytes().to_vec()))
    }

    fn register(
        &self,
        request: &McpRequest,
        authority: Authority,
        exchange: &Exchange,
        reply: oneshot::Sender<McpClientReply>,
        limits: Limits,
    ) -> Result<(), RuntimeFailure> {
        let Authority {
            parent,
            task_key,
            context,
        } = authority;
        let method = request.method.as_str();
        let progress = request_token(&request.params).map_err(FailureCode::Input.redact())?;
        let mut pending = self
            .pending
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        if pending.len() >= self.config.limits.pending_requests {
            return Err(fail(FailureCode::McpTransport));
        }
        if let Some(token) = &progress {
            self.claim_progress(token)?;
        }
        let subscription = self.begin_subscription(method, &request.params)?;
        pending.insert(
            exchange.key.clone(),
            PendingRequest {
                parent,
                task_creation: method == "tools/call"
                    && as_map(&request.params)
                        .is_ok_and(|p| matches!(p.get("task"), Some(Value::Map(_)))),
                task_target: task_target(method, &request.params),
                progress: progress.map(|token| (token, ProgressCursor::default())),
                subscription,
                task_key,
                reply,
                limits,
                sent: exchange.sent.clone(),
                cancellation: request.cancellation.clone(),
                deadline: exchange.deadline,
                context,
            },
        );
        Ok(())
    }

    fn claim_progress(&self, token: &McpProgressToken) -> Result<(), RuntimeFailure> {
        let digest = JsonDocument::from_value(&token.to_value(), &self.limits)
            .map_err(FailureCode::Input.redact())?
            .digest();
        let mut used = self
            .used_progress
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        if used.contains_key(&digest) {
            return Err(fail(FailureCode::Input));
        }
        used.insert(digest, self.reserve(128)?);
        Ok(())
    }
}

fn task_target(method: &str, params: &Value) -> Option<(String, bool)> {
    if matches!(method, "tasks/get" | "tasks/result" | "tasks/cancel") {
        as_map(params)
            .ok()
            .and_then(|p| p.get("taskId"))
            .and_then(|v| as_text(v).ok())
            .map(|id| (id.into(), method == "tasks/result"))
    } else {
        None
    }
}

fn response_limits(request: &McpRequest) -> Result<Limits, RuntimeFailure> {
    let mut limits = request.response_limits.clone();
    limits.max_document_bytes = limits.max_document_bytes.min(request.max_response_bytes);
    if request.response_limits.validate().is_err()
        || [request.timeout_ms, request.cancellation_grace_ms]
            .into_iter()
            .any(|ms| {
                ms == 0
                    || ms > i64::MAX as u64
                    || std::time::Instant::now()
                        .checked_add(Duration::from_millis(ms))
                        .is_none()
            })
    {
        return Err(fail(FailureCode::Profile));
    }
    Ok(limits)
}
