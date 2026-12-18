use super::*;
mod controls;
use crate::{
    clock::CoordinatorClock,
    failure::{FailureCode, RuntimeFailure},
    mcp::{McpCancellation, client::*},
};
use std::{collections::BTreeMap, sync::Arc};

struct Host;

impl CoordinatorClock for Host {
    fn now_ms(&self) -> Result<i64, RuntimeFailure> {
        Ok(20)
    }
}

impl McpClientAuthorizer for Host {
    fn authorize(
        &self,
        _: &HostContext,
        _: McpClientAuthorization<'_>,
    ) -> Result<(), RuntimeFailure> {
        Ok(())
    }
}

impl McpClientHandler for Host {
    fn handle<'a>(
        &'a self,
        _: &'a McpInteractionContext,
        _: &'a JsonDocument,
    ) -> McpServiceFuture<'a> {
        panic!("task admission and controls cannot dispatch underlying work")
    }
}

fn receiver(
    f: &Fixture,
    service: McpClientService,
    rows: usize,
    active: usize,
) -> Result<McpTaskReceiver, RuntimeFailure> {
    bounded_receiver(f, service, rows, active, 65536)
}

fn bounded_receiver(
    f: &Fixture,
    service: McpClientService,
    rows: usize,
    active: usize,
    retained_bytes: usize,
) -> Result<McpTaskReceiver, RuntimeFailure> {
    let host = Arc::new(Host);
    let services = BTreeMap::from([(service, host.clone() as Arc<dyn McpClientHandler>)]);
    let bounds = McpClientLimits {
        frame_bytes: 16640,
        retained_bytes,
        callbacks: 2,
        requests_per_session: 4,
        pending_requests: 2,
        ..Default::default()
    };
    let mut store = f.store.clone();
    store.config.limits.max_document_bytes = 65536;
    let config = McpClientConfig::new(bounds, services, None)?
        .with_persistence(McpClientPersistence::new(store, host.clone()))
        .with_authorizer(host);
    let timing = McpReceivedTaskTiming {
        default_ttl_ms: 100,
        maximum_ttl_ms: 500,
        poll_interval_ms: 5,
    };
    let limits = McpReceivedTaskLimits::new(rows, active, timing, 16384, rows * 17408).unwrap();
    let settings = McpTaskReceiverSettings::new(
        McpTaskReceiverMethods {
            sampling: false,
            elicitation: true,
        },
        limits,
        McpTaskReceiverWait::new(200, 5, 2, 16640)?,
    )?;
    McpTaskReceiver::new(config, settings)
}

#[actix::test]
async fn either_elicitation_handler_can_back_the_exact_bounded_receiver() {
    use McpClientService::*;
    let f = Fixture::new().await;
    for service in [ElicitationForm, ElicitationUrl] {
        assert_eq!(
            bounded_receiver(&f, service, 4, 2, 65535)
                .err()
                .unwrap()
                .code(),
            FailureCode::Profile
        );
        let host = receiver(&f, service, 4, 2).unwrap();
        assert!(host.supports("elicitation/create"));
        assert!(!host.supports("sampling/createMessage"));
    }
    for (service, rows, active) in [
        (Sampling, 4, 2),
        (ElicitationForm, 5, 2),
        (ElicitationUrl, 4, 3),
    ] {
        assert_eq!(
            receiver(&f, service, rows, active).err().unwrap().code(),
            FailureCode::Profile
        );
    }
}

fn doc(raw: &str) -> JsonDocument {
    JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
}

fn member<'a>(value: &'a Value, key: &str) -> &'a Value {
    let Value::Map(map) = value else {
        panic!()
    };
    map.get(key).unwrap()
}

#[actix::test]
async fn only_the_admitted_augmented_request_can_reserve_and_list_the_task() {
    let f = Fixture::new().await;
    let host = receiver(&f, McpClientService::ElicitationForm, 4, 2).unwrap();
    let McpReceiverSession { session, server } = f.source;
    let accept = async |id, request: &JsonDocument| {
        host.accept(&f.owner, server, session, id, request).await
    };
    for raw in [
        r#"{"method":"roots/list","params":false}"#,
        r#"{"method":"elicitation/create"}"#,
        r#"{"method":"elicitation/create","params":{}}"#,
    ] {
        assert!(accept(server, &doc(raw)).await.unwrap().is_none());
    }
    let id = f.receive(1, "elicitation/create").await;
    let original = f.store.mcp_interaction(&f.owner, id).await.unwrap();
    let request = JsonDocument::new(&original.request, &Limits::default()).unwrap();
    let changed = doc(&String::from_utf8(original.request)
        .unwrap()
        .replace("Continue?", "Changed?"));
    assert_eq!(
        accept(id, &changed).await.unwrap_err().code(),
        FailureCode::McpIdentity
    );
    let saved = accept(id, &request).await.unwrap().unwrap();
    let again = accept(id, &request).await.unwrap().unwrap();
    assert_eq!(saved.result, again.result);
    assert_eq!(saved.task.interaction_id(), id);
    let control = async |raw: &str| {
        host.handle_request(
            &f.owner,
            server,
            session,
            &doc(raw),
            Arc::new(McpCancellation::new()),
        )
        .await
        .unwrap()
    };
    assert!(control(r#"{"method":"ping"}"#).await.is_none());
    let list = control(r#"{"jsonrpc":"2.0","id":7,"method":"tasks/list"}"#)
        .await
        .unwrap();
    assert_eq!(member(list.value(), "id"), &Value::Integer(7));
    let task = saved.task.protocol_task(&Limits::default()).unwrap();
    assert_eq!(
        member(member(list.value(), "result"), "tasks"),
        &Value::Array(vec![task.value().clone()])
    );
    let invalid = control(r#"{"jsonrpc":"2.0","id":8,"method":"tasks/get"}"#)
        .await
        .unwrap();
    assert_eq!(
        member(member(invalid.value(), "error"), "code"),
        &Value::Integer(-32602)
    );
    assert_eq!(
        f.store.mcp_interaction(&f.owner, id).await.unwrap().state,
        McpWorkState::Pending
    );
}
