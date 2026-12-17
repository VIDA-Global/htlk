use super::*;
use htlk_executable::{BuiltinType, TypeContext, ValueType};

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
