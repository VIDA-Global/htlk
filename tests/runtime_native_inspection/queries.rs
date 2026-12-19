use super::*;
use htlk::runtime::inspection::{EntityId, Inspector, Reference, RunSelector};
use htlk::runtime::store::{RecordFamily, RecordKey};
use std::sync::atomic::Ordering::SeqCst;

#[path = "measure.rs"]
mod measure;

const COMPARE: &str = include_str!("../../examples/inspection/inspect_run.htlk");
const HISTORY: &str = include_str!("../../examples/inspection/inspect_history.htlk");
const ARTIFACT: &str = include_str!("../../examples/inspection/inspect_artifact.htlk");
const RELATIONS: &str = include_str!("../../examples/inspection/inspect_relationships.htlk");
const CHANGES: &str = include_str!("../../examples/inspection/inspect_changes.htlk");
const PRODUCER: &str = r#"ir_version="0.1" graph example.produce{
    inputs={} outputs={answer=integer}
    nodes{produce=eval(integer,9007199254740993)}
    edges{edge result{from=produce.outputs.value to=outputs.answer}}
}"#;

fn text(s: impl ToString) -> Value {
    Value::Text(s.to_string())
}

fn bytes(v: &Value) -> &[u8] {
    let Value::Bytes(b) = v else {
        panic!("expected native bytes")
    };
    b
}

fn items(v: &Value) -> &[Value] {
    let Value::Array(a) = field(v, "items") else {
        panic!("expected page")
    };
    a
}

impl Host {
    async fn execute(
        &self,
        src: &str,
        inputs: &[(&str, Value)],
        key: &str,
        status: RunStatus,
    ) -> RunId {
        let inputs = inputs
            .iter()
            .map(|(k, v)| (k.parse().unwrap(), InputValue::Inline(v.clone())))
            .collect();
        let run = self.start(src, inputs, key).await;
        let header = self.finish(&run).await;
        assert_eq!(header.status, status, "{key}");
        run
    }
}

#[test]
fn concurrent_targets_and_refreshed_caller_match_their_pinned_identities() {
    actix::System::new().block_on(async {
        let host = Host::new(true).await;
        let engine = host.launch();
        let completed = host
            .execute(PRODUCER, &[], "complete", RunStatus::Succeeded)
            .await;
        let active = host.start(PARK, BTreeMap::new(), "live").await;
        host.wait(&active).await;
        let inputs = [("completed", text(&completed)), ("active", text(&active))];
        let observer = host
            .execute(COMPARE, &inputs, "compare", RunStatus::Succeeded)
            .await;
        for (name, id, status) in [
            ("completed", &completed, "succeeded"),
            ("active", &active, "running"),
            ("caller", &observer, "running"),
            ("refreshed", &observer, "running"),
        ] {
            let value = host.output(&observer, name).await;
            let reference =
                Reference::decode(bytes(field(&value, "reference")), &Limits::default()).unwrap();
            assert_eq!(reference.run_id(), id);
            assert_eq!(field(&value, "run_status"), &text(status));
            let inspector = Inspector::new(host.store.clone().into(), host.policy.clone());
            let ctx = InspectionContext::new(host.context.clone(), None);
            let (_, entity) = inspector.resolve_reference(&ctx, &reference).await.unwrap();
            assert_eq!(
                field(&value, "sequence"),
                &Value::Integer(entity.sequence.unwrap())
            );
        }
        let runs = host.output(&observer, "runs").await;
        assert_eq!(field(&items(&runs)[0], "run_id"), &text(&completed));
        *host.policy.hidden.lock().unwrap() = Some(active);
        host.execute(COMPARE, &inputs, "hidden", RunStatus::Failed)
            .await;
        engine.shutdown_and_confirm().await;
    });
}

async fn artifact(host: &Host, run: &RunId) -> (Value, Value) {
    let inspector = Inspector::new(host.store.clone().into(), host.policy.clone());
    let ctx = InspectionContext::new(host.context.clone(), None);
    let snapshot = inspector
        .open_snapshot(&ctx, RunSelector::Id(run.clone()), None)
        .await
        .unwrap();
    let view = host.runtime.inspect_run(&host.context, run).await.unwrap();
    let Value::Text(id) = field(field(&view.outputs.unwrap(), "answer"), "artifact_id").clone()
    else {
        panic!()
    };
    let key = RecordKey {
        family: RecordFamily::Artifact,
        id,
    };
    let selected = inspector
        .select(&ctx, &snapshot, EntityId::Record(key))
        .await
        .unwrap();
    let reference = Value::Bytes(selected.reference.encode(&Limits::default()).unwrap());
    let map = |fields: [(&str, Value); 2]| {
        Value::Map(
            htlk_executable::cbor::Map::try_from_entries(fields.map(|(k, v)| (k.to_owned(), v)))
                .unwrap(),
        )
    };
    let position = map([
        ("number", Value::Integer(snapshot.position().number())),
        ("namespace", text(snapshot.position().namespace())),
    ]);
    (
        map([("run_id", text(run)), ("position", position)]),
        reference,
    )
}

#[test]
fn typed_read_checks_artifact_without_json_round_trip_or_coercion() {
    let source = r#"ir_version="0.1"
        graph inspection.typed {
            inputs={pin=record {run_id=string,position=record {namespace=string,number=integer}},reference=bytes}
            outputs={result=record {availability=string,data=optional(integer)}}
            nodes{read=inspect.read_content(integer) size=eval(integer,9)}
            edges{
                edge pin{from=inputs.pin to=read.inputs.snapshot}
                edge reference{from=inputs.reference to=read.inputs.reference}
                edge bound{from=size.outputs.value to=read.inputs.max_bytes}
                edge result{from=read.outputs.value to=outputs.result}
            }
        }"#;
    actix::System::new().block_on(async {
        let host = Host::new(true).await;
        let engine = host.launch();
        let run = host
            .execute(PRODUCER, &[], "producer", RunStatus::Succeeded)
            .await;
        let (pin, reference) = artifact(&host, &run).await;
        let args = [("pin", pin), ("reference", reference)];
        let read = host
            .execute(source, &args, "typed", RunStatus::Succeeded)
            .await;
        assert_eq!(
            field(&host.output(&read, "result").await, "data"),
            &Value::Integer(9_007_199_254_740_993)
        );
        let wrong = source
            .replace("optional(integer)", "optional(float)")
            .replace("read_content(integer)", "read_content(float)");
        host.execute(&wrong, &args, "mismatch", RunStatus::Failed)
            .await;
        engine.shutdown_and_confirm().await;
    });
}

#[test]
fn original_bytes_and_provenance_obey_separate_current_grants() {
    actix::System::new().block_on(async {
        let host = Host::new(true).await;
        let engine = host.launch();
        let run = host
            .execute(PRODUCER, &[], "produce", RunStatus::Succeeded)
            .await;
        let (pin, reference) = artifact(&host, &run).await;
        let trace = host
            .execute(
                RELATIONS,
                &[("reference", reference.clone())],
                "trace",
                RunStatus::Succeeded,
            )
            .await;
        let parents = host.output(&trace, "parents").await;
        assert_eq!(items(&parents).len(), 1);
        assert_eq!(field(&items(&parents)[0], "source"), &reference);
        let target = Reference::decode(
            bytes(field(&items(&parents)[0], "target")),
            &Limits::default(),
        )
        .unwrap();
        assert!(
            matches!(target.entity(),EntityId::Record(k) if k.family==RecordFamily::Invocation)
        );
        host.policy.no_structure.store(true, SeqCst);
        let inputs = |bound| {
            [
                ("pin", pin.clone()),
                ("reference", reference.clone()),
                ("max_bytes", Value::Integer(bound)),
            ]
        };
        let read = host
            .execute(ARTIFACT, &inputs(9), "read", RunStatus::Succeeded)
            .await;
        for port in ["original", "selected"] {
            let output = host.output(&read, port).await;
            assert_eq!(field(&output, "availability"), &text("available"));
            assert_eq!(
                bytes(field(&output, "data")),
                &[0x1b, 0, 0x20, 0, 0, 0, 0, 0, 1]
            );
            assert!(!bytes(field(&output, "protection")).is_empty());
        }
        let small = host
            .execute(ARTIFACT, &inputs(8), "small", RunStatus::Succeeded)
            .await;
        assert_eq!(
            field(&host.output(&small, "original").await, "availability"),
            &text("too_large")
        );
        host.policy.no_artifacts.store(true, SeqCst);
        host.execute(ARTIFACT, &inputs(9), "revoked", RunStatus::Failed)
            .await;
        engine.shutdown_and_confirm().await;
    });
}

#[test]
fn history_continuation_keeps_the_original_pin_and_reauthorizes() {
    actix::System::new().block_on(async {
        let host = Host::new(true).await;
        let engine = host.launch();
        let failed = host
            .execute(
                &PRODUCER.replace(
                    "eval(integer,9007199254740993)",
                    "eval(integer,1){preconditions=false}",
                ),
                &[],
                "failure",
                RunStatus::Failed,
            )
            .await;
        let mut inputs = vec![("run_id", text(&failed)), ("page_size", Value::Integer(1))];
        let first = host
            .execute(HISTORY, &inputs, "first", RunStatus::Succeeded)
            .await;
        let page = host.output(&first, "events").await;
        assert_eq!(field(&items(&page)[0], "sequence"), &Value::Integer(1));
        inputs.push(("cursor", field(&page, "next").clone()));
        host.execute(HISTORY, &inputs, "wrong_pin", RunStatus::Failed)
            .await;
        inputs.push(("at", field(&page, "position").clone()));
        let second = host
            .execute(HISTORY, &inputs, "second", RunStatus::Succeeded)
            .await;
        let next = host.output(&second, "events").await;
        assert_eq!(field(&items(&next)[0], "sequence"), &Value::Integer(2));
        host.policy.no_structure.store(true, SeqCst);
        let filtered = host
            .execute(HISTORY, &inputs, "filtered", RunStatus::Succeeded)
            .await;
        let empty = host.output(&filtered, "events").await;
        assert!(items(&empty).is_empty());
        assert_eq!(field(&empty, "next"), field(&next, "next"));
        *host.policy.hidden.lock().unwrap() = Some(failed);
        host.execute(HISTORY, &inputs, "revoked", RunStatus::Failed)
            .await;
        engine.shutdown_and_confirm().await;
    });
}

#[test]
fn absent_authority_and_revoked_operation_never_accept_results() {
    actix::System::new().block_on(async {
        for enabled in [false, true] {
            let host = Host::new(enabled).await;
            *host.policy.denied.lock().unwrap() = Some(InspectionQuery::OpenCaller);
            let engine = host.launch();
            let run = host.execute(SELF, &[], "disabled", RunStatus::Failed).await;
            engine.shutdown_and_confirm().await;
            let view = host.runtime.inspect_run(&host.context, &run).await.unwrap();
            assert!(view.outputs.is_none());
            assert_eq!(
                host.policy.calls.lock().unwrap().len(),
                usize::from(enabled)
            );
        }
    });
}

#[test]
fn nested_loop_keeps_caller_and_performs_distinct_bounded_reads() {
    let source = r#"ir_version="0.1"
    type Pin=record {run_id=string,position=record {namespace=string,number=integer}}
    task observe {
        inputs={} outputs={pin=Pin}
        nodes{read=inspect.open_snapshot(caller)}
        edges{edge result{from=read.outputs.value to=outputs.pin}}
    }
    graph example.repeat {
        inputs={seed=boolean} outputs={pin=Pin}
        nodes {
            cycle=loop{
                inputs={seed=boolean} outputs={pin=Pin} carried={done=inputs.seed}
                body{
                    nodes{
                        current=use(observe)
                        advance=eval(boolean,true)
                    }
                    edges{
                        edge carry{from=advance.outputs.value to=next.done}
                        edge result{from=current.outputs.pin to=outputs.pin}
                    }
                }
                until=carried.done max_iterations=2
            }
        }
        edges{
            edge seed{from=inputs.seed to=cycle.inputs.seed}
            edge result{from=cycle.outputs.pin to=outputs.pin}
        }
    }"#;
    actix::System::new().block_on(async {
        let host = Host::new(true).await;
        let engine = host.launch();
        let run = host
            .execute(
                source,
                &[("seed", Value::Bool(false))],
                "loop",
                RunStatus::Succeeded,
            )
            .await;
        engine.shutdown_and_confirm().await;
        let pin = host.output(&run, "pin").await;
        assert_eq!(field(&pin, "run_id"), &text(&run));
        let calls = host.policy.calls.lock().unwrap();
        assert_eq!(*calls, vec![(run, InspectionQuery::OpenCaller); 2]);
    });
}

#[test]
fn change_offsets_are_independent_bounded_and_never_subscribe() {
    actix::System::new().block_on(async {
        let host = Host::new(true).await;
        let engine = host.launch();
        let mut inputs = vec![("page_size", Value::Integer(1))];
        let first = host
            .execute(CHANGES, &inputs, "first", RunStatus::Succeeded)
            .await;
        let page = host.output(&first, "page").await;
        assert_eq!(items(&page).len(), 1);
        inputs.push(("through", field(&page, "position").clone()));
        inputs.push(("after", field(&page, "next").clone()));
        let a = host
            .execute(CHANGES, &inputs, "consumer_a", RunStatus::Succeeded)
            .await;
        let b = host
            .execute(CHANGES, &inputs, "consumer_b", RunStatus::Succeeded)
            .await;
        let next = host.output(&a, "page").await;
        assert_eq!(next, host.output(&b, "page").await);
        assert_ne!(field(&page, "next"), field(&next, "next"));
        for bound in [0, -1, 257] {
            host.execute(
                CHANGES,
                &[("page_size", Value::Integer(bound))],
                &format!("invalid{bound}"),
                RunStatus::Failed,
            )
            .await;
        }
        engine.shutdown_and_confirm().await;
    });
}
