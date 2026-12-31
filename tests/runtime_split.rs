//! A registration is shared; a run, its owner and its evidence are local.
#![cfg(feature = "sqlite")]
#[expect(
    dead_code,
    reason = "this test uses only the local execution subset of the shared peer fixtures"
)]
#[path = "support/e2e.rs"]
mod e2e;
mod support;
use htlk::runtime::{
    NativeRegistry, Runtime, RuntimeConfig,
    execution::ExecutionEngine,
    store::{DataStore, ExecutionStore, Store, StoreError},
};
use htlk_executable::cbor::Value;
use std::{path::PathBuf, sync::Arc};

const SOURCE: &str = r#"ir_version="0.1" graph test.split {
  inputs={} outputs={value=integer}
  nodes { answer=eval(integer,42){} }
  edges { edge result { from=answer.outputs.value to=outputs.value } }
}"#;

struct Root(PathBuf);

impl Root {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("htlk-split-{label}-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    async fn data(&self, name: &str) -> DataStore {
        DataStore::open_sqlite(self.0.join(name), Default::default())
            .await
            .unwrap()
    }

    async fn local(&self, name: &str, data: &DataStore) -> ExecutionStore {
        ExecutionStore::initialize(self.0.join(name), Default::default(), data)
            .await
            .unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// Reopening with an empty cache must not consume the fixture's one-second
// execution budget on instrumented builds. The host polling watchdog is real.
struct FixedTime;

impl htlk::runtime::clock::CoordinatorClock for FixedTime {
    fn now_ms(&self) -> Result<i64, htlk::runtime::failure::RuntimeFailure> {
        Ok(1000)
    }
}

fn runtime(store: &ExecutionStore, registry: &Arc<NativeRegistry>) -> Runtime {
    Runtime::new(
        store.clone(),
        registry.clone(),
        Arc::new(e2e::Policy),
        RuntimeConfig {
            max_cached_executables: 0,
            ..Default::default()
        },
    )
    .unwrap()
    .with_clock(Arc::new(FixedTime))
}

#[actix::test]
async fn execution_identity_refuses_rebinding_and_accidental_creation() {
    let root = Root::new("binding");
    let path = root.0.join("owner");
    assert!(
        ExecutionStore::open(&path, Default::default())
            .await
            .is_err()
    );
    assert!(!path.exists());
    let data = root.data("data").await;
    let other = root.data("other").await;
    let local = root.local("owner", &data).await;
    local.verify_registry(&data).unwrap();
    assert_eq!(local.verify_registry(&other), Err(StoreError::Conflict));
    assert!(matches!(
        ExecutionStore::initialize(&path, Default::default(), &other).await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        Store::open(&path, Default::default()).await,
        Err(StoreError::Schema)
    ));
    assert!(matches!(
        DataStore::open_sqlite(&path, Default::default()).await,
        Err(StoreError::Schema)
    ));
    assert!(
        runtime(&local, &Arc::new(support::native_compiler().1))
            .with_data_store(other)
            .is_err()
    );
    local.close().await.unwrap();
    data.close().await.unwrap();
}

#[actix::test]
async fn sqlite_registration_is_shared_and_cold_recovery_is_local() {
    let root = Root::new("sqlite");
    let file = cold_recovery(&root, root.data("data").await).await;
    verify_reporting(&file, root.data("data").await).await;
}

#[actix::test]
async fn competing_runtimes_route_exact_retries_to_one_receipt() {
    let root = Root::new("race");
    let (compiler, registry) = support::native_compiler();
    let registry = Arc::new(registry);
    let graph = compiler
        .compile_source(SOURCE, &support::catalogs())
        .unwrap();
    let data = root.data("shared").await;
    let first = root.local("first", &data).await;
    let second = root.local("second", &data).await;
    let left = runtime(&first, &registry)
        .with_data_store(data.clone())
        .unwrap();
    let right = runtime(&second, &registry)
        .with_data_store(root.data("shared").await)
        .unwrap();
    let caller = e2e::caller();
    left.register_graph(&caller, &graph.executable_bytes, &[])
        .await
        .unwrap();
    let input = Default::default();
    let fp = graph.fingerprint;
    let key = "request\0one";
    assert_eq!(data.start_owner(&caller, fp, key).await.unwrap(), None);
    let (a, b) = tokio::join!(
        left.start_run(&caller, fp, &input, key, None),
        right.start_run(&caller, fp, &input, key, None)
    );
    let (winner, loser, file, run, error) = match (a, b) {
        (Ok(run), Err(e)) => (&left, &second, &first, run, e),
        (Err(e), Ok(run)) => (&right, &first, &second, run, e),
        other => panic!("expected a single admission: {other:?}"),
    };
    assert_eq!(error.code(), htlk::runtime::failure::FailureCode::Fenced);
    assert_eq!(
        data.start_owner(&caller, fp, key).await.unwrap().as_deref(),
        Some(file.owner())
    );
    assert_eq!(
        data.start_owner(&caller, fp, "request").await.unwrap(),
        None
    );
    assert!(
        loser
            .inspection_changes(0, None, 1)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        winner
            .start_run(&caller, fp, &input, key, None)
            .await
            .unwrap(),
        run
    );
    first.close().await.unwrap();
    second.close().await.unwrap();
    data.close().await.unwrap();
}

#[cfg(feature = "postgres")]
#[actix::test]
async fn postgres_registration_is_shared_and_cold_recovery_is_local() {
    let root = Root::new("postgres");
    let mut settings =
        htlk::runtime::store::PostgresConfig::new(std::env::var("HTLK_TEST_POSTGRES_URL").unwrap());
    settings.schema = format!("htlk_split_{}", std::process::id());
    let data = DataStore::initialize_postgres(settings.clone(), Default::default())
        .await
        .unwrap();
    let file = cold_recovery(&root, data).await;
    let data = DataStore::open_postgres(settings, Default::default())
        .await
        .unwrap();
    verify_reporting(&file, data).await;
}

async fn cold_recovery(root: &Root, data: DataStore) -> ExecutionStore {
    let (compiler, registry) = support::native_compiler();
    let registry = Arc::new(registry);
    let graph = compiler
        .compile_source(SOURCE, &support::catalogs())
        .unwrap();
    let publisher = root.local("publisher", &data).await;
    let caller = e2e::caller();
    runtime(&publisher, &registry)
        .with_data_store(data.clone())
        .unwrap()
        .register_graph(&caller, &graph.executable_bytes, &[])
        .await
        .unwrap();
    let local = root.local("executor", &data).await;
    let owner = local.owner().to_owned();
    assert_ne!(publisher.owner(), owner);
    let online = runtime(&local, &registry)
        .with_data_store(data.clone())
        .unwrap();
    let run = online
        .start_run(&caller, graph.fingerprint, &Default::default(), "key", None)
        .await
        .unwrap();
    assert_eq!(
        data.start_owner(&caller, graph.fingerprint, "key")
            .await
            .unwrap(),
        Some(owner.clone())
    );
    assert_eq!(
        publisher.run_header(&run.run_id).await,
        Err(StoreError::Missing)
    );
    publisher.close().await.unwrap();
    data.close().await.unwrap();
    local.close().await.unwrap();
    drop(online);
    let file = ExecutionStore::open(root.0.join("executor"), Default::default())
        .await
        .unwrap();
    assert_eq!(file.owner(), owner);
    let offline = Arc::new(runtime(&file, &registry));
    assert_eq!(
        offline
            .start_run(&caller, graph.fingerprint, &Default::default(), "key", None)
            .await
            .unwrap(),
        run
    );
    assert!(
        offline
            .start_run(&caller, graph.fingerprint, &Default::default(), "new", None)
            .await
            .is_err()
    );
    let engine = ExecutionEngine::launch(offline.clone(), Default::default()).unwrap();
    let view = e2e::terminal(&offline, &run.run_id).await;
    assert_eq!(
        view.header.status,
        htlk::runtime::records::RunStatus::Succeeded,
        "{:?}",
        view.failure
    );
    assert_eq!(
        e2e::output(&offline, &view, "value").await,
        Value::Integer(42)
    );
    engine.shutdown_and_confirm().await;
    e2e::assert_replay(&file, &run.run_id).await;
    file
}

async fn verify_reporting(file: &ExecutionStore, data: DataStore) {
    let notices = file.pending_outbox(32).await.unwrap();
    assert!(!notices.is_empty());
    assert!(data.summaries(None, 1).await.unwrap().is_empty());
    let (stop, active) = tokio::sync::watch::channel(false);
    let worker = data.report_until(file, 2, std::time::Duration::from_millis(10), active);
    let read = async {
        loop {
            let page = data.summaries(None, 1).await.unwrap();
            if let Some(row) = page.first()
                && row.status.is_terminal()
            {
                stop.send(true).unwrap();
                break row.clone();
            }
            actix::clock::sleep(std::time::Duration::from_millis(2)).await;
        }
    };
    let (published, last) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(worker, read)
    })
    .await
    .unwrap();
    published.unwrap();
    assert_eq!(last.owner, file.owner());
    assert_eq!(last.run_id, notices[0].run_id);
    let header = file.run_header(&last.run_id).await.unwrap();
    assert_eq!(header.sequence, last.sequence);
    assert_eq!(header.status, last.status);
    assert!(
        data.summaries(Some(&last.run_id), 1)
            .await
            .unwrap()
            .is_empty()
    );
    data.replay_reports(file).await.unwrap();
    assert_eq!(data.publish_changes(file, 1).await.unwrap(), 1);
    assert_eq!(
        data.summaries(None, 1).await.unwrap(),
        std::slice::from_ref(&last)
    );
    while data.publish_changes(file, 16).await.unwrap() > 0 {}
    assert_eq!(data.summaries(None, 16).await.unwrap(), [last]);
    assert_eq!(file.pending_outbox(32).await.unwrap(), notices);
    data.clone().close().await.unwrap();
    assert!(data.publish_changes(file, 1).await.is_err());
    file.clone().close().await.unwrap();
}
