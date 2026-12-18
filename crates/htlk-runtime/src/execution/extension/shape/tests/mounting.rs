use super::*;
use crate::execution::step::tests::{root_state, waiting_run};
use std::sync::atomic::{AtomicI64, Ordering};

struct Crossing(AtomicI64);

impl crate::clock::CoordinatorClock for Crossing {
    fn now_ms(&self) -> Result<i64, crate::failure::RuntimeFailure> {
        Ok(self.0.fetch_add(1, Ordering::SeqCst))
    }
}

fn wrapper(old: &Scope) -> Scope {
    let input = || "request".parse().unwrap();
    let preserved = node(operand_node("preserved", old));
    definition(ScopeFields {
        inputs: old.fields().inputs.clone(),
        edges: vec![Edge::new(
            input(),
            EdgeSource::Input(input()),
            EdgeDestination::Input {
                node: preserved.id().clone(),
                port: input(),
            },
        )],
        nodes: vec![preserved],
        ..Default::default()
    })
}

#[actix::test]
async fn expiry_during_preparation_and_missing_reply_identity_cannot_install_a_mount() {
    for (start, code) in [
        (2000, FailureCode::Timeout),
        (1999, FailureCode::Timeout),
        (1000, FailureCode::Input),
    ] {
        let (runtime, actor, lease, wait_id) = waiting_run().await;
        let runtime = Arc::new(
            Arc::into_inner(runtime)
                .unwrap()
                .with_clock(Arc::new(Crossing(AtomicI64::new(start)))),
        );
        let scope = root_state(&runtime, &lease).await;
        let root = wrapper(&scope.definition);
        let header = runtime.store.run_header(lease.run_id()).await.unwrap();
        let request = ExtensionRequest {
            expected_fingerprint: header.fingerprint,
            composed_fingerprint: header.fingerprint,
            inputs: BTreeMap::new(),
            close_wait: (start == 1000).then_some(CloseWait {
                wait_id,
                value: Value::Bool(true),
                idempotency_key: String::new(),
            }),
        };
        let command = runtime
            .extension_command(&actor, lease.run_id(), &request, "extend")
            .unwrap();
        let attempt = Attempt {
            runtime: &runtime,
            lease: &lease,
            command: &command,
            request: &request,
            header: &header,
            new: &scope.executable,
            root: &root,
        };
        let previous = attempt.previous(scope.executable.document()).await.unwrap();
        let mount = key(RecordFamily::Scope, previous.id);
        let result = attempt
            .prepare(previous, vec![&root.fields().nodes[0]])
            .await;
        assert_eq!(result.unwrap_err().code(), code, "start={start}");
        assert_eq!(
            runtime.store.run_header(lease.run_id()).await.unwrap(),
            header
        );
        assert_eq!(
            runtime.store.record(lease.run_id(), &mount).await,
            Err(StoreError::Missing)
        );
        assert_eq!(root_state(&runtime, &lease).await.record, scope.record);
    }
}
