use htlk::{
    compiler::{
        CompilationSuccess,
        executable::{
            ExecutionLimits, Identifier,
            cbor::{Limits, Value},
            digest::{Digest, hash_bytes},
        },
    },
    runtime::{
        Authorization, HostContext, NativeRegistry, RunStartRequest, Runtime, RuntimeConfig,
        RuntimePolicy,
        execution::{
            ExecutionConfig, ExecutionEngine, ExecutionScope, ProcessingBudget, ProcessingGrant,
            ReplyReceipt, RunView, WaitView,
        },
        failure::{FailureCode, RuntimeFailure},
        identity::{RunId, WaitId},
        inspection::{
            ContentKind, DiscoveryTarget, EntityId, InspectionContext, InspectionPolicy,
            InspectionTarget, Inspector, OriginalArtifactResult, RunSelector,
        },
        mcp::McpFuture,
        records::{InputValue, RunStatus, SecurityLabels},
        store::{RecordFamily, RecordKey, RunLease, Store},
    },
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

pub const SOURCE: &str = r#"
ir_version="0.1"
graph example.host_input {
  inputs={prompt=json}
  outputs={answer=string}
  nodes{request_input=wait(string){topic="example.host_input" timeout_ms=1800000}}
  edges{
    edge request{from=inputs.prompt to=request_input.inputs.request}
    edge response{from=request_input.outputs.value to=outputs.answer}
  }
}"#;

struct Access;

impl htlk::runtime::clock::CoordinatorClock for Access {
    fn now_ms(&self) -> Result<i64, RuntimeFailure> {
        Ok(1000)
    }
}

impl RuntimePolicy for Access {
    fn authorize(&self, host: &HostContext, _: Authorization<'_>) -> Result<(), RuntimeFailure> {
        if host.principal() == "reader" {
            Ok(())
        } else {
            Err(RuntimeFailure::new(FailureCode::Policy))
        }
    }

    fn input_labels(
        &self,
        _: &HostContext,
        _: Digest,
        _: &Identifier,
        _: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::new(vec!["protected".into()], &Limits::default()).unwrap())
    }
}

impl InspectionPolicy for Access {
    fn discover(&self, c: &InspectionContext, _: &DiscoveryTarget<'_>) -> bool {
        c.host().principal() == "reader"
    }

    fn structure(&self, c: &InspectionContext, _: &InspectionTarget<'_>) -> bool {
        c.host().principal() == "reader"
    }

    fn content(&self, c: &InspectionContext, _: &InspectionTarget<'_>, kind: ContentKind) -> bool {
        c.host().principal() == "reader" && kind == ContentKind::ArtifactValue
    }
}

type Reservation = (RunId, String, i64, Option<Duration>);

#[derive(Default)]
struct Meter(Mutex<Vec<Reservation>>);

impl ProcessingBudget for Meter {
    fn reserve<'a>(&'a self, lease: &'a RunLease) -> McpFuture<'a, Option<ProcessingGrant>> {
        Box::pin(async move {
            let mut log = self.0.lock().unwrap();
            let id = i64::try_from(log.len()).unwrap();
            log.push((
                lease.run_id().clone(),
                lease.owner().into(),
                lease.fence(),
                None,
            ));
            Ok(Some(ProcessingGrant {
                id,
                allowance: Duration::from_secs(30),
            }))
        })
    }

    fn settle<'a>(
        &'a self,
        lease: &'a RunLease,
        grant: ProcessingGrant,
        elapsed: Duration,
    ) -> McpFuture<'a, ()> {
        Box::pin(async move {
            let mut log = self.0.lock().unwrap();
            let (id, owner, fence, previous) = &mut log[usize::try_from(grant.id).unwrap()];
            assert_eq!(id, lease.run_id());
            assert_eq!(owner, lease.owner());
            assert_eq!(*fence, lease.fence());
            assert!(previous.replace(elapsed).is_none());
            Ok(())
        })
    }
}

struct Host {
    runtime: Arc<Runtime>,
    caller: HostContext,
    meter: Arc<Meter>,
}

impl Host {
    fn new(store: &Store, registry: NativeRegistry) -> Self {
        let meter = Arc::new(Meter::default());
        let runtime = Runtime::new(
            store.clone(),
            Arc::new(registry),
            Arc::new(Access),
            RuntimeConfig::default(),
        )
        .unwrap()
        .with_clock(Arc::new(Access))
        .with_processing_budget(meter.clone());
        let caller = HostContext::new("reader".into(), &Limits::default()).unwrap();
        Self {
            runtime: Arc::new(runtime),
            caller,
            meter,
        }
    }

    async fn attach(&self, id: &RunId) -> ExecutionEngine {
        let config = ExecutionConfig {
            scope: ExecutionScope::Attached,
            ..Default::default()
        };
        let engine = ExecutionEngine::launch(self.runtime.clone(), config).unwrap();
        engine.attach_run(id).await.unwrap();
        engine
    }

    async fn observe(&self, id: &RunId, ready: impl Fn(&RunView) -> bool) -> RunView {
        actix::clock::timeout(Duration::from_secs(45), async {
            loop {
                let view = self.runtime.inspect_run(&self.caller, id).await.unwrap();
                if ready(&view) {
                    return view;
                }
                assert!(!view.header.status.is_terminal(), "{:?}", view.failure);
                actix::clock::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    }

    async fn stop(self, engine: ExecutionEngine, run: &RunId) {
        engine.shutdown_and_confirm().await;
        let log = self.meter.0.lock().unwrap();
        assert!(!log.is_empty());
        assert!(
            log.iter()
                .all(|(id, _, _, elapsed)| id == run && elapsed.is_some())
        );
    }
}

pub struct Pending {
    run: RunId,
    wait: WaitId,
    fingerprint: Digest,
    expires: i64,
}

fn prompt() -> Value {
    Value::Array(vec![
        Value::Text("not executable: }".into()),
        Value::Array(vec![Value::Integer(42)]),
    ])
}

async fn admit(host: &Host, fingerprint: Digest, deadline: i64) -> RunId {
    let inputs = BTreeMap::from([("prompt".parse().unwrap(), InputValue::Inline(prompt()))]);
    let limits = ExecutionLimits::new().with_timeout_ms(1000).unwrap();
    let request = RunStartRequest {
        context: &host.caller,
        fingerprint,
        inputs: &inputs,
        idempotency_key: "start",
        limits: Some(&limits),
    };
    let rt = &host.runtime;
    let digest = |at| {
        rt.start_run_request_digest(&host.caller, fingerprint, &inputs, Some(&limits), Some(at))
            .unwrap()
    };
    assert_ne!(digest(deadline), digest(deadline + 1));
    let lookup = |at| rt.reconcile_run_start(request, Some(at));
    assert_eq!(lookup(deadline).await.unwrap(), None);
    let started = rt.start_run_not_after(request, deadline).await.unwrap();
    assert_eq!(lookup(deadline).await.unwrap().unwrap(), started);
    assert_eq!(
        lookup(deadline + 1).await.unwrap_err().code(),
        FailureCode::IdempotencyConflict
    );
    started.run_id
}

pub async fn start(store: Store, graph: CompilationSuccess, registry: NativeRegistry) -> Pending {
    let host = Host::new(&store, registry);
    host.runtime
        .register_graph(&host.caller, &graph.executable_bytes, &[])
        .await
        .unwrap();
    let deadline = 1900;
    let run = admit(&host, graph.fingerprint, deadline).await;
    let engine = host.attach(&run).await;
    let view = host
        .observe(&run, |v| v.header.owner.is_none() && !v.waits.is_empty())
        .await;
    let [wait] = view.waits.as_slice() else {
        panic!("expected one wait")
    };
    assert_eq!(view.header.fingerprint, graph.fingerprint);
    assert_eq!(wait.scope_instance_id, view.header.root_scope);
    assert_eq!(wait.generation, 0);
    assert_eq!(wait.purpose, "input");
    assert_eq!(wait.state, "open");
    assert_eq!(wait.topic, "example.host_input");
    assert_eq!(wait.expires_at, deadline);
    verify_prompt(&store, &host, &run, wait).await;
    host.stop(engine, &run).await;
    store.close().await.unwrap();
    Pending {
        run,
        wait: wait.wait_id,
        fingerprint: graph.fingerprint,
        expires: wait.expires_at,
    }
}

async fn verify_prompt(store: &Store, host: &Host, run: &RunId, wait: &WaitView) {
    let id = wait.request_artifact_id.unwrap();
    let value = host.runtime.read_artifact(&host.caller, id).await.unwrap();
    assert_eq!(value.value, prompt());
    let inspector = Inspector::new(store.clone(), Arc::new(Access));
    let context = InspectionContext::new(host.caller.clone(), None);
    let pin = inspector
        .open_snapshot(&context, RunSelector::Id(run.clone()), None)
        .await
        .unwrap();
    let key = RecordKey {
        family: RecordFamily::Artifact,
        id: id.to_string(),
    };
    let selected = inspector
        .select(&context, &pin, EntityId::Record(key))
        .await
        .unwrap();
    let OriginalArtifactResult::Available(original) = inspector
        .read_original_artifact(&context, &pin, &selected.reference, 65536)
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(original.bytes(), b"\x82\x71not executable: }\x81\x18\x2a");
    assert_eq!(
        hash_bytes(original.bytes()),
        value.metadata.storage_reference()
    );
    assert_eq!(original.protection.artifact.as_ref(), Some(&value.metadata));
}

pub async fn finish(store: Store, pending: Pending, registry: NativeRegistry) -> ReplyReceipt {
    let Pending {
        run,
        wait,
        fingerprint,
        expires,
    } = pending;
    let host = Host::new(&store, registry);
    let rt = &host.runtime;
    let caller = &host.caller;
    let view = rt.inspect_run(caller, &run).await.unwrap();
    assert_eq!(view.header.fingerprint, fingerprint);
    assert_eq!(view.waits[0].wait_id, wait);
    assert_eq!(view.waits[0].expires_at, expires);
    let answer = Value::Text("retained answer".into());
    let lookup = || rt.reconcile_reply(caller, wait, answer.clone(), "answer");
    assert_eq!(lookup().await.unwrap(), None);
    assert!(host.meter.0.lock().unwrap().is_empty());
    let engine = host.attach(&run).await;
    let denied = HostContext::new("other".into(), &Limits::default()).unwrap();
    assert_eq!(
        rt.submit_reply(&denied, wait, answer.clone(), "answer")
            .await
            .unwrap_err()
            .code(),
        FailureCode::Policy
    );
    assert_eq!(
        rt.submit_approval(caller, wait, fingerprint, true, "answer")
            .await
            .unwrap_err()
            .code(),
        FailureCode::Policy
    );
    let receipt = rt
        .submit_reply(caller, wait, answer.clone(), "answer")
        .await
        .unwrap();
    assert_eq!(lookup().await.unwrap().unwrap(), receipt);
    let done = host.observe(&run, |v| v.header.status.is_terminal()).await;
    assert_eq!(done.header.status, RunStatus::Succeeded);
    let Some(Value::Map(outputs)) = done.outputs else {
        panic!()
    };
    let Some(Value::Map(output)) = outputs.get("answer") else {
        panic!()
    };
    let Some(Value::Text(id)) = output.get("artifact_id") else {
        panic!()
    };
    assert_eq!(
        rt.read_artifact(caller, id.parse().unwrap())
            .await
            .unwrap()
            .value,
        answer
    );
    host.stop(engine, &run).await;
    store.close().await.unwrap();
    receipt
}

pub async fn reconcile(store: Store, receipt: ReplyReceipt, registry: NativeRegistry) {
    let host = Host::new(&store, registry);
    let before = store.inspection_position().await.unwrap();
    let recovered = host
        .runtime
        .reconcile_reply(
            &host.caller,
            receipt.wait_id,
            Value::Text("retained answer".into()),
            "answer",
        )
        .await
        .unwrap();
    assert_eq!(recovered, Some(receipt));
    assert_eq!(before, store.inspection_position().await.unwrap());
    assert!(host.meter.0.lock().unwrap().is_empty());
    drop(host);
    store.close().await.unwrap();
}
