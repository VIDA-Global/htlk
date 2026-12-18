use super::*;
use std::sync::Arc;

struct At(i64);

impl crate::clock::CoordinatorClock for At {
    fn now_ms(&self) -> Result<i64, crate::failure::RuntimeFailure> {
        Ok(self.0)
    }
}

async fn request(store: &SqliteStore, lease: &RunLease) -> GraphResponseCommit {
    GraphResponseCommit {
        namespace: store
            .inspection_position()
            .await
            .unwrap()
            .namespace()
            .to_owned(),
        attempt: Digest::from_bytes([2; 32]).to_string().parse().unwrap(),
        response_digest: Digest::from_bytes([3; 32]),
        sequence: store.run_header(lease.run_id()).await.unwrap().sequence,
        first: None,
    }
}

fn response(request: &GraphResponseCommit) -> Transition {
    let id = request.attempt.to_string();
    let mut record = write(&id, None, true, 0);
    record.key.family = RecordFamily::Response;
    record.payload = Value::Map(
        cbor::Map::try_from_entries([(
            "host_recovery_digest".into(),
            Value::Text(request.response_digest.to_string()),
        )])
        .unwrap(),
    );
    transition(&format!("recover-response:{id}"), vec![record], 1)
}

#[actix::test]
async fn only_fresh_authority_can_publish_or_replay_the_original_recovery_receipt() {
    let (store, lease) = active().await;
    let submit = async |request, now| {
        store
            .commit_graph_response(&lease, request, Arc::new(At(now)))
            .await
    };
    let mut first = request(&store, &lease).await;
    first.first = Some((12, response(&first)));
    assert_eq!(
        submit(first, 12).await,
        Err(StoreError::Deadline(FailureCode::Timeout))
    );
    let mut first = request(&store, &lease).await;
    first.first = Some((13, response(&first)));
    let receipt = submit(first, 12).await.unwrap();
    let stale = request(&store, &lease).await;
    store.renew(&lease, 13, 101).await.unwrap();
    let before = counts(&store).await;
    assert_eq!(submit(stale, 14).await, Err(StoreError::Conflict));
    let mut foreign = request(&store, &lease).await;
    foreign.namespace.push('0');
    assert_eq!(submit(foreign, 14).await, Err(StoreError::Invalid));
    let mut changed = request(&store, &lease).await;
    changed.response_digest = Digest::from_bytes([4; 32]);
    assert_eq!(
        submit(changed, 14).await,
        Err(StoreError::IdempotencyConflict)
    );
    assert_eq!(
        submit(request(&store, &lease).await, 14).await.unwrap(),
        receipt
    );
    assert_eq!(
        submit(request(&store, &lease).await, 101).await,
        Err(StoreError::Fenced)
    );
    assert_eq!(counts(&store).await, before);
}

#[actix::test]
async fn malformed_or_provisional_responses_are_not_replay_authority() {
    for provisional in [false, true] {
        let (store, lease) = active().await;
        let mut command = response(&request(&store, &lease).await);
        if provisional {
            command.writes[0].final_record = false;
        } else {
            command.writes[0].payload = Value::Null;
        }
        store.commit(&lease, command).await.unwrap();
        let prior = request(&store, &lease).await;
        assert_eq!(
            store
                .commit_graph_response(&lease, prior, Arc::new(At(2)))
                .await,
            Err(StoreError::Corrupt)
        );
        assert_eq!(counts(&store).await, (1, 3, 3));
    }
}
