use super::*;

#[actix::test]
async fn filters_intersect_at_the_pinned_time_and_bad_cursors_are_not_empty_pages() {
    let db = Store::in_memory(StoreConfig::default()).await.unwrap();
    let mut run = seed("selected");
    run.timestamp_ms = 10;
    db.create_run(run.clone()).await.unwrap();
    let at = db.inspection_position().await.unwrap();
    db.acquire(&run.run_id, "worker".into(), 20, 30)
        .await
        .unwrap();
    let exact = InspectionRunFilter {
        run_id: Some(run.run_id.clone()),
        fingerprint: Some(run.fingerprint),
        status: Some(RunStatus::Running),
        since_ms: Some(10),
        until_ms: Some(10),
    };
    let list = |filter, after| db.inspection_runs(Some(&at), filter, after, 2);
    let selected = list(exact.clone(), 0).await.unwrap();
    assert_eq!(selected.runs.len(), 1);
    assert_eq!(selected.runs[0].last_time_ms, 10);
    for filter in [
        InspectionRunFilter {
            run_id: Some(seed("other").run_id),
            ..exact.clone()
        },
        InspectionRunFilter {
            fingerprint: Some(Digest::from_bytes([2; 32])),
            ..exact.clone()
        },
        InspectionRunFilter {
            since_ms: Some(11),
            until_ms: None,
            ..exact.clone()
        },
        InspectionRunFilter {
            since_ms: None,
            until_ms: Some(9),
            ..exact.clone()
        },
    ] {
        assert!(list(filter, 0).await.unwrap().runs.is_empty());
    }
    for (first, last, after) in [(0, 1, -1), (-1, 1, 0), (0, -1, 0), (11, 10, 0)] {
        let filter = InspectionRunFilter {
            since_ms: Some(first),
            until_ms: Some(last),
            ..Default::default()
        };
        assert_eq!(list(filter, after).await.unwrap_err(), StoreError::Invalid);
    }
    assert_eq!(
        db.inspection_changes(-1, Some(&at), 1).await.unwrap_err(),
        StoreError::Invalid
    );
}

#[actix::test]
async fn malformed_pins_and_headers_never_fall_back_to_live_authority() {
    let db = Store::in_memory(StoreConfig::default()).await.unwrap();
    let run = seed("pinned");
    db.create_run(run.clone()).await.unwrap();
    let pin = db.inspection_position().await.unwrap();
    let live = db.run_header(&run.run_id).await.unwrap();
    for sql in [
        "UPDATE runtime_identity SET namespace='short'",
        "UPDATE runtime_identity SET namespace='zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz'",
        "UPDATE inspection_clock SET position=-1",
        "UPDATE inspection_headers SET sequence=0",
        "UPDATE inspection_headers SET fence=-1",
        "UPDATE inspection_headers SET last_time_ms=-1",
        "UPDATE inspection_headers SET owner='orphan'",
        "UPDATE inspection_headers SET lease_expires_ms=1",
        "UPDATE inspection_headers SET status='unknown'",
        "UPDATE inspection_headers SET fingerprint='malformed'",
        "UPDATE inspection_headers SET root_scope='malformed'",
    ] {
        inject(&db, sql).await;
        assert_eq!(
            db.open_inspection_snapshot(&run.run_id, Some(&pin)).await,
            Err(StoreError::Corrupt),
            "{sql}"
        );
        restore(&db).await;
        let restored = db
            .open_inspection_snapshot(&run.run_id, Some(&pin))
            .await
            .unwrap();
        assert_eq!(restored.header(), &live);
    }
}

pub(super) async fn inject(db: &Store, sql: &str) {
    let statement = format!(
        "SAVEPOINT damage; PRAGMA ignore_check_constraints=ON; {sql}; PRAGMA ignore_check_constraints=OFF;"
    );
    db.connection
        .call(move |db| db.execute_batch(&statement))
        .await
        .unwrap();
}

pub(super) async fn restore(db: &Store) {
    db.connection
        .call(|db| db.execute_batch("ROLLBACK TO damage; RELEASE damage;"))
        .await
        .unwrap();
}
