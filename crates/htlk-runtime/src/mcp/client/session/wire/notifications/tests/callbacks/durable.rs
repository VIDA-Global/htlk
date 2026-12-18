use super::*;
use crate::{clock::CoordinatorClock, store::SqliteStore};

struct Clock;

impl CoordinatorClock for Clock {
    fn now_ms(&self) -> Result<i64, RuntimeFailure> {
        Ok(1000)
    }
}

#[actix::test]
async fn queued_updates_recheck_the_live_token_cancellation_and_exact_deadline_before_delivery() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let config = McpClientConfig::new(Default::default(), BTreeMap::new(), None)
        .unwrap()
        .with_persistence(McpClientPersistence::new(store, Arc::new(Clock)));
    let fixture = super::super::super::super::tests::configured(config).await;
    let wire = &fixture.wire;
    let request = request(1, 7);
    let mut ctx = context(wire, 1);
    wire.incoming.lock().unwrap().insert(
        ctx.request_id.clone(),
        (request.digest(), ctx.cancellation.clone()),
    );
    let stale = wire.progress_reporter(&request, &ctx).unwrap().unwrap();
    let update = McpProgress::new(stale.token().clone(), 1.0, None, None, &wire.limits).unwrap();
    let rejected = async |expected| {
        let reply = stale.report(update.clone()).await.unwrap();
        assert_eq!(reply.delivery, McpDelivery::NotSent);
        assert_eq!(reply.result.unwrap_err().code(), expected);
    };
    rejected(FailureCode::Cancelled).await;
    ctx.deadline_ms += 1;
    let install = |token| {
        wire.clear_progress(&ctx.request_id);
        wire.progress_reporter(&super::request(1, token), &ctx)
            .unwrap()
            .unwrap()
    };
    install(8);
    rejected(FailureCode::Input).await;
    install(7);
    // An otherwise admissible update must still reach the authorization gate.
    rejected(FailureCode::Profile).await;
    rejected(FailureCode::Input).await;
    let mut replacement = ctx.clone();
    replacement.cancellation = Arc::new(McpCancellation::new());
    wire.clear_progress(&ctx.request_id);
    wire.progress_reporter(&request, &replacement)
        .unwrap()
        .unwrap();
    replacement.cancellation.cancel();
    rejected(FailureCode::Cancelled).await;
    wire.close().await;
}
