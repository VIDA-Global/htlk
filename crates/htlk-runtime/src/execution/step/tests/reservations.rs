use super::*;

#[actix::test]
async fn recovery_refuses_unbalanced_reservations_without_advancing_the_wait() {
    let run = Value::Text("run".into());
    let missing = Value::Text("scope:missing".into());
    for (keys, reserved, spent) in [
        (Value::Null, 0, 0),
        (Value::Array(vec![run.clone(), run.clone()]), 2, 2),
        (Value::Array(vec![run.clone(), missing]), 1, 1),
        (Value::Array(vec![run.clone()]), 1, 0),
        (Value::Array(vec![run.clone()]), 0, 1),
    ] {
        let (runtime, _, lease, wait) = waiting_run().await;
        recovery::validate(&runtime, &lease).await.unwrap();
        let read = async |family, id: String| {
            runtime
                .store
                .record(lease.run_id(), &key(family, id))
                .await
                .unwrap()
        };
        let before = read(RecordFamily::Wait, wait.to_string()).await;
        let usage = read(RecordFamily::Usage, "run".into()).await;
        let counters = replace(
            &usage.payload,
            [
                ("concurrency_reserved", Value::Integer(reserved)),
                ("calls_spent", Value::Integer(spent)),
            ],
        )
        .unwrap();
        let reservation = object([
            ("usage_keys", keys),
            ("state", Value::Text("outstanding".into())),
            ("calls_spent", Value::Integer(1)),
            (
                "invocation_id",
                field(&before.payload, "invocation_id").unwrap().clone(),
            ),
        ])
        .unwrap();
        let writes = vec![
            update(&usage, counters, false),
            insert(RecordFamily::Reservation, "pending", reservation, false),
        ];
        commit(&runtime, &lease, "reserve".into(), writes, None)
            .await
            .unwrap();
        let header = runtime.store.run_header(lease.run_id()).await.unwrap();
        assert_eq!(
            recovery::validate(&runtime, &lease)
                .await
                .unwrap_err()
                .code(),
            FailureCode::Digest
        );
        assert_eq!(
            runtime.store.run_header(lease.run_id()).await.unwrap(),
            header
        );
        assert_eq!(read(RecordFamily::Wait, wait.to_string()).await, before);
    }
}
