use super::*;
use crate::source::{SourceEntry, SourceOrigin, SourceSidecar};
use htlk_executable::{JsonPointer, digest::hash_bytes};

#[actix::test]
async fn inheritance_keeps_only_byte_identical_targets_and_original_provenance() {
    let (runtime, context, lease, _) = waiting_run().await;
    let from = runtime
        .store
        .run_header(lease.run_id())
        .await
        .unwrap()
        .fingerprint;
    let limits = &runtime.config.limits;
    let mut fields = review_scope(limits).fields().clone();
    fields.postconditions = Expression::literal(ScalarLiteral::Boolean(false));
    let (_, bytes) = test_graph(limits, Scope::new(fields, limits).unwrap(), vec![], 65536);
    let to = runtime
        .register_graph(&context, &bytes, &[])
        .await
        .unwrap()
        .fingerprint;
    assert_ne!(from, to);
    let mut source = report(limits);
    let original = runtime
        .attach_source(&context, from, &source)
        .await
        .unwrap();
    let inspect = async |fingerprint| {
        let mut sources = vec![];
        let mut after = None;
        // Registration and source provenance share the same cursor.
        for _ in 0..3 {
            let page = runtime
                .inspect_sources(&context, fingerprint, after, 1)
                .await
                .unwrap();
            sources.extend(page.sources);
            if page.next.is_none() {
                assert_eq!(sources.len(), 1);
                return sources.pop().unwrap();
            }
            assert!(page.next > after);
            after = page.next;
        }
        panic!("unexpected extra provenance")
    };
    let old = inspect(from).await;
    assert_eq!(old.id, original);
    assert_eq!(old.sidecar, source);
    assert!(
        runtime
            .inherit_sources(&context, from, from)
            .await
            .unwrap()
            .is_empty()
    );
    let inherited = runtime.inherit_sources(&context, from, to).await.unwrap();
    let copy = inspect(to).await;
    assert_eq!(inherited, [copy.id]);
    assert_ne!(copy.id, original);
    source.entries.pop();
    assert_eq!(copy.sidecar, source);
    assert_eq!(copy.attached_by, context.principal());
    assert_eq!(copy.labels, old.labels);
}

fn report(limits: &Limits) -> SourceSidecar {
    let entry = |path| SourceEntry {
        canonical_path: JsonPointer::new(path, limits).unwrap(),
        origin: SourceOrigin::Inline,
        span: Some((1, 5)),
        declaration_name: None,
        description: None,
    };
    SourceSidecar {
        provenance: hash_bytes(b"authored"),
        entries: vec![entry("/profile"), entry("/root_scope")],
    }
}
