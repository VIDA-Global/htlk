use super::*;

#[actix::test]
async fn opaque_resume_cursors_include_empty_pages_and_preserve_duplicate_tools() {
    let bounds = McpClientLimits {
        catalog_items: 2,
        ..Default::default()
    };
    let (client, session) = bounded_peer(None, bounds).await;
    let enumerate = async |start: Option<&str>| {
        let cursor =
            start.map(|value| McpCatalogCursor::new(value.into(), &Limits::default()).unwrap());
        session
            .enumerate_catalog(
                McpCatalogKind::Tools,
                cursor.as_ref(),
                McpCatalogLimits::new(5, 8, 4096, 16384, 2000).unwrap(),
                Arc::new(McpCancellation::new()),
            )
            .await
            .unwrap()
    };
    for (start, pages, count) in [(None, 3, 2), (Some(""), 2, 1)] {
        let catalog = enumerate(start).await;
        assert!(matches!(
            catalog.status(),
            McpCatalogStatus::Incomplete(McpCatalogStop::CursorCycle)
        ));
        assert_eq!(catalog.pages(), pages);
        assert_eq!(catalog.next_cursor().unwrap().as_str(), "");
        assert_eq!(catalog.descriptors().len(), count);
    }
    let end = enumerate(Some("end")).await;
    assert!(matches!(end.status(), McpCatalogStatus::Complete));
    assert!(end.next_cursor().is_none());
    let [first, second] = end.descriptors() else {
        panic!("expected both tool descriptors")
    };
    assert_eq!(first, second);
    let overflow = enumerate(Some("overflow")).await;
    assert!(matches!(
        overflow.status(),
        McpCatalogStatus::Incomplete(McpCatalogStop::Failed(McpServiceError::ResponseLimit))
    ));
    assert_eq!(overflow.pages(), 0);
    assert_eq!(overflow.next_cursor().unwrap().as_str(), "overflow");
    session.close().await.unwrap();
    client.shutdown().await.unwrap();
}
