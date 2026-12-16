use super::*;
use htlk::runtime::mcp::McpPolicy;
use htlk_executable::{cbor, digest::hash_bytes};

struct Approval;
impl RuntimePolicy for Approval {
    fn authorize(&self, _: &HostContext, _: Authorization<'_>) -> Result<(), RuntimeFailure> {
        Ok(())
    }
    fn input_labels(
        &self,
        _: &HostContext,
        _: Digest,
        _: &Identifier,
        _: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::default())
    }
    fn mcp_policy(&self, _: &HostContext, _: &McpBinding) -> Result<McpPolicy, RuntimeFailure> {
        Ok(McpPolicy {
            approval_authority: Some("reviewer".into()),
            policy_version: "1".into(),
            ..Default::default()
        })
    }
}

fn altered(wait: &StoredRecord, case: &str) -> RecordWrite {
    let Value::Map(fields) = &wait.payload else {
        panic!()
    };
    let request = fields.get("approval_request").unwrap();
    let other = Value::Text(Digest::from_bytes([9; 32]).to_string());
    let payload = match case {
        "generation" => change(&wait.payload, [("generation", Value::Integer(-1))]),
        "identity" => {
            let Some(Value::Integer(n)) = fields.get("generation") else {
                panic!()
            };
            change(&wait.payload, [("generation", Value::Integer(n + 1))])
        }
        "digest" => change(&wait.payload, [("request_digest", other)]),
        "input_hash" | "invocation_id" => {
            let key = if case == "input_hash" {
                "input_hash"
            } else {
                "invocation_id"
            };
            let replaced = change(request, [(key, other)]);
            let preimage = Value::Array(vec![
                Value::Text("htlk.approval_request".into()),
                Value::Text("0.1".into()),
                replaced.clone(),
            ]);
            let digest = hash_bytes(&cbor::encode(&preimage, &Limits::default()).unwrap());
            change(
                &wait.payload,
                [
                    ("approval_request", replaced),
                    ("request_digest", Value::Text(digest.to_string())),
                ],
            )
        }
        _ => panic!(),
    };
    update(wait, payload, false)
}

#[actix::test]
async fn recovery_checks_approval_identity_and_input_even_with_a_recomputed_request_digest() {
    let (compiler, registry) = support::native_compiler_with_timeouts(30000, 10000);
    let graph = compiler
        .compile_source(
            r#"ir_version="0.1"
        graph test.approval_recovery {
            inputs={} outputs={value=json}
            nodes{args=eval(json,{query="question"}) lookup=call(mcp.tool("research","lookup"))}
            edges{edge args{from=args.outputs.value to=lookup.inputs.arguments}
                  edge value{from=lookup.outputs.value to=outputs.value}}
        }"#,
            &support::catalogs(),
        )
        .unwrap();
    let registry = Arc::new(registry);
    let caller = HostContext::new("alice".into(), &Limits::default()).unwrap();
    let config = ExecutionConfig {
        lease_ms: 100,
        poll_interval: Duration::from_millis(2),
        ..Default::default()
    };
    for case in [
        "generation",
        "identity",
        "digest",
        "input_hash",
        "invocation_id",
        "valid",
    ] {
        let adapter = Arc::new(Held {
            descriptors: graph
                .canonical_document
                .fields()
                .bindings
                .values()
                .map(|b| {
                    (
                        b.descriptor(),
                        graph.canonical_document.fields().documents[&b.descriptor()].clone(),
                    )
                })
                .collect(),
            sent: AtomicUsize::new(0),
            release: AtomicBool::new(true),
        });
        let store = SqliteStore::in_memory(StoreConfig::default())
            .await
            .unwrap();
        let clock = Arc::new(Clock(AtomicI64::new(1000)));
        let runtime = || {
            Arc::new(
                Runtime::new(
                    store.clone(),
                    registry.clone(),
                    Arc::new(Approval),
                    RuntimeConfig::default(),
                )
                .unwrap()
                .with_clock(clock.clone())
                .with_mcp(adapter.clone()),
            )
        };
        let initial = runtime();
        initial
            .register_graph(&caller, &graph.executable_bytes, &[])
            .await
            .unwrap();
        let engine = ExecutionEngine::launch(initial.clone(), config.clone()).unwrap();
        let run = initial
            .start_run(
                &caller,
                graph.fingerprint,
                &BTreeMap::new(),
                "initial",
                None,
            )
            .await
            .unwrap()
            .run_id;
        let id = open_wait(&initial, &caller, &run, None).await;
        engine.shutdown().await.unwrap();
        clock.0.store(1200, Ordering::SeqCst);
        if case != "valid" {
            let lease = store
                .acquire(&run, "writer".into(), 1200, 1300)
                .await
                .unwrap();
            let wait = store
                .record(
                    &run,
                    &RecordKey {
                        family: RecordFamily::Wait,
                        id: id.to_string(),
                    },
                )
                .await
                .unwrap();
            store
                .commit(&lease, transaction(vec![altered(&wait, case)], 1200))
                .await
                .unwrap();
        }
        clock.0.store(1400, Ordering::SeqCst);
        let next = runtime();
        let engine = ExecutionEngine::launch(next.clone(), config.clone()).unwrap();
        if case == "valid" {
            tokio::time::timeout(Duration::from_secs(10), async {
                while store.run_header(&run).await.unwrap().fence < 2 {
                    actix::clock::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(open_wait(&next, &caller, &run, None).await, id);
            let digest = next.inspect_run(&caller, &run).await.unwrap().waits[0]
                .request_digest
                .unwrap();
            next.submit_approval(&caller, id, digest, true, "allow")
                .await
                .unwrap();
        }
        let view = terminal(&next, &caller, &run).await;
        assert_eq!(
            view.header.status,
            if case == "valid" {
                RunStatus::Succeeded
            } else {
                RunStatus::Failed
            },
            "{case}"
        );
        assert_eq!(
            adapter.sent.load(Ordering::SeqCst),
            usize::from(case == "valid"),
            "{case}"
        );
        engine.shutdown().await.unwrap();
        store.close().await.unwrap();
    }
}
