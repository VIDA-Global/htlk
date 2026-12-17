use super::*;

#[actix::test]
async fn expiry_requires_a_decodable_terminal_journal_boundary() {
    let (store, artifact, lease) = published().await;
    finish(&store, &lease).await;
    let original = store
        .connection
        .call(|db| {
            db.query_row(
                "SELECT payload FROM journal WHERE command_id='finish'",
                [],
                |row| row.get::<_, Vec<u8>>(0),
            )
        })
        .await
        .unwrap();
    let replace = async |payload: Vec<u8>| {
        store
            .connection
            .call(move |db| {
                db.execute(
                    "UPDATE journal SET payload=?1 WHERE command_id='finish'",
                    [payload],
                )
            })
            .await
            .unwrap()
    };
    let expire = || store.expire_artifact(artifact.metadata(), "owner", 5, 0);
    for invalid in [
        Value::Null,
        Value::Array(vec![Value::Null; 3]),
        Value::Array(vec![
            Value::Null,
            Value::Null,
            Value::Array(vec![Value::Null; 2]),
        ]),
    ] {
        assert_eq!(
            replace(cbor::encode(&invalid, &Limits::default()).unwrap()).await,
            1
        );
        assert_eq!(expire().await, Err(StoreError::Corrupt));
        assert_eq!(store.collect_garbage(None, 2).await.unwrap().removed, 0);
    }
    assert_eq!(replace(original).await, 1);
    assert_eq!(
        expire().await.unwrap(),
        RetentionDisposition::Expired { at_ms: 5 }
    );
}

#[actix::test]
async fn invalid_saved_retention_never_defaults_to_a_shorter_deployment_window() {
    for duration in [None, Some(-1), Some(0), Some(10)] {
        let (store, artifact, lease) = published().await;
        let payload = duration.map_or(Value::Null, |ms| {
            Value::Map(
                Map::try_from_entries([("audit_retention_ms".into(), Value::Integer(ms))]).unwrap(),
            )
        });
        let mut end = transition(
            "finish",
            vec![RecordWrite {
                key: RecordKey {
                    family: RecordFamily::Usage,
                    id: "run".into(),
                },
                expected_revision: None,
                final_record: true,
                payload,
            }],
        );
        end.next_status = Some(RunStatus::Succeeded);
        store.commit(&lease, end).await.unwrap();
        let expire = |now, audit| store.expire_artifact(artifact.metadata(), "owner", now, audit);
        if duration == Some(10) {
            assert_eq!(
                expire(10, 0).await.unwrap(),
                RetentionDisposition::Protected
            );
            assert_eq!(
                expire(11, 11).await.unwrap(),
                RetentionDisposition::Protected
            );
            assert_eq!(
                expire(12, 11).await.unwrap(),
                RetentionDisposition::Expired { at_ms: 12 }
            );
        } else {
            assert_eq!(expire(12, 0).await, Err(StoreError::Corrupt));
            assert_eq!(store.collect_garbage(None, 2).await.unwrap().removed, 0);
        }
    }
}
