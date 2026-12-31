//! Exercise the workflow boundary against actual retained facts, including forged inputs.
use super::*;
use crate::failure::FailureCode;
use htlk_executable::InspectionQuery as Q;
use std::collections::BTreeMap;

struct Reader {
    service: Inspector,
    context: InspectionContext,
    policy: Arc<Policy>,
    owner: Run,
    snapshot: Value,
    artifact: Reference,
}

impl Reader {
    async fn new() -> Self {
        let store = Store::in_memory(StoreConfig::default()).await.unwrap();
        let admitted = graph(&store, "workflow.inspection").await;
        let owner = run(&store, &admitted, "source").await;
        let artifact = artifacts::publish(&store, &admitted, &owner).await;
        let policy = Policy::all();
        let service = Inspector::new(store, policy.clone());
        let context = context("self", Some(owner.id.clone()));
        let pin = service
            .open_snapshot(&context, RunSelector::Caller, None)
            .await
            .unwrap();
        let artifact = reference(
            &pin,
            RecordFamily::Artifact,
            artifact.metadata().artifact_id(),
        );
        let position = object([
            ("namespace", text(pin.position().namespace())),
            ("number", Value::Integer(pin.position().number())),
        ]);
        let snapshot = object([("run_id", text(&owner.id)), ("position", position)]);
        Self {
            service,
            context,
            policy,
            owner,
            snapshot,
            artifact,
        }
    }

    async fn query(
        &self,
        q: Q,
        args: &[(&str, Value)],
    ) -> std::result::Result<(Value, SecurityLabels), FailureCode> {
        let limits = Limits::default();
        let mut influence = SecurityLabels::new(vec!["reader".into()], &limits).unwrap();
        let inputs = args.iter().cloned().collect::<BTreeMap<_, _>>();
        self.service
            .observe(&self.context, q, inputs, &mut influence, &limits)
            .await
            .map(|v| (v, influence))
            .map_err(|e| e.code())
    }

    async fn read(&self, q: Q, args: &[(&str, Value)]) -> Value {
        self.query(q, args).await.unwrap().0
    }

    fn pin(&self) -> (&'static str, Value) {
        ("snapshot", self.snapshot.clone())
    }

    fn token(&self) -> Value {
        Value::Bytes(self.artifact.encode(&Limits::default()).unwrap())
    }
}

fn get<'a>(value: &'a Value, key: &str) -> &'a Value {
    let Value::Map(m) = value else {
        panic!()
    };
    m.get(key).unwrap()
}

fn items(page: &Value) -> &[Value] {
    let Value::Array(items) = get(page, "items") else {
        panic!()
    };
    items
}

#[actix::test]
async fn direct_inspector_grants_do_not_implicitly_authorize_workflows() {
    let r = Reader::new().await;
    assert_eq!(r.policy.workflow_labels(&r.context, Q::OpenCaller), None);
    let limits = Limits::default();
    let mut labels = SecurityLabels::new(vec!["input".into()], &limits).unwrap();
    let error = r
        .service
        .classify(&r.context, Q::OpenCaller, &mut labels, &limits)
        .unwrap_err();
    assert_eq!(error.code(), FailureCode::Policy);
    assert_eq!(labels.as_slice(), ["input"]);
}

#[actix::test]
async fn closed_store_is_an_operational_error_not_a_workflow_failure() {
    let r = Reader::new().await;
    r.service.store.clone().close().await.unwrap();
    let mut labels = SecurityLabels::default();
    let result = r
        .service
        .observe(
            &r.context,
            Q::OpenCaller,
            BTreeMap::new(),
            &mut labels,
            &Limits::default(),
        )
        .await;
    assert!(matches!(result, Err(crate::RuntimeError::Storage(_))));
}

#[actix::test]
async fn workflow_selectors_preserve_pinned_identities_and_closed_shapes() {
    let r = Reader::new().await;
    assert_eq!(r.read(Q::OpenCaller, &[]).await, r.snapshot);
    let at = get(&r.snapshot, "position").clone();
    let explicit = r
        .read(
            Q::OpenSnapshot,
            &[("run_id", text(&r.owner.id)), ("at", at)],
        )
        .await;
    assert_eq!(explicit, r.snapshot);
    assert_eq!(r.read(Q::RefreshSnapshot, &[r.pin()]).await, r.snapshot);
    for kind in [
        "graph",
        "definitions",
        "run",
        "events",
        "invocation",
        "scope",
        "artifact",
    ] {
        let page = r
            .read(
                Q::ListEntities,
                &[
                    r.pin(),
                    ("kind", text(kind)),
                    ("page_size", Value::Integer(256)),
                ],
            )
            .await;
        assert!(!items(&page).is_empty(), "{kind}");
        for item in items(&page) {
            let selector = get(item, "entity").clone();
            let selected = r.read(Q::Select, &[r.pin(), ("entity", selector)]).await;
            assert_eq!(item, &selected);
            let token = get(item, "reference").clone();
            let inspected = r
                .read(Q::InspectEntity, &[r.pin(), ("reference", token.clone())])
                .await;
            assert_eq!(item, &inspected);
            let restored = r.read(Q::ResolveReference, &[("reference", token)]).await;
            assert_eq!(get(&restored, "snapshot"), &r.snapshot);
            assert_eq!(get(&restored, "entity"), item);
        }
    }
}

#[actix::test]
async fn run_inputs_have_no_producer_and_the_root_is_an_execution_child() {
    let r = Reader::new().await;
    // This artifact is a run input, not an invocation output.
    let relations = r
        .read(
            Q::FollowRelations,
            &[
                r.pin(),
                ("reference", r.token()),
                ("relation", text("provenance")),
            ],
        )
        .await;
    assert!(items(&relations).is_empty());
    let run = r
        .read(
            Q::Select,
            &[r.pin(), ("entity", object([("kind", text("run"))]))],
        )
        .await;
    let root = get(&run, "reference").clone();
    let children = r
        .read(
            Q::FollowRelations,
            &[
                r.pin(),
                ("reference", root.clone()),
                ("relation", text("execution_child")),
            ],
        )
        .await;
    assert_eq!(get(&items(&children)[0], "source"), &root);
    assert_eq!(
        get(&items(&children)[0], "relation"),
        &text("execution_child")
    );
}

#[actix::test]
async fn workflow_artifact_content_requires_current_grant_and_accumulates_source_labels() {
    let r = Reader::new().await;
    let mut args = vec![
        r.pin(),
        ("reference", r.token()),
        ("max_bytes", Value::Integer(17)),
    ];
    r.policy.structure.store(false, Ordering::SeqCst);
    let (original, protection) = r.query(Q::ReadOriginalArtifact, &args).await.unwrap();
    assert_eq!(
        get(&original, "data"),
        &Value::Bytes(b"\x70cross-run secret".to_vec())
    );
    assert_eq!(protection.as_slice(), ["reader", "source-secret"]);
    let (decoded, labels) = r.query(Q::ReadArtifact, &args).await.unwrap();
    assert_eq!(get(&decoded, "data"), &text("cross-run secret"));
    assert_eq!(labels, protection);
    args.push(("kind", text("artifact_value")));
    assert_eq!(r.read(Q::ReadContent, &args).await, original);
    args[2].1 = Value::Integer(16);
    assert_eq!(
        r.read(Q::ReadContent, &args).await,
        object([("availability", text("too_large"))])
    );
    r.policy.content.store(false, Ordering::SeqCst);
    assert_eq!(
        r.query(Q::ReadContent, &args).await.unwrap_err(),
        FailureCode::Policy
    );
    args.pop();
    assert_eq!(
        r.query(Q::ReadOriginalArtifact, &args).await.unwrap_err(),
        FailureCode::Policy
    );
    for n in [-1, 0, 64 * 1024 * 1024 + 1] {
        args[2].1 = Value::Integer(n);
        assert_eq!(
            r.query(Q::ReadOriginalArtifact, &args).await.unwrap_err(),
            FailureCode::Input
        );
    }
}

#[actix::test]
async fn workflow_pages_keep_history_and_change_continuations_separate() {
    let r = Reader::new().await;
    let page = r.read(Q::ReadHistory, &[r.pin()]).await;
    assert_eq!(get(&items(&page)[0], "sequence"), &Value::Integer(1));
    let cursor = get(&page, "next").clone();
    let second = r
        .read(Q::ReadHistory, &[r.pin(), ("cursor", cursor.clone())])
        .await;
    assert_eq!(get(&items(&second)[0], "sequence"), &Value::Integer(2));
    let changes = r.read(Q::ReadChanges, &[]).await;
    let after = get(&changes, "next").clone();
    let resumed = r
        .read(
            Q::ReadChanges,
            &[
                ("after", after.clone()),
                ("through", get(&changes, "position").clone()),
            ],
        )
        .await;
    assert_ne!(get(&resumed, "next"), &after);
    assert_eq!(
        r.query(Q::ReadHistory, &[r.pin(), ("cursor", after)])
            .await
            .unwrap_err(),
        FailureCode::Input
    );
    assert_eq!(
        r.query(Q::ReadChanges, &[("after", cursor)])
            .await
            .unwrap_err(),
        FailureCode::Input
    );
    let filters = [
        ("status", text("running")),
        ("run_id", text(&r.owner.id)),
        ("since_ms", Value::Integer(0)),
        ("until_ms", Value::Integer(1000)),
    ];
    let runs = r.read(Q::ListRuns, &filters).await;
    assert_eq!(get(&items(&runs)[0], "run_id"), &text("source"));
    let bad = [
        ("since_ms", Value::Integer(5)),
        ("until_ms", Value::Integer(4)),
    ];
    assert_eq!(
        r.query(Q::ListRuns, &bad).await.unwrap_err(),
        FailureCode::Input
    );
}

#[actix::test]
async fn selected_payloads_remain_canonical_and_never_require_structure() {
    let r = Reader::new().await;
    let mut references = Vec::new();
    for kind in ["run", "graph", "events", "observation"] {
        let page = r
            .read(Q::ListEntities, &[r.pin(), ("kind", text(kind))])
            .await;
        references.push(get(&items(&page)[0], "reference").clone());
    }
    r.policy.structure.store(false, Ordering::SeqCst);
    let limits = Limits::default();
    for reference in references {
        let args = [
            r.pin(),
            ("reference", reference),
            ("kind", text("payload")),
            ("max_bytes", Value::Integer(1_048_576)),
        ];
        let content = r.read(Q::ReadContent, &args).await;
        let Value::Bytes(data) = get(&content, "data") else {
            panic!()
        };
        let decoded = cbor::decode(data, &limits).unwrap();
        assert_eq!(cbor::encode(&decoded, &limits).unwrap(), *data);
        assert_eq!(get(&content, "availability"), &text("available"));
    }
}

#[actix::test]
async fn malformed_structural_inputs_and_cross_domain_tokens_fail_closed() {
    let r = Reader::new().await;
    let at = object([
        ("namespace", text("foreign")),
        ("number", Value::Integer(1)),
        ("extra", Value::Bool(true)),
    ]);
    for (query, args) in [
        (Q::OpenCaller, vec![("at", at)]),
        (Q::OpenSnapshot, vec![("run_id", Value::Integer(0))]),
        (Q::RefreshSnapshot, vec![("snapshot", r.token())]),
        (Q::ReadHistory, vec![r.pin(), ("cursor", text("not bytes"))]),
        (Q::ReadChanges, vec![("after", r.token())]),
        (Q::ListRuns, vec![("status", text("unknown"))]),
        (
            Q::ReadContent,
            vec![
                r.pin(),
                ("reference", r.token()),
                ("kind", text("original")),
                ("max_bytes", Value::Integer(17)),
            ],
        ),
    ] {
        assert_eq!(
            r.query(query, &args).await.unwrap_err(),
            FailureCode::Input,
            "{query:?}"
        );
    }
}

#[actix::test]
async fn workflow_rejects_extra_authority_fields_bad_bounds_and_false_identities() {
    let r = Reader::new().await;
    for selector in [
        object([("kind", text("run")), ("principal", text("other"))]),
        object([("kind", text("record")), ("family", text("artifact"))]),
        object([("kind", text("event")), ("sequence", Value::Integer(0))]),
        object([("kind", text("graph")), ("executable", text("malformed"))]),
    ] {
        assert_eq!(
            r.query(Q::Select, &[r.pin(), ("entity", selector)])
                .await
                .unwrap_err(),
            FailureCode::Input
        );
    }
    for n in [0, 4097, i64::MAX] {
        assert_eq!(
            r.query(Q::ListRuns, &[("page_size", Value::Integer(n))])
                .await
                .unwrap_err(),
            FailureCode::Input
        );
    }
    let forged = object([
        ("run_id", text("source")),
        ("position", get(&r.snapshot, "position").clone()),
        ("tenant", text("other")),
    ]);
    assert_eq!(
        r.query(Q::RefreshSnapshot, &[("snapshot", forged)])
            .await
            .unwrap_err(),
        FailureCode::Input
    );
    r.policy.discover.store(false, Ordering::SeqCst);
    for id in ["source", "unknown"] {
        assert_eq!(
            r.query(Q::OpenSnapshot, &[("run_id", text(id))])
                .await
                .unwrap_err(),
            FailureCode::Policy
        );
    }
}
