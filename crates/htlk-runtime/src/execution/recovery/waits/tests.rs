use super::*;
use htlk_executable::{BuiltinType, TypeContext, ValueType};

#[actix::test]
async fn wait_recovery_requires_the_issuing_policy_principal_and_an_unexpired_owner_boundary() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let mut recovery = Recovery::load(&runtime, &lease, header.fence, header.root_scope)
        .await
        .unwrap();
    recovery.validate_origins().await.unwrap();
    recovery.waits().await.unwrap();
    let wait = control::all(&runtime, &lease, RecordFamily::Wait)
        .await
        .unwrap()
        .remove(0);
    let (id, node) = recovery.invocation(&wait).unwrap();
    let policy = field(&wait.payload, "authorization_policy").unwrap();
    for (name, value) in [("authority", ""), ("version", ""), ("requester", "other")] {
        let changed = replace(policy, [(name, Value::Text(value.into()))]).unwrap();
        let forged = StoredRecord {
            payload: replace(&wait.payload, [("authorization_policy", changed)]).unwrap(),
            ..wait.clone()
        };
        assert_eq!(
            recovery.purpose(&forged, node).unwrap_err().code(),
            FailureCode::Digest
        );
    }
    let approval = StoredRecord {
        payload: replace(&wait.payload, [("purpose", Value::Text("approval".into()))]).unwrap(),
        ..wait.clone()
    };
    assert_eq!(
        recovery.purpose(&approval, node).unwrap_err().code(),
        FailureCode::Digest
    );
    let expires = number(&wait.payload, "expires_at").unwrap();
    for deadline in [expires, expires - 1] {
        let node = recovery.invocations.get_mut(&id).unwrap();
        node.payload = replace(&node.payload, [("deadline_ms", Value::Integer(deadline))]).unwrap();
        let result = recovery.waits().await.map_err(|e| e.code());
        if deadline == expires {
            result.unwrap();
        } else {
            assert_eq!(result, Err(FailureCode::Digest));
        }
    }
}

#[actix::test]
async fn approval_identity_binds_generation_and_rechecks_even_a_rehashed_action() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let limits = &runtime.config.limits;
    let mut wait = control::all(&runtime, &lease, RecordFamily::Wait)
        .await
        .unwrap()
        .remove(0);
    let scope = step::tests::root_state(&runtime, &lease).await;
    let node = &scope.nodes[&"review".parse::<Identifier>().unwrap()];
    let id: InvocationId = node.key.id.parse().unwrap();
    wait.key.id = WaitId::approval(id, 3, limits).unwrap().to_string();
    let check = |generation| identity(&wait, node, id, generation, "approval", limits);
    check(3).unwrap();
    for generation in [-1, 2, 4] {
        assert_eq!(check(generation).unwrap_err().code(), FailureCode::Digest);
    }
    let input = field(&node.payload, "input_hash").unwrap();
    let action = |hash, invocation: String| {
        object([
            ("input_hash", hash),
            ("invocation_id", Value::Text(invocation)),
        ])
        .unwrap()
    };
    let original = action(input.clone(), id.to_string());
    let verify = |request: &Value, hashed: &Value| {
        let digest = crate::identity::hash("approval_request", &[hashed], limits).unwrap();
        let mut proposed = wait.clone();
        proposed.payload = object([
            ("approval_request", request.clone()),
            ("request_digest", Value::Text(digest.to_string())),
        ])
        .unwrap();
        approval(&proposed, node, id, limits).map_err(|e| e.code())
    };
    verify(&original, &original).unwrap();
    for changed in [
        action(Value::Null, id.to_string()),
        action(input.clone(), "other".into()),
    ] {
        assert_eq!(verify(&changed, &changed), Err(FailureCode::Digest));
        assert_eq!(verify(&original, &changed), Err(FailureCode::Digest));
    }
}

#[actix::test]
async fn accepted_wait_requires_its_original_boolean_reply_type_and_owner() {
    let (runtime, actor, lease, id) = step::tests::waiting_run().await;
    step::tests::accept_reply(&runtime, &actor, &lease, id).await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let mut recovery = Recovery::load(&runtime, &lease, header.fence, header.root_scope)
        .await
        .unwrap();
    recovery.validate_origins().await.unwrap();
    recovery.waits().await.unwrap();
    let wait = control::all(&runtime, &lease, RecordFamily::Wait)
        .await
        .unwrap()
        .remove(0);
    let (invocation, node) = recovery.invocation(&wait).unwrap();
    let limits = &runtime.config.limits;
    let other_type = ValueType::builtin(BuiltinType::String)
        .to_value(TypeContext::Value, limits)
        .unwrap();
    let wrong = StoredRecord {
        payload: replace(&wait.payload, [("response_type", other_type)]).unwrap(),
        ..wait.clone()
    };
    assert_eq!(
        recovery.purpose(&wrong, node).unwrap_err().code(),
        FailureCode::Digest
    );
    let other = recovery
        .invocations
        .iter()
        .find(|(key, _)| **key != invocation)
        .unwrap()
        .1;
    assert_eq!(
        recovery.purpose(&wait, other).unwrap_err().code(),
        FailureCode::Digest
    );
    for (field, value) in [
        ("reply_value", Value::Null),
        (
            "reply_value",
            Value::Bytes(htlk_executable::cbor::encode(&Value::Bool(true), limits).unwrap()),
        ),
        ("accepted_reply_digest", Value::Text("different".into())),
        ("state", Value::Text("open".into())),
    ] {
        let changed = StoredRecord {
            payload: replace(&wait.payload, [(field, value)]).unwrap(),
            ..wait.clone()
        };
        assert_eq!(
            evidence(&changed, node, invocation, "input", limits)
                .unwrap_err()
                .code(),
            FailureCode::Digest
        );
    }
    validate(&runtime, &lease).await.unwrap();
}
