use super::*;
use crate::mcp::client::{McpClientAction, McpClientLimits};

struct Inspect(Option<(Digest, FailureCode)>);

impl McpClientAuthorizer for Inspect {
    fn authorize(
        &self,
        _: &HostContext,
        grant: McpClientAuthorization<'_>,
    ) -> Result<(), RuntimeFailure> {
        if let Some((denied, code)) = self.0
            && grant.action == McpClientAction::Inspect
            && grant.interaction_id == Some(denied)
        {
            return Err(RuntimeFailure::new(code));
        }
        Ok(())
    }
}

impl Fixture {
    fn reader(
        &self,
        frame_bytes: usize,
        denial: Option<(Digest, FailureCode)>,
    ) -> McpInteractionHost {
        let limits = McpClientLimits {
            frame_bytes,
            ..Default::default()
        };
        let config = McpClientConfig::new(limits, Default::default(), None)
            .unwrap()
            .with_persistence(McpClientPersistence::new(
                self.store.clone(),
                Arc::new(Host),
            ))
            .with_authorizer(Arc::new(Inspect(denial)));
        McpInteractionHost::new(config).unwrap()
    }
}

#[actix::test]
async fn denied_url_pages_advance_by_scanned_identity_but_other_errors_are_not_filtered() {
    let f = Fixture::new().await;
    let mut ids = [
        f.require(50).await.unwrap(),
        f.require_for(2, &PARAMS.replace("visit", "other"), 50)
            .await
            .unwrap(),
    ];
    ids.sort();
    let list = async |code, after| {
        f.reader(4096, Some((ids[0], code)))
            .list_urls(f.owner.host(), &f.owner, after, 1)
            .await
    };
    let hidden = list(FailureCode::Policy, None).await.unwrap();
    assert!(hidden.interactions.is_empty());
    assert_eq!(hidden.next, Some(ids[0]));
    let visible = list(FailureCode::Policy, hidden.next).await.unwrap();
    assert_eq!(visible.interactions.len(), 1);
    assert_eq!(visible.interactions[0].interaction_id, ids[1]);
    assert_eq!(
        list(FailureCode::Invariant, None)
            .await
            .err()
            .unwrap()
            .code(),
        FailureCode::Invariant
    );
}

#[actix::test]
async fn stored_url_and_original_error_have_independent_disclosure_limits_and_require_a_consent_handler()
 {
    let f = Fixture::new().await;
    let interaction_id = f.require(50).await.unwrap();
    let address = McpUrlAddress {
        server: SERVER,
        session: f.session,
        interaction_id,
    };
    let actor = f.owner.host();
    let read = async |bytes| {
        f.reader(bytes, None)
            .inspect_url(actor, &f.owner, address)
            .await
    };
    let error = async |bytes| {
        f.reader(bytes, None)
            .inspect_url_required_error(
                actor,
                &f.owner,
                SERVER,
                f.session,
                McpRequestId::Integer(1),
            )
            .await
    };
    let size = error(4096).await.unwrap().error.as_bytes().len();
    let original = error(size).await.unwrap();
    assert_eq!(original.interactions, [interaction_id]);
    assert_eq!(
        error(size - 1).await.unwrap_err().code(),
        FailureCode::Input
    );
    let size = f
        .inspect(interaction_id)
        .await
        .request
        .params()
        .as_bytes()
        .len();
    let record = read(size).await.unwrap();
    assert_eq!(read(size - 1).await.unwrap_err().code(), FailureCode::Input);
    let decision = McpInteractionResponse {
        request_digest: record.request.params().digest(),
        result: JsonDocument::new(br#"{"action":"accept"}"#, &Limits::default()).unwrap(),
        idempotency_key: "grant",
    };
    let denied = f
        .reader(4096, None)
        .respond_url(actor, &f.owner, address, decision)
        .await
        .unwrap_err();
    assert_eq!(denied.code(), FailureCode::Policy);
    assert_eq!(
        f.inspect(interaction_id).await.consent,
        McpUrlConsent::Pending
    );
}
