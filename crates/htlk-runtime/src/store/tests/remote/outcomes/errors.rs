use super::*;

fn error(index: usize) -> Vec<u8> {
    format!(r#"{{"code":-32603,"message":"failure {index}"}}"#).into_bytes()
}

#[actix::test]
async fn creation_rejection_retains_original_bytes_and_excludes_retrieval() {
    let (mut db, owner, address) = claimed().await;
    db.config.limits.max_document_bytes = 4096;
    let create = |bytes| db.record_mcp_remote_task_create_error(&owner, address, bytes, 21);
    let mut bytes = error(1);
    bytes.resize(513, b' ');
    assert_eq!(create(bytes.clone()).await, Err(StoreError::Invalid));
    bytes.pop();
    create(bytes.clone()).await.unwrap();
    create(bytes.clone()).await.unwrap();
    assert_eq!(create(error(1)).await, Err(StoreError::IdempotencyConflict));
    assert_eq!(
        db.record_mcp_remote_task_retrieval_error(&owner, address, error(2), 22)
            .await,
        Err(StoreError::Missing)
    );
    let saved = db
        .inspect_mcp_remote_task_intent(&owner, address.server, address.key)
        .await
        .unwrap();
    assert_eq!(saved.create_error, Some(bytes));
    assert!(saved.task.is_none() && saved.final_payload.is_none());
}

#[actix::test]
async fn retrieval_errors_deduplicate_at_capacity_without_completing_the_task() {
    let (mut db, owner, address) = accepted().await;
    db.config.limits.max_document_bytes = 65536;
    assert_eq!(
        db.record_mcp_remote_task_create_error(&owner, address, error(0), 21)
            .await,
        Err(StoreError::IdempotencyConflict)
    );
    let record = |n| db.record_mcp_remote_task_retrieval_error(&owner, address, error(n), 22);
    for n in 0..64 {
        record(n).await.unwrap();
    }
    record(0).await.unwrap();
    assert_eq!(record(64).await, Err(StoreError::Budget));
    let events = db.mcp_journal(&owner, 0, 96).await.unwrap();
    let errors: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "remote_task_retrieval_error")
        .collect();
    assert_eq!(errors.len(), 64);
    for (index, event) in errors.iter().enumerate() {
        let Value::Array(fields) = &event.payload else {
            panic!()
        };
        assert_eq!(
            fields[1],
            Value::Text(hash_bytes(&error(index)).to_string())
        );
        assert_eq!(fields[2], Value::Bytes(error(index)));
    }
    let saved = db
        .inspect_mcp_remote_task_intent(&owner, address.server, address.key)
        .await
        .unwrap();
    assert_eq!(saved.task.unwrap().status(), McpTaskStatus::Working);
    assert!(saved.create_error.is_none() && saved.final_payload.is_none());
}

#[actix::test]
async fn retrieval_byte_ceiling_counts_encoded_receipts_before_the_item_ceiling() {
    let (db, owner, address) = accepted().await;
    let record = |n| {
        let mut bytes = error(n);
        bytes.resize(512, b' ');
        db.record_mcp_remote_task_retrieval_error(&owner, address, bytes, 22)
    };
    for n in 0..6 {
        record(n).await.unwrap();
    }
    assert_eq!(record(6).await, Err(StoreError::Budget));
    record(5).await.unwrap();
}
