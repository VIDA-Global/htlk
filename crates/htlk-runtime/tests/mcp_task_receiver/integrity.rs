//! Bypass SQL constraints on a separate connection to exercise recovery admission.
use super::*;
use rusqlite::{Connection, params};

struct Evidence<'a> {
    fixture: &'a Fixture,
    db: Connection,
    id: String,
}

impl<'a> Evidence<'a> {
    fn new(fixture: &'a Fixture, task: &McpReceivedTask) -> Self {
        let db = Connection::open(&fixture._path.0).unwrap();
        db.execute_batch(
            "PRAGMA ignore_check_constraints=ON;
            CREATE TEMP TABLE saved AS SELECT * FROM mcp_received_tasks;",
        )
        .unwrap();
        Self {
            fixture,
            db,
            id: task.task_id().into(),
        }
    }

    async fn read(&self, id: &str) -> Result<McpReceivedTask, StoreError> {
        let f = self.fixture;
        f.second
            .mcp_received_task(&f.owner, f.session.id, f.session.server, id, f.now())
            .await
    }

    async fn reject(&self, id: &str, case: &str) {
        assert_eq!(
            self.read(id).await.unwrap_err(),
            StoreError::Corrupt,
            "{case}"
        );
        self.db
            .execute_batch(
                "BEGIN; DELETE FROM mcp_received_tasks;
            INSERT INTO mcp_received_tasks SELECT * FROM saved; COMMIT;",
            )
            .unwrap();
    }

    async fn changes(&self, changes: &[&str]) {
        for change in changes {
            assert_eq!(
                self.db
                    .execute(&format!("UPDATE mcp_received_tasks SET {change}"), [])
                    .unwrap(),
                1
            );
            self.reject(&self.id, change).await;
        }
    }

    async fn substitute(&self, id: &str) {
        let altered = doc(&format!(
            r#"{{"action":"accept","_meta":{{"io.modelcontextprotocol/related-task":{{"taskId":"{id}"}}}}}}"#
        ));
        self.db
            .execute(
                "UPDATE mcp_received_tasks SET result=?1,result_digest=?2",
                params![altered.as_bytes(), altered.digest().to_string()],
            )
            .unwrap();
        self.reject(&self.id, "substituted result with matching hash")
            .await;
    }
}

#[actix::test]
async fn working_task_recovery_requires_a_valid_identity_lifetime_and_capacity() {
    if test_store::postgres_selected() {
        return;
    }
    let f = Fixture::new(16, 8).await;
    let (_, task) = f
        .accept(&request("1", "sampling/createMessage", Some("{}")), 900)
        .await;
    let other = f
        .first
        .open_mcp_epoch(&f.owner, f.session.server, f.now())
        .await
        .unwrap();
    let evidence = Evidence::new(&f, &task);
    evidence
        .db
        .execute(
            "UPDATE mcp_received_tasks SET session_id=?1",
            [other.id.to_string()],
        )
        .unwrap();
    evidence.reject(&evidence.id, "foreign session").await;
    for id in ["a".repeat(63), "g".repeat(64)] {
        evidence
            .db
            .execute("UPDATE mcp_received_tasks SET task_id=?1", [&id])
            .unwrap();
        evidence.reject(&id, "identity").await;
    }
    evidence
        .changes(&[
            "created_ms=-1",
            "updated_ms=created_ms-1",
            "updated_ms=9223372036854775807",
            "expires_ms=9223372036854775807",
            "ttl_ms=ttl_ms+1",
            "poll_interval_ms=0",
            "result_capacity=9223372036854775807",
            "status='completed'",
        ])
        .await;
    assert_eq!(
        evidence.read(&evidence.id).await.unwrap().status(),
        McpReceivedTaskStatus::Working
    );
    assert_eq!(
        f.first.mcp_owner_usage(&f.owner).await.unwrap().calls_spent,
        0
    );
}

#[actix::test]
async fn failed_task_publication_rolls_back_deadline_cancellation_until_the_result_can_commit() {
    if test_store::postgres_selected() {
        return;
    }
    let f = Fixture::new(2, 2).await;
    let (work, task) = f
        .accept(&request("1", "sampling/createMessage", Some("{}")), 30)
        .await;
    f.first
        .begin_mcp_work(&f.owner, work.id, 20, 2, 2)
        .await
        .unwrap();
    let evidence = Evidence::new(&f, &task);
    let read = || {
        f.second
            .mcp_received_task(&f.owner, f.session.id, f.session.server, task.task_id(), 30)
    };
    evidence.db.execute_batch("CREATE TRIGGER suppress BEFORE UPDATE ON mcp_received_tasks BEGIN SELECT RAISE(IGNORE); END;").unwrap();
    assert_eq!(read().await.unwrap_err(), StoreError::Conflict);
    assert_eq!(
        f.first
            .mcp_interaction(&f.owner, work.id)
            .await
            .unwrap()
            .state,
        McpWorkState::Intent
    );
    evidence
        .db
        .execute_batch("DROP TRIGGER suppress; UPDATE mcp_received_tasks SET result_capacity=1;")
        .unwrap();
    assert_eq!(read().await.unwrap_err(), StoreError::Invalid);
    assert_eq!(
        f.first
            .mcp_interaction(&f.owner, work.id)
            .await
            .unwrap()
            .state,
        McpWorkState::Intent
    );
    evidence
        .db
        .execute_batch(
            "UPDATE mcp_received_tasks SET result_capacity=(SELECT result_capacity FROM saved)",
        )
        .unwrap();
    let failed = read().await.unwrap();
    assert_eq!(failed.status(), McpReceivedTaskStatus::Failed);
    assert_eq!(
        field(failed.result().unwrap().payload(), "code"),
        &Value::Integer(-32000)
    );
    assert_eq!(
        f.first
            .mcp_interaction(&f.owner, work.id)
            .await
            .unwrap()
            .state,
        McpWorkState::Cancelled
    );
}

#[actix::test]
async fn terminal_result_requires_exact_task_binding_and_the_original_reply() {
    if test_store::postgres_selected() {
        return;
    }
    let f = Fixture::new(16, 8).await;
    let (work, task) = f
        .accept(&request("1", "elicitation/create", Some("{}")), 900)
        .await;
    f.first
        .begin_mcp_work(&f.owner, work.id, 20, 16, 8)
        .await
        .unwrap();
    f.complete(
        &work,
        br#"{"jsonrpc":"2.0","id":1,"result":{"action":"decline"}}"#.to_vec(),
    )
    .await
    .unwrap();
    let saved = f
        .first
        .mcp_received_task(&f.owner, f.session.id, f.session.server, task.task_id(), 20)
        .await
        .unwrap();
    let evidence = Evidence::new(&f, &saved);
    evidence
        .changes(&[
            "result_capacity=1",
            "result_kind='error'",
            "result_kind='unknown'",
            "result_digest='different'",
            "source_reply_digest=NULL",
            "source_reply_digest=result_digest",
            "status='working'",
            "status='failed',result_kind='error',source_reply_digest=NULL",
        ])
        .await;
    evidence.substitute("other").await;
    evidence.substitute(&evidence.id).await;
    let restored = evidence.read(&evidence.id).await.unwrap();
    assert_eq!(
        restored.result().unwrap().payload().as_bytes(),
        saved.result().unwrap().payload().as_bytes()
    );
    assert_eq!(
        field(restored.result().unwrap().payload(), "action"),
        &Value::Text("decline".into())
    );
}
