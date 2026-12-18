//! Admit whole pages and preserve the resume cursor at every incomplete stop.
use super::*;
#[cfg(test)]
mod tests;

impl McpClientSession {
    /// Lists one fully validated page of any catalog category. No operation is
    /// invoked and no descriptor is adopted. The item ceiling also applies to this
    /// page; oversized pages fail rather than silently truncating their contents.
    ///
    /// # Errors
    /// Returns capability, request/response, item-budget, or protocol failures.
    pub async fn list_catalog(
        &self,
        kind: McpCatalogKind,
        cursor: Option<&McpCatalogCursor>,
        limits: McpServiceLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpCatalogPage, McpServiceError> {
        let (capability, method, ..) = kind.protocol();
        self.require_capability(capability, None)?;
        let params = match cursor {
            Some(cursor) => obj([("cursor", Value::Text(cursor.0.clone()))]),
            None => obj([]),
        }
        .map_err(|_| McpServiceError::InvalidInput)?;
        let (document, response_bytes) = self
            .service_request(method, params, limits, cancellation)
            .await?;
        self.catalog_page(kind, &document, response_bytes)
    }

    fn catalog_page(
        &self,
        kind: McpCatalogKind,
        document: &JsonDocument,
        response_bytes: usize,
    ) -> Result<McpCatalogPage, McpServiceError> {
        let (_, _, field, page_kind, descriptor_kind) = kind.protocol();
        let representation = self.representation_limits();
        validate_mcp_message(page_kind, document, representation)
            .map_err(|_| McpServiceError::InvalidResponse)?;
        let fields = as_map(document.value()).map_err(|_| McpServiceError::InvalidResponse)?;
        let Some(Value::Array(items)) = fields.get(field) else {
            return Err(McpServiceError::InvalidResponse);
        };
        if items.len() > self.client_limits().catalog_items {
            return Err(McpServiceError::ResponseLimit);
        }
        let descriptors = descriptors(items, descriptor_kind, representation)?;
        let next_cursor = match fields.get("nextCursor") {
            None => None,
            Some(Value::Text(cursor)) => Some(McpCatalogCursor(cursor.clone())),
            _ => return Err(McpServiceError::InvalidResponse),
        };
        Ok(McpCatalogPage {
            kind,
            descriptors,
            next_cursor,
            response_bytes,
        })
    }

    /// Enumerates a bounded prefix of complete pages, retaining explicit stop and
    /// resume state. Cursor history includes an initial resume cursor. A repeated
    /// cursor stops immediately before another request, even across empty pages.
    /// Catalogs can change between pages; duplicates are intentionally preserved.
    ///
    /// # Errors
    /// Returns missing capability before dispatch. Later failures are represented
    /// by an incomplete result so previously validated pages remain inspectable.
    pub async fn enumerate_catalog(
        &self,
        kind: McpCatalogKind,
        cursor: Option<&McpCatalogCursor>,
        limits: McpCatalogLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpCatalog, McpServiceError> {
        self.require_capability(kind.protocol().0, None)?;
        let budget = Budget::new(limits, self.client_limits());
        let mut seen: BTreeSet<_> = cursor.into_iter().cloned().collect();
        let mut catalog = McpCatalog {
            kind,
            descriptors: Vec::new(),
            pages: 0,
            response_bytes: 0,
            next_cursor: cursor.cloned(),
            status: McpCatalogStatus::Complete,
        };
        let stopped = loop {
            let page_limits = match budget.next(&catalog, &cancellation) {
                Ok(limits) => limits,
                Err(stop) => break stop,
            };
            let page = match self
                .list_catalog(
                    kind,
                    catalog.next_cursor.as_ref(),
                    page_limits,
                    cancellation.clone(),
                )
                .await
            {
                Ok(page) => page,
                Err(error) => break stop_reason(error),
            };
            if let Err(stop) = budget.accept(&mut catalog, page, &cancellation) {
                break stop;
            }
            match &catalog.next_cursor {
                None => return Ok(catalog),
                Some(cursor) if !seen.insert(cursor.clone()) => break McpCatalogStop::CursorCycle,
                Some(_) => {},
            }
        };
        catalog.status = McpCatalogStatus::Incomplete(stopped);
        Ok(catalog)
    }
}

fn descriptors(
    items: &[Value],
    descriptor_kind: McpDescriptorKind,
    representation: &Limits,
) -> Result<Vec<JsonDocument>, McpServiceError> {
    let descriptors = items
        .iter()
        .map(|item| {
            let descriptor = JsonDocument::from_value(item, representation)
                .map_err(|_| McpServiceError::InvalidResponse)?;
            validate_mcp_descriptor(descriptor_kind, &descriptor, representation)
                .map_err(|_| McpServiceError::InvalidResponse)?;
            Ok(descriptor)
        })
        .collect::<Result<Vec<_>, McpServiceError>>()?;
    Ok(descriptors)
}

fn stop_reason(error: McpServiceError) -> McpCatalogStop {
    if let McpServiceError::Local { failure, .. } = &error {
        match failure.code() {
            FailureCode::McpTimeout => return McpCatalogStop::Deadline,
            FailureCode::Cancelled => return McpCatalogStop::Cancelled,
            _ => {},
        }
    }
    McpCatalogStop::Failed(error)
}

struct Budget {
    started: std::time::Instant,
    deadline: Duration,
    limits: McpCatalogLimits,
}

impl Budget {
    fn new(mut limits: McpCatalogLimits, client: &crate::mcp::client::McpClientLimits) -> Self {
        limits.pages = limits.pages.min(client.catalog_pages);
        limits.items = limits.items.min(client.catalog_items);
        Self {
            started: std::time::Instant::now(),
            deadline: Duration::from_millis(limits.page.timeout_ms.min(client.timeout_ms)),
            limits,
        }
    }

    fn active(&self, cancellation: &McpCancellation) -> Result<(), McpCatalogStop> {
        if cancellation.is_cancelled() {
            return Err(McpCatalogStop::Cancelled);
        }
        if self.started.elapsed() >= self.deadline {
            return Err(McpCatalogStop::Deadline);
        }
        Ok(())
    }

    fn next(
        &self,
        catalog: &McpCatalog,
        cancellation: &McpCancellation,
    ) -> Result<McpServiceLimits, McpCatalogStop> {
        self.active(cancellation)?;
        let Self {
            started,
            deadline,
            limits,
        } = self;
        if catalog.pages >= limits.pages {
            return Err(McpCatalogStop::PageLimit);
        }
        if catalog.descriptors.len() >= limits.items {
            return Err(McpCatalogStop::ItemLimit);
        }
        if catalog.response_bytes >= limits.total_bytes {
            return Err(McpCatalogStop::ByteLimit);
        }
        let remaining_ms =
            (deadline.saturating_sub(started.elapsed()).as_millis()).min(u64::MAX as u128) as u64;
        if remaining_ms == 0 {
            return Err(McpCatalogStop::Deadline);
        }
        Ok(McpServiceLimits {
            timeout_ms: remaining_ms,
            ..limits.page
        })
    }

    fn accept(
        &self,
        catalog: &mut McpCatalog,
        page: McpCatalogPage,
        cancellation: &McpCancellation,
    ) -> Result<(), McpCatalogStop> {
        self.active(cancellation)?;
        if page.response_bytes > self.limits.total_bytes - catalog.response_bytes {
            return Err(McpCatalogStop::ByteLimit);
        }
        if page.descriptors.len() > self.limits.items - catalog.descriptors.len() {
            return Err(McpCatalogStop::ItemLimit);
        }
        catalog.pages += 1;
        catalog.response_bytes += page.response_bytes;
        catalog.descriptors.extend(page.descriptors);
        catalog.next_cursor = page.next_cursor;
        Ok(())
    }
}
