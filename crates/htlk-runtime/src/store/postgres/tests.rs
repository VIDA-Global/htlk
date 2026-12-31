use super::*;
mod admission;
mod projection;
use crate::{
    identity::{RunId, ScopeInstanceId},
    store::{RecordFamily, RecordKey, RecordWrite, RunSeed, Transition, TransitionContext},
};
use htlk_executable::{
    cbor::{Limits, Value as Cbor},
    digest::Digest,
};
use postgres::Client;
use std::sync::atomic::{AtomicU64, Ordering};

fn settings() -> PostgresConfig {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let url = std::env::var("HTLK_TEST_POSTGRES_URL")
        .expect("postgres feature tests require HTLK_TEST_POSTGRES_URL (see docs/testing.md)");
    let mut settings = PostgresConfig::new(url);
    settings.schema = format!(
        "htlk_test_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    settings
}

fn seed(name: &str) -> RunSeed {
    let limits = Limits::default();
    let run_id = RunId::new(name.into(), &limits).unwrap();
    let root_scope = ScopeInstanceId::root(&run_id, &limits).unwrap();
    RunSeed {
        run_id,
        root_scope,
        fingerprint: Digest::from_bytes([1; 32]),
        actor: "host".into(),
        causation: "test".into(),
        timestamp_ms: 1,
    }
}

fn change(id: &str, revision: Option<i64>) -> Transition {
    Transition {
        context: TransitionContext {
            command_id: id.into(),
            actor: "host".into(),
            causation: "test".into(),
            timestamp_ms: 3,
        },
        writes: vec![RecordWrite {
            key: RecordKey {
                family: RecordFamily::Invocation,
                id: "node".into(),
            },
            expected_revision: revision,
            final_record: false,
            payload: Cbor::Null,
        }],
        next_status: None,
        root: None,
        expected_fingerprint: None,
    }
}

#[test]
fn inspection_open_coexists_with_run_writer_but_initialization_waits() {
    let mut config = settings();
    let db = Database::connect(config.clone(), true, 65536, &COMBINED).unwrap();
    db.begin(OperationMode::Run("active".into())).unwrap();
    config.lock_timeout = Duration::from_millis(200);
    Database::connect(config.clone(), false, 65536, &COMBINED).unwrap();
    assert!(Database::connect(config.clone(), true, 65536, &COMBINED).is_err());
    db.finish(false).unwrap();
    Database::connect(config, true, 65536, &COMBINED).unwrap();
}

#[test]
fn point_reads_have_one_read_only_snapshot_and_do_not_change_writers() {
    let db = Database::connect(settings(), true, 65536, &COMBINED).unwrap();
    db.begin(OperationMode::PointRead).unwrap();
    let result = db.query_one("SELECT current_setting('transaction_read_only') = 'on' AND current_setting('transaction_isolation') = 'repeatable read'", vec![]).unwrap();
    assert!(matches!(result.as_slice(), [Value::Integer(1)]));
    assert!(db.query_one("SELECT 1::bigint", vec![]).is_err());
    assert!(db.batch("BEGIN").is_err());
    db.finish(false).unwrap();
    db.begin(OperationMode::Exclusive).unwrap();
    db.batch("UPDATE runs SET sequence=sequence WHERE false")
        .unwrap();
    db.finish(false).unwrap();
}

#[test]
fn native_layout_reopen_fencing_cas_and_exact_opaque_identities() {
    actix::System::new().block_on(async {
        let settings = settings();
        let store = PostgresStore::initialize(settings.clone(), StoreConfig::default())
            .await
            .unwrap();
        let other = PostgresStore::open(settings.clone(), StoreConfig::default())
            .await
            .unwrap();
        let run = seed(&format!("nul\0é{}", "x".repeat(8192)));
        store.create_run(run.clone()).await.unwrap();
        assert_eq!(
            other.run_header(&run.run_id).await.unwrap().run_id,
            run.run_id
        );
        let lease = store
            .acquire(&run.run_id, "coordinator\0one".into(), 2, 100)
            .await
            .unwrap();
        assert_eq!(
            other.acquire(&run.run_id, "other".into(), 2, 100).await,
            Err(StoreError::Fenced)
        );
        let receipt = store.commit(&lease, change("first", None)).await.unwrap();
        assert_eq!(
            other.commit(&lease, change("first", None)).await.unwrap(),
            receipt
        );
        assert_eq!(
            other.commit(&lease, change("stale", None)).await,
            Err(StoreError::Conflict)
        );
        assert_eq!(
            other
                .records(&run.run_id, RecordFamily::Invocation, None, 2)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(other.journal(&run.run_id, 0, 10).await.unwrap().len(), 3);
        assert_eq!(
            other.running_runs(None, 2).await.unwrap(),
            vec![run.run_id.clone()]
        );
        store.close().await.unwrap();
        other.close().await.unwrap();
        let reopened = PostgresStore::open(settings, StoreConfig::default())
            .await
            .unwrap();
        let current = reopened
            .acquire(&run.run_id, "new".into(), 100, 200)
            .await
            .unwrap();
        assert!(current.fence() > lease.fence());
        assert_eq!(
            reopened.commit(&lease, change("late", Some(1))).await,
            Err(StoreError::Fenced)
        );
        reopened.close().await.unwrap();
    });
}

#[test]
fn incompatible_state_is_preserved_and_concurrent_initialization_is_atomic() {
    let settings = settings();
    actix::System::new().block_on(async {
        let left = settings.clone();
        let right = settings.clone();
        let (a, b) = tokio::join!(
            PostgresStore::initialize(left, StoreConfig::default()),
            PostgresStore::initialize(right, StoreConfig::default())
        );
        a.unwrap().close().await.unwrap();
        b.unwrap().close().await.unwrap();
    });
    let mut admin = Client::connect(&settings.connection, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!(
            "UPDATE \"{}\".htlk_metadata SET version=999",
            settings.schema
        ))
        .unwrap();
    actix::System::new().block_on(async {
        assert!(matches!(
            PostgresStore::open(settings.clone(), StoreConfig::default()).await,
            Err(StoreError::Schema)
        ));
        assert!(matches!(
            PostgresStore::initialize(settings.clone(), StoreConfig::default()).await,
            Err(StoreError::Schema)
        ));
    });
    assert_eq!(
        admin
            .query_one(
                &format!("SELECT version FROM \"{}\".htlk_metadata", settings.schema),
                &[]
            )
            .unwrap()
            .get::<_, i64>(0),
        999
    );
    assert_foreign_untouched(&mut admin);
    assert_open_does_not_create(&mut admin);
}

fn assert_foreign_untouched(admin: &mut Client) {
    let foreign = settings();
    admin.batch_execute(&format!("CREATE SCHEMA \"{}\"; CREATE TABLE \"{}\".unrelated(value text); INSERT INTO \"{}\".unrelated VALUES('retained')", foreign.schema, foreign.schema, foreign.schema)).unwrap();
    actix::System::new().block_on(async {
        assert!(matches!(
            PostgresStore::initialize(foreign.clone(), StoreConfig::default()).await,
            Err(StoreError::Schema)
        ));
    });
    assert_eq!(
        admin
            .query_one(
                &format!("SELECT value FROM \"{}\".unrelated", foreign.schema),
                &[]
            )
            .unwrap()
            .get::<_, String>(0),
        "retained"
    );
}

fn assert_open_does_not_create(admin: &mut Client) {
    let absent = settings();
    actix::System::new().block_on(async {
        assert!(matches!(
            PostgresStore::open(absent.clone(), StoreConfig::default()).await,
            Err(StoreError::Schema)
        ));
    });
    assert!(
        !admin
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname=$1)",
                &[&absent.schema]
            )
            .unwrap()
            .get::<_, bool>(0)
    );
}

#[test]
fn configuration_validation_and_debug_output_do_not_disclose_credentials() {
    let mut config = PostgresConfig::new("postgres://user:protected-password@localhost/database");
    assert!(!format!("{config:?}").contains("protected-password"));
    assert!(!format!("{config:?}").contains("postgres://"));
    config.schema = "unsafe; DROP SCHEMA public".into();
    assert_eq!(config.validate(), Err(StoreError::Invalid));
    config.schema = "htlk".into();
    config.operation_timeout = Duration::ZERO;
    assert_eq!(config.validate(), Err(StoreError::Invalid));
    config.operation_timeout = Duration::from_secs(301);
    assert_eq!(config.validate(), Err(StoreError::Invalid));
    config = config.with_options(PostgresOptions {
        max_timeout: Duration::from_secs(301),
        ..Default::default()
    });
    config.validate().unwrap();
    config.options.fetch_rows = 0;
    assert_eq!(config.validate(), Err(StoreError::Invalid));
}
