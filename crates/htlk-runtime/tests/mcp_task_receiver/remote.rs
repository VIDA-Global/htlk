//! An outbound creation, its acknowledgment and the final operation have separate evidence.
use super::*;

fn address(f: &Fixture) -> McpRemoteTaskAddress {
    McpRemoteTaskAddress {
        session: f.session.id,
        server: f.session.server,
        key: hash_bytes(b"operation"),
    }
}

fn intent() -> McpRemoteTaskIntent {
    McpRemoteTaskIntent {
        descriptor: doc(
            r#"{"name":"work","inputSchema":{"type":"object"},"execution":{"taskSupport":"required"}}"#,
        ),
        params: doc(r#"{"name":"work","arguments":{},"task":{"ttl":100}}"#),
        deadline_ms: 900,
        context: None,
        maximum: 1,
    }
}

async fn claim(f: &Fixture, proposed: McpRemoteTaskIntent) -> Result<bool, StoreError> {
    f.first
        .claim_mcp_remote_task(&f.owner, address(f), proposed, 20)
        .await
}

fn state(id: &str, status: &str) -> McpTaskState {
    let value = doc(&format!(
        r#"{{"taskId":"{id}","status":"{status}","createdAt":"1970-01-01T00:00:00.020Z","lastUpdatedAt":"1970-01-01T00:00:00.020Z","ttl":100,"pollInterval":1}}"#
    ));
    McpTaskState::from_document(value, &representation()).unwrap()
}

fn receipt(id: &str) -> Vec<u8> {
    let task = state(id, "working");
    format!(
        r#"{{"task":{}}}"#,
        std::str::from_utf8(task.document().as_bytes()).unwrap()
    )
    .into_bytes()
}

async fn accept(f: &Fixture, task: McpTaskState, bytes: Vec<u8>) -> Result<(), StoreError> {
    f.second
        .accept_mcp_remote_task(&f.owner, address(f), task, bytes, 20)
        .await
}

async fn accepted() -> Fixture {
    let f = Fixture::new(2, 1).await;
    assert!(claim(&f, intent()).await.unwrap());
    accept(&f, state("remote", "working"), receipt("remote"))
        .await
        .unwrap();
    f
}

#[actix::test]
async fn malformed_or_over_budget_intent_does_not_reserve_the_logical_key() {
    let f = Fixture::new(2, 1).await;
    let large = doc(&format!(r#"{{"padding":"{}"}}"#, "x".repeat(8192)));
    let unsupported = doc(r#"{"name":"work","inputSchema":{"type":"object"}}"#);
    for bad in [
        McpRemoteTaskIntent {
            maximum: 0,
            ..intent()
        },
        McpRemoteTaskIntent {
            maximum: 65537,
            ..intent()
        },
        McpRemoteTaskIntent {
            descriptor: large.clone(),
            ..intent()
        },
        McpRemoteTaskIntent {
            params: large,
            ..intent()
        },
        McpRemoteTaskIntent {
            descriptor: unsupported,
            ..intent()
        },
    ] {
        assert_eq!(claim(&f, bad).await, Err(StoreError::Invalid));
    }
    for raw in [
        r#"{"name":"other","task":{}}"#,
        r#"{"name":"work","arguments":[],"task":{}}"#,
        r#"{"name":"work","task":{"ttl":-1}}"#,
        r#"{"name":"work","task":{"ttl":"1"}}"#,
    ] {
        assert_eq!(
            claim(
                &f,
                McpRemoteTaskIntent {
                    params: doc(raw),
                    ..intent()
                }
            )
            .await,
            Err(StoreError::Invalid)
        );
    }
    assert!(claim(&f, intent()).await.unwrap());
    assert!(!claim(&f, intent()).await.unwrap());
    let another = McpRemoteTaskAddress {
        key: hash_bytes(b"other"),
        ..address(&f)
    };
    assert_eq!(
        f.second
            .claim_mcp_remote_task(&f.owner, another, intent(), 20)
            .await,
        Err(StoreError::Budget)
    );
}

#[actix::test]
async fn duplicate_intents_bind_descriptor_and_arguments_while_receipts_bind_exact_bytes() {
    let f = accepted().await;
    let descriptor = doc(
        r#"{"name":"work","inputSchema":{"type":"object"},"execution":{"taskSupport":"optional"}}"#,
    );
    let params = doc(r#"{"name":"work","arguments":{"changed":true},"task":{}}"#);
    for changed in [
        McpRemoteTaskIntent {
            descriptor,
            ..intent()
        },
        McpRemoteTaskIntent { params, ..intent() },
    ] {
        assert_eq!(
            claim(&f, changed).await,
            Err(StoreError::IdempotencyConflict)
        );
    }
    let task = state("remote", "working");
    let bytes = receipt("remote");
    accept(&f, task.clone(), bytes.clone()).await.unwrap();
    let mut changed = bytes.clone();
    changed.push(b' ');
    assert_eq!(
        accept(&f, task, changed).await,
        Err(StoreError::IdempotencyConflict)
    );
    assert_eq!(
        accept(&f, state("other", "working"), receipt("other")).await,
        Err(StoreError::IdempotencyConflict)
    );
    let saved = f
        .first
        .inspect_mcp_remote_task_intent(&f.owner, f.session.server, address(&f).key)
        .await
        .unwrap();
    assert_eq!(saved.acceptance, Some(bytes));
    assert_eq!(saved.expires_ms, Some(120));
}

#[actix::test]
async fn acceptance_must_match_the_working_snapshot_before_the_expiry_clock_starts() {
    let f = Fixture::new(2, 1).await;
    assert!(claim(&f, intent()).await.unwrap());
    let task = state("remote", "working");
    for bad in [receipt("other"), vec![b' '; 8193], b"{}".to_vec()] {
        assert_eq!(
            accept(&f, task.clone(), bad).await,
            Err(StoreError::Invalid)
        );
    }
    assert_eq!(
        accept(&f, state("remote", "completed"), receipt("remote")).await,
        Err(StoreError::Invalid)
    );
    accept(&f, task.clone(), receipt("remote")).await.unwrap();
    for now in [119, 120, 900] {
        let resolved = f
            .first
            .resolve_mcp_remote_task(&f.owner, f.session.id, f.session.server, "remote", now)
            .await;
        if now == 119 {
            assert_eq!(resolved.unwrap().expires_ms, Some(120));
        } else {
            assert_eq!(resolved.unwrap_err(), StoreError::Expired);
        }
    }
    assert_eq!(
        f.first
            .update_mcp_remote_task(&f.owner, address(&f), Some(task), None, 120)
            .await,
        Err(StoreError::Expired)
    );
}

fn rpc_error(n: usize) -> Vec<u8> {
    format!(r#"{{"code":-32000,"message":"rpc {n}"}}"#).into_bytes()
}

#[actix::test]
async fn creation_rejection_excludes_acceptance_but_keeps_the_intent_consumed() {
    let f = Fixture::new(2, 1).await;
    assert!(claim(&f, intent()).await.unwrap());
    let a = address(&f);
    let reject = |bytes| {
        f.first
            .record_mcp_remote_task_create_error(&f.owner, a, bytes, 21)
    };
    assert_eq!(reject(vec![0; 8193]).await, Err(StoreError::Invalid));
    assert_eq!(
        f.second
            .record_mcp_remote_task_retrieval_error(&f.owner, a, rpc_error(0), 21)
            .await,
        Err(StoreError::Missing)
    );
    reject(rpc_error(1)).await.unwrap();
    reject(rpc_error(1)).await.unwrap();
    assert_eq!(
        reject(rpc_error(2)).await,
        Err(StoreError::IdempotencyConflict)
    );
    assert_eq!(
        accept(&f, state("remote", "working"), receipt("remote")).await,
        Err(StoreError::IdempotencyConflict)
    );
    assert!(!claim(&f, intent()).await.unwrap());
    let saved = f
        .second
        .inspect_mcp_remote_task_intent(&f.owner, a.server, a.key)
        .await
        .unwrap();
    assert_eq!(saved.create_error, Some(rpc_error(1)));
    assert!(saved.task.is_none() && saved.final_payload.is_none());
}

fn result(id: &str, failed: bool) -> Vec<u8> {
    format!(r#"{{"content":[],"isError":{failed},"_meta":{{"io.modelcontextprotocol/related-task":{{"taskId":"{id}"}}}}}}"#).into_bytes()
}

async fn finish(f: &Fixture, bytes: Vec<u8>) -> Result<(), StoreError> {
    f.second
        .update_mcp_remote_task(&f.owner, address(f), None, Some((false, bytes)), 22)
        .await
}

#[actix::test]
async fn retrieval_ceiling_counts_distinct_errors_and_preserves_the_deferred_result_slot() {
    let f = accepted().await;
    let a = address(&f);
    let record = |n| {
        f.first
            .record_mcp_remote_task_retrieval_error(&f.owner, a, rpc_error(n), 21)
    };
    assert_eq!(
        f.first
            .record_mcp_remote_task_create_error(&f.owner, a, rpc_error(0), 21)
            .await,
        Err(StoreError::IdempotencyConflict)
    );
    for n in 0..64 {
        record(n).await.unwrap();
    }
    record(0).await.unwrap();
    assert_eq!(record(64).await, Err(StoreError::Budget));
    let saved = f
        .second
        .inspect_mcp_remote_task_intent(&f.owner, a.server, a.key)
        .await
        .unwrap();
    assert!(saved.final_payload.is_none() && saved.result_status.is_none());
    assert_eq!(
        finish(&f, result("other", false)).await,
        Err(StoreError::Invalid)
    );
    assert_eq!(finish(&f, vec![0; 8193]).await, Err(StoreError::Invalid));
    let bytes = result("remote", false);
    finish(&f, bytes.clone()).await.unwrap();
    finish(&f, bytes.clone()).await.unwrap();
    assert_eq!(
        finish(&f, result("remote", true)).await,
        Err(StoreError::IdempotencyConflict)
    );
    let saved = f
        .first
        .inspect_mcp_remote_task_intent(&f.owner, a.server, a.key)
        .await
        .unwrap();
    assert_eq!(saved.result_status, Some(McpTaskStatus::Completed));
    assert_eq!(saved.final_payload, Some((false, bytes)));
}

#[actix::test]
async fn encoded_retrieval_bytes_are_bounded_even_below_the_count_ceiling() {
    let f = accepted().await;
    let a = address(&f);
    let record = |n| {
        let mut bytes = rpc_error(n);
        bytes.resize(8192, b' ');
        f.first
            .record_mcp_remote_task_retrieval_error(&f.owner, a, bytes, 21)
    };
    for n in 0..7 {
        record(n).await.unwrap();
    }
    assert_eq!(record(7).await, Err(StoreError::Budget));
    record(0).await.unwrap();
    finish(&f, result("remote", false)).await.unwrap();
}

#[actix::test]
async fn execution_error_needs_both_a_failed_snapshot_and_matching_association() {
    let f = accepted().await;
    let a = address(&f);
    let bytes = br#"{"code":-32001,"message":"operation","_meta":{"io.modelcontextprotocol/related-task":{"taskId":"remote"}}}"#;
    let publish = |value| {
        f.second
            .update_mcp_remote_task(&f.owner, a, None, Some((true, value)), 22)
    };
    assert_eq!(publish(bytes.to_vec()).await, Err(StoreError::Invalid));
    f.first
        .update_mcp_remote_task(&f.owner, a, Some(state("remote", "failed")), None, 21)
        .await
        .unwrap();
    assert_eq!(publish(rpc_error(0)).await, Err(StoreError::Invalid));
    publish(bytes.to_vec()).await.unwrap();
    let saved = f
        .first
        .inspect_mcp_remote_task_intent(&f.owner, a.server, a.key)
        .await
        .unwrap();
    assert_eq!(saved.final_payload, Some((true, bytes.to_vec())));
    assert!(saved.result_status.is_none());
}

#[actix::test]
async fn terminal_snapshot_constrains_later_result_classification() {
    for (status, expected, failed) in [
        ("failed", McpTaskStatus::Failed, true),
        ("completed", McpTaskStatus::Completed, false),
        ("cancelled", McpTaskStatus::Cancelled, true),
    ] {
        let f = accepted().await;
        let a = address(&f);
        f.first
            .update_mcp_remote_task(&f.owner, a, Some(state("remote", status)), None, 21)
            .await
            .unwrap();
        assert_eq!(
            f.second
                .resolve_mcp_remote_task(&f.owner, a.session, a.server, "remote", 21)
                .await
                .unwrap_err(),
            StoreError::Terminal
        );
        if status != "cancelled" {
            assert_eq!(
                finish(&f, result("remote", !failed)).await,
                Err(StoreError::Terminal)
            );
        }
        finish(&f, result("remote", failed)).await.unwrap();
        let saved = f
            .first
            .inspect_mcp_remote_task_intent(&f.owner, a.server, a.key)
            .await
            .unwrap();
        assert_eq!(saved.result_status, Some(expected));
    }
}
