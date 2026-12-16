//! Page through the durable task ledger, disclosing only authorized observations.
use super::*;
use crate::mcp::client::interactions::Target;
use crate::store::McpReceiverSession;
impl McpTaskReceiver {
    pub(super) async fn list(
        &self,
        owner: &McpOwner,
        server: Digest,
        session: Digest,
        request: &JsonDocument,
        params: Option<&Map>,
    ) -> Result<JsonDocument, RuntimeFailure> {
        let cursor = match params.and_then(|params| params.get("cursor")) {
            None => None,
            Some(Value::Text(cursor)) => Some(cursor.as_str()),
            _ => return self.error_reply(request, -32602, "Invalid task cursor."),
        };
        let page = match self
            .persistence
            .store
            .mcp_received_tasks(
                owner,
                McpReceiverSession { session, server },
                cursor,
                self.settings
                    .wait
                    .page_size
                    .min(self.persistence.store.config().max_page_size),
                self.persistence.clock.now_ms()?,
            )
            .await
        {
            Ok(page) => page,
            Err(error) => return self.store_error_reply(request, error),
        };
        let tasks = self.visible_tasks(owner, server, page.tasks).await?;
        self.page_reply(request, tasks, page.next_cursor)
    }
    fn page_reply(
        &self,
        request: &JsonDocument,
        tasks: Vec<Value>,
        next_cursor: Option<String>,
    ) -> Result<JsonDocument, RuntimeFailure> {
        let mut entries = vec![("tasks".into(), Value::Array(tasks))];
        if let Some(cursor) = next_cursor {
            entries.push(("nextCursor".into(), Value::Text(cursor)));
        }
        let page = JsonDocument::from_value(
            &Value::Map(Map::try_from_entries(entries).map_err(FailureCode::Profile.redact())?),
            &self.representation,
        )
        .map_err(FailureCode::Profile.redact())?;
        self.result_reply(request, page)
    }
    async fn visible_tasks(
        &self,
        owner: &McpOwner,
        server: Digest,
        entries: Vec<McpReceivedTask>,
    ) -> Result<Vec<Value>, RuntimeFailure> {
        let mut tasks = vec![];
        for task in entries {
            let record = self.host.record(owner, task.interaction_id()).await?;
            if self
                .host
                .authorize(
                    owner.host(),
                    owner,
                    Target {
                        server,
                        record: &record,
                    },
                    McpClientAction::Inspect,
                    None,
                )
                .is_ok()
            {
                tasks.push(
                    task.protocol_task(&self.representation)
                        .map_err(RuntimeFailure::from_store)?
                        .value()
                        .clone(),
                );
            }
        }
        Ok(tasks)
    }
}
