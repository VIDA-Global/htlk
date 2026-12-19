//! Authored native observations on the production scheduler and test-selected store.
#[path = "runtime_native_inspection/queries.rs"]
mod queries;
mod support;
use htlk::{
    compiler::MCPCatalogInputs,
    runtime::{
        Authorization, HostContext, Runtime, RuntimeConfig, RuntimePolicy,
        execution::{ExecutionConfig, ExecutionEngine},
        failure::RuntimeFailure,
        identity::RunId,
        inspection::{
            ContentKind, DiscoveryTarget, InspectionContext, InspectionPolicy, InspectionTarget,
        },
        records::{InputValue, RunStatus, SecurityLabels},
        store::{RunHeader, StoreConfig},
    },
};
use htlk_executable::{
    Identifier, InspectionQuery,
    cbor::{Limits, Value},
    digest::Digest,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::store::TestStore;

#[derive(Default)]
struct Policy {
    calls: Mutex<Vec<(RunId, InspectionQuery)>>,
    denied: Mutex<Option<InspectionQuery>>,
    hidden: Mutex<Option<RunId>>,
    no_structure: std::sync::atomic::AtomicBool,
    no_artifacts: std::sync::atomic::AtomicBool,
}

impl RuntimePolicy for Policy {
    fn authorize(&self, _: &HostContext, _: Authorization<'_>) -> Result<(), RuntimeFailure> {
        Ok(())
    }

    fn input_labels(
        &self,
        _: &HostContext,
        _: Digest,
        _: &Identifier,
        _: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::default())
    }
}

impl InspectionPolicy for Policy {
    fn workflow_labels(&self, c: &InspectionContext, q: InspectionQuery) -> Option<SecurityLabels> {
        self.calls
            .lock()
            .unwrap()
            .push((c.caller_run()?.clone(), q));
        if *self.denied.lock().unwrap() == Some(q) {
            return None;
        }
        Some(SecurityLabels::new(vec!["restricted".into()], &Limits::default()).unwrap())
    }

    fn discover(&self, c: &InspectionContext, target: &DiscoveryTarget<'_>) -> bool {
        c.host().principal() == "alice"
            && self.hidden.lock().unwrap().as_ref() != Some(target.reference.run_id())
    }

    fn structure(&self, _: &InspectionContext, _: &InspectionTarget<'_>) -> bool {
        !self.no_structure.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn content(&self, _: &InspectionContext, _: &InspectionTarget<'_>, kind: ContentKind) -> bool {
        kind != ContentKind::ArtifactValue
            || !self.no_artifacts.load(std::sync::atomic::Ordering::SeqCst)
    }
}

struct Host {
    runtime: Arc<Runtime>,
    store: TestStore,
    context: HostContext,
    policy: Arc<Policy>,
    compiler: htlk::compiler::Compiler,
}

impl Host {
    async fn new(enabled: bool) -> Self {
        let store = TestStore::in_memory(StoreConfig::default()).await.unwrap();
        Self::on(store, enabled)
    }

    fn on(store: TestStore, enabled: bool) -> Self {
        let (compiler, registry) = support::native_compiler_with_timeouts(60_000, 2000);
        let policy = Arc::new(Policy::default());
        let mut runtime = Runtime::new(
            store.clone(),
            Arc::new(registry),
            policy.clone(),
            RuntimeConfig::default(),
        )
        .unwrap();
        if enabled {
            runtime = runtime.with_inspection_policy(policy.clone());
        }
        let context = HostContext::new("alice".into(), &Limits::default()).unwrap();
        Self {
            runtime: Arc::new(runtime),
            store,
            context,
            policy,
            compiler,
        }
    }

    fn launch(&self) -> ExecutionEngine {
        ExecutionEngine::launch(
            self.runtime.clone(),
            ExecutionConfig {
                poll_interval: Duration::from_millis(2),
                ..Default::default()
            },
        )
        .unwrap()
    }

    async fn start(
        &self,
        source: &str,
        inputs: BTreeMap<Identifier, InputValue>,
        key: &str,
    ) -> RunId {
        let graph = self
            .compiler
            .compile_source(source, &MCPCatalogInputs::empty())
            .unwrap();
        assert!(graph.canonical_document.fields().bindings.is_empty());
        self.runtime
            .register_graph(&self.context, &graph.executable_bytes, &[])
            .await
            .unwrap();
        self.runtime
            .start_run(&self.context, graph.fingerprint, &inputs, key, None)
            .await
            .unwrap()
            .run_id
    }

    async fn finish(&self, run: &RunId) -> RunHeader {
        for _ in 0..3000 {
            let header = self.store.run_header(run).await.unwrap();
            if header.status.is_terminal() {
                return header;
            }
            actix::clock::sleep(Duration::from_millis(10)).await;
        }
        panic!("workflow did not settle")
    }

    async fn wait(&self, run: &RunId) -> htlk::runtime::identity::WaitId {
        for _ in 0..1000 {
            match self.runtime.inspect_run(&self.context, run).await {
                Ok(view) => {
                    assert_eq!(view.header.status, RunStatus::Running);
                    if let Some(wait) = view.waits.first() {
                        return wait.wait_id;
                    }
                },
                Err(e) => assert_eq!(e.code(), htlk::runtime::failure::FailureCode::Fenced),
            }
            actix::clock::sleep(Duration::from_millis(10)).await;
        }
        panic!("wait never opened")
    }

    async fn resume(&self, wait: htlk::runtime::identity::WaitId) {
        // The wait is visible before the new coordinator has acquired its lease.
        // Resubmit the same idempotent host command only during that handoff.
        for _ in 0..1000 {
            match self
                .runtime
                .submit_reply(&self.context, wait, Value::Bool(true), "resume")
                .await
            {
                Ok(_) => return,
                Err(e) => assert_eq!(e.code(), htlk::runtime::failure::FailureCode::Fenced),
            }
            actix::clock::sleep(Duration::from_millis(10)).await;
        }
        panic!("reopened coordinator never accepted the reply")
    }

    async fn output(&self, run: &RunId, key: &str) -> Value {
        let view = self.runtime.inspect_run(&self.context, run).await.unwrap();
        let id = field(field(&view.outputs.unwrap(), key), "artifact_id").clone();
        let Value::Text(id) = id else {
            panic!()
        };
        let artifact = self
            .runtime
            .read_artifact(&self.context, id.parse().unwrap())
            .await
            .unwrap();
        assert!(
            artifact
                .metadata
                .security_labels()
                .as_slice()
                .contains(&"restricted".into())
        );
        artifact.value
    }
}

fn field<'a>(v: &'a Value, key: &str) -> &'a Value {
    let Value::Map(m) = v else {
        panic!("not a record")
    };
    m.get(key).unwrap()
}

const SELF: &str = include_str!("../examples/inspection/inspect_self.htlk");

#[test]
fn unrelated_catalogs_do_not_affect_native_operation_identity() {
    let (compiler, _) = support::native_compiler();
    let native = compiler
        .compile_source(SELF, &MCPCatalogInputs::empty())
        .unwrap();
    let unrelated = compiler.compile_source(SELF, &support::catalogs()).unwrap();
    assert_eq!(native.executable_bytes, unrelated.executable_bytes);
    let changed = SELF
        .replace("inspect.open_snapshot(caller)", "inspect.open_snapshot()")
        .replace("inputs = {}", "inputs = { target = string }")
        .replace(
            "edges {",
            "edges { edge target { from = inputs.target to = snapshot.inputs.run_id }",
        );
    let explicit = compiler
        .compile_source(&changed, &MCPCatalogInputs::empty())
        .unwrap();
    assert_ne!(native.fingerprint, explicit.fingerprint);
}

const PARK: &str = r#"ir_version="0.1"
graph inspection.park {
    inputs={} outputs={pin=record {run_id=string}, resumed=boolean}
    nodes {
        pin=inspect.open_snapshot(caller)
        pause=wait(boolean){topic="resume" timeout_ms=50000}
    }
    edges {
        edge request{from=pin.outputs.value to=pause.inputs.request}
        edge pin{from=pin.outputs.value to=outputs.pin}
        edge resumed{from=pause.outputs.value to=outputs.resumed}
    }
}"#;

#[test]
fn accepted_pin_survives_reopen_without_inspection_authority() {
    actix::System::new().block_on(async {
        let path =
            std::env::temp_dir().join(format!("htlk-inspection-{}.sqlite", std::process::id()));
        let host = Host::on(
            TestStore::open(&path, StoreConfig::default())
                .await
                .unwrap(),
            true,
        );
        let engine = host.launch();
        let run = host.start(PARK, BTreeMap::new(), "park").await;
        let wait = host.wait(&run).await;
        engine.shutdown_and_confirm().await;
        let view = host.runtime.inspect_run(&host.context, &run).await.unwrap();
        let request = view.waits[0].request_artifact_id.unwrap();
        let original = host
            .runtime
            .read_artifact(&host.context, request)
            .await
            .unwrap()
            .value;
        // A lease may expire before acceptance. Count durable producer records,
        // not policy checks made by workers that lost the race.
        let calls = host.policy.calls.lock().unwrap().clone();
        assert!(!calls.is_empty());
        assert!(
            calls
                .iter()
                .all(|(id, q)| id == &run && *q == InspectionQuery::OpenCaller)
        );
        let artifacts = host
            .store
            .records(&run, htlk::runtime::store::RecordFamily::Artifact, None, 2)
            .await
            .unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].key.id, request.to_string());
        host.store.close().await.unwrap();
        drop(host.runtime);
        let reopened = Host::on(
            TestStore::open(&path, StoreConfig::default())
                .await
                .unwrap(),
            false,
        );
        let engine = reopened.launch();
        assert_eq!(reopened.wait(&run).await, wait);
        reopened.resume(wait).await;
        let header = reopened.finish(&run).await;
        engine.shutdown_and_confirm().await;
        assert_eq!(header.status, RunStatus::Succeeded);
        assert_eq!(reopened.output(&run, "pin").await, original);
        verify_replay(&reopened.store, &header).await;
        reopened.store.close().await.unwrap();
        support::store::remove_file(path).unwrap();
    });
}

async fn verify_replay(store: &TestStore, header: &RunHeader) {
    use htlk::runtime::store::{RecordFamily, ReplayState};
    let entries = store.journal(&header.run_id, 0, 100).await.unwrap();
    let limits = Limits::default();
    let mut replay = ReplayState::begin(&entries[0], &limits).unwrap();
    for entry in &entries[1..] {
        replay.apply(entry, &limits).unwrap();
    }
    assert_eq!(replay.header(), header);
    for family in [
        RecordFamily::Artifact,
        RecordFamily::Invocation,
        RecordFamily::Binding,
    ] {
        let records = store
            .records(&header.run_id, family, None, 100)
            .await
            .unwrap();
        assert!(!records.is_empty());
        for record in records {
            assert_eq!(replay.record(&record.key), Some(&record));
        }
    }
    for family in [RecordFamily::Attempt, RecordFamily::Response] {
        assert!(
            store
                .records(&header.run_id, family, None, 1)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn self_observation_is_running_after_completion_without_mcp() {
    actix::System::new().block_on(async {
        let host = Host::new(true).await;
        let engine = host.launch();
        let run = host.start(SELF, BTreeMap::new(), "self").await;
        let header = host.finish(&run).await;
        engine.shutdown().await.unwrap();
        assert_eq!(header.status, RunStatus::Succeeded);
        let pin = host.output(&run, "pin").await;
        assert_eq!(field(&pin, "run_id"), &Value::Text(run.to_string()));
        let observed = host.output(&run, "observed").await;
        assert_eq!(
            field(&observed, "run_status"),
            &Value::Text("running".into())
        );
        assert!(matches!(field(&observed,"sequence"),Value::Integer(n) if *n<header.sequence));
        let history = host.output(&run, "history").await;
        assert!(matches!(field(&history,"items"),Value::Array(items) if items.len()==1));
        let calls = host.policy.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls.iter().all(|(id, _)| id == &run));
    });
}
