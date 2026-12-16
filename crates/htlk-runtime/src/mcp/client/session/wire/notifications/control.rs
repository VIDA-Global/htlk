//! Recheck owner and delivery authorization before writing a queued control.
use super::*;
impl Wire {
    pub(in crate::mcp::client::session::wire) fn start_controls(
        self: &Arc<Self>,
        mut receive: mpsc::Receiver<ControlCommand>,
    ) {
        let wire = self.clone();
        tokio::spawn(async move {
            let mut jobs = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _=wire.stop.cancelled()=>break,
                    _=jobs.join_next(),if !jobs.is_empty()=>{},
                    command=receive.recv()=>match command {
                        None=>break,
                        Some(command)=>{
                            if jobs.len()>=2 {
                                let _=command.reply.send(McpNotificationReply{delivery:McpDelivery::NotSent,result:Err(fail(FailureCode::Budget))});
                                continue;
                            }
                            let wire=wire.clone();jobs.spawn(async move {wire.send_control(command).await;});
                        }
                    }
                }
            }
            jobs.abort_all();
        });
    }
    pub async fn roots_changed(
        &self,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpNotificationReply, RuntimeFailure> {
        if self
            .config
            .handler(McpClientService::RootsChanged)
            .is_none()
        {
            return Err(fail(FailureCode::Profile));
        }
        let document = model::envelope("notifications/roots/list_changed", obj([])?, &self.limits)?;
        validate_mcp_message(McpMessageKind::RootsChanged, &document, &self.limits)
            .map_err(FailureCode::Input.redact())?;
        self.submit_control(Control::RootsChanged, document, cancellation)
            .await
    }
    async fn submit_control(
        &self,
        control: Control,
        document: JsonDocument,
        parent: Arc<McpCancellation>,
    ) -> Result<McpNotificationReply, RuntimeFailure> {
        if parent.is_cancelled() || self.stop.is_cancelled() {
            return Err(fail(FailureCode::Cancelled));
        }
        let cancellation = Arc::new(McpCancellation::linked(&parent));
        struct Cancel(Arc<McpCancellation>);
        impl Drop for Cancel {
            fn drop(&mut self) {
                self.0.cancel();
            }
        }
        let _cancel = Cancel(cancellation.clone());
        let memory = self.reserve(document.as_bytes().len())?;
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(self.config.limits.timeout_ms);
        let (reply, receive) = oneshot::channel();
        let command = ControlCommand {
            control,
            document,
            cancellation: cancellation.clone(),
            deadline,
            reply,
            _memory: memory,
        };
        tokio::time::timeout_at(deadline,async {
            tokio::select!{biased;_=cancellation.cancelled()=>return Err(fail(FailureCode::Cancelled)),_=self.stop.cancelled()=>return Err(fail(FailureCode::Cancelled)),sent=self.controls.send(command)=>sent.map_err(|_|fail(FailureCode::McpTransport))?}
            receive.await.map_err(|_|fail(FailureCode::McpTransport))
        }).await.map_err(|_|fail(FailureCode::McpTimeout))?
    }
    async fn send_control(&self, command: ControlCommand) {
        let mut delivery = McpDelivery::NotSent;
        let result = tokio::time::timeout_at(command.deadline, async {
            if self.control_sequence.fetch_add(1, Ordering::Relaxed)
                >= self.config.limits.messages_per_session as u64
            {
                return Err(fail(FailureCode::Budget));
            }
            self.check_owner().await?;
            if self.stop.is_cancelled() || command.cancellation.is_cancelled() {
                return Err(fail(FailureCode::Cancelled));
            }
            self.check_control(&command)?;
            // Once a transport operation begins its result cannot prove no-send.
            delivery = McpDelivery::PossiblySent;
            tokio::select! {
            biased;
            _=command.cancellation.cancelled()=>Err(fail(FailureCode::Cancelled)),
            _=self.stop.cancelled()=>Err(fail(FailureCode::Cancelled)),
            result=self.send_bytes(command.document.as_bytes(),None)=>result,
            }
        })
        .await
        .unwrap_or_else(|_| Err(fail(FailureCode::McpTimeout)));
        let _ = command
            .reply
            .send(McpNotificationReply { delivery, result });
    }
    fn check_control(&self, command: &ControlCommand) -> Result<(), RuntimeFailure> {
        match &command.control {
            Control::RootsChanged => {
                if self
                    .config
                    .handler(McpClientService::RootsChanged)
                    .is_none()
                {
                    return Err(fail(FailureCode::Profile));
                }
            }
            Control::Progress {
                request,
                digest,
                update,
            } => {
                let (context, request) = self.admit_progress(request, digest, update)?;
                self.authorize_progress(context, request, &command.document)?;
            }
        }
        Ok(())
    }
    fn admit_progress(
        &self,
        request: &McpRequestId,
        digest: &Digest,
        update: &McpProgress,
    ) -> Result<(McpInteractionContext, JsonDocument), RuntimeFailure> {
        let incoming = self
            .incoming
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        if !incoming
            .get(request)
            .is_some_and(|(actual, _)| actual == digest)
        {
            return Err(fail(FailureCode::Fenced));
        }
        let mut progress = self
            .callback_progress
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        let state = progress
            .get_mut(request)
            .ok_or_else(FailureCode::Fenced.on_missing())?;
        self.advance(state, update)?;
        Ok((state.context.clone(), state.request.clone()))
    }
    fn advance(
        &self,
        state: &mut CallbackProgress,
        update: &McpProgress,
    ) -> Result<(), RuntimeFailure> {
        let now = self
            .config
            .persistence
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?
            .clock
            .now_ms()?;
        if state.cancellation.is_cancelled() || now >= state.deadline_ms {
            return Err(fail(FailureCode::Cancelled));
        }
        let mut update = update.clone();
        if state.token != *update.token() || !state.cursor.admit(&mut update) {
            return Err(fail(FailureCode::Input));
        }
        Ok(())
    }
    fn authorize_progress(
        &self,
        context: McpInteractionContext,
        request: JsonDocument,
        document: &JsonDocument,
    ) -> Result<(), RuntimeFailure> {
        let authorizer = self
            .config
            .authorizer
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let additional = authorizer.result_labels(self.owner.host(), &self.owner, document)?;
        let labels = context
            .labels
            .union(&additional, &self.limits)
            .map_err(FailureCode::Profile.redact())?;
        authorizer.authorize(
            self.owner.host(),
            McpClientAuthorization {
                origin: context.origin.as_ref(),
                action: McpClientAction::Deliver,
                owner: &self.owner,
                server: Some(
                    self.server
                        .digest(&self.limits)
                        .map_err(FailureCode::McpIdentity.redact())?,
                ),
                interaction_id: Some(context.interaction_id),
                request_digest: Some(request.digest()),
                labels: &labels,
                request: Some(&request),
                response: Some(document),
            },
        )?;
        Ok(())
    }
    pub(in crate::mcp::client::session::wire) fn progress_reporter(
        self: &Arc<Self>,
        request: &JsonDocument,
        context: &McpInteractionContext,
    ) -> Result<Option<McpProgressReporter>, RuntimeFailure> {
        let Some(token) = as_map(request.value())?
            .get("params")
            .map(request_token)
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        let mut progress = self
            .callback_progress
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        if progress.values().any(|state| state.token == token) {
            return Err(fail(FailureCode::McpProtocol));
        }
        if progress.len() >= self.config.limits.callbacks {
            return Err(fail(FailureCode::Budget));
        }
        progress.insert(
            context.request_id.clone(),
            CallbackProgress {
                token: token.clone(),
                cursor: ProgressCursor::default(),
                deadline_ms: context.deadline_ms,
                cancellation: context.cancellation.clone(),
                context: context.clone(),
                request: request.clone(),
            },
        );
        let wire = Arc::downgrade(self);
        let request_id = context.request_id.clone();
        let digest = request.digest();
        let cancellation = context.cancellation.clone();
        Ok(Some(McpProgressReporter {
            token,
            send: Arc::new(move |update| {
                let (wire, request, cancellation) =
                    (wire.clone(), request_id.clone(), cancellation.clone());
                Box::pin(async move {
                    let wire = wire
                        .upgrade()
                        .ok_or_else(FailureCode::Fenced.on_missing())?;
                    let document = update.envelope(&wire.limits)?;
                    validate_mcp_message(
                        McpMessageKind::ProgressNotification,
                        &document,
                        &wire.limits,
                    )
                    .map_err(FailureCode::Input.redact())?;
                    wire.submit_control(
                        Control::Progress {
                            request,
                            digest,
                            update,
                        },
                        document,
                        cancellation,
                    )
                    .await
                })
            }),
        }))
    }
    pub(in crate::mcp::client::session::wire) fn clear_progress(&self, id: &McpRequestId) {
        if let Ok(mut progress) = self.callback_progress.lock() {
            progress.remove(id);
        }
    }
}
