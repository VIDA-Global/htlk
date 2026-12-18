use super::*;

fn failure(f: &Fixture, rpc: i64, label: &str) -> McpUrlFailure {
    McpUrlFailure {
        server: f.server,
        session: f.session,
        request_id: McpRequestId::Integer(rpc),
        error: required_one().error().clone(),
        origin: None,
        labels: labels(label),
        deadline_ms: 900,
    }
}

async fn receive(store: &SqliteStore, f: &Fixture, rpc: i64, elicitation: &str) -> McpUrlCallback {
    let url = request(elicitation);
    let params = std::str::from_utf8(url.params().as_bytes()).unwrap();
    let raw = format!(
        r#"{{"jsonrpc":"2.0","id":{rpc},"method":"elicitation/create","params":{params}}}"#
    );
    let ingress = McpInteractionIngress {
        session: f.session,
        request: raw.into_bytes(),
        labels: labels("callback"),
        deadline_ms: 950,
        now_ms: 41,
        maximum_records: 16,
    };
    let record = store
        .receive_mcp_interaction(&f.owner, ingress)
        .await
        .unwrap();
    McpUrlCallback {
        server: f.server,
        session: f.session,
        callback: record.id,
    }
}

#[test]
fn required_error_replay_preserves_bytes_limits_and_monotonic_protection() {
    let f = Fixture::new();
    actix::System::new().block_on(async {
        let db = SqliteStore::open(&f.path.0, StoreConfig::default())
            .await
            .unwrap();
        let save = |failure| db.record_mcp_url_required_error(&f.owner, failure, 40, 1);
        let ids = save(failure(&f, 1, "original")).await.unwrap();
        let mut replay = failure(&f, 1, "additional");
        replay.deadline_ms = 1000;
        assert_eq!(save(replay).await.unwrap(), ids);
        assert_eq!(
            save(failure(&f, 2, "other")).await,
            Err(StoreError::Invalid)
        );
        let mut changed = failure(&f, 1, "conflict");
        let raw = std::str::from_utf8(changed.error.as_bytes())
            .unwrap()
            .replace("private original", "changed");
        changed.error = required(&raw).error().clone();
        assert_eq!(save(changed).await, Err(StoreError::IdempotencyConflict));
        let original = db
            .mcp_url_required_error(&f.owner, f.server, f.session, McpRequestId::Integer(1))
            .await
            .unwrap();
        assert_eq!(original.error.as_bytes(), required_one().error().as_bytes());
        assert_eq!(original.labels.as_slice(), &["additional", "original"]);
        assert_eq!(original.interactions, ids);
        let url = db
            .mcp_url_interaction(&f.owner, f.server, f.session, ids[0])
            .await
            .unwrap();
        assert_eq!(url.labels, original.labels);
        assert_eq!(url.deadline_ms, 900);
        assert_eq!(url.request.message(), "private explanation");
        for text in [format!("{url:?}"), format!("{original:?}")] {
            assert!(!text.contains("private") && !text.contains("opaque"));
        }
        db.close().await.unwrap();
    });
}

#[test]
fn callback_can_link_once_to_pending_requirement_but_cannot_replace_consent() {
    for answered in [false, true] {
        let f = Fixture::new();
        actix::System::new().block_on(async {
            let db = SqliteStore::open(&f.path.0, StoreConfig::default())
                .await
                .unwrap();
            let id = db
                .record_mcp_url_required_error(&f.owner, failure(&f, 1, "original"), 40, 2)
                .await
                .unwrap()[0];
            if answered {
                let address = McpUrlAddress {
                    server: f.server,
                    session: f.session,
                    interaction_id: id,
                };
                let response = McpUrlSubmission {
                    request_digest: request("needed").params().digest(),
                    responder: f.owner.host(),
                    idempotency_key: "decision",
                    result: doc(r#"{"action":"decline"}"#),
                    labels: labels("human"),
                };
                db.submit_mcp_url_consent(&f.owner, address, response, 41)
                    .await
                    .unwrap();
            }
            let callback = receive(&db, &f, 2, "needed").await;
            let other = receive(&db, &f, 3, "needed").await;
            let register = |source| db.track_mcp_url_callback(&f.owner, source, 42, 2);
            let expected = if answered {
                Err(StoreError::IdempotencyConflict)
            } else {
                Ok(id)
            };
            assert_eq!(register(McpUrlCallback { ..callback }).await, expected);
            assert_eq!(register(McpUrlCallback { ..callback }).await, expected);
            assert_eq!(register(other).await, Err(StoreError::IdempotencyConflict));
            let url = db
                .mcp_url_interaction(&f.owner, f.server, f.session, id)
                .await
                .unwrap();
            assert_eq!(url.callback_id, (!answered).then_some(callback.callback));
            assert_eq!(
                url.consent,
                if answered {
                    McpUrlConsent::Declined
                } else {
                    McpUrlConsent::Pending
                }
            );
            assert_eq!(url.deadline_ms, 900);
            let fresh = receive(&db, &f, 4, "new").await;
            for max in [0, usize::MAX, 1] {
                assert_eq!(
                    db.track_mcp_url_callback(&f.owner, McpUrlCallback { ..fresh }, 43, max)
                        .await,
                    Err(StoreError::Invalid)
                );
            }
            assert_eq!(
                db.mcp_url_addresses(&f.owner, None, 8).await.unwrap().len(),
                1
            );
            db.close().await.unwrap();
        });
    }
}
