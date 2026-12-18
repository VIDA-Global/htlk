//! One durable, ancestor-accounted host operation, separate from callback execution.
use super::*;
use crate::mcp::client::interactions::Target;
use crate::mcp::{as_map, get};
use crate::store::McpStoredInteraction;

/// Protected bounded evidence of the actual operation under a host-work claim.
/// A native RPC outcome is separate from the handler's mapped sampling result.
#[derive(Clone)]
pub struct McpHostWorkEvidence {
    /// Stable durable operation claim.
    pub claim_id: Digest,
    /// Host-selected routing and input/context identities.
    pub descriptor: Value,
    /// Native outcome envelope: delivery plus exact `raw` or `protocol_error`
    /// bytes/digests, or a redacted local failure. None is unknown, not no work.
    pub native_outcome: Option<Value>,
}

/// Receipt for exactly one accounted operation. This is an attribution/idempotency
/// address, not permission to launch an independent workflow or additional calls.
/// Hosts must pass this identity to provider deduplication/status APIs when supported.
#[derive(Clone)]
pub struct McpHostWorkReceipt {
    session: McpClientSession,
    pub(super) depth: usize,
    host: McpInteractionHost,
    owner: McpOwner,
    server: Digest,
    dispatched: Arc<std::sync::atomic::AtomicBool>,
    /// Stable interaction identity, independent of ownership takeover.
    pub(super) interaction_id: Digest,
    /// Stable durable claim identity for the one operation charged to all ancestors.
    claim_id: Digest,
    /// Real graph ancestry, absent for explicitly budgeted host-session work.
    origin: Option<McpOperationOrigin>,
    /// Maximum inherited absolute deadline.
    deadline_ms: i64,
    /// Parent-linked stop signal. Cancellation never proves provider rollback.
    cancellation: Arc<McpCancellation>,
    /// Minimum protection of operation inputs and evidence.
    labels: crate::records::SecurityLabels,
}

impl McpHostWorkReceipt {
    /// Stable parent interaction address.
    pub fn interaction_id(&self) -> Digest {
        self.interaction_id
    }

    /// Stable durable identity of the single accounted operation.
    pub fn claim_id(&self) -> Digest {
        self.claim_id
    }

    /// Real originating invocation and attempt, when established.
    pub fn origin(&self) -> Option<&McpOperationOrigin> {
        self.origin.as_ref()
    }

    /// Inherited absolute deadline; hosts cannot extend this authority.
    pub fn deadline_ms(&self) -> i64 {
        self.deadline_ms
    }

    /// Parent-linked cooperative cancellation.
    pub fn cancellation(&self) -> &Arc<McpCancellation> {
        &self.cancellation
    }

    /// Minimum operation protection.
    pub fn labels(&self) -> &crate::records::SecurityLabels {
        &self.labels
    }

    /// Dispatches the one native child RPC covered by this receipt. Its callbacks
    /// inherit real interaction ancestry, cancellation and all run reservations.
    /// This cannot create a second workflow with independent budgets. The host
    /// chooses the endpoint and maps the protected reply to a sampling result.
    pub async fn invoke(&self, mut request: crate::mcp::McpRequest) -> McpClientReply {
        let session = &self.session;
        use std::sync::atomic::Ordering;
        let rejected = |code| McpClientReply::failed(crate::mcp::McpDelivery::NotSent, code);
        if !self.matches_session() {
            return rejected(FailureCode::McpIdentity);
        }
        let record = match self.host.record(&self.owner, self.interaction_id).await {
            Ok(record) => record,
            Err(error) => return rejected(error.code()),
        };
        if record.state != crate::store::McpWorkState::Intent || self.cancellation.is_cancelled() {
            return rejected(FailureCode::Cancelled);
        }
        let now = match self.host.persistence.clock.now_ms() {
            Ok(now) => now,
            Err(error) => return rejected(error.code()),
        };
        let remaining = self.deadline_ms.saturating_sub(now);
        if remaining <= 0 {
            return rejected(FailureCode::McpTimeout);
        }
        if self.dispatched.swap(true, Ordering::AcqRel) {
            return rejected(FailureCode::EffectUncertain);
        }
        request.timeout_ms = request.timeout_ms.min(remaining as u64);
        // The exact native outcome has its own bounded durable evidence envelope.
        request.max_response_bytes = request.max_response_bytes.min(
            self.host
                .persistence
                .store
                .config()
                .limits
                .max_document_bytes
                / 16,
        );
        let mut cancellation = McpCancellation::linked(&self.cancellation);
        cancellation
            .parents
            .push(request.cancellation.state.clone());
        cancellation
            .parents
            .extend(request.cancellation.parents.iter().cloned());
        request.cancellation = Arc::new(cancellation);
        let context = self
            .origin
            .clone()
            .map(|origin| crate::mcp::McpAttemptContext {
                origin,
                server: self.server,
                deadline_ms: self.deadline_ms,
                labels: self.labels.clone(),
                graph_attempt: None,
            });
        session
            .invoke_parent(request, context, None, Some(Arc::new(self.clone())))
            .await
    }

    fn matches_session(&self) -> bool {
        let session = &self.session;
        session.owner().key() == self.owner.key()
            && session.owner().generation() == self.owner.generation()
            && session
                .server()
                .digest(session.representation_limits())
                .ok()
                == Some(self.server)
    }

    pub(super) async fn claim_native_dispatch(&self) -> Result<(), RuntimeFailure> {
        self.host
            .persistence
            .store
            .claim_mcp_native_operation(
                &self.owner,
                self.interaction_id,
                self.claim_id,
                self.host.persistence.clock.now_ms()?,
            )
            .await
            .map_err(|error| fail(error.code()))
    }

    pub(super) async fn retain_native_outcome(
        &self,
        reply: &McpClientReply,
    ) -> Result<(), RuntimeFailure> {
        let payload = session::wire::outcome_value(reply)?;
        let labels = match &reply.result {
            Ok(Ok(result)) => {
                self.host
                    .authorizer
                    .result_labels(self.owner.host(), &self.owner, result)?
            },
            Ok(Err(error)) => self.host.authorizer.result_labels(
                self.owner.host(),
                &self.owner,
                error.document(),
            )?,
            Err(_) => self.labels.clone(),
        };
        self.host
            .persistence
            .store
            .retain_mcp_native_outcome(
                &self.owner,
                self.interaction_id,
                payload,
                labels,
                self.host.persistence.clock.now_ms()?,
            )
            .await
            .map_err(|error| fail(error.code()))
    }
}

/// Native single-operation wrapper minted only after durable callback admission.
/// Clones share one durable claim: they cannot spend the same reservation twice.
/// Use `run` for an actual host model operation, returning its protocol result and
/// trusted usage. Completion is persisted before control returns to the handler.
/// Arbitrary child `Runtime::start_run` calls do not inherit this accounting.
#[derive(Clone)]
pub struct McpHostWork {
    session: McpClientSession,
    host: McpInteractionHost,
    owner: McpOwner,
    record: McpStoredInteraction,
    cancellation: Arc<McpCancellation>,
}

impl McpHostWork {
    pub(super) fn new(
        host: McpInteractionHost,
        owner: McpOwner,
        record: McpStoredInteraction,
        cancellation: Arc<McpCancellation>,
        session: McpClientSession,
    ) -> Self {
        Self {
            session,
            host,
            owner,
            record,
            cancellation,
        }
    }

    /// Stable parent address, usable for protected evidence inspection.
    pub fn interaction_id(&self) -> Digest {
        self.record.id
    }

    /// Executes at most one host operation under the existing ancestor reservation.
    /// `descriptor` is bounded protected host evidence (for example selected model,
    /// context digest and provider request identity), reauthorized before dispatch.
    /// The closure must perform only the one operation represented by the receipt;
    /// additional operations need their own independently admitted reservations.
    /// A saved known result is returned without constructing/polling another operation.
    ///
    /// # Errors
    /// Returns denial, cancellation, deadline, stale authority, storage failure, or
    /// uncertainty when a previous claim has no known completion. Never blind retry.
    pub async fn run<F, Fut>(
        &self,
        descriptor: JsonDocument,
        operation: F,
    ) -> Result<McpServiceOutcome, RuntimeFailure>
    where
        F: FnOnce(McpHostWorkReceipt) -> Fut,
        Fut: Future<Output = McpServiceOutcome> + Send,
    {
        let (mut old, settlement) = self
            .host
            .persistence
            .store
            .mcp_work_outcome(&self.owner, self.record.id)
            .await
            .map_err(|error| fail(error.code()))?;
        let descriptor_labels = self.authorize_dispatch(&mut old, &descriptor).await?;
        if (old.reply.is_some() || settlement.is_some())
            && old.work_delivery != McpWorkDelivery::Uncertain
        {
            return decode(&old, settlement.as_ref(), &self.host.limits);
        }
        if self.cancellation.is_cancelled() {
            return Err(fail(FailureCode::Cancelled));
        }
        let (old, receipt) = self.claim(old.id, descriptor_labels, descriptor).await?;
        // The independent I/O supervisor enforces the absolute deadline even if
        // this host future blocks. We keep polling cooperative late completion so
        // protected evidence survives without publishing an expired response.
        let outcome = operation(receipt).await;
        let saved = self.host.finish(&self.owner, &old, outcome).await?;
        decode(&saved, None, &self.host.limits)
    }

    async fn authorize_dispatch(
        &self,
        old: &mut McpStoredInteraction,
        descriptor: &JsonDocument,
    ) -> Result<crate::records::SecurityLabels, RuntimeFailure> {
        let labels =
            self.host
                .authorizer
                .result_labels(self.owner.host(), &self.owner, descriptor)?;
        old.labels = old
            .labels
            .union(&labels, &self.host.limits)
            .map_err(FailureCode::Profile.redact())?;
        self.host.authorize(
            self.owner.host(),
            &self.owner,
            Target {
                server: self.host.server(&self.owner, old).await?,
                record: old,
            },
            McpClientAction::Dispatch,
            Some(descriptor),
        )?;
        Ok(labels)
    }

    async fn claim(
        &self,
        id: Digest,
        descriptor_labels: crate::records::SecurityLabels,
        descriptor: JsonDocument,
    ) -> Result<(McpStoredInteraction, McpHostWorkReceipt), RuntimeFailure> {
        let claim_id = self
            .host
            .persistence
            .store
            .claim_mcp_host_operation(
                &self.owner,
                id,
                descriptor_labels,
                descriptor,
                self.host.persistence.clock.now_ms()?,
            )
            .await
            .map_err(|error| {
                fail(if matches!(error, crate::store::StoreError::Conflict) {
                    FailureCode::EffectUncertain
                } else {
                    error.code()
                })
            })?;
        let old = self.host.record(&self.owner, id).await?;
        let receipt = McpHostWorkReceipt {
            session: self.session.clone(),
            depth: old.depth,
            host: self.host.clone(),
            owner: self.owner.clone(),
            server: self.host.server(&self.owner, &old).await?,
            dispatched: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            interaction_id: old.id,
            claim_id,
            origin: old.origin.clone(),
            deadline_ms: old.deadline_ms,
            cancellation: self.cancellation.clone(),
            labels: old.labels.clone(),
        };
        Ok((old, receipt))
    }
}

impl McpInteractionHost {
    /// Inspects actual claimed operation evidence under the interaction's current
    /// grant. Inspection performs no dispatch and cannot release uncertain work.
    ///
    /// # Errors
    /// Returns denial, missing interaction, corrupt evidence or storage failure.
    pub async fn inspect_work(
        &self,
        actor: &HostContext,
        owner: &McpOwner,
        id: Digest,
    ) -> Result<Option<McpHostWorkEvidence>, RuntimeFailure> {
        let (record, evidence) = self
            .persistence
            .store
            .mcp_host_work_evidence(owner, id)
            .await
            .map_err(|error| fail(error.code()))?;
        self.authorize(
            actor,
            owner,
            Target {
                server: self.server(owner, &record).await?,
                record: &record,
            },
            McpClientAction::Inspect,
            None,
        )?;
        Ok(evidence)
    }

    /// Recovers a known host-work outcome by its original stable interaction ID.
    /// This never opens a connection or launches work. Unknown completion requires
    /// explicit provider reconciliation, including after callback interruption.
    ///
    /// # Errors
    /// Returns denial, missing evidence, unknown completion or storage failure.
    pub async fn recover_work(
        &self,
        actor: &HostContext,
        owner: &McpOwner,
        id: Digest,
    ) -> Result<McpServiceOutcome, RuntimeFailure> {
        let (record, settlement) = self
            .persistence
            .store
            .mcp_work_outcome(owner, id)
            .await
            .map_err(|error| fail(error.code()))?;
        self.authorize(
            actor,
            owner,
            Target {
                server: self.server(owner, &record).await?,
                record: &record,
            },
            McpClientAction::Inspect,
            None,
        )?;
        if record.work_delivery == McpWorkDelivery::Uncertain {
            return Err(fail(FailureCode::EffectUncertain));
        }
        decode(&record, settlement.as_ref(), &self.limits)
    }
}

fn decode(
    record: &McpStoredInteraction,
    settlement: Option<&crate::store::McpLateReply>,
    limits: &Limits,
) -> Result<McpServiceOutcome, RuntimeFailure> {
    let reply = JsonDocument::new(
        settlement
            .map(|evidence| evidence.reply.as_slice())
            .or(record.reply.as_deref())
            .ok_or_else(FailureCode::EffectUncertain.on_missing())?,
        limits,
    )
    .map_err(FailureCode::McpProtocol.redact())?;
    let fields = as_map(reply.value())?;
    let result = if let Some(result) = fields.get("result") {
        Ok(JsonDocument::from_value(result, limits).map_err(FailureCode::McpProtocol.redact())?)
    } else {
        Err(McpRpcError::new(
            JsonDocument::from_value(get(fields, "error")?, limits)
                .map_err(FailureCode::McpProtocol.redact())?,
        )?)
    };
    Ok(McpServiceOutcome {
        result,
        delivery: record.work_delivery,
        labels: record.labels.clone(),
        usage: settlement
            .map_or(record.usage.as_ref(), |evidence| evidence.usage.as_ref())
            .map(usage)
            .transpose()?,
    })
}

fn usage(value: &Value) -> Result<McpUsage, RuntimeFailure> {
    let fields = as_map(value)?;
    Ok(McpUsage {
        input_tokens: counter(get(fields, "input_tokens")?)?,
        output_tokens: counter(get(fields, "output_tokens")?)?,
        cost: cost(get(fields, "cost")?)?,
        provider_operation_id: operation_id(get(fields, "provider_operation_id")?)?,
    })
}

fn operation_id(value: &Value) -> Result<Option<String>, RuntimeFailure> {
    match value {
        Value::Null => Ok(None),
        value => Ok(Some(crate::mcp::as_text(value)?.into())),
    }
}

fn counter(value: &Value) -> Result<Option<u64>, RuntimeFailure> {
    match value {
        Value::Null => Ok(None),
        Value::Integer(n) if *n >= 0 => Ok(Some(*n as u64)),
        _ => Err(fail(FailureCode::McpProtocol)),
    }
}

fn cost(value: &Value) -> Result<Option<McpCost>, RuntimeFailure> {
    if matches!(value, Value::Null) {
        return Ok(None);
    }
    let cost = as_map(value)?;
    Ok(Some(McpCost {
        amount: counter(get(cost, "amount")?)?.ok_or_else(FailureCode::McpProtocol.on_missing())?,
        unit: crate::mcp::as_text(get(cost, "unit")?)?.into(),
    }))
}

#[cfg(all(test, feature = "sqlite"))]
mod audit_tests {
    mod authority;
    use super::*;
    use crate::clock::CoordinatorClock;
    use crate::store::McpLateEvidence;

    struct Clock;

    impl CoordinatorClock for Clock {
        fn now_ms(&self) -> Result<i64, RuntimeFailure> {
            Ok(10)
        }
    }

    struct Policy;

    impl McpClientAuthorizer for Policy {
        fn authorize(
            &self,
            _: &HostContext,
            _: McpClientAuthorization<'_>,
        ) -> Result<(), RuntimeFailure> {
            Ok(())
        }
    }

    fn doc(raw: &str) -> JsonDocument {
        JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
    }

    #[test]
    fn cached_run_reuses_selected_settlement_even_without_an_original_wire_reply() {
        actix::System::new().block_on(async {
            let store = crate::store::SqliteStore::in_memory(Default::default()).await.unwrap();
            let actor = HostContext::new("alice".into(), &Limits::default()).unwrap();
            let owner = store.acquire_mcp_owner(&actor, "cache", 1, 1000).await.unwrap();
            let bounds = McpClientLimits { timeout_ms: 2_000, ..Default::default() };
            let config = McpClientConfig::new(bounds, BTreeMap::new(), None).unwrap()
                .with_persistence(McpClientPersistence::new(store.clone(), Arc::new(Clock)))
                .with_authorizer(Arc::new(Policy));
            let client = NativeMcpClient::new(config.clone()).unwrap();
            let server = ServerIdentity::new("peer".into(), htlk_executable::McpTransport::Stdio, "peer".into(), "1".into(), &Limits::default()).unwrap();
            let session = client.open(owner.clone(), server, crate::mcp::McpEndpoint::Stdio { program: "node".into(),
                arguments: vec!["--input-type=module".into(), "-e".into(), r#"import{createInterface}from'node:readline';for await(const line of createInterface({input:process.stdin})){const r=JSON.parse(line);if(r.method==='initialize')console.log(JSON.stringify({jsonrpc:'2.0',id:r.id,result:{protocolVersion:'2025-11-25',serverInfo:{name:'peer',version:'1'},capabilities:{}}}));}"#.into()], environment: BTreeMap::new() }, Limits::default(), Arc::new(McpCancellation::new())).await.unwrap();
            let record = store.receive_mcp_interaction(&owner,crate::store::McpInteractionIngress{session: session.durable_identity().unwrap(),request: br#"{"jsonrpc":"2.0","id":1,"method":"sampling/createMessage","params":{"messages":[],"maxTokens":10}}"#.to_vec(),labels: Default::default(),deadline_ms: 900,now_ms: 3,maximum_records: 8}).await.unwrap();
            store.begin_mcp_work(&owner, record.id, 4, 8, 1).await.unwrap();
            let work = McpHostWork::new(McpInteractionHost::new(config).unwrap(), owner.clone(), record.clone(), Arc::new(McpCancellation::new()), session);
            authority::check(&work).await;
            authority::cancelled(&work).await;
            let late = br#"{"jsonrpc":"2.0","id":1,"result":{"role":"assistant","model":"known","content":{"type":"text","text":"actual result"}}}"#.to_vec();
            let evidence = store.retain_mcp_late_reply(&owner,record.id,McpLateEvidence{reply: late,labels: Default::default(),work_delivery: McpWorkDelivery::Completed,usage: None},4).await.unwrap();
            store.settle_mcp_work(&owner, record.id, evidence, 12).await.unwrap();
            let recovered = work.run(doc("{}"), |_| async { panic!("cached settlement must not construct another model operation") }).await.unwrap();
            assert_eq!(get(as_map(recovered.result.unwrap().value()).unwrap(), "model").unwrap(), &Value::Text("known".into()));
            assert_eq!(store.mcp_owner_usage(&owner).await.unwrap().calls_spent, 1);
            assert!(store.mcp_interaction(&owner, record.id).await.unwrap().reply.is_none());
            client.shutdown().await.unwrap();
        });
    }
}
