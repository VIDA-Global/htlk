use super::super::schedule::Tick;
use super::*;
use crate::execution::processing::{ProcessingBudget, ProcessingGrant};
use crate::mcp::{McpCancellation, McpFuture};
use std::sync::atomic::{AtomicUsize, Ordering};

struct UncertainSettlement(AtomicUsize);

impl ProcessingBudget for UncertainSettlement {
    fn reserve<'a>(&'a self, _: &'a RunLease) -> McpFuture<'a, Option<ProcessingGrant>> {
        assert_eq!(self.0.fetch_add(1, Ordering::SeqCst), 0);
        Box::pin(async {
            Ok(Some(ProcessingGrant {
                id: 1,
                allowance: Duration::from_secs(10),
            }))
        })
    }

    fn settle<'a>(
        &'a self,
        _: &'a RunLease,
        grant: ProcessingGrant,
        _: Duration,
    ) -> McpFuture<'a, ()> {
        assert_eq!(grant.id, 1);
        assert_eq!(self.0.fetch_add(1, Ordering::SeqCst), 1);
        Box::pin(async { Err(RuntimeFailure::new(FailureCode::Policy)) })
    }
}

#[test]
fn draft_checks_preserve_usage_and_reject_mismatches() {
    use crate::{
        BuiltinType, EvaluationMeter, EvaluatorLimits, ValueType,
        evaluate::compile_regex_for_match, validate_typed_value,
    };
    let policy = EvaluatorLimits {
        max_expression_depth: 64,
        max_value_bytes: 65536,
        max_collection_visits: 10000,
        max_regex_bytes: 256,
        max_regex_compiled_bytes: 65536,
        max_output_bytes: 65536,
        max_steps: 1000000,
    };
    let limits = Limits::default();
    let ty = ValueType::builtin(BuiltinType::Json);
    let value = Value::Array(vec![Value::Text("example".into())]);
    let check = || {
        let json = validate_typed_value(&value, &ty, None, &limits, &policy).unwrap();
        let mut meter = EvaluationMeter::new(&policy, &limits).unwrap();
        assert!(
            compile_regex_for_match("abc", "i", &mut meter)
                .unwrap()
                .is_match("ABC")
        );
        (json, meter.usage())
    };
    let cold = check();
    assert!(!drafting());
    PURE_DRAFT.sync_scope(Default::default(), || {
        assert!(drafting());
        assert_eq!(check(), cold);
        assert_eq!(
            with_checks(|c| !c.json.is_empty() && !c.regex.is_empty()),
            Some(true)
        );
        assert_eq!(check(), cold);
        assert_eq!(with_checks(|c| c.json.len()), Some(1));
        assert!(validate_typed_value(&Value::Bytes(vec![1]), &ty, None, &limits, &policy).is_err());
        let mut meter = EvaluationMeter::new(&policy, &limits).unwrap();
        assert!(
            !compile_regex_for_match("abc", "", &mut meter)
                .unwrap()
                .is_match("ABC")
        );
        assert_eq!(check(), cold);
        assert_eq!(with_checks(|c| c.regex.len()), Some(2));
        let strict = EvaluatorLimits {
            max_regex_bytes: 2,
            ..policy
        };
        let mut short = EvaluationMeter::new(&strict, &limits).unwrap();
        assert!(compile_regex_for_match("abc", "i", &mut short).is_err());
        let cheap = EvaluatorLimits { max_steps: 64, ..policy };
        let mut low = EvaluationMeter::new(&cheap, &limits).unwrap();
        assert!(compile_regex_for_match("abc", "", &mut low).is_err());
        // The raw string fits the tighter codec, but its JSON escapes do not.
        // A successful earlier check must not authorize that representation.
        let escaped = Value::Text("\n".repeat(600));
        validate_typed_value(&escaped, &ty, None, &limits, &policy).unwrap();
        let tight = Limits {
            max_document_bytes: 1024,
            ..limits.clone()
        };
        assert!(cbor::encode(&escaped, &tight).is_ok());
        assert!(validate_typed_value(&escaped, &ty, None, &tight, &policy).is_err());
    });
    assert!(with_checks(|_| ()).is_none());
}

#[test]
fn draft_cache_eviction_preserves_metering_and_stricter_codec_checks() {
    use crate::{
        EvaluationMeter, EvaluatorLimits, ValueType, evaluate::compile_regex_for_match,
        validate_typed_value,
    };
    let limits = Limits::default();
    let policy = EvaluatorLimits {
        max_expression_depth: 64,
        max_value_bytes: 256 * 1024,
        max_collection_visits: 10000,
        max_regex_bytes: 128 * 1024,
        max_regex_compiled_bytes: 65536,
        max_output_bytes: 256 * 1024,
        max_steps: 100_000_000,
    };
    let ty = ValueType::builtin(BuiltinType::Json);
    let check = |v: &Value, bounds: &Limits| validate_typed_value(v, &ty, None, bounds, &policy);
    let large = Value::Text("x".repeat(40000));
    let cold = check(&large, &limits).unwrap();
    PURE_DRAFT.sync_scope(Default::default(), || {
        for i in 0..17 {
            check(&Value::Integer(i), &limits).unwrap();
            let mut meter = EvaluationMeter::new(&policy, &limits).unwrap();
            let pattern = format!("^{i}$");
            assert!(
                compile_regex_for_match(&pattern, "", &mut meter)
                    .unwrap()
                    .is_match(&i.to_string())
            );
        }
        with_checks(|cache| {
            assert_eq!(cache.json.len(), 8);
            assert_eq!(cache.regex.len(), 16);
        })
        .unwrap();
        for value in [&large, &Value::Text("y".repeat(40000)), &large] {
            assert_eq!(check(value, &limits).unwrap(), cold);
        }
        let mut strict = limits.clone();
        strict.max_depth -= 1;
        assert_eq!(check(&large, &strict).unwrap(), cold);
        strict.max_document_bytes = 1024;
        assert!(check(&large, &strict).is_err());
        check(&Value::Text("z".repeat(65536)), &limits).unwrap();
        assert_eq!(with_checks(|c| c.json.len()), Some(1));
        // Two operands at exactly the combined byte limit fit. A third
        // replaces the oldest, not the entire set.
        for ch in ["a", "b", "c"] {
            check(&Value::Text(ch.repeat(32766)), &limits).unwrap();
        }
        assert_eq!(with_checks(|c| c.json.len()), Some(2));
        let pattern = format!("(?x)^1$#{}", "x".repeat(1024));
        for bound in [16, 11, 17] {
            let high = EvaluatorLimits {
                max_regex_compiled_bytes: bound * 1024 * 1024,
                ..policy
            };
            let mut meter = EvaluationMeter::new(&high, &limits).unwrap();
            assert!(
                compile_regex_for_match(&pattern, "", &mut meter)
                    .unwrap()
                    .is_match("1")
            );
            assert_eq!(with_checks(|c| c.regex.len()), Some(1));
        }
    });
}

#[test]
fn matcher_eviction_accounts_for_pattern_bytes_independently_of_compiled_size() {
    let policy = EvaluatorLimits {
        max_expression_depth: 64,
        max_value_bytes: 256 * 1024,
        max_collection_visits: 10000,
        max_regex_bytes: 128 * 1024,
        max_regex_compiled_bytes: 1024 * 1024,
        max_output_bytes: 256 * 1024,
        max_steps: 100_000_000,
    };
    let limits = Limits::default();
    PURE_DRAFT.sync_scope(Default::default(), || {
        // Verbose-mode comments occupy source bytes without increasing
        // the matching program. Reuse must preserve the literal match.
        for (ch, len, retained) in [
            ('a', 32768, 1),
            ('b', 32768, 2),
            ('c', 32768, 2),
            ('d', 65537, 2),
            ('e', 40000, 1),
        ] {
            let pattern = format!("(?x){ch}#{}", "x".repeat(len - 6));
            let mut meter = crate::EvaluationMeter::new(&policy, &limits).unwrap();
            let matcher =
                crate::evaluate::compile_regex_for_match(&pattern, "", &mut meter).unwrap();
            assert!(matcher.is_match(&ch.to_string()));
            assert_eq!(with_checks(|c| c.regex.len()), Some(retained));
        }
    });
}

#[test]
fn a_small_matcher_fits_beside_a_fifteen_megabyte_reservation() {
    let limits = Limits::default();
    let policy = EvaluatorLimits {
        max_expression_depth: 64,
        max_value_bytes: 65536,
        max_collection_visits: 10000,
        max_regex_bytes: 2048,
        max_regex_compiled_bytes: 15 << 20,
        max_output_bytes: 65536,
        max_steps: 128 << 20,
    };
    PURE_DRAFT.sync_scope(Default::default(), || {
        // The long pattern reserves the full policy; a 1024-byte pattern
        // fits the smaller engine exactly alongside it. A third evicts one.
        for (ch, len, count) in [('a', 1025, 1), ('b', 1024, 2), ('c', 1024, 2)] {
            let pattern = format!("(?x){ch}#{}", "x".repeat(len - 6));
            let mut meter = crate::EvaluationMeter::new(&policy, &limits).unwrap();
            let matcher =
                crate::evaluate::compile_regex_for_match(&pattern, "", &mut meter).unwrap();
            assert!(matcher.is_match(&ch.to_string()));
            assert_eq!(with_checks(|c| c.regex.len()), Some(count));
        }
    });
}

#[test]
fn short_matchers_share_the_draft_budget_without_weakening_policy() {
    use crate::{EvaluationMeter, EvaluatorLimits, evaluate::compile_regex_for_match};
    let limits = Limits::default();
    let policy = EvaluatorLimits {
        max_expression_depth: 64,
        max_value_bytes: 65536,
        max_collection_visits: 10000,
        max_regex_bytes: 256,
        max_regex_compiled_bytes: 16 << 20,
        max_output_bytes: 65536,
        max_steps: 128 << 20,
    };
    let exercise = || {
        let mut meter = EvaluationMeter::new(&policy, &limits).unwrap();
        for word in ["abc", "def", "abc"] {
            let re = compile_regex_for_match(word, "i", &mut meter).unwrap();
            assert_eq!(re.is_match("ABC"), word == "abc");
        }
        meter.usage()
    };
    let cold = exercise();
    PURE_DRAFT.sync_scope(Default::default(), || {
        assert_eq!(exercise(), cold);
        assert_eq!(with_checks(|c| c.regex.len()), Some(2));
        let pattern = r"\w{100}";
        let strict = EvaluatorLimits {
            max_regex_compiled_bytes: 1 << 20,
            ..policy
        };
        let mut meter = EvaluationMeter::new(&policy, &limits).unwrap();
        let large = compile_regex_for_match(pattern, "", &mut meter).unwrap();
        assert!(large.is_match(&"a".repeat(100)));
        assert_eq!(with_checks(|c| c.regex.len()), Some(1));
        let mut meter = EvaluationMeter::new(&strict, &limits).unwrap();
        assert!(compile_regex_for_match(pattern, "", &mut meter).is_err());
    });
}

#[test]
fn repeated_guard_probes_charge_both_budgets_at_the_boundary() {
    for (bytes, guards) in [(200, 300), (300, 200)] {
        let mut draft = PureDraft {
            max_bytes: bytes,
            ..Default::default()
        };
        draft.charge_guard("same", guards).unwrap();
        draft.charge_guard("same", guards).unwrap();
        assert!(!draft.oversize);
        assert!(draft.charge_guard("same", guards).is_err());
        assert!(draft.oversize);
    }
}

#[test]
fn cumulative_draft_budget_accepts_the_last_byte_then_selects_fallback() {
    let mut draft = PureDraft {
        max_bytes: 10,
        ..Default::default()
    };
    draft.charge(8).unwrap();
    draft.charge(2).unwrap();
    assert!(!draft.oversize);
    assert!(draft.charge(1).is_err());
    assert!(draft.oversize);
}

#[test]
fn wake_hint_uses_only_live_run_scope_and_invocation_deadlines() {
    use crate::execution::control::earliest;
    use RecordFamily::{Invocation, Observation, Scope, Usage};
    let deadline = |family, at, closed| {
        let payload = object([("deadline_ms", Value::Integer(at))]).unwrap();
        insert(family, format!("item-{at}"), payload, closed)
    };
    let mut writes = vec![
        deadline(Observation, 1, false),
        deadline(Invocation, 2, true),
        deadline(Scope, 3, true),
        deadline(Usage, 4, true),
    ];
    assert_eq!(earliest(&writes), None);
    for (family, at) in [(Usage, 90), (Invocation, 70), (Scope, 50)] {
        writes.push(deadline(family, at, false));
        assert_eq!(earliest(&writes), Some(at));
    }
    writes.reverse();
    assert_eq!(earliest(&writes), Some(50));
}

fn index(scope: &ScopeState, name: &str) -> usize {
    scope
        .definition
        .fields()
        .nodes
        .iter()
        .position(|node| node.id().as_str() == name)
        .unwrap()
}

#[actix::test]
async fn blocked_consumers_and_due_waits_never_publish_speculative_progress() {
    let (runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let header = || runtime.store.run_header(lease.run_id());
    let before = header().await.unwrap();
    let mut reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: 1000,
        sequence: before.sequence,
        pure_batch_steps: 8,
        started: std::time::Instant::now(),
    };
    for name in ["consume", "review"] {
        assert_eq!(
            reducer
                .batch_local(&scope, index(&scope, name))
                .await
                .unwrap(),
            Some(false)
        );
    }
    reducer.now = 1500;
    assert_eq!(
        reducer
            .batch_local(&scope, index(&scope, "review"))
            .await
            .unwrap(),
        Some(false)
    );
    assert_eq!(header().await.unwrap(), before);
    assert_eq!(root_state(&runtime, &lease).await.nodes, scope.nodes);
}

fn large_output() -> Scope {
    let limits = &Limits::default();
    let mut fields = ScopeFields {
        inputs: ports("request", BuiltinType::Json),
        ..Default::default()
    };
    let mut node = NodeFields::new(
        "review".parse().unwrap(),
        Operation::Eval(Expression::literal(ScalarLiteral::String(
            "x".repeat(1024 * 1024),
        ))),
    );
    node.outputs = ports("value", BuiltinType::String);
    fields.nodes = vec![Node::new(node, limits).unwrap()];
    fields.outputs = ports("result", BuiltinType::String);
    fields.edges = vec![Edge::new(
        "result".parse().unwrap(),
        EdgeSource::Output {
            node: "review".parse().unwrap(),
            port: "value".parse().unwrap(),
        },
        EdgeDestination::Output("result".parse().unwrap()),
    )];
    Scope::new(fields, limits).unwrap()
}

#[actix::test]
async fn oversized_output_falls_back_to_one_decision_without_publishing_the_draft() {
    let (mut runtime, _, lease) = start_scope(large_output(), 8 * 1024 * 1024).await;
    Arc::get_mut(&mut runtime).unwrap().options.max_draft_bytes = 1024 * 1024;
    assert!(matches!(
        tick(runtime.clone(), lease.clone(), 1).await.unwrap(),
        Progress::Changed
    ));
    let header = || runtime.store.run_header(lease.run_id());
    let before = header().await.unwrap();
    let scope = root_state(&runtime, &lease).await;
    let reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: 1000,
        sequence: before.sequence,
        pure_batch_steps: 8,
        started: std::time::Instant::now(),
    };
    assert_eq!(
        reducer
            .batch_local(&scope, index(&scope, "review"))
            .await
            .unwrap(),
        None
    );
    assert_eq!(header().await.unwrap(), before);
    assert_eq!(root_state(&runtime, &lease).await.nodes, scope.nodes);
    assert!(matches!(
        tick(runtime.clone(), lease.clone(), 8).await.unwrap(),
        Progress::Changed
    ));
    assert_eq!(header().await.unwrap().sequence, before.sequence + 1);
    for _ in 0..10 {
        if matches!(
            tick(runtime.clone(), lease.clone(), 8).await.unwrap(),
            Progress::Terminal
        ) {
            break;
        }
    }
    assert_eq!(header().await.unwrap().status, RunStatus::Succeeded);
    assert_replay(&runtime, &lease).await;
}

fn dependent_chain() -> Scope {
    let limits = &Limits::default();
    let mut fields = ScopeFields {
        inputs: ports("request", BuiltinType::Json),
        outputs: ports("result", BuiltinType::Boolean),
        ..ScopeFields::default()
    };
    let mut source = None;
    for n in 0..7 {
        let id: Identifier = format!("step{n}").parse().unwrap();
        let mut node = if let Some(output) = source {
            fields.edges.push(Edge::new(
                format!("input{n}").parse().unwrap(),
                output,
                EdgeDestination::Input {
                    node: id.clone(),
                    port: "answer".parse().unwrap(),
                },
            ));
            let (_, mut node) = review_nodes(limits);
            node.id = id.clone();
            node
        } else {
            NodeFields::new(
                id.clone(),
                Operation::Eval(Expression::literal(ScalarLiteral::Boolean(true))),
            )
        };
        node.outputs = ports("value", BuiltinType::Boolean);
        fields.nodes.push(Node::new(node, limits).unwrap());
        source = Some(EdgeSource::Output {
            node: id,
            port: "value".parse().unwrap(),
        });
    }
    fields.edges.push(Edge::new(
        "result".parse().unwrap(),
        source.unwrap(),
        EdgeDestination::Output("result".parse().unwrap()),
    ));
    Scope::new(fields, limits).unwrap()
}

#[actix::test]
async fn zero_time_or_guard_budget_yields_after_one_decision_and_preserves_replay() {
    for guard_limited in [false, true] {
        let (mut runtime, _, lease) = start_scope(dependent_chain(), 65536).await;
        let tuning = &mut Arc::get_mut(&mut runtime).unwrap().tuning;
        if guard_limited {
            tuning.max_guard_index_bytes = 0;
        } else {
            tuning.batch_slice = Duration::ZERO;
        }
        let before = runtime.store.run_header(lease.run_id()).await.unwrap();
        tick(runtime.clone(), lease.clone(), 64).await.unwrap();
        let after = runtime.store.run_header(lease.run_id()).await.unwrap();
        assert_eq!(after.sequence, before.sequence + 1);
        assert_replay(&runtime, &lease).await;
    }
}

#[actix::test]
async fn dependent_draft_publishes_one_snapshot_with_independent_notices_and_replay() {
    let (runtime, context, lease) = start_scope(dependent_chain(), 65536).await;
    let store = &runtime.store;
    let run = lease.run_id();
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    let before = store.run_header(run).await.unwrap().sequence;
    tick(runtime.clone(), lease.clone(), 64).await.unwrap();
    let last = store.run_header(run).await.unwrap().sequence;
    assert!(last > before + 8 && last <= before + 64);
    let scope = root_state(&runtime, &lease).await;
    let mut previous = None;
    for n in 0..7 {
        let id: Identifier = format!("step{n}").parse().unwrap();
        let output = &scope.nodes[&id].payload;
        assert_eq!(string(output, "status").unwrap(), "succeeded");
        let artifact = entry(field(field(output, "outputs").unwrap(), "value").unwrap())
            .unwrap()
            .unwrap();
        let value = runtime.read_artifact(&context, artifact).await.unwrap();
        assert_eq!(value.value, Value::Bool(true));
        assert_eq!(value.metadata.input_artifact_ids(), previous.as_slice());
        previous = Some(artifact);
    }
    // Restart at the batch boundary. Each logical notice remains independently
    // acknowledgeable even when the physical transaction exceeds eight rows.
    recovery::validate(&runtime, &lease).await.unwrap();
    for seq in 1..=last {
        let notices = store.pending_outbox(1).await.unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].sequence, seq);
        store.acknowledge(&notices[0]).await.unwrap();
        store.acknowledge(&notices[0]).await.unwrap();
    }
    assert!(store.pending_outbox(1).await.unwrap().is_empty());
    assert_replay(&runtime, &lease).await;
}

#[derive(Default)]
struct NoRead(std::sync::atomic::AtomicBool);

impl RuntimePolicy for NoRead {
    fn authorize(&self, _: &HostContext, action: Authorization<'_>) -> Result<(), RuntimeFailure> {
        if matches!(action, Authorization::ReadArtifact { .. }) {
            self.0.store(true, Ordering::Relaxed);
            return Err(RuntimeFailure::new(FailureCode::Policy));
        }
        Ok(())
    }

    fn input_labels(
        &self,
        _: &HostContext,
        _: htlk_executable::digest::Digest,
        _: &Identifier,
        _: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::default())
    }
}

fn draft_input(
    scope: &ScopeState,
    lease: &RunLease,
    value: &Value,
    limits: &Limits,
) -> PreparedArtifact {
    PreparedArtifact::new(
        &scope.executable,
        ArtifactInput {
            producer: ArtifactProducer::RunInput {
                run_id: lease.run_id().clone(),
                extension_number: 0,
                port: "request".parse().unwrap(),
            },
            value_type: &ValueType::builtin(BuiltinType::Json),
            value,
            input_artifact_ids: vec![],
            security_labels: SecurityLabels::default(),
            accepted_at: 1000,
        },
        limits,
    )
    .unwrap()
}

#[actix::test]
async fn draft_artifact_checks_evict_only_as_needed_for_entry_and_byte_limits() {
    let (runtime, context, lease) = start_scope(review_scope(&Limits::default()), 512 * 1024).await;
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    let scope = root_state(&runtime, &lease).await;
    let limits = &runtime.config.limits;
    let reader = runtime.artifact_reader();
    let read = |text: &str, length| {
        let value = Value::Text(text.repeat(length));
        let artifact = draft_input(&scope, &lease, &value, limits);
        assert_eq!(reader.proposed(&context, &artifact).unwrap().value, value);
        artifact
    };
    let assert_cached = |expected: &[&PreparedArtifact]| {
        with_checks(|checks| {
            assert_eq!(checks.content.len(), expected.len());
            for (check, artifact) in checks.content.iter().zip(expected) {
                assert!(check.matches(artifact.metadata(), artifact.bytes(), limits));
            }
        })
        .unwrap();
    };
    PURE_DRAFT.sync_scope(Default::default(), || {
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|text| read(text, 1024));
        assert_cached(&[&a, &b, &c, &d]);
        let e = read("e", 1024);
        assert_cached(&[&b, &c, &d, &e]);
    });
    PURE_DRAFT.sync_scope(Default::default(), || {
        // Include the CBOR text headers to fill exactly 256 KiB in three entries.
        let a = read("a", 64 * 1024 - 3);
        let b = read("b", 64 * 1024 - 3);
        let c = read("c", 128 * 1024 - 5);
        assert_eq!(
            a.bytes().len() + b.bytes().len() + c.bytes().len(),
            256 * 1024
        );
        assert_cached(&[&a, &b, &c]);
        // One eviction would leave the cache over budget; two are sufficient.
        let d = read("d", 96 * 1024);
        assert_cached(&[&c, &d]);
    });
}

#[actix::test]
async fn proposed_values_fit_the_draft_budget_and_recheck_access_on_reuse() {
    let (runtime, context, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let limits = &runtime.config.limits;
    let value = Value::Text("private draft value".repeat(128));
    let prepare = || draft_input(&scope, &lease, &value, limits);
    let size = cbor::encode(&value, limits).unwrap().len();
    let mut small = PureDraft {
        max_bytes: size - 1,
        ..Default::default()
    };
    assert!(small.stage(prepare()).is_err());
    assert!(small.oversize && small.blobs.is_empty());
    let mut exact = PureDraft {
        max_bytes: size,
        ..Default::default()
    };
    exact.stage(prepare()).unwrap();
    assert_eq!(exact.bytes, size);
    let id = exact.blobs[0].metadata().artifact_id();
    let denied = crate::artifact::access::ArtifactReader::new(
        runtime.store.clone(),
        Arc::new(NoRead::default()),
        limits.clone(),
    );
    PURE_DRAFT.sync_scope(exact.into(), || {
        let read = proposed(&runtime.artifact_reader(), &context, id)
            .unwrap()
            .unwrap();
        assert_eq!(read.value, value);
        assert!(read.metadata.verify_value(&[], limits).is_err());
        let repeat = proposed(&runtime.artifact_reader(), &context, id)
            .unwrap()
            .unwrap();
        assert_eq!(repeat, read);
        let bytes = cbor::encode(&value, limits).unwrap();
        check_comparison(&read.metadata, bytes, limits);
        assert_eq!(
            proposed(&denied, &context, id).unwrap().unwrap_err().code(),
            FailureCode::Policy
        );
    });
    assert!(proposed(&runtime.artifact_reader(), &context, id).is_none());
    PURE_DRAFT.sync_scope(Default::default(), || {
        assert_eq!(with_checks(|c| c.content.len()), Some(0));
    });
}

fn check_comparison(
    metadata: &crate::artifact::ArtifactMetadata,
    mut bytes: Vec<u8>,
    limits: &Limits,
) {
    with_checks(|c| {
        assert_eq!(c.content.len(), 1);
        let check = &c.content[0];
        assert!(check.matches(metadata, &bytes, limits));
        let mut smaller = limits.clone();
        smaller.max_document_bytes = bytes.len();
        assert!(!check.matches(metadata, &bytes, &smaller));
        smaller = limits.clone();
        smaller.max_depth -= 1;
        assert!(!check.matches(metadata, &bytes, &smaller));
        *bytes.last_mut().unwrap() ^= 1;
        assert!(!check.matches(metadata, &bytes, limits));
    })
    .unwrap();
}

#[actix::test]
async fn dependent_read_requires_the_same_permission_in_a_draft() {
    for limit in [1, 64] {
        let (mut runtime, _, lease) = start_scope(dependent_chain(), 65536).await;
        tick(runtime.clone(), lease.clone(), 1).await.unwrap();
        let policy = Arc::new(NoRead::default());
        Arc::get_mut(&mut runtime).unwrap().policy = policy.clone();
        for _ in 0..32 {
            match tick(runtime.clone(), lease.clone(), limit).await {
                Err(error) => {
                    assert_eq!(error.code(), FailureCode::Policy);
                    break;
                },
                Ok(Progress::Terminal) => break,
                _ => {},
            }
        }
        assert!(policy.0.load(Ordering::Relaxed));
        let scope = root_state(&runtime, &lease).await;
        for n in 1..7 {
            let id: Identifier = format!("step{n}").parse().unwrap();
            assert_ne!(
                string(&scope.nodes[&id].payload, "status").unwrap(),
                "succeeded"
            );
        }
    }
}

#[actix::test]
async fn complete_response_tail_publishes_three_decisions_at_one_position() {
    let (runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    let position = runtime.store.inspection_position().await.unwrap();
    let commands = ["release:x", "normalize:x", "succeed:x"];
    let tail = async {
        for command in commands {
            commit(&runtime, &lease, command.into(), vec![], None).await?;
        }
        Ok(true)
    };
    assert!(
        fold_response(&runtime, &lease, &scope, before.sequence, tail)
            .await
            .unwrap()
    );
    let after = runtime.store.inspection_position().await.unwrap();
    assert_eq!(after.number(), position.number() + 1);
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    assert_eq!(header.sequence, before.sequence + 3);
    assert_replay(&runtime, &lease).await;
}

#[actix::test]
async fn incomplete_or_unaffordable_response_tails_cannot_publish_partial_releases() {
    let (mut runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    let sequence = before.sequence;
    for commands in [
        &["release:x"][..],
        &["release:x", "succeed:x", "normalize:x"],
    ] {
        let tail = async {
            for command in commands {
                commit(&runtime, &lease, (*command).into(), vec![], None).await?;
            }
            Ok(true)
        };
        assert!(
            !fold_response(&runtime, &lease, &scope, sequence, tail)
                .await
                .unwrap()
        );
    }
    assert!(matches!(
        fold_response(&runtime, &lease, &scope, sequence, async {
            Err(StoreError::Fenced.into())
        })
        .await,
        Err(RuntimeError::Storage(StoreError::Fenced))
    ));
    Arc::get_mut(&mut runtime).unwrap().options.max_draft_bytes = 1;
    let tail = async {
        commit(&runtime, &lease, "release:x".into(), vec![], None).await?;
        Ok(true)
    };
    assert!(
        !fold_response(&runtime, &lease, &scope, sequence, tail)
            .await
            .unwrap()
    );
    Arc::get_mut(&mut runtime).unwrap().tuning.batch_slice = Duration::ZERO;
    let tail = async { panic!("an expired slice must not evaluate the response") };
    assert!(
        !fold_response(&runtime, &lease, &scope, sequence, tail)
            .await
            .unwrap()
    );
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        before
    );
}

#[actix::test]
async fn uncertain_settlement_never_retries_or_replays_the_committed_batch() {
    let (runtime, _, lease) = start_scope(dependent_chain(), 65536).await;
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    let meter = Arc::new(UncertainSettlement(AtomicUsize::new(0)));
    let runtime = Arc::new(
        Arc::into_inner(runtime)
            .unwrap()
            .with_processing_budget(meter.clone()),
    );
    let before = runtime
        .store
        .run_header(lease.run_id())
        .await
        .unwrap()
        .sequence;
    let result = processing::drive(
        runtime.clone(),
        lease.clone(),
        false,
        8,
        Arc::new(McpCancellation::new()),
    )
    .await;
    assert!(matches!(result,Err(e) if e.code()==FailureCode::Policy));
    assert_eq!(meter.0.load(Ordering::SeqCst), 2);
    assert_eq!(
        runtime
            .store
            .run_header(lease.run_id())
            .await
            .unwrap()
            .sequence,
        before + 8
    );
}

#[actix::test]
async fn stopped_workers_and_expired_grants_cannot_publish_a_speculative_slice() {
    let (runtime, _, lease) = start_scope(dependent_chain(), 65536).await;
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    let scope = root_state(&runtime, &lease).await;
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    let reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: 1000,
        sequence: before.sequence,
        pure_batch_steps: 64,
        started: std::time::Instant::now(),
    };
    let stop = Arc::new(McpCancellation::new());
    stop.cancel();
    let plan = || reducer.batch_local(&scope, index(&scope, "step0"));
    assert!(matches!(
        processing::STOP.scope(stop, plan()).await,
        Err(RuntimeError::Storage(StoreError::Fenced))
    ));
    let result = processing::DEADLINE
        .scope(std::time::Instant::now(), plan())
        .await;
    assert!(matches!(result, Err(e) if e.code() == FailureCode::Budget));
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        before
    );
}
