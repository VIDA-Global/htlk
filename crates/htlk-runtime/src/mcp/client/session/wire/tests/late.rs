use super::*;
use crate::{
    clock::SystemClock,
    identity::{AttemptId, InvocationId, RunId, ScopeInstanceId},
    records::SecurityLabels,
    store::{RunSeed, SqliteStore},
};
use htlk_executable::cbor;

#[actix::test]
async fn abandoned_replies_keep_exact_protected_bytes_once_without_advancing_the_run() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let persistence = McpClientPersistence::new(store.clone(), Arc::new(SystemClock));
    let fixture = configured(
        McpClientConfig::new(Default::default(), BTreeMap::new(), None)
            .unwrap()
            .with_persistence(persistence),
    )
    .await;
    let wire = &fixture.wire;
    let limits = &wire.limits;
    let run_id = RunId::new("late".into(), limits).unwrap();
    let root_scope = ScopeInstanceId::root(&run_id, limits).unwrap();
    store
        .create_run(RunSeed {
            run_id: run_id.clone(),
            root_scope,
            fingerprint: Digest::from_bytes([4; 32]),
            actor: "alice".into(),
            causation: "start".into(),
            timestamp_ms: 1,
        })
        .await
        .unwrap();
    let before = store.run_header(&run_id).await.unwrap();
    let invocation_id = InvocationId::new(root_scope, &"lookup".parse().unwrap(), limits).unwrap();
    let attempt_id = AttemptId::new(invocation_id, 1, limits).unwrap();
    let mut ctx = McpAttemptContext {
        origin: McpOperationOrigin {
            run_id: run_id.clone(),
            invocation_id,
            attempt_id,
        },
        labels: SecurityLabels::new(vec!["private".into()], limits).unwrap(),
        deadline_ms: 2,
        server: wire.server.digest(limits).unwrap(),
        graph_attempt: None,
    };
    let raw = br#"{ "content" : [] }"#;
    exercise_handoff(wire, &ctx, raw).await;
    assert_saved(&store, &ctx, raw, limits).await;
    let reply = correlated(raw, limits);
    wire.retain_abandoned_outcome(Some(&ctx), &reply).await;
    assert_eq!(wire.session().ended(), None);
    assert_saved(&store, &ctx, raw, limits).await;
    assert_eq!(store.run_header(&run_id).await.unwrap(), before);
    ctx.origin.run_id = RunId::new("missing".into(), limits).unwrap();
    let (sender, receiver) = oneshot::channel();
    drop(receiver);
    wire.hand_off(sender, Some(&ctx), reply).await;
    assert_eq!(wire.session().ended(), Some(McpSessionEnd::Transport));
    wire.close().await;
}

fn correlated(raw: &[u8], limits: &Limits) -> McpClientReply {
    McpClientReply::correlated(
        Ok(JsonDocument::new(raw, limits).unwrap()),
        Some(raw.to_vec()),
    )
}

async fn exercise_handoff(wire: &Wire, ctx: &McpAttemptContext, raw: &[u8]) {
    let (sender, receiver) = oneshot::channel();
    let ordinary = br#"{"ordinary":true}"#;
    let (_, consumed) = tokio::join!(
        wire.hand_off(sender, Some(ctx), correlated(ordinary, &wire.limits)),
        async { receiver.await.unwrap().take() }
    );
    assert_eq!(consumed.raw_result.as_deref(), Some(ordinary.as_slice()));
    let (sender, receiver) = oneshot::channel();
    // A successful send does not prove the bounded caller consumed the reply.
    tokio::join!(biased;
        wire.hand_off(sender, Some(ctx), correlated(raw,&wire.limits)),
        async { assert!(!receiver.is_empty()); drop(receiver); }
    );
}

async fn assert_saved(store: &SqliteStore, ctx: &McpAttemptContext, raw: &[u8], limits: &Limits) {
    let (count, id, bytes, labels) = store
        .connection
        .call(|db| {
            db.query_row(
                "SELECT count(*),attempt_id,payload,protection FROM late_responses",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                    ))
                },
            )
        })
        .await
        .unwrap();
    assert_eq!((count, id), (1, ctx.origin.attempt_id.to_string()));
    let Value::Map(fields) = cbor::decode(&bytes, limits).unwrap() else {
        panic!()
    };
    assert_eq!(fields.get("raw"), Some(&Value::Bytes(raw.to_vec())));
    assert_eq!(
        cbor::decode(&labels, limits).unwrap(),
        ctx.labels.to_value(limits).unwrap()
    );
}
