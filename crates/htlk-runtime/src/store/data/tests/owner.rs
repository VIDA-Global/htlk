use super::*;
use crate::{
    Authorization, HostContext, NativeRegistry, Runtime, RuntimePolicy,
    failure::RuntimeFailure,
    records::SecurityLabels,
    source::{SourceEntry, SourceOrigin, SourceSidecar},
};
use htlk_executable::{CanonicalDocument, Identifier, JsonPointer};
use std::sync::Arc;

async fn check_wal(store: &ExecutionStore, page: i64) {
    let settings: (i64, i64, i64, i64, String) = store
        .connection
        .read(|db| {
            Ok::<_, db::Error>((
                db.pragma_query_value(None, "page_size", |row| row.get(0))?,
                db.pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))?,
                db.pragma_query_value(None, "synchronous", |row| row.get(0))?,
                db.pragma_query_value(None, "foreign_keys", |row| row.get(0))?,
                db.pragma_query_value(None, "journal_mode", |row| row.get(0))?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(
        settings,
        (page, 16 * 1024 * 1024 / page, 2, 1, "wal".into())
    );
}

#[tokio::test]
async fn execution_wal_keeps_existing_pages_and_reapplies_checkpoint_target() {
    let root = std::env::temp_dir().join(format!("htlk-pages-{}", std::process::id()));
    let management = root.with_extension("management");
    let data = DataStore::open_sqlite(&management, Default::default())
        .await
        .unwrap();
    for (suffix, page) in [("fresh", 2048), ("existing", 4096)] {
        let path = root.with_extension(suffix);
        if suffix == "existing" {
            let db = ::rusqlite::Connection::open(&path).unwrap();
            db.execute_batch("PRAGMA page_size=4096; VACUUM;").unwrap();
        }
        let store = ExecutionStore::initialize(&path, Default::default(), &data)
            .await
            .unwrap();
        let owner = store.owner().to_owned();
        check_wal(&store, page).await;
        store.close().await.unwrap();
        let existing = ExecutionStore::initialize(&path, Default::default(), &data)
            .await
            .unwrap();
        check_wal(&existing, page).await;
        existing.close().await.unwrap();
        let reopened = ExecutionStore::open(&path, Default::default())
            .await
            .unwrap();
        check_wal(&reopened, page).await;
        assert_eq!(reopened.owner(), owner);
        reopened.close().await.unwrap();
        std::fs::remove_file(&path).unwrap();
    }
    data.close().await.unwrap();
    std::fs::remove_file(management).unwrap();
}

pub(super) struct Policy;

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

#[tokio::test]
async fn execution_binding_is_checked_before_serving_a_reopened_file() {
    let path = std::env::temp_dir().join(format!("htlk-bound-{}.sqlite", std::process::id()));
    let data = DataStore::open_sqlite(path.with_extension("management"), Default::default())
        .await
        .unwrap();
    let other = DataStore::open_sqlite(path.with_extension("foreign"), Default::default())
        .await
        .unwrap();
    let local = ExecutionStore::initialize(&path, Default::default(), &data)
        .await
        .unwrap();
    assert_eq!(
        local.owner(),
        local.inspection_position().await.unwrap().namespace()
    );
    assert_ne!(local.owner(), data.namespace());
    let owner = local.owner().to_owned();
    local.clone().close().await.unwrap();
    assert_eq!(local.inspection_position().await, Err(StoreError::Closed));
    assert!(matches!(
        ExecutionStore::initialize(&path, Default::default(), &other).await,
        Err(StoreError::Conflict)
    ));
    let reopened = ExecutionStore::open(&path, Default::default())
        .await
        .unwrap();
    assert_eq!(reopened.owner(), owner);
    assert_eq!(
        other.publish_changes(&reopened, 1).await,
        Err(StoreError::Conflict)
    );
    assert_eq!(
        other.replay_reports(&reopened).await,
        Err(StoreError::Conflict)
    );
    reopened.close().await.unwrap();
    {
        let db = ::rusqlite::Connection::open(&path).unwrap();
        db.execute("UPDATE execution_binding SET management='invalid'", [])
            .unwrap();
        assert!(matches!(
            ExecutionStore::open(&path, Default::default()).await,
            Err(StoreError::Corrupt)
        ));
    }
    data.close().await.unwrap();
    other.close().await.unwrap();
    std::fs::remove_file(path.with_extension("management")).unwrap();
    std::fs::remove_file(path.with_extension("foreign")).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn only_runtime_admission_can_pin_and_start_a_registered_graph() {
    let path = std::env::temp_dir().join(format!("htlk-admit-{}.sqlite", std::process::id()));
    let config = StoreConfig {
        max_page_size: 2,
        ..Default::default()
    };
    let data = DataStore::open_sqlite(path.with_extension("data"), config)
        .await
        .unwrap();
    let local = ExecutionStore::initialize(&path, Default::default(), &data)
        .await
        .unwrap();
    let (graph, bytes) = registration::tests::executable();
    let limits = Limits::default();
    let mut registry = NativeRegistry::new(&limits).unwrap();
    registry.link_policy(graph.policy()).unwrap();
    let host = Runtime::new(
        local.clone(),
        Arc::new(registry),
        Arc::new(Policy),
        Default::default(),
    )
    .unwrap()
    .with_data_store(data.clone())
    .unwrap();
    let caller = HostContext::new("alice".into(), &limits).unwrap();
    let fp = graph.fingerprint();
    assert_eq!(
        host.executable(&caller, fp).await.err().unwrap().code(),
        FailureCode::Executable
    );
    host.register_graph(&caller, &bytes, &[]).await.unwrap();
    assert_eq!(local.graph_bytes(fp).await, Err(StoreError::Missing));
    let other = inherit_annotations(&host, &caller, graph.document(), fp).await;
    let inspected = host.inspect_graph(&caller, other).await.unwrap();
    assert!(!inspected.sources.sources.is_empty());
    assert_eq!(local.graph_bytes(other).await, Err(StoreError::Missing));
    let run_id = local.reserve_run_id().await.unwrap();
    let raw = RunSeed {
        root_scope: ScopeInstanceId::root(&run_id, &limits).unwrap(),
        run_id,
        fingerprint: fp,
        actor: "alice".into(),
        causation: "raw".into(),
        timestamp_ms: 0,
    };
    assert_eq!(local.create_run(raw).await, Err(StoreError::Invalid));
    let run = host
        .start_run(&caller, fp, &Default::default(), "accepted", None)
        .await
        .unwrap();
    data.close().await.unwrap();
    assert_eq!(local.graph_bytes(fp).await.unwrap(), bytes);
    assert_eq!(local.run_header(&run.run_id).await.unwrap().fingerprint, fp);
    let a = host.admitted(fp).await.unwrap();
    let b = host.admitted(fp).await.unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    local.close().await.unwrap();
    std::fs::remove_file(path.with_extension("data")).unwrap();
    std::fs::remove_file(path).unwrap();
}

async fn inherit_annotations(
    host: &Runtime,
    caller: &HostContext,
    doc: &CanonicalDocument,
    fp: Digest,
) -> Digest {
    let limits = Limits::default();
    let mut source = SourceSidecar {
        provenance: fp,
        entries: vec![SourceEntry {
            canonical_path: JsonPointer::new("/missing", &limits).unwrap(),
            origin: SourceOrigin::Synthetic {
                reason: "generated".into(),
            },
            span: None,
            declaration_name: None,
            description: None,
        }],
    };
    assert!(host.attach_source(caller, fp, &source).await.is_err());
    source.entries[0].canonical_path = JsonPointer::new("/scopes", &limits).unwrap();
    host.attach_source(caller, fp, &source).await.unwrap();
    let mut second = source.clone();
    second.entries[0].description = Some("alternate description".into());
    host.attach_source(caller, fp, &second).await.unwrap();
    let mut fields = doc.fields().clone();
    fields.graph_id = "test.alternate".into();
    let bytes = CanonicalDocument::new(fields, &limits)
        .unwrap()
        .envelope(&limits)
        .unwrap()
        .encode(&limits)
        .unwrap();
    let other = host
        .register_graph(caller, &bytes, &[])
        .await
        .unwrap()
        .fingerprint;
    let ids = host.inherit_sources(caller, fp, other).await.unwrap();
    assert_eq!(ids.len(), 2);
    let first = host.inspect_sources(caller, other, None, 2).await.unwrap();
    let last = host
        .inspect_sources(caller, other, first.next, 2)
        .await
        .unwrap();
    let sources: Vec<_> = first.sources.into_iter().chain(last.sources).collect();
    assert_eq!(sources.len(), 2);
    for expected in [source, second] {
        assert!(
            sources
                .iter()
                .any(|s| ids.contains(&s.id) && s.sidecar == expected)
        );
    }
    other
}

#[tokio::test]
async fn only_recoverable_envelopes_can_be_pinned_at_the_exact_local_limit() {
    let path = std::env::temp_dir().join(format!("htlk-ceiling-{}.sqlite", std::process::id()));
    let data = DataStore::open_sqlite(path.with_extension("data"), Default::default())
        .await
        .unwrap();
    let (graph, bytes) = registration::tests::executable();
    let fp = graph.fingerprint();
    let mut config = StoreConfig::default();
    config.limits.max_document_bytes = bytes.len() - 1;
    let local = ExecutionStore::initialize(&path, config.clone(), &data)
        .await
        .unwrap();
    let id = graph.document().fields().graph_id.clone();
    assert_eq!(
        local.pin_graph(fp, id.clone(), bytes.clone()).await,
        Err(StoreError::Budget)
    );
    assert_eq!(local.graph_bytes(fp).await, Err(StoreError::Missing));
    local.close().await.unwrap();
    config.limits.max_document_bytes = bytes.len();
    let local = ExecutionStore::open(&path, config.clone()).await.unwrap();
    local.pin_graph(fp, id, bytes.clone()).await.unwrap();
    local.close().await.unwrap();
    data.close().await.unwrap();
    let local = ExecutionStore::open(&path, config).await.unwrap();
    assert_eq!(local.graph_bytes(fp).await.unwrap(), bytes);
    local.close().await.unwrap();
    std::fs::remove_file(path.with_extension("data")).unwrap();
    std::fs::remove_file(path).unwrap();
}
