use super::*;

#[test]
fn expanded_timeout_budget_still_requires_positive_signed_milliseconds() {
    let mut config = PostgresConfig::new("");
    config.options.max_timeout = Duration::MAX;
    config.lock_timeout = Duration::from_millis(i32::MAX as u64);
    config.validate().unwrap();
    config.lock_timeout += Duration::from_millis(1);
    assert!(config.validate().is_err());
    config.lock_timeout = Duration::from_micros(999);
    assert!(config.validate().is_err());
    config.lock_timeout = Duration::from_millis(1);
    config.validate().unwrap();
    config.options.fetch_rows = usize::MAX;
    if usize::BITS == 64 {
        assert!(config.validate().is_err());
    }
}

#[test]
fn schema_identifiers_and_operation_budgets_have_inclusive_upper_bounds() {
    let mut config = PostgresConfig::new("");
    for name in ["", "1prefix", "a.b", "é", &"a".repeat(64)] {
        config.schema = name.into();
        assert_eq!(config.validate(), Err(StoreError::Invalid));
    }
    config.schema = format!("_A{}", "9".repeat(61));
    let maximum = Duration::from_secs(300);
    config.connect_timeout = maximum;
    config.statement_timeout = maximum;
    config.lock_timeout = maximum;
    config.operation_timeout = maximum;
    config.validate().unwrap();
    for invalid in [Duration::ZERO, maximum + Duration::from_nanos(1)] {
        for candidate in [
            PostgresConfig {
                connect_timeout: invalid,
                ..config.clone()
            },
            PostgresConfig {
                statement_timeout: invalid,
                ..config.clone()
            },
            PostgresConfig {
                lock_timeout: invalid,
                ..config.clone()
            },
            PostgresConfig {
                operation_timeout: invalid,
                ..config.clone()
            },
        ] {
            assert_eq!(candidate.validate(), Err(StoreError::Invalid));
        }
    }
}

#[test]
fn empty_schema_requires_initialization_and_identity_drift_is_never_repaired() {
    let config = settings();
    let mut admin = Client::connect(&config.connection, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!(
            "CREATE SCHEMA \"{}\"; SET search_path TO \"{}\"",
            config.schema, config.schema
        ))
        .unwrap();
    actix::System::new().block_on(async {
        assert!(matches!(
            PostgresStore::open(config.clone(), Default::default()).await,
            Err(StoreError::Schema)
        ));
        PostgresStore::initialize(config.clone(), Default::default())
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
    });
    let original = admin
        .query_one("SELECT application,layout_digest FROM htlk_metadata", &[])
        .unwrap();
    let app: String = original.get(0);
    let layout: String = original.get(1);
    for (name, digest) in [
        ("x".repeat(app.len()), layout.clone()),
        (app, "x".repeat(layout.len())),
    ] {
        admin
            .execute(
                "UPDATE htlk_metadata SET application=$1, layout_digest=$2",
                &[&name, &digest],
            )
            .unwrap();
        actix::System::new().block_on(async {
            assert!(matches!(
                PostgresStore::initialize(config.clone(), Default::default()).await,
                Err(StoreError::Schema)
            ));
        });
        let current = admin
            .query_one("SELECT application,layout_digest FROM htlk_metadata", &[])
            .unwrap();
        assert_eq!(current.get::<_, String>(0), name);
        assert_eq!(current.get::<_, String>(1), digest);
    }
}
