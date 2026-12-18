use super::*;
use crate::execution::step::{
    commit,
    tests::{root_state, waiting_run},
};
use crate::records::RuntimeRecordError;
use htlk_executable::cbor;

fn malformed(checkpoint: &Value, limits: &Limits) -> Vec<Value> {
    let Value::Bytes(bytes) = checkpoint else {
        panic!()
    };
    let original = cbor::decode(bytes, limits).unwrap();
    let entries = field(&original, "entries").unwrap();
    let entry = field(entries, "request").unwrap();
    let mut invalid = vec![
        replace(&original, [("unrecognized", Value::Null)]).unwrap(),
        replace(&original, [("entries", Value::Null)]).unwrap(),
        replace(&original, [("record_version", Value::Text("0.2".into()))]).unwrap(),
    ];
    for changed in [
        Value::Null,
        replace(entry, [("state", Value::Text("pending".into()))]).unwrap(),
        replace(entry, [("state", Value::Text("absent".into()))]).unwrap(),
        replace(entry, [("artifact_id", Value::Null)]).unwrap(),
        replace(entry, [("unrecognized", Value::Null)]).unwrap(),
    ] {
        let entries = replace(entries, [("request", changed)]).unwrap();
        invalid.push(replace(&original, [("entries", entries)]).unwrap());
    }
    invalid
        .iter()
        .map(|v| Value::Bytes(cbor::encode(v, limits).unwrap()))
        .collect()
}

#[actix::test]
async fn only_a_live_matching_root_with_a_valid_generation_can_be_preserved() {
    let (runtime, actor, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let request = ExtensionRequest {
        expected_fingerprint: header.fingerprint,
        composed_fingerprint: header.fingerprint,
        inputs: BTreeMap::new(),
        close_wait: None,
    };
    let command = runtime
        .extension_command(&actor, lease.run_id(), &request, "extend")
        .unwrap();
    let original = &scope.record.payload;
    let foreign = Value::Text(Digest::from_bytes([3; 32]).to_string());
    for (key, payload, code) in [
        (
            "different",
            replace(original, [("definition_digest", foreign)]).unwrap(),
            FailureCode::Extension,
        ),
        (
            "invalid",
            replace(original, [("extension_number", Value::Null)]).unwrap(),
            FailureCode::Invariant,
        ),
        ("final", original.clone(), FailureCode::Extension),
    ] {
        let current = runtime
            .store
            .record(lease.run_id(), &scope.record.key)
            .await
            .unwrap();
        let write = update(&current, payload, key == "final");
        commit(&runtime, &lease, key.into(), vec![write], None)
            .await
            .unwrap();
        let header = runtime.store.run_header(lease.run_id()).await.unwrap();
        let attempt = Attempt {
            runtime: &runtime,
            lease: &lease,
            command: &command,
            request: &request,
            header: &header,
            new: &scope.executable,
            root: &scope.definition,
        };
        let result = attempt.previous(scope.executable.document()).await;
        assert_eq!(result.err().unwrap().code(), code);
        assert_eq!(
            runtime.store.run_header(lease.run_id()).await.unwrap(),
            header
        );
    }
}

#[actix::test]
async fn extension_rejects_noncanonical_inventory_even_with_the_original_input_hash() {
    let (runtime, actor, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let request = ExtensionRequest {
        expected_fingerprint: header.fingerprint,
        composed_fingerprint: header.fingerprint,
        inputs: BTreeMap::new(),
        close_wait: None,
    };
    let command = runtime
        .extension_command(&actor, lease.run_id(), &request, "extend")
        .unwrap();
    let mut record = scope.record;
    let original = field(&record.payload, "input_checkpoint").unwrap().clone();
    let mut cases = malformed(&original, &runtime.config.limits);
    cases.push(Value::Null);
    cases.push(original.clone());
    for (index, checkpoint) in cases.into_iter().enumerate() {
        let payload = replace(&record.payload, [("input_checkpoint", checkpoint.clone())]).unwrap();
        let write = update(&record, payload, false);
        commit(
            &runtime,
            &lease,
            format!("checkpoint:{index}"),
            vec![write],
            None,
        )
        .await
        .unwrap();
        record = runtime
            .store
            .record(lease.run_id(), &record.key)
            .await
            .unwrap();
        let header = runtime.store.run_header(lease.run_id()).await.unwrap();
        let attempt = Attempt {
            runtime: &runtime,
            lease: &lease,
            command: &command,
            request: &request,
            header: &header,
            new: &scope.executable,
            root: &scope.definition,
        };
        let result = attempt.previous(scope.executable.document()).await;
        if checkpoint == original {
            let restored = result.unwrap().original;
            let bytes = restored.encode(&runtime.config.limits).unwrap();
            assert_eq!(Value::Bytes(bytes), original);
        } else if checkpoint == Value::Null {
            assert_eq!(result.err().unwrap().code(), FailureCode::Invariant);
        } else {
            assert!(matches!(
                result,
                Err(RuntimeError::Record(RuntimeRecordError::Manifest))
            ));
        }
        assert_eq!(
            runtime.store.run_header(lease.run_id()).await.unwrap(),
            header
        );
    }
}
