use super::super::super::tests::configured;
use super::*;
use crate::{
    clock::SystemClock,
    store::{McpWorkState, SqliteStore, StoreError},
};

struct CancelOnGrant(Arc<McpCancellation>);

impl McpClientAuthorizer for CancelOnGrant {
    fn authorize(
        &self,
        _: &HostContext,
        grant: McpClientAuthorization<'_>,
    ) -> Result<(), RuntimeFailure> {
        if grant.interaction_id.is_some() && grant.action == McpClientAction::Dispatch {
            self.0.cancel();
        }
        Ok(())
    }
}

impl McpClientHandler for CancelOnGrant {
    fn handle<'a>(
        &'a self,
        _: &'a McpInteractionContext,
        _: &'a JsonDocument,
    ) -> McpServiceFuture<'a> {
        panic!("cancelled or uncertain work must not be dispatched")
    }
}

#[actix::test]
async fn cancellation_before_and_after_ingress_cannot_dispatch_or_replay_uncertain_work() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let cancellation = Arc::new(McpCancellation::new());
    let roots = Arc::new(CancelOnGrant(cancellation.clone()));
    let services = BTreeMap::from([(
        McpClientService::Roots,
        roots.clone() as Arc<dyn McpClientHandler>,
    )]);
    let config = McpClientConfig::new(Default::default(), services, None)
        .unwrap()
        .with_persistence(McpClientPersistence::new(
            store.clone(),
            Arc::new(SystemClock),
        ))
        .with_authorizer(roots);
    let host = McpInteractionHost::new(config.clone()).unwrap();
    let fixture = configured(config).await;
    let wire = &fixture.wire;
    let rpc = McpRequestId::Integer(5);
    let (db, id) = wire.callback_identity(&rpc).unwrap();
    let raw = br#"{"jsonrpc":"2.0","id":5,"method":"roots/list","params":{}}"#;
    let submit = async |token| {
        let scope = wire.scope(None, None, db).unwrap();
        let mut ctx = wire.context(scope, id, rpc.clone(), None, db).unwrap();
        ctx.cancellation = token;
        let request = JsonDocument::new(raw, &wire.limits).unwrap();
        wire.run_callback(host.clone(), ctx, request, raw.to_vec())
            .await
            .err()
            .unwrap()
            .code()
    };
    let stopped = Arc::new(McpCancellation::new());
    stopped.cancel();
    assert_eq!(submit(stopped).await, FailureCode::Cancelled);
    assert!(matches!(
        store.mcp_interaction(&wire.owner, id).await,
        Err(StoreError::Missing)
    ));
    assert_eq!(submit(cancellation).await, FailureCode::Cancelled);
    let read = || store.mcp_interaction(&wire.owner, id);
    assert_eq!(read().await.unwrap().state, McpWorkState::Pending);
    host.begin(&wire.owner, id).await.unwrap();
    assert_eq!(
        submit(Arc::new(McpCancellation::new())).await,
        FailureCode::EffectUncertain
    );
    let saved = read().await.unwrap();
    assert_eq!(saved.state, McpWorkState::Intent);
    assert!(saved.reply.is_none());
    wire.close().await;
}
