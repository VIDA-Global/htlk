use super::*;

#[test]
fn every_task_budget_is_positive_and_representable() {
    let new = McpTaskLimits::new;
    new(1, 1, 1, 1, 1, 1).unwrap();
    for n in [0, usize::MAX] {
        for bad in [
            new(n, 1, 1, 1, 1, 1),
            new(1, 1, n, 1, 1, 1),
            new(1, 1, 1, n, 1, 1),
            new(1, 1, 1, 1, n, 1),
        ] {
            assert_eq!(bad.unwrap_err(), McpTaskError::InvalidInput);
        }
    }
    for n in [0, i64::MAX as u64 + 1] {
        assert_eq!(
            new(1, n, 1, 1, 1, 1).unwrap_err(),
            McpTaskError::InvalidInput
        );
        assert_eq!(
            new(1, 1, 1, 1, 1, n).unwrap_err(),
            McpTaskError::InvalidInput
        );
    }
}

fn state(created: u8, updated: u8, status: &str) -> McpTaskState {
    let document = document(&format!(
        r#"{{"taskId":"hidden-id","status":"{status}","createdAt":"2026-01-01T00:00:{created:02}Z","lastUpdatedAt":"2026-01-01T00:00:{updated:02}Z","ttl":null,"statusMessage":"private-message"}}"#
    ));
    McpTaskState::from_document(document, &Limits::default()).unwrap()
}

#[test]
fn task_status_cannot_rebase_creation_regress_time_or_change_terminal_identity() {
    let last = state(1, 3, "completed");
    last.validate_successor(&state(1, 4, "completed")).unwrap();
    for next in [
        state(2, 4, "completed"),
        state(1, 2, "completed"),
        state(1, 4, "failed"),
    ] {
        assert_eq!(
            last.validate_successor(&next),
            Err(McpTaskError::InvalidTransition)
        );
    }
    let debug = format!("{last:?}");
    assert!(!debug.contains("hidden-id") && !debug.contains("private-message"));
}

#[actix::test]
async fn explicit_reattachment_requires_capability_and_never_creates_an_operation() {
    for scenario in ["normal", "no-cap"] {
        let client = native();
        let session = open(&client, scenario).await;
        let restored = session.resume_remote_task(state(1, 2, "working"), None);
        if scenario == "normal" {
            let task = restored.unwrap();
            assert_eq!(task.session().epoch(), session.epoch());
            assert_eq!(task.state().task_id(), "hidden-id");
            assert!(!format!("{task:?}").contains("hidden-id"));
        } else {
            assert_eq!(restored.unwrap_err(), McpTaskError::Unsupported);
        }
        assert_eq!(stats(&session).await["creates"], 0);
        client.shutdown().await.unwrap();
    }
}

#[actix::test]
async fn accepted_work_stays_bound_to_the_prepared_epoch_and_a_cancel_needs_confirmation() {
    for scenario in ["accept-related", "cancel-working"] {
        let client = native();
        let session = open(&client, scenario).await;
        let frozen = descriptor(Some("required"));
        let prepared = session
            .prepare_tool_task_call(
                &frozen,
                params(),
                McpToolTaskMode::Task { ttl_ms: Some(1000) },
            )
            .unwrap();
        assert_eq!(prepared.descriptor().as_bytes(), frozen.as_bytes());
        assert_eq!(prepared.session().epoch(), session.epoch());
        assert!(!format!("{prepared:?}").contains("whole-task-lifetime"));
        let mut task = accepted(prepared.dispatch(limits(), cancellation()).await.unwrap());
        assert_eq!(task.session().epoch(), session.epoch());
        if scenario == "cancel-working" {
            let reply = task.cancel(limits(), cancellation()).await.unwrap();
            assert_eq!(reply.value.unwrap_err(), McpTaskError::InvalidTransition);
            assert_eq!(reply.reply.delivery, McpDelivery::ResponseReceived);
            assert_eq!(task.state().status(), McpTaskStatus::Working);
        }
        assert_eq!(stats(&session).await["creates"], 1);
        client.shutdown().await.unwrap();
    }
}

#[actix::test]
async fn task_inventory_retains_only_complete_pages_and_redacts_private_ids() {
    for (scenario, items, bytes, expected, stop) in [
        ("normal", 2, 300, 1, McpTaskError::Limit),
        ("normal", 1, 32768, 1, McpTaskError::Limit),
        ("list-overlap", 2, 32768, 1, McpTaskError::InvalidResponse),
    ] {
        let client = native();
        let session = open(&client, scenario).await;
        let bounds = McpTaskLimits::new(16384, 2000, 4, items, bytes, 5).unwrap();
        let inventory = session
            .list_remote_tasks(bounds, cancellation())
            .await
            .unwrap();
        assert!(!inventory.complete);
        assert_eq!(inventory.stop, Some(stop));
        assert_eq!(inventory.tasks.len(), expected);
        let last = inventory.last_reply.unwrap();
        assert_eq!(last.reply.delivery, McpDelivery::ResponseReceived);
        let page = last.value.unwrap().unwrap();
        assert!(!format!("{page:?}").contains("private/task"));
        assert_eq!(stats(&session).await["lists"], expected as i64 + 1);
        client.shutdown().await.unwrap();
    }
}
