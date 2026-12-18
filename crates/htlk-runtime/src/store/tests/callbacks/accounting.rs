use super::*;

async fn rejected(r: &Run, error: StoreError) {
    let id = r.sample().await.unwrap().id;
    let run = &r.origin.run_id;
    let before = r.db.run_header(run).await.unwrap();
    let result = r.db.begin_mcp_work(&r.owner, id, 5, 8, 8).await;
    assert_eq!(result.err(), Some(error));
    assert_eq!(r.db.run_header(run).await.unwrap(), before);
    let fresh = r.db.mcp_interaction(&r.owner, id).await.unwrap();
    assert_eq!(fresh.state, McpWorkState::Pending);
    assert!(!fresh.outstanding && !fresh.call_charged);
}

#[actix::test]
async fn reservation_must_cover_each_authoritative_usage_row_once() {
    for value in [
        Value::Null,
        Value::Array(vec![Value::Integer(1)]),
        Value::Array(vec![]),
        Value::Array(vec![Value::Text("run".into()); 2]),
    ] {
        let r = Run::new(|rows| edit(&mut rows[3], "usage_keys", value)).await;
        rejected(&r, StoreError::Corrupt).await;
    }
    for key in ["calls_spent", "concurrency_reserved"] {
        let r = Run::new(|rows| edit(&mut rows[4], key, Value::Integer(-1))).await;
        rejected(&r, StoreError::Corrupt).await;
    }
    let r = Run::new(|rows| rows[3].final_record = true).await;
    rejected(&r, StoreError::Fenced).await;
    let r =
        Run::new(|rows| edit(&mut rows[3], "invocation_id", Value::Text("foreign".into()))).await;
    rejected(&r, StoreError::Fenced).await;
}

async fn reject_sql(r: &Run, sql: String, undo: String) {
    r.db.connection
        .call(move |db| db.execute_batch(&sql))
        .await
        .unwrap();
    let validate = || r.db.validate_run_mcp_interactions(&r.origin.run_id);
    assert_eq!(validate().await, Err(StoreError::Corrupt));
    r.db.connection
        .call(move |db| db.execute_batch(&undo))
        .await
        .unwrap();
    validate().await.unwrap();
}

pub(super) async fn reject_damage(r: &Run, parent: Digest, child: Digest) {
    let origin = &r.origin;
    for (change, undo) in [
        ("generation=2", "generation=1".into()),
        ("deadline_ms=71", "deadline_ms=70".into()),
        (
            "origin_run='other'",
            format!("origin_run='{}'", origin.run_id.as_str()),
        ),
        (
            "origin_run=NULL,origin_attempt=NULL,origin_invocation=NULL",
            format!(
                "origin_run='{}',origin_attempt='{}',origin_invocation='{}'",
                origin.run_id.as_str(),
                origin.attempt_id,
                origin.invocation_id
            ),
        ),
    ] {
        reject_sql(
            r,
            format!("UPDATE mcp_interactions SET {change} WHERE interaction_id='{child}';"),
            format!("UPDATE mcp_interactions SET {undo} WHERE interaction_id='{child}';"),
        )
        .await;
    }
    reject_sql(
        r,
        format!("UPDATE record_heads SET final=1 WHERE record_id='client:{parent}';"),
        format!("UPDATE record_heads SET final=0 WHERE record_id='client:{parent}';"),
    )
    .await;
    reject_parent_damage(r, parent).await;
    reject_checkpoint_damage(r, child).await;
}

async fn reject_parent_damage(r: &Run, parent: Digest) {
    for depth in [
        Value::Null,
        Value::Array(vec![Value::Text(parent.to_string()), Value::Integer(3)]),
    ] {
        let bytes = cbor::encode(&depth, &Limits::default()).unwrap();
        let original =
            r.db.connection
                .call(move |db| {
                    let old: Vec<u8> = db.query_row(
                        "SELECT payload FROM mcp_events WHERE kind='interaction_parent'",
                        [],
                        |row| row.get(0),
                    )?;
                    db.execute(
                        "UPDATE mcp_events SET payload=?1 WHERE kind='interaction_parent'",
                        params![bytes],
                    )?;
                    Ok::<_, rusqlite::Error>(old)
                })
                .await
                .unwrap();
        assert_eq!(
            r.db.validate_run_mcp_interactions(&r.origin.run_id).await,
            Err(StoreError::Corrupt)
        );
        r.db.connection
            .call(move |db| {
                db.execute(
                    "UPDATE mcp_events SET payload=?1 WHERE kind='interaction_parent'",
                    params![original],
                )
            })
            .await
            .unwrap();
    }
}

async fn reject_checkpoint_damage(r: &Run, child: Digest) {
    for (family, id, key, value) in [
        (
            RecordFamily::Attempt,
            r.origin.attempt_id.to_string(),
            "number",
            Value::Integer(2),
        ),
        (
            RecordFamily::Attempt,
            r.origin.attempt_id.to_string(),
            "invocation_id",
            Value::Text("other".into()),
        ),
        (
            RecordFamily::Reservation,
            format!("client:{child}"),
            "calls_spent",
            Value::Integer(2),
        ),
        (
            RecordFamily::Reservation,
            format!("client:{child}"),
            "invocation_id",
            Value::Text("other".into()),
        ),
    ] {
        let record =
            r.db.record(
                &r.origin.run_id,
                &RecordKey {
                    family,
                    id: id.clone(),
                },
            )
            .await
            .unwrap();
        let original = cbor::encode(&record.payload, &Limits::default()).unwrap();
        let mut changed = RecordWrite {
            key: record.key,
            expected_revision: None,
            final_record: false,
            payload: record.payload,
        };
        edit(&mut changed, key, value);
        let bytes = cbor::encode(&changed.payload, &Limits::default()).unwrap();
        let replace = |bytes: Vec<u8>| {
            let id = id.clone();
            r.db.connection.call(move |db|db.execute("UPDATE checkpoint_payloads SET payload=?1 WHERE payload_digest=(SELECT payload_digest FROM record_heads WHERE record_id=?2 AND family=?3)",params![bytes,id,family.as_str()]))
        };
        assert_eq!(replace(bytes).await.unwrap(), 1);
        assert_eq!(
            r.db.validate_run_mcp_interactions(&r.origin.run_id).await,
            Err(StoreError::Corrupt)
        );
        assert_eq!(replace(original).await.unwrap(), 1);
    }
    r.db.validate_run_mcp_interactions(&r.origin.run_id)
        .await
        .unwrap();
}
