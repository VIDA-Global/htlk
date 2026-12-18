use super::*;

#[actix::test]
async fn cancellation_reserve_and_representation_depth_are_independent_installation_bounds() {
    let install = |store, retained_bytes| {
        let handlers = BTreeMap::from([(
            McpClientService::Sampling,
            Arc::new(Installed) as Arc<dyn McpClientHandler>,
        )]);
        let limits = McpClientLimits {
            frame_bytes: 16384,
            retained_bytes,
            ..Default::default()
        };
        let config = McpClientConfig::new(limits, handlers, None)
            .unwrap()
            .with_persistence(McpClientPersistence::new(
                store,
                Arc::new(Clock(AtomicI64::new(20))),
            ))
            .with_authorizer(Arc::new(Policy));
        let quota = McpReceivedTaskLimits::new(2, 1, timing(1, 2, 1), 8448, 65536).unwrap();
        let wait = McpTaskReceiverWait::new(50, 1, 1, 8704).unwrap();
        let selected =
            McpTaskReceiverSettings::new(selection(true, false).unwrap().methods(), quota, wait)
                .unwrap();
        McpTaskReceiver::new(config, selected)
    };
    for depth in [3, 4] {
        let mut bounds = store_config();
        bounds.limits.max_depth = depth;
        let store = SqliteStore::in_memory(bounds).await.unwrap();
        for retained in [65535, 65536] {
            let receiver = install(store.clone(), retained);
            if (depth, retained) == (4, 65536) {
                assert!(receiver.unwrap().supports("sampling/createMessage"));
            } else {
                assert_eq!(receiver.err().unwrap().code(), FailureCode::Profile);
            }
        }
    }
}

#[actix::test]
async fn request_identity_is_preserved_without_params_and_counts_toward_the_error_envelope() {
    let f = Fixture::new(2, 1).await;
    let quota = McpReceivedTaskLimits::new(2, 1, timing(1, 2, 1), 8448, 65536).unwrap();
    let wait = McpTaskReceiverWait::new(50, 1, 1, 8704).unwrap();
    let selected = McpTaskReceiverSettings::new(settings(2, 1).methods(), quota, wait).unwrap();
    let receiver =
        McpTaskReceiver::new(config(f.first.clone(), f.clock.clone()), selected).unwrap();
    let handle = async |id: &str| {
        let request = doc(&format!(
            r#"{{"jsonrpc":"2.0","method":"tasks/get","id":"{id}"}}"#
        ));
        assert_eq!(
            mcp_without_task_augmentation(&request, &representation())
                .unwrap()
                .value(),
            request.value()
        );
        receiver
            .handle_request(
                &f.owner,
                f.session.server,
                f.session.id,
                &request,
                Arc::new(McpCancellation::new()),
            )
            .await
    };
    let sample = handle("x").await.unwrap().unwrap();
    assert_eq!(error_code(&sample), -32602);
    let id = "x".repeat(8705 - sample.as_bytes().len());
    let exact = handle(&id).await.unwrap().unwrap();
    assert_eq!(exact.as_bytes().len(), 8704);
    assert_eq!(field(&exact, "id"), &Value::Text(id.clone()));
    assert_eq!(
        handle(&(id + "x")).await.unwrap_err().code(),
        FailureCode::Budget
    );
}

fn selection(sampling: bool, elicitation: bool) -> Result<McpTaskReceiverSettings, RuntimeFailure> {
    McpTaskReceiverSettings::new(
        McpTaskReceiverMethods {
            sampling,
            elicitation,
        },
        quota(2, 1),
        McpTaskReceiverWait::new(100, 5, 1, 65536).unwrap(),
    )
}

#[actix::test]
async fn task_capabilities_require_the_corresponding_authorized_handlers() {
    use McpClientService::{ElicitationForm, ElicitationUrl, Sampling};
    let f = Fixture::new(2, 1).await;
    let install = |service, authorized, settings| {
        let handlers =
            BTreeMap::from([(service, Arc::new(Installed) as Arc<dyn McpClientHandler>)]);
        let mut config = McpClientConfig::new(McpClientLimits::default(), handlers, None)
            .unwrap()
            .with_persistence(McpClientPersistence::new(f.first.clone(), f.clock.clone()));
        if authorized {
            config = config.with_authorizer(Arc::new(Policy));
        }
        McpTaskReceiver::new(config, settings)
    };
    let sampling = selection(true, false).unwrap();
    let elicitation = selection(false, true).unwrap();
    let caps = sampling.capabilities(&representation()).unwrap();
    assert_eq!(
        field(&caps, "requests"),
        doc(r#"{"sampling":{"createMessage":{}}}"#).value()
    );
    assert_eq!(
        selection(false, false).unwrap_err().code(),
        FailureCode::Profile
    );
    for denied in [
        install(Sampling, false, sampling),
        install(Sampling, true, elicitation),
        install(ElicitationForm, true, sampling),
    ] {
        assert_eq!(denied.err().unwrap().code(), FailureCode::Profile);
    }
    let receiver = install(Sampling, true, sampling).unwrap();
    assert!(receiver.supports("sampling/createMessage"));
    assert!(!receiver.supports("elicitation/create"));
    for service in [ElicitationForm, ElicitationUrl] {
        assert!(
            install(service, true, elicitation)
                .unwrap()
                .supports("elicitation/create")
        );
    }
}

#[actix::test]
async fn only_the_exact_augmented_request_can_consume_the_task_reservation() {
    let f = Fixture::new(1, 1).await;
    let method = "sampling/createMessage";
    let original = request("1", method, Some("{}"));
    let record = f.receive(&original, 900).await;
    let other = hash_bytes(b"unrelated");
    for ordinary in [
        request("2", method, None),
        doc(r#"{"method":"roots/list","params":{"task":false}}"#),
    ] {
        assert!(
            f.receiver
                .accept(&f.owner, other, other, other, &ordinary)
                .await
                .unwrap()
                .is_none()
        );
    }
    for (session, doc, code) in [
        (f.session.id, doc("{}"), FailureCode::McpProtocol),
        (
            f.session.id,
            request("3", method, Some("{}")),
            FailureCode::McpIdentity,
        ),
        (other, original.clone(), FailureCode::McpIdentity),
    ] {
        assert_eq!(
            f.receiver
                .accept(&f.owner, f.session.server, session, record.id, &doc)
                .await
                .unwrap_err()
                .code(),
            code
        );
    }
    let accepted = f
        .receiver
        .accept(
            &f.owner,
            f.session.server,
            f.session.id,
            record.id,
            &original,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(accepted.task.interaction_id(), record.id);
    assert_eq!(
        f.first.mcp_owner_usage(&f.owner).await.unwrap().calls_spent,
        0
    );
}
