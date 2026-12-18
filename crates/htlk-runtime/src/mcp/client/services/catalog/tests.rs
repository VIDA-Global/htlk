use super::*;

fn page(count: usize, bytes: usize, cursor: Option<&str>) -> McpCatalogPage {
    let descriptor = JsonDocument::new(br#"{"name":"p"}"#, &Limits::default()).unwrap();
    McpCatalogPage {
        kind: McpCatalogKind::Prompts,
        descriptors: vec![descriptor; count],
        next_cursor: cursor.map(|s| McpCatalogCursor(s.into())),
        response_bytes: bytes,
    }
}

fn empty() -> McpCatalog {
    McpCatalog {
        kind: McpCatalogKind::Prompts,
        descriptors: Vec::new(),
        pages: 0,
        response_bytes: 0,
        next_cursor: None,
        status: McpCatalogStatus::Complete,
    }
}

fn budget() -> Budget {
    Budget {
        started: std::time::Instant::now(),
        deadline: Duration::from_secs(30),
        limits: McpCatalogLimits::new(3, 3, 256, 200, 30000).unwrap(),
    }
}

#[test]
fn session_and_request_ceilings_apply_across_pages_including_elapsed_time() {
    let live = McpCancellation::new();
    for (pages, items, expected) in [
        (1, 3, McpCatalogStop::PageLimit),
        (3, 1, McpCatalogStop::ItemLimit),
    ] {
        for session_tighter in [true, false] {
            let (session, request) = if session_tighter {
                ((pages, items, 10000), (4, 4, 30000))
            } else {
                ((4, 4, 30000), (pages, items, 10000))
            };
            let client = crate::mcp::client::McpClientLimits {
                catalog_pages: session.0,
                catalog_items: session.1,
                timeout_ms: session.2,
                ..Default::default()
            };
            let limits = McpCatalogLimits::new(request.0, request.1, 256, 200, request.2).unwrap();
            let mut budget = Budget::new(limits, &client);
            let mut catalog = empty();
            budget.started -= Duration::from_secs(3);
            let page_limits = budget.next(&catalog, &live).unwrap();
            assert!((1..=7000).contains(&page_limits.timeout_ms));
            budget
                .accept(&mut catalog, page(1, 40, Some("resume")), &live)
                .unwrap();
            assert!(matches!(
                (budget.next(&catalog, &live), &expected),
                (Err(McpCatalogStop::PageLimit), McpCatalogStop::PageLimit)
                    | (Err(McpCatalogStop::ItemLimit), McpCatalogStop::ItemLimit)
            ));
        }
    }
}

#[test]
fn a_rejected_page_preserves_the_exact_resume_cursor_and_cumulative_original_bytes() {
    let mut catalog = empty();
    let budget = budget();
    let live = McpCancellation::new();
    budget
        .accept(&mut catalog, page(0, 50, Some("next")), &live)
        .unwrap();
    budget
        .accept(&mut catalog, page(2, 80, Some("")), &live)
        .unwrap();
    assert!(matches!(
        budget.accept(&mut catalog, page(1, 71, None), &live),
        Err(McpCatalogStop::ByteLimit)
    ));
    assert!(matches!(
        budget.accept(&mut catalog, page(2, 70, None), &live),
        Err(McpCatalogStop::ItemLimit)
    ));
    assert_eq!(catalog.pages(), 2);
    assert_eq!(catalog.response_bytes(), 130);
    assert_eq!(catalog.descriptors().len(), 2);
    assert_eq!(catalog.next_cursor().unwrap().as_str(), "");
    budget.next(&catalog, &live).unwrap();
    budget
        .accept(&mut catalog, page(1, 70, None), &live)
        .unwrap();
    assert_eq!(catalog.pages(), 3);
    assert_eq!(catalog.response_bytes(), 200);
    assert_eq!(catalog.descriptors().len(), 3);
    assert!(catalog.next_cursor().is_none());
    assert!(matches!(
        budget.next(&catalog, &live),
        Err(McpCatalogStop::PageLimit)
    ));
}

#[test]
fn cancellation_or_elapsed_deadline_prevents_adoption_even_after_a_complete_response() {
    let mut catalog = empty();
    let mut budget = budget();
    let stop = McpCancellation::new();
    budget.deadline = Duration::ZERO;
    assert!(matches!(
        budget.accept(&mut catalog, page(1, 60, None), &stop),
        Err(McpCatalogStop::Deadline)
    ));
    stop.cancel();
    assert!(matches!(
        budget.accept(&mut catalog, page(1, 60, None), &stop),
        Err(McpCatalogStop::Cancelled)
    ));
    assert_eq!(catalog.pages(), 0);
    assert_eq!(catalog.response_bytes(), 0);
    assert!(catalog.descriptors().is_empty());
}
