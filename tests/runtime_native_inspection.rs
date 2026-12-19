//! Authored native observations on the production scheduler and test-selected store.
#[allow(dead_code)]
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
        Some(SecurityLabels::new(vec!["restricted".into()], &Limits::default()).unwrap())
    }

    fn discover(&self, c: &InspectionContext, _: &DiscoveryTarget<'_>) -> bool {
        c.host().principal() == "alice"
    }

    fn structure(&self, _: &InspectionContext, _: &InspectionTarget<'_>) -> bool {
        true
    }

    fn content(&self, _: &InspectionContext, _: &InspectionTarget<'_>, _: ContentKind) -> bool {
        true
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
