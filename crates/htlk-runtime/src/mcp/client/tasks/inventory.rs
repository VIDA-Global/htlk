//! Enumerate complete task pages without adopting remote work.
use super::*;

impl McpClientSession {
    /// Gets one bounded tasks/list page. A page is an observation, not authority
    /// to adopt other principals' work. Cursors remain opaque, including empty ones.
    pub async fn task_list_page(
        &self,
        cursor: Option<&str>,
        limits: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpTaskReply<McpTaskPage>, McpTaskError> {
        if !self.task_capabilities()?.list {
            return Err(McpTaskError::Unsupported);
        }
        let params = object(
            cursor
                .map(|s| vec![("cursor".into(), Value::Text(s.into()))])
                .unwrap_or_default(),
        )?;
        let reply = rpc(
            self,
            "tasks/list",
            params,
            limits,
            cancellation,
            self.representation_limits(),
        )
        .await?;
        let value = success(&reply)
            .map(|document| self.page(document, limits))
            .transpose();
        Ok(McpTaskReply { reply, value })
    }

    fn page(
        &self,
        document: &JsonDocument,
        limits: McpTaskLimits,
    ) -> Result<McpTaskPage, McpTaskError> {
        validate_mcp_message(
            McpMessageKind::TaskList,
            document,
            self.representation_limits(),
        )
        .map_err(|_| McpTaskError::InvalidResponse)?;
        let fields = map(document.value())?;
        let Some(Value::Array(values)) = fields.get("tasks") else {
            return Err(McpTaskError::InvalidResponse);
        };
        if values.len() > limits.items.min(self.client_limits().catalog_items) {
            return Err(McpTaskError::Limit);
        }
        let tasks = unique_tasks(values, self.representation_limits())?;
        let next_cursor = match fields.get("nextCursor") {
            None => None,
            Some(Value::Text(value)) => Some(value.clone()),
            _ => return Err(McpTaskError::InvalidResponse),
        };
        Ok(McpTaskPage { tasks, next_cursor })
    }

    /// Enumerates tasks under cumulative page, item, byte and absolute-time bounds.
    /// Repeated opaque cursors and duplicate task identities stop enumeration with
    /// an explicit partial inventory. No task is adopted or executed by listing.
    pub async fn list_remote_tasks(
        &self,
        limits: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpTaskInventory, McpTaskError> {
        let end = deadline(self, limits);
        let pages = limits.requests.min(self.client_limits().catalog_pages);
        let items = limits.items.min(self.client_limits().catalog_items);
        let mut inventory = McpTaskInventory {
            tasks: vec![],
            complete: false,
            stop: None,
            last_reply: None,
        };
        let mut cursor = None;
        let mut history = History::default();
        let mut bytes = 0usize;
        for _ in 0..pages {
            let next_limits = match remaining(limits, end) {
                Ok(limits) => limits,
                Err(error) => {
                    inventory.stop = Some(error);
                    return Ok(inventory);
                },
            };
            // Release the previous response's reservation before dispatch.
            inventory.last_reply = None;
            let page = self
                .task_list_page(cursor.as_deref(), next_limits, cancellation.clone())
                .await?;
            bytes = bytes
                .checked_add(reply_bytes(&page.reply))
                .ok_or(McpTaskError::Limit)?;
            if bytes > limits.total_bytes.min(self.client_limits().retained_bytes) {
                inventory.stop = Some(McpTaskError::Limit);
            } else if let Ok(Some(admitted)) = &page.value {
                cursor = history.append(&mut inventory, admitted, items);
            }
            if inventory.retain_page(page) {
                return Ok(inventory);
            }
        }
        inventory.stop = Some(McpTaskError::Limit);
        Ok(inventory)
    }
}

impl McpTaskInventory {
    fn retain_page(&mut self, page: McpTaskReply<McpTaskPage>) -> bool {
        let failed = !matches!(page.value, Ok(Some(_)));
        self.last_reply = Some(page);
        failed || self.complete || self.stop.is_some()
    }
}

fn unique_tasks(values: &[Value], limits: &Limits) -> Result<Vec<McpTaskState>, McpTaskError> {
    let mut ids = BTreeSet::new();
    let mut tasks = Vec::with_capacity(values.len());
    for value in values {
        let state = state(value, limits)?;
        if !ids.insert(state.id.clone()) {
            return Err(McpTaskError::InvalidResponse);
        }
        tasks.push(state);
    }
    Ok(tasks)
}

#[derive(Default)]
struct History {
    identities: BTreeSet<String>,
    cursors: BTreeSet<String>,
}

impl History {
    fn append(
        &mut self,
        inventory: &mut McpTaskInventory,
        admitted: &McpTaskPage,
        items: usize,
    ) -> Option<String> {
        if inventory.tasks.len().saturating_add(admitted.tasks.len()) > items {
            inventory.stop = Some(McpTaskError::Limit);
        } else if admitted
            .tasks
            .iter()
            .any(|task| self.identities.contains(task.task_id()))
        {
            inventory.stop = Some(McpTaskError::InvalidResponse);
        } else {
            for task in &admitted.tasks {
                self.identities.insert(task.id.clone());
                inventory.tasks.push(task.clone());
            }
            match &admitted.next_cursor {
                None => inventory.complete = true,
                Some(next) if !self.cursors.insert(next.clone()) => {
                    inventory.stop = Some(McpTaskError::InvalidResponse)
                },
                Some(next) => return Some(next.clone()),
            }
        }
        None
    }
}
