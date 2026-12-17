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

    async fn replace_reservation(&self, id: Digest, payload: &Value) {
        let bytes = cbor::encode(payload, &Limits::default()).unwrap();
        let changed=self.db.connection.call(move |db|db.execute(
            "UPDATE checkpoint_payloads SET payload=?1 WHERE payload_digest=(
                SELECT payload_digest FROM record_heads WHERE record_id=?2 AND family='reservation')",
            params![bytes,format!("client:{id}")],
        )).await.unwrap();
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
        let mut changed = RecordWrite {
            key: key.clone(),
            expected_revision: None,
            final_record: false,
            payload: original.payload.clone(),
        };
        edit(&mut changed, field, value);
        r.replace_reservation(id, &changed.payload).await;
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
    r.replace_reservation(id, &original.payload).await;
    let saved = r.finish(id).await.unwrap();
    assert!(!saved.outstanding);
    assert_eq!(r.finish(id).await.unwrap().revision, saved.revision);
    r.check_charges(1).await;
    r.db.validate_run_mcp_interactions(run).await.unwrap();
}
