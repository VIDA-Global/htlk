use super::*;

pub(super) async fn inspect(
    host: &McpInteractionHost,
    owner: &McpOwner,
    sample: &McpInteractionView,
) {
    let limits = Limits::default();
    let list_only = HostContext::new("list-only".into(), &limits).unwrap();
    let unavailable = HostContext::new("unavailable".into(), &limits).unwrap();
    let mut cursor = None;
    for _ in 0..3 {
        let hidden = host.list(&list_only, owner, cursor, 1).await.unwrap();
        let visible = host.list(owner.host(), owner, cursor, 1).await.unwrap();
        assert!(hidden.interactions.is_empty());
        assert_eq!(visible.interactions.len(), 1);
        assert_eq!(hidden.next, Some(visible.interactions[0]));
        cursor = hidden.next;
    }
    assert!(
        host.list(&list_only, owner, cursor, 1)
            .await
            .unwrap()
            .next
            .is_none()
    );
    assert_eq!(
        host.list(&unavailable, owner, None, 1)
            .await
            .err()
            .unwrap()
            .code(),
        FailureCode::Invariant
    );
    let record = &sample.record;
    let read = |n| host.inspect(owner.host(), owner, record.id, n);
    for n in [0, limits.max_document_bytes + 1] {
        assert_eq!(read(n).await.err().unwrap().code(), FailureCode::Input);
    }
    let truncated = read(1).await.unwrap();
    assert!(truncated.request_truncated && truncated.reply_truncated && truncated.usage_truncated);
    assert_eq!(truncated.record.request, &record.request[..1]);
    assert!(truncated.record.usage.is_none());
    let bytes = record.request.len() + record.reply.as_ref().unwrap().len();
    let usage = htlk_executable::cbor::encode(record.usage.as_ref().unwrap(), &limits).unwrap();
    let exact = read(bytes + usage.len()).await.unwrap();
    assert!(!exact.usage_truncated);
    assert_eq!(exact.record.usage, record.usage);
    assert!(read(bytes + usage.len() - 1).await.unwrap().usage_truncated);
    for (request_digest, code) in [
        (Digest::from_bytes([0; 32]), FailureCode::Digest),
        (record.request_digest, FailureCode::Policy),
    ] {
        let response = McpInteractionResponse {
            request_digest,
            result: doc(r#"{"action":"accept"}"#),
            idempotency_key: "human",
        };
        assert_eq!(
            host.respond(owner.host(), owner, record.id, response)
                .await
                .err()
                .unwrap()
                .code(),
            code
        );
    }
    assert_eq!(read(bytes).await.unwrap().record.reply, record.reply);
}

pub(super) async fn settle(
    host: &McpInteractionHost,
    owner: &McpOwner,
    id: Digest,
    evidence: Digest,
) {
    let denied = HostContext::new("other".into(), &Limits::default()).unwrap();
    let read = || host.inspect(owner.host(), owner, id, 8192);
    let saved = read().await.unwrap().record;
    assert_eq!(
        host.cancel(&denied, owner, id).await.unwrap_err().code(),
        FailureCode::Policy
    );
    assert_eq!(
        host.reconcile(&denied, owner, id, evidence)
            .await
            .unwrap_err()
            .code(),
        FailureCode::Policy
    );
    assert!(
        host.reconcile(owner.host(), owner, id, Digest::from_bytes([0; 32]))
            .await
            .is_err()
    );
    let state = host.cancel(owner.host(), owner, id).await.unwrap();
    assert!(read().await.unwrap().record.outstanding);
    host.reconcile(owner.host(), owner, id, evidence)
        .await
        .unwrap();
    let settled = read().await.unwrap().record;
    assert_eq!(settled.state, state);
    assert_eq!(settled.reply, saved.reply);
    assert_eq!(settled.work_delivery, McpWorkDelivery::Completed);
    assert!(!settled.outstanding);
}
