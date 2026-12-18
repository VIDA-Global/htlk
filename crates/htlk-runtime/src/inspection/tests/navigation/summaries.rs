use super::*;

pub(super) async fn check(
    inspector: &Inspector,
    host: &InspectionContext,
    snapshot: &Snapshot,
    repeat: InvocationId,
) {
    let select = async |entity| inspector.select(host, snapshot, entity).await.unwrap();
    let run = select(EntityId::Run).await;
    assert_eq!(run.sequence, Some(snapshot.stored.header().sequence));
    assert_eq!(run.run_status, Some(snapshot.stored.header().status));
    for (source, number, generation, deadline) in [
        (
            reference(snapshot, RecordFamily::Invocation, repeat),
            None,
            None,
            Some(850),
        ),
        (
            reference(snapshot, RecordFamily::Wait, "wait-one"),
            None,
            Some(3),
            Some(700),
        ),
        (
            reference(snapshot, RecordFamily::Attempt, "attempt-one"),
            Some(2),
            None,
            None,
        ),
    ] {
        let item = select(source.entity().clone()).await;
        assert_eq!(item.run_status, None);
        assert_eq!(item.sequence, None);
        assert_eq!(item.attempt_number, number);
        assert_eq!(item.generation, generation);
        assert_eq!(item.deadline_ms, deadline);
    }
    definitions(inspector, host, snapshot).await;
}

async fn definitions(inspector: &Inspector, host: &InspectionContext, snapshot: &Snapshot) {
    let mut page = PageRequest::new(1);
    let mut definitions = Vec::new();
    loop {
        let result = inspector
            .list_entities(host, snapshot, EntityKind::Definitions, page.clone())
            .await
            .unwrap();
        let [item] = result.items.as_slice() else {
            panic!("expected one definition per page")
        };
        assert!(!definitions.contains(&item.reference));
        definitions.push(item.reference.clone());
        let Some(cursor) = result.next else {
            break;
        };
        page.cursor = Some(cursor);
    }
    let all = inspector
        .list_entities(
            host,
            snapshot,
            EntityKind::Definitions,
            PageRequest::new(256),
        )
        .await
        .unwrap();
    assert!(all.next.is_none());
    assert!(definitions.len() > 1);
    assert_eq!(
        definitions,
        all.items
            .into_iter()
            .map(|item| item.reference)
            .collect::<Vec<_>>()
    );
}
