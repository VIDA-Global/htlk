use super::*;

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
