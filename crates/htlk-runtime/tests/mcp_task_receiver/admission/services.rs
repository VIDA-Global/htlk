use super::*;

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
