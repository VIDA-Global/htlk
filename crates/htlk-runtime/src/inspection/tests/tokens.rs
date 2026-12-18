use super::*;

#[test]
fn larger_token_budget_requires_explicit_opt_in_on_both_sides() {
    let cursor = ChangeCursor {
        namespace: "a".repeat(16_384),
        after: 1,
    };
    let codec = Limits::default();
    assert!(cursor.encode(&codec).is_err());
    let bytes = cursor.encode_with_limits(&codec).unwrap();
    assert!(ChangeCursor::decode(&bytes, &codec).is_err());
    assert_eq!(
        ChangeCursor::decode_with_limits(&bytes, &codec).unwrap(),
        cursor
    );
}

#[test]
fn references_cursors_and_foreign_snapshots_are_not_authority() {
    actix::System::new().block_on(async {
        let store = Store::in_memory(StoreConfig::default()).await.unwrap();
        let other_store = Store::in_memory(StoreConfig::default()).await.unwrap();
        let admitted = graph(&store, "tokens.test").await;
        let a = run(&store, &admitted, "a").await;
        let b = run(&store, &admitted, "b").await;
        let policy = Policy::all();
        let inspector = Inspector::new(store.clone(), policy.clone());
        let other = Inspector::new(other_store, policy);
        let host = context("host", None);
        let pin = store.inspection_position().await.unwrap();
        let a = inspector
            .open_snapshot(&host, RunSelector::Id(a.id), Some(&pin))
            .await
            .unwrap();
        let b = inspector
            .open_snapshot(&host, RunSelector::Id(b.id), Some(&pin))
            .await
            .unwrap();
        let l = Limits::default();
        let reference = reference(&a, RecordFamily::Invocation, a.stored.header().root_scope); // absent, still representable
        assert_eq!(
            Reference::decode(&reference.encode(&l).unwrap(), &l).unwrap(),
            reference
        );
        assert_eq!(
            other.refresh_snapshot(&host, &a).await.unwrap_err(),
            InspectionError::InvalidReference
        );
        assert_eq!(
            other
                .resolve_reference(&host, &a.reference())
                .await
                .unwrap_err(),
            InspectionError::InvalidReference
        );
        assert_eq!(
            inspector
                .inspect_entity(&host, &b, &a.reference())
                .await
                .unwrap_err(),
            InspectionError::InvalidReference
        );
        cursors(&inspector, &other, &host, &a, &b, &l).await;
        foreign(&store, &inspector, &host, &a, &l).await;
    });
}

async fn cursors(
    inspector: &Inspector,
    other: &Inspector,
    host: &InspectionContext,
    a: &Snapshot,
    b: &Snapshot,
    l: &Limits,
) {
    let page = inspector
        .list_entities(
            host,
            a,
            EntityKind::Records(RecordFamily::Observation),
            PageRequest::new(1),
        )
        .await
        .unwrap();
    let cursor = page.next.unwrap();
    reject_rebound(inspector, host, a, &cursor).await;
    assert_eq!(
        Cursor::decode(&cursor.encode(l).unwrap(), l).unwrap(),
        cursor
    );
    assert_eq!(
        inspector
            .list_entities(
                host,
                b,
                EntityKind::Records(RecordFamily::Observation),
                PageRequest {
                    limit: 1,
                    cursor: Some(cursor.clone())
                }
            )
            .await
            .unwrap_err(),
        InspectionError::InvalidCursor
    );
    assert_eq!(
        inspector
            .list_entities(
                host,
                a,
                EntityKind::Events,
                PageRequest {
                    limit: 1,
                    cursor: Some(cursor)
                }
            )
            .await
            .unwrap_err(),
        InspectionError::InvalidCursor
    );
    let feed = inspector.read_changes(host, None, None, 1).await.unwrap();
    assert_eq!(
        ChangeCursor::decode(&feed.next.encode(l).unwrap(), l).unwrap(),
        feed.next
    );
    assert_eq!(
        other
            .read_changes(host, Some(&feed.next), None, 1)
            .await
            .unwrap_err(),
        InspectionError::InvalidCursor
    );
}

#[test]
fn a_future_feed_version_is_not_a_valid_current_offset() {
    let limits = &Limits::default();
    let value = Value::Array(vec![
        text("htlk.inspection.changes.2"),
        text("local"),
        Value::Integer(1),
    ]);
    let bytes = cbor::encode(&value, limits).unwrap();
    assert_eq!(
        ChangeCursor::decode(&bytes, limits),
        Err(InspectionError::InvalidCursor)
    );
}

async fn reject_rebound(
    inspector: &Inspector,
    host: &InspectionContext,
    pin: &Snapshot,
    cursor: &Cursor,
) {
    for forged in [
        Cursor {
            namespace: "foreign".into(),
            ..cursor.clone()
        },
        Cursor {
            position: cursor.position - 1,
            ..cursor.clone()
        },
        Cursor {
            after: -1,
            ..cursor.clone()
        },
    ] {
        let page = PageRequest {
            limit: 1,
            cursor: Some(forged),
        };
        let result = inspector
            .list_entities(
                host,
                pin,
                EntityKind::Records(RecordFamily::Observation),
                page,
            )
            .await;
        assert_eq!(result.unwrap_err(), InspectionError::InvalidCursor);
    }
    for forged in [
        Reference {
            namespace: "foreign".into(),
            ..pin.reference()
        },
        Reference {
            position: cursor.position - 1,
            ..pin.reference()
        },
        pin.reference_for(EntityId::Event(0)),
    ] {
        let result = inspector.inspect_entity(host, pin, &forged).await;
        assert_eq!(result.unwrap_err(), InspectionError::InvalidReference);
    }
}

async fn foreign(
    store: &Store,
    inspector: &Inspector,
    host: &InspectionContext,
    a: &Snapshot,
    l: &Limits,
) {
    assert!(Reference::decode(&vec![0; 16_385], l).is_err());
    assert!(Cursor::decode(&[0], l).is_err());
    let foreign_graph = graph(store, "foreign.graph").await;
    assert_eq!(
        inspector
            .select(host, a, EntityId::Graph(foreign_graph.fingerprint()))
            .await
            .unwrap_err(),
        InspectionError::InvalidReference
    );
    let mut forged = a.reference();
    forged.entity = EntityId::Graph(foreign_graph.fingerprint());
    forged.witness = Some(RecordKey {
        family: RecordFamily::Observation,
        id: "mcp-recorded".into(),
    });
    let forged = Reference::decode(&forged.encode(l).unwrap(), l).unwrap();
    assert_eq!(
        inspector
            .resolve_reference(host, &forged)
            .await
            .unwrap_err(),
        InspectionError::InvalidReference
    );
}
