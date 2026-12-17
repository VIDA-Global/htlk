use super::*;
use std::collections::BTreeMap;

fn evidence(usage: i64) -> McpLateEvidence {
    McpLateEvidence {
        reply: OK.to_vec(),
        labels: Default::default(),
        work_delivery: Completed,
        usage: Some(Value::Integer(usage)),
    }
}

#[actix::test]
async fn late_reply_requires_exact_rpc_identity_shape_and_original_byte_capacity() {
    let mut r = Run::new(|_| {}).await;
    let id = r.started().await;
    r.db.config.limits.max_document_bytes = 8192;
    let retain = |reply| {
        let mut item = evidence(1);
        item.reply = reply;
        r.db.retain_mcp_late_reply(&r.owner, id, item, 1)
    };
    for raw in [
        r#"{"jsonrpc":"1.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":"1","result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"ping","result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":null}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{"code":1,"message":"x"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":"1","message":"x"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":1,"message":false}}"#,
    ] {
        assert_eq!(
            retain(raw.as_bytes().to_vec()).await,
            Err(StoreError::Invalid)
        );
    }
    let mut padded = ERROR.to_vec();
    padded.resize(1025, b' ');
    assert_eq!(retain(padded.clone()).await, Err(StoreError::Invalid));
    padded.pop();
    let digest = retain(padded.clone()).await.unwrap();
    let page = r.db.mcp_late_replies(&r.owner, id, None, 1).await.unwrap();
    assert_eq!(page[0].digest, digest);
    assert_eq!(page[0].reply, padded);
    r.check_charges(2).await;
}

#[actix::test]
async fn rejected_retention_limits_cannot_occupy_the_only_evidence_slot() {
    let r = Run::new(|_| {}).await;
    let id = r.started().await;
    let retain = |usage, maximum| {
        r.db.retain_mcp_late_reply(&r.owner, id, evidence(usage), maximum)
    };
    for invalid in [0, 2] {
        assert_eq!(retain(1, invalid).await, Err(StoreError::Invalid));
        assert!(matches!(
            r.db.mcp_late_replies(&r.owner, id, None, invalid).await,
            Err(StoreError::Invalid)
        ));
    }
    let digest = retain(2, 1).await.unwrap();
    assert_eq!(retain(2, 1).await, Ok(digest));
    assert_eq!(retain(3, 1).await, Err(StoreError::Invalid));
    let page = r.db.mcp_late_replies(&r.owner, id, None, 1).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].digest, digest);
    assert_eq!(page[0].usage, Some(Value::Integer(2)));
    r.check_charges(2).await;
}

#[actix::test]
async fn late_pages_resume_at_the_last_returned_digest_without_releasing_work() {
    let mut r = Run::new(|_| {}).await;
    r.db.config.max_page_size = 16;
    let id = r.started().await;
    r.db.cancel_mcp_work(&r.owner, id, 7).await.unwrap();
    let mut expected = BTreeMap::new();
    for usage in 0..16 {
        let digest =
            r.db.retain_mcp_late_reply(&r.owner, id, evidence(usage), 16)
                .await
                .unwrap();
        assert!(expected.insert(digest, Value::Integer(usage)).is_none());
    }
    r.db.config.limits.max_document_bytes = 8192;
    let page = |after| r.db.mcp_late_replies(&r.owner, id, after, 16);
    let first = page(None).await.unwrap();
    let limits = &r.db.config.limits;
    let labels = first[0].labels.to_value(limits).unwrap();
    let protection = cbor::encode(&labels, limits).unwrap().len();
    // All sixteen usage integers fit a single CBOR byte.
    let row = 512 + OK.len() + protection + 1;
    assert_eq!(first.len(), 8192 / row);
    let second = page(Some(first.last().unwrap().digest)).await.unwrap();
    let mut observed = Vec::new();
    for entry in first.into_iter().chain(second) {
        assert_eq!(entry.reply, OK);
        assert_eq!(entry.raw_digest, hash_bytes(OK));
        observed.push((entry.digest, entry.usage.unwrap()));
    }
    assert_eq!(observed, expected.into_iter().collect::<Vec<_>>());
    assert!(
        page(Some(observed.last().unwrap().0))
            .await
            .unwrap()
            .is_empty()
    );
    r.check_charges(2).await;
}

#[actix::test]
async fn late_evidence_rejects_independent_changes_to_original_bytes_delivery_and_usage() {
    for change in [
        "UPDATE mcp_late_results SET raw_digest=digest",
        "UPDATE mcp_late_results SET work_delivery='uncertain'",
        "UPDATE mcp_late_results SET usage=x'02'",
    ] {
        let r = Run::new(|_| {}).await;
        let id = r.started().await;
        r.db.cancel_mcp_work(&r.owner, id, 7).await.unwrap();
        let digest =
            r.db.retain_mcp_late_reply(&r.owner, id, evidence(1), 1)
                .await
                .unwrap();
        r.alter(change).await;
        assert!(matches!(
            r.db.mcp_late_replies(&r.owner, id, None, 1).await,
            Err(StoreError::Corrupt)
        ));
        assert!(matches!(
            r.db.settle_mcp_work(&r.owner, id, digest, 8).await,
            Err(StoreError::Corrupt)
        ));
        assert!(
            r.db.mcp_interaction(&r.owner, id)
                .await
                .unwrap()
                .outstanding
        );
        r.check_charges(2).await;
    }
}
