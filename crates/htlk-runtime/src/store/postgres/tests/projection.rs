use super::*;

#[test]
fn a_pin_must_belong_to_a_well_formed_namespace_and_a_committed_position() {
    let db = Database::connect(settings(), true, 65536, &COMBINED).unwrap();
    let ns = "abcdef0123456789abcdef0123456789";
    let validate = |stored: &str, latest: i64, position: i64| {
        let row = db
            .client
            .borrow()
            .query_one("SELECT $1::text, $2::bigint", &[&stored, &latest])
            .map_err(pg_error)?;
        Database::validate_pin(&row, ns, position)
    };
    for pos in [0, 1, 2] {
        validate(ns, 2, pos).unwrap();
    }
    for pos in [-1, 3] {
        assert!(matches!(validate(ns, 2, pos), Err(Error::Invalid)));
    }
    assert!(matches!(
        validate(&"0".repeat(32), 2, 1),
        Err(Error::Invalid)
    ));
    for (stored, latest) in [(&ns[..31], 1), (&"z".repeat(32), 1), (ns, -1)] {
        assert!(matches!(validate(stored, latest, 0), Err(Error::Corrupt)));
    }
}

#[test]
fn translated_statements_obey_cache_and_query_size_limits() {
    for capacity in [0, 1] {
        let mut config = settings();
        config.options.statement_cache_capacity = capacity;
        let db = Database::connect(config, true, 65536, &COMBINED).unwrap();
        db.begin(OperationMode::Read).unwrap();
        for i in [1, 1, 2] {
            let sql = format!("SELECT {i}::bigint");
            let result = db.query_one(&sql, vec![]).unwrap();
            assert!(matches!(result.as_slice(), [Value::Integer(n)] if *n == i));
            assert_eq!(db.statements.borrow().len(), capacity);
            assert_eq!(db.projections.borrow().len(), capacity);
        }
        for len in [4096, 4097] {
            let sql = format!("{:len$}", "SELECT 1::bigint");
            assert_eq!(db.projection_sql(&sql).unwrap(), sql);
            assert_eq!(
                db.projections.borrow().contains_key(&sql),
                capacity == 1 && len == 4096
            );
        }
        db.finish(true).unwrap();
    }
}

#[actix::test]
async fn envelope_checks_track_replacement_and_removal_even_with_same_fingerprint_and_size() {
    let config = settings();
    let store = PostgresStore::initialize(config, StoreConfig::default())
        .await
        .unwrap();
    let id = Digest::from_bytes([7; 32]);
    let original = htlk_executable::digest::hash_bytes(b"abc");
    let update = |sql: &'static str| {
        store
            .connection
            .call(move |db| db.execute(sql, [id.to_string()]))
    };
    update("INSERT INTO graphs(fingerprint,graph_id,envelope) VALUES(?1,'id','abc')")
        .await
        .unwrap();
    assert!(store.envelope_matches(id, original, 3).await.unwrap());
    let mut bounded = store.0.clone();
    bounded.config.limits.max_document_bytes = 3;
    assert!(bounded.envelope_matches(id, original, 3).await.unwrap());
    bounded.config.limits.max_document_bytes = 2;
    assert!(!bounded.envelope_matches(id, original, 3).await.unwrap());
    drop(bounded);
    assert!(!store.envelope_matches(id, original, 2).await.unwrap());
    update("UPDATE graphs SET envelope='def' WHERE fingerprint=?1")
        .await
        .unwrap();
    assert!(!store.envelope_matches(id, original, 3).await.unwrap());
    assert_eq!(store.graph_bytes(id).await.unwrap(), b"def");
    update("DELETE FROM graphs WHERE fingerprint=?1")
        .await
        .unwrap();
    assert!(!store.envelope_matches(id, original, 3).await.unwrap());
    assert_eq!(store.graph_bytes(id).await, Err(StoreError::Missing));
    store.close().await.unwrap();
}

#[test]
fn aggregate_casts_stop_at_each_unquoted_closing_parenthesis() {
    let input = "SELECT 'sum(?1)',sum(length('π'')')+coalesce(n,?1)),sum(m) FROM totals";
    let expected =
        "SELECT 'sum(?1)',sum(length('π'')')+coalesce(n,$1))::bigint,sum(m)::bigint FROM totals";
    assert_eq!(dialect(input).unwrap(), expected);
    assert_eq!(dialect("SELECT 'sum('").unwrap(), "SELECT 'sum('");
    assert!(dialect("SELECT sum(x),sum(length(')') FROM totals").is_err());
}

#[test]
fn projection_measures_encoded_bytes_without_rewriting_literals_or_nested_fields() {
    let config = settings();
    actix::System::new().block_on(async {
        let store = PostgresStore::initialize(config.clone(), StoreConfig::default())
            .await
            .unwrap();
        store.close().await.unwrap();
    });
    let mut db = Client::connect(&config.connection, postgres::NoTls).unwrap();
    db.batch_execute(&format!("SET search_path TO {}", config.schema))
        .unwrap();
    let query=dialect("SELECT '(?1, FROM )',coalesce(NULL,?1::bigint),v.label,v.data FROM (VALUES (?2::text,?3::bytea)) v(label,data)").unwrap();
    let sql = bounded_projection(&query, 4).unwrap();
    let bytes = vec![0u8, 1, 2, 3];
    let row = db.query_one(&sql, &[&42i64, &"éé", &bytes]).unwrap();
    assert_eq!(row.get::<_, String>(0), "(?1, FROM )");
    assert_eq!(row.get::<_, i64>(1), 42);
    assert_eq!(row.get::<_, String>("label"), "éé");
    assert_eq!(row.get::<_, Vec<u8>>("data"), bytes);
    for (label, blob) in [("ééx", vec![]), ("ok", vec![1u8; 5])] {
        let error = db.query_one(&sql, &[&42i64, &label, &blob]).unwrap_err();
        assert_eq!(error.code().unwrap().code(), "22001");
    }
    db.batch_execute(&format!("DROP SCHEMA {} CASCADE", config.schema))
        .unwrap();
}

#[test]
fn indexed_lookups_require_both_the_derived_key_and_original_bytes() {
    let mut db = Client::connect(&settings().connection, postgres::NoTls).unwrap();
    for (table, column, key) in [
        ("commands", "command_id", "command_key"),
        ("record_heads", "run_id", "run_key"),
        ("record_heads", "record_id", "record_key"),
        ("artifact_producers", "producer_id", "producer_key"),
        ("artifact_producers", "port", "port_key"),
        ("host_receipts", "principal", "principal_key"),
        ("host_receipts", "target", "target_key"),
        ("host_receipts", "idempotency_key", "idempotency_key_hash"),
        ("mcp_resource_subscriptions", "uri", "uri_key"),
        (
            "mcp_subscription_consumers",
            "subscriber_key",
            "subscriber_key_hash",
        ),
        ("mcp_remote_tasks", "task_id", "task_key"),
    ] {
        // Simulate both a hash collision and a stale derived key independently.
        let sql = format!(
            "WITH {table}(n,{column},{key}) AS (VALUES
            (1,'one'::bytea,sha256('one')), (2,'two',sha256('one')), (3,'one',sha256('two')))
            SELECT n FROM {table} t WHERE t.{column}=?1"
        );
        let query = dialect(&sql).unwrap();
        let rows = db.query(&query, &[&b"one".as_slice()]).unwrap();
        assert_eq!(rows.len(), 1, "{table}.{column}");
        assert_eq!(rows[0].get::<_, i32>(0), 1);
    }
}

#[test]
fn pure_journal_receipts_use_the_expression_index_without_weakening_exact_identity() {
    let query = dialect(
        "SELECT sequence FROM journal WHERE pure_receipt=1 AND run_id=?1 AND command_id=?2",
    )
    .unwrap();
    assert!(query.contains("sha256(command_id)=sha256($2)"));
    assert!(query.contains("AND command_id=$2"));
    let ordinary = dialect("SELECT sequence FROM journal WHERE command_id=?1").unwrap();
    assert_eq!(ordinary, "SELECT sequence FROM journal WHERE command_id=$1");
}

#[test]
fn only_indexed_tables_use_derived_lookup_keys_and_full_values_still_decide_equality() {
    let mut db = Client::connect(&settings().connection, postgres::NoTls).unwrap();
    db.batch_execute(
        "CREATE TEMP TABLE mcp_resource_subscriptions(uri bytea,uri_key bytea);
        INSERT INTO mcp_resource_subscriptions VALUES ('one',sha256('one')),('two',sha256('one'))",
    )
    .unwrap();
    let lookup = dialect("SELECT uri FROM mcp_resource_subscriptions WHERE uri=?1").unwrap();
    let rows = db.query(&lookup, &[&b"one".as_slice()]).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<_, Vec<u8>>(0), b"one");
    let query=dialect("SELECT 1 FROM (VALUES ('a','a','a','a','a')) v(principal,target,uri,origin_run,command_id) WHERE principal=?1 AND target=?1 AND uri=?1 AND origin_run=?1 AND command_id=?1").unwrap();
    assert_eq!(db.query(&query, &[&"a"]).unwrap().len(), 1);
    assert!(dialect("SELECT 'incomplete").is_err());
    assert!(dialect("SELECT sum(x FROM records").is_err());
    assert!(bounded_projection("UPDATE records SET revision=1", 4).is_err());
    assert!(bounded_projection("SELECT value) FROM records", 4).is_err());
}
