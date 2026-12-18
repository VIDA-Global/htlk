//! Start the selected transport and reserve control capacity before accepting traffic.
use super::*;
#[cfg(test)]
mod tests;
type Output = Option<tokio::process::ChildStdout>;

impl Wire {
    pub(in crate::mcp::client::session) fn start(
        supervisor: &Supervisor,
        request: Opening,
        epoch: u64,
        stop: Arc<McpCancellation>,
        stored_session: Option<crate::store::McpStoredSession>,
    ) -> Result<Arc<Self>, RuntimeFailure> {
        let Opening {
            owner,
            server,
            endpoint,
            mut limits,
            ..
        } = request;
        let config = supervisor.config.clone();
        limits.max_document_bytes = limits.max_document_bytes.min(config.limits.frame_bytes);
        let (transport, output) = transport(endpoint, &server, &owner, &limits, &config)?;
        let (events, receiver) = mpsc::channel(config.limits.events);
        let (controls, control_receiver) = mpsc::channel(config.limits.pending_requests);
        let memory = Arc::new(tokio::sync::Semaphore::new(config.limits.retained_bytes));
        let task_cancel_memory = reserve(&memory, &config)?;
        let wire = Arc::new(Self {
            dispatcher: supervisor.dispatcher.clone(),
            owner,
            server,
            epoch,
            initialization: OnceLock::new(),
            stop,
            stored_session,
            closed: tokio::sync::watch::channel(false).0,
            ended: tokio::sync::watch::channel(None).0,
            server_events: tokio::sync::watch::channel(output.is_some().then_some(true)).0,
            memory,
            _task_cancel_memory: task_cancel_memory,
            task_controls: Arc::new(tokio::sync::Semaphore::new(config.limits.pending_requests)),
            task_cancel_controls: Arc::new(tokio::sync::Semaphore::new(
                config.options.cancel_slots,
            )),
            accepted_callbacks: Mutex::new(Default::default()),
            task_waits: Mutex::new(Default::default()),
            config,
            limits,
            transport,
            pending: Mutex::new(BTreeMap::new()),
            next: AtomicU64::new(1),
            task_sequence: AtomicU64::new(1),
            events,
            event_sequence: AtomicU64::new(1),
            received: AtomicU64::new(0),
            cleanup: tokio::sync::Mutex::new(()),
            executors: supervisor.executors.clone(),
            incoming: Mutex::new(BTreeMap::new()),
            used_progress: Mutex::new(Default::default()),
            subscriptions: Mutex::new(Default::default()),
            callback_progress: Mutex::new(Default::default()),
            task_progress: Mutex::new(Default::default()),
            controls,
            control_sequence: AtomicU64::new(0),
        });
        wire.start_controls(control_receiver);
        wire.read_until_closed(output);
        let consumer = wire.clone();
        tokio::spawn(async move {
            consumer.deliver_events(receiver).await;
        });
        wire.watch_owner();
        Ok(wire)
    }

    fn read_until_closed(self: &Arc<Self>, output: Output) {
        let reader = self.clone();
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = async {
                    reader.stop.cancelled().await;
                    let active = reader.pending.lock().is_ok_and(|pending| !pending.is_empty());
                    if active { tokio::time::sleep(Duration::from_millis(reader.config.limits.cancellation_grace_ms)).await; }
                } => Err(fail(FailureCode::Cancelled)),
                result = async {
                    if let Some(output) = output { reader.read(output).await }
                    else { std::future::pending().await }
                } => result,
            };
            let code = result.err().map_or(FailureCode::McpTransport, |e| e.code());
            reader.end(match code {
                FailureCode::Cancelled => McpSessionEnd::Cancelled,
                FailureCode::McpProtocol => McpSessionEnd::Protocol,
                _ => McpSessionEnd::Transport,
            });
            reader.fail_pending(code);
            reader.stop.cancel();
            reader.close().await;
        });
    }

    fn watch_owner(self: &Arc<Self>) {
        if self.config.persistence.is_some() {
            let watcher = self.clone();
            tokio::spawn(async move {
                while !watcher.stop.is_cancelled() {
                    let checked = tokio::select! {
                        biased;
                        _ = watcher.stop.cancelled() => break,
                        result = watcher.check_owner() => result,
                    };
                    if checked.is_err() {
                        watcher.end(McpSessionEnd::Cancelled);
                        break;
                    }
                    tokio::select! {
                        _ = watcher.stop.cancelled() => break,
                        _ = tokio::time::sleep(watcher.config.options.timing.owner_poll) => {}
                    }
                }
            });
        }
    }
}

fn reserve(
    memory: &Arc<tokio::sync::Semaphore>,
    config: &McpClientConfig,
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>, RuntimeFailure> {
    // Reserve cancellation bytes before any application/control saturation.
    // Client validation checks the request and reply budget across all slots.
    let task_cancel_memory = if config.task_receiver.is_some() {
        Some(
            memory
                .clone()
                .try_acquire_many_owned(config.options.cancel_reserve_bytes as u32)
                .map_err(FailureCode::Budget.redact())?,
        )
    } else {
        None
    };
    Ok(task_cancel_memory)
}

fn transport(
    endpoint: McpEndpoint,
    server: &ServerIdentity,
    owner: &McpOwner,
    limits: &Limits,
    config: &McpClientConfig,
) -> Result<(Transport, Output), RuntimeFailure> {
    Ok(match endpoint {
        McpEndpoint::Stdio {
            program,
            arguments,
            environment,
        } if server.transport() == McpTransport::Stdio => {
            let mut child = tokio::process::Command::new(program)
                .args(arguments)
                .envs(environment)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(FailureCode::McpTransport.redact())?;
            let input = child
                .stdin
                .take()
                .ok_or_else(FailureCode::McpTransport.on_missing())?;
            let output = child
                .stdout
                .take()
                .ok_or_else(FailureCode::McpTransport.on_missing())?;
            (
                Transport::Stdio {
                    child: tokio::sync::Mutex::new(child),
                    input: tokio::sync::Mutex::new(input),
                },
                Some(output),
            )
        },
        McpEndpoint::Http { url, headers }
            if server.transport() == McpTransport::StreamableHttp =>
        {
            (
                Transport::Http(http::Http::new(
                    url,
                    headers,
                    owner,
                    server,
                    limits,
                    config.credentials.clone(),
                )?),
                None,
            )
        },
        _ => return Err(fail(FailureCode::McpIdentity)),
    })
}
