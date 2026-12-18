use super::*;
use crate::mcp::client::McpWorkDelivery;

impl Run {
    async fn finish(&self, id: Digest) -> Result<McpStoredInteraction, StoreError> {
        let submission = McpReplySubmission {
            responder: self.owner.host(),
            idempotency_key: "finish",
            reply: br#"{"jsonrpc":"2.0","id":1,"result":{}}"#.to_vec(),
            labels: SecurityLabels::default(),
            now_ms: 8,
        };
        self.db
            .complete_mcp_work(
                &self.owner,
                id,
                submission,
                None,
                McpWorkDelivery::Completed,
            )
            .await
    }

    async fn damage(&self, original: &StoredRecord, field: &str, value: Value) {
        let mut changed = RecordWrite {
            key: original.key.clone(),
            expected_revision: None,
            final_record: original.final_record,
            payload: original.payload.clone(),
        };
        edit(&mut changed, field, value);
        self.overwrite(&changed.key, &changed.payload).await;
    }

    async fn overwrite(&self, key: &RecordKey, payload: &Value) {
        let key = key.clone();
        let bytes = cbor::encode(payload, &Limits::default()).unwrap();
        let changed = self
            .db
            .connection
            .call(move |db| {
                db.execute(
                    "UPDATE checkpoint_payloads SET payload=?1 WHERE payload_digest=(
                     SELECT payload_digest FROM record_heads WHERE record_id=?2 AND family=?3)",
                    params![bytes, key.id, key.family.as_str()],
                )
            })
            .await
            .unwrap();
        assert_eq!(changed, 1);
    }

    pub(super) async fn check_charges(&self, concurrent: i64) {
        let run = &self.origin.run_id;
        let header = self.db.run_header(run).await.unwrap();
        for id in [
            "run".into(),
            format!("scope:{}", header.root_scope),
            format!("node:{}", self.origin.invocation_id),
        ] {
            let key = RecordKey {
                family: RecordFamily::Usage,
                id,
            };
            let record = self.db.record(run, &key).await.unwrap();
            let Value::Map(usage) = record.payload else {
                panic!()
            };
            assert_eq!(usage.get("calls_spent"), Some(&Value::Integer(2)));
            assert_eq!(
                usage.get("concurrency_reserved"),
                Some(&Value::Integer(concurrent))
            );
        }
    }
}

#[actix::test]
async fn incomplete_or_redirected_release_rolls_back_reply_receipt_and_all_charges() {
    let r = Run::new(|_| {}).await;
    let id = r.sample().await.unwrap().id;
    r.db.begin_mcp_work(&r.owner, id, 5, 8, 8).await.unwrap();
    let run = &r.origin.run_id;
    let before = r.db.run_header(run).await.unwrap();
    let key = RecordKey {
        family: RecordFamily::Reservation,
        id: format!("client:{id}"),
    };
    let original = r.db.record(run, &key).await.unwrap();
    for (field, value) in [
        ("usage_keys", Value::Null),
        ("usage_keys", Value::Array(vec![Value::Integer(1)])),
        ("usage_keys", Value::Array(vec![Value::Text("run".into())])),
        (
            "usage_keys",
            Value::Array(vec![Value::Text("run".into()); 2]),
        ),
        (
            "usage_keys",
            Value::Array(vec![Value::Text("node:other".into())]),
        ),
        ("state", Value::Text("released".into())),
        ("invocation_id", Value::Text("other".into())),
        ("calls_spent", Value::Integer(0)),
    ] {
        r.damage(&original, field, value).await;
        assert_eq!(
            r.db.validate_run_mcp_interactions(run).await,
            Err(StoreError::Corrupt)
        );
        assert_eq!(r.finish(id).await.unwrap_err(), StoreError::Corrupt);
        assert_eq!(r.db.run_header(run).await.unwrap(), before);
        let old = r.db.mcp_interaction(&r.owner, id).await.unwrap();
        assert!(old.outstanding && old.reply.is_none());
        r.check_charges(2).await;
    }
    r.overwrite(&key, &original.payload).await;
    let saved = r.finish(id).await.unwrap();
    assert!(!saved.outstanding);
    assert_eq!(r.finish(id).await.unwrap().revision, saved.revision);
    r.check_charges(1).await;
    r.db.validate_run_mcp_interactions(run).await.unwrap();
    let released = r.db.record(run, &key).await.unwrap();
    for (field, value) in [
        ("calls_spent", Value::Integer(2)),
        ("invocation_id", Value::Text("foreign".into())),
    ] {
        r.damage(&released, field, value).await;
        assert_eq!(
            r.db.validate_run_mcp_interactions(run).await,
            Err(StoreError::Corrupt)
        );
    }
    r.overwrite(&key, &released.payload).await;
    r.db.validate_run_mcp_interactions(run).await.unwrap();
}

#[actix::test]
async fn live_authority_is_rechecked_before_intent_and_damaged_usage_blocks_release() {
    let r = Run::new(|_| {}).await;
    let pending = r.sample().await.unwrap();
    let run = &r.origin.run_id;
    let before = r.db.run_header(run).await.unwrap();
    let key = RecordKey {
        family: RecordFamily::Scope,
        id: before.root_scope.to_string(),
    };
    let original = r.db.record(run, &key).await.unwrap();
    let labels = SecurityLabels::new(vec!["added".into()], &Limits::default()).unwrap();
    for (field, value) in [
        ("deadline_ms", Value::Integer(69)),
        (
            "influence_labels",
            labels.to_value(&Limits::default()).unwrap(),
        ),
    ] {
        r.damage(&original, field, value).await;
        let result = r.db.begin_mcp_work(&r.owner, pending.id, 5, 8, 8).await;
        assert_eq!(result.unwrap_err(), StoreError::Conflict);
        assert_eq!(r.db.run_header(run).await.unwrap(), before);
        assert_eq!(
            r.db.mcp_interaction(&r.owner, pending.id)
                .await
                .unwrap()
                .state,
            McpWorkState::Pending
        );
    }
    r.overwrite(&key, &original.payload).await;
    r.db.begin_mcp_work(&r.owner, pending.id, 5, 8, 8)
        .await
        .unwrap();
    let key = RecordKey {
        family: RecordFamily::Usage,
        id: "run".into(),
    };
    let usage = r.db.record(run, &key).await.unwrap();
    r.damage(&usage, "concurrency_reserved", Value::Integer(0))
        .await;
    assert_eq!(r.finish(pending.id).await.unwrap_err(), StoreError::Corrupt);
    r.overwrite(&key, &usage.payload).await;
    r.check_charges(2).await;
    r.finish(pending.id).await.unwrap();
    r.check_charges(1).await;
}
