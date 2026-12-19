//! Timings are descriptive only. Assert identities and observable work, never wall time.
use super::*;
use htlk::runtime::inspection::{
    ContentResult, EntityKind, OriginalArtifactResult, PageRequest, RelationKind, Snapshot,
};
use htlk_executable::cbor;
use std::time::Instant;

struct Sample<'a> {
    host: &'a Host,
    inspector: Inspector,
    context: InspectionContext,
    pin: Snapshot,
    reference: Reference,
}

impl Sample<'_> {
    async fn workflow(&self, name: &str, source: &str, inputs: &[(&str, Value)], ports: &[&str]) {
        let h = self.host;
        let graph = h
            .compiler
            .compile_source(source, &MCPCatalogInputs::empty())
            .unwrap();
        h.runtime
            .register_graph(&h.context, &graph.executable_bytes, &[])
            .await
            .unwrap();
        let inputs = inputs
            .iter()
            .map(|(k, v)| (k.parse().unwrap(), InputValue::Inline(v.clone())))
            .collect();
        let before = h.store.write_metrics();
        let start = Instant::now();
        let run = h
            .runtime
            .start_run(&h.context, graph.fingerprint, &inputs, name, None)
            .await
            .unwrap()
            .run_id;
        let header = h.finish(&run).await;
        let elapsed = start.elapsed();
        let writes = h.store.write_metrics().operations - before.operations;
        assert_eq!(header.status, RunStatus::Succeeded);
        let mut bytes = 0;
        for port in ports {
            bytes += cbor::encode(&h.output(&run, port).await, &Limits::default())
                .unwrap()
                .len();
        }
        let entries = h.store.journal(&run, 0, 100).await.unwrap();
        assert_eq!(entries.len() as i64, header.sequence);
        let journal: usize = entries
            .iter()
            .map(|e| cbor::encode(&e.payload, &Limits::default()).unwrap().len())
            .sum();
        println!(
            "{name}: workflow_us={} outputs_bytes={bytes} journal_payload_bytes={journal} writes={writes}",
            elapsed.as_micros()
        );
    }

    async fn direct(&self) {
        let (s, c) = (&self.inspector, &self.context);
        let before = self.host.store.write_metrics();
        let start = Instant::now();
        let pin = s
            .open_snapshot(
                c,
                RunSelector::Id(self.pin.run_id().clone()),
                Some(self.pin.position()),
            )
            .await
            .unwrap();
        let opened = start.elapsed();
        let root = s.select(c, &pin, EntityId::Run).await.unwrap();
        let selected = start.elapsed();
        let list = s
            .list_entities(
                c,
                &pin,
                EntityKind::Records(RecordFamily::Invocation),
                PageRequest::new(1),
            )
            .await
            .unwrap();
        let listed = start.elapsed();
        let history = s
            .read_history(c, &pin, None, PageRequest::new(1))
            .await
            .unwrap();
        let read = start.elapsed();
        let (resolved, entity) = s.resolve_reference(c, &self.reference).await.unwrap();
        let checked = s
            .inspect_entity(c, &resolved, &self.reference)
            .await
            .unwrap();
        let links = s
            .follow_relations(
                c,
                &resolved,
                &self.reference,
                RelationKind::Provenance,
                PageRequest::new(1),
            )
            .await
            .unwrap();
        let traversed = start.elapsed();
        let content = s
            .read_content(c, &pin, &self.reference, ContentKind::ArtifactValue, 9)
            .await
            .unwrap();
        let decoded = start.elapsed();
        let original = s
            .read_original_artifact(c, &pin, &self.reference, 9)
            .await
            .unwrap();
        let verified = start.elapsed();
        assert_eq!(self.host.store.write_metrics(), before);
        assert_eq!(root.run_status, Some(RunStatus::Succeeded));
        assert_eq!(entity.reference, checked.reference);
        assert_eq!(list.items.len(), 1);
        assert_eq!(history.items[0].sequence, 1);
        assert_eq!(links.items[0].target, list.items[0].reference);
        assert!(matches!(content, ContentResult::Available(_)));
        assert!(matches!(original, OriginalArtifactResult::Available(_)));
        println!(
            "direct_us: open={} select={} list={} history={} resolve_inspect_follow={} content={} original={}",
            opened.as_micros(),
            (selected - opened).as_micros(),
            (listed - selected).as_micros(),
            (read - listed).as_micros(),
            (traversed - read).as_micros(),
            (decoded - traversed).as_micros(),
            (verified - decoded).as_micros()
        );
    }
}

#[test]
fn compare_native_and_direct_reads_on_one_producer() {
    actix::System::new().block_on(async {
        let host = Host::new(true).await;
        let engine = host.launch();
        let producer = host
            .execute(PRODUCER, &[], "producer", RunStatus::Succeeded)
            .await;
        let (pin, token) = artifact(&host, &producer).await;
        let reference = Reference::decode(bytes(&token), &Limits::default()).unwrap();
        let inspector = Inspector::new(host.store.clone().into(), host.policy.clone());
        let context = InspectionContext::new(host.context.clone(), None);
        let (snapshot, _) = inspector
            .resolve_reference(&context, &reference)
            .await
            .unwrap();
        let sample = Sample {
            host: &host,
            inspector,
            context,
            pin: snapshot,
            reference,
        };
        sample.direct().await;
        sample
            .workflow(
                "history",
                HISTORY,
                &[
                    ("run_id", text(&producer)),
                    ("at", field(&pin, "position").clone()),
                    ("page_size", Value::Integer(1)),
                ],
                &["events", "invocations"],
            )
            .await;
        sample
            .workflow(
                "trace",
                RELATIONS,
                &[("reference", token.clone())],
                &["source", "parents"],
            )
            .await;
        sample
            .workflow(
                "artifact",
                ARTIFACT,
                &[
                    ("pin", pin),
                    ("reference", token),
                    ("max_bytes", Value::Integer(9)),
                ],
                &["original", "selected"],
            )
            .await;
        for name in ["first", "second", "third"] {
            sample
                .workflow(name, SELF, &[], &["pin", "observed", "history"])
                .await;
        }
        engine.shutdown_and_confirm().await;
    });
}
