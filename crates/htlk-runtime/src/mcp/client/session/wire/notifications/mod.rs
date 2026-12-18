//! Notification admission stays separate from URL/task control and never acquires
//! content. Outgoing controls run on the I/O reactor, not the callback worker.
use super::*;
use crate::mcp::client::notifications::{self as model, ProgressCursor};
use htlk_analyzer::{McpMessageKind, validate_mcp_message};

mod control;
mod progress;
mod subscription;
#[cfg(test)]
mod tests;
use McpNotificationIgnored as Ignored;

pub(super) struct SubscriptionObservation {
    state: McpResourceUpdateState,
    inflight: usize,
    conflicted: bool,
    _memory: tokio::sync::OwnedSemaphorePermit,
}

pub(super) struct SubscriptionRequest {
    uri: String,
    subscribing: bool,
    previous: McpResourceUpdateState,
}

pub(super) struct CallbackProgress {
    token: McpProgressToken,
    cursor: ProgressCursor,
    deadline_ms: i64,
    cancellation: Arc<McpCancellation>,
    context: McpInteractionContext,
    request: JsonDocument,
}

pub(super) struct ProgressLease {
    request_id: McpRequestId,
    token: McpProgressToken,
    cursor: ProgressCursor,
    origin: Option<McpOperationOrigin>,
    deadline: tokio::time::Instant,
    cancellation: Arc<McpCancellation>,
}

pub(super) struct TaskProgress {
    lease: ProgressLease,
    task_id: String,
    _memory: tokio::sync::OwnedSemaphorePermit,
}

pub(super) enum Control {
    RootsChanged,
    Progress {
        request: McpRequestId,
        digest: Digest,
        update: McpProgress,
    },
}

pub(super) struct ControlCommand {
    control: Control,
    document: JsonDocument,
    cancellation: Arc<McpCancellation>,
    deadline: tokio::time::Instant,
    reply: oneshot::Sender<McpNotificationReply>,
    _memory: tokio::sync::OwnedSemaphorePermit,
}

impl Wire {
    fn capability(&self, name: &str, extension: Option<&str>) -> bool {
        self.initialization
            .get()
            .and_then(|d| as_map(d.value()).ok())
            .and_then(|p| p.get("capabilities"))
            .and_then(|p| as_map(p).ok())
            .and_then(|p| p.get(name))
            .and_then(|p| as_map(p).ok())
            .is_some_and(|p| extension.is_none_or(|key| p.get(key) == Some(&Value::Bool(true))))
    }

    pub(super) fn notification(
        &self,
        method: &str,
        document: &JsonDocument,
        associated: Option<&McpRequestId>,
    ) -> Result<Option<McpNotification>, RuntimeFailure> {
        let Some((shape, capability, extension)) = requirements(method) else {
            return Ok(None);
        };
        if self.initialization.get().is_none() {
            return Ok(Some(McpNotification::Ignored(
                Ignored::BeforeInitialization,
            )));
        }
        if capability.is_some_and(|name| !self.capability(name, extension)) {
            return Ok(Some(McpNotification::Ignored(
                Ignored::UnsupportedCapability,
            )));
        }
        validate_mcp_message(shape, document, &self.limits)
            .map_err(FailureCode::McpProtocol.redact())?;
        self.decode_notification(method, document, associated)
            .map(Some)
    }

    fn decode_notification(
        &self,
        method: &str,
        document: &JsonDocument,
        associated: Option<&McpRequestId>,
    ) -> Result<McpNotification, RuntimeFailure> {
        let params = as_map(document.value())?
            .get("params")
            .and_then(|value| as_map(value).ok());
        Ok(match method {
            "notifications/resources/updated" => return self.resource_update(params),
            "notifications/tools/list_changed" => {
                McpNotification::CatalogChanged(McpCatalogChanged::Tools)
            },
            "notifications/prompts/list_changed" => {
                McpNotification::CatalogChanged(McpCatalogChanged::Prompts)
            },
            "notifications/resources/list_changed" => {
                McpNotification::CatalogChanged(McpCatalogChanged::ResourcesAndTemplates)
            },
            "notifications/message" => return self.log_message(params),
            "notifications/progress" => return self.progress(document, associated),
            _ => unreachable!(),
        })
    }

    fn resource_update(&self, params: Option<&Map>) -> Result<McpNotification, RuntimeFailure> {
        let uri = as_text(get(
            params.ok_or_else(FailureCode::McpProtocol.on_missing())?,
            "uri",
        )?)?
        .to_owned();
        let subscription = self
            .subscriptions
            .lock()
            .map_err(FailureCode::Invariant.redact())?
            .get(&uri)
            .map_or(McpResourceUpdateState::Unknown, |state| state.state);
        Ok(McpNotification::ResourceUpdated { uri, subscription })
    }

    fn log_message(&self, params: Option<&Map>) -> Result<McpNotification, RuntimeFailure> {
        let params = params.ok_or_else(FailureCode::McpProtocol.on_missing())?;
        Ok(McpNotification::Logging {
            level: model::logging_level(get(params, "level")?)?,
            logger: params
                .get("logger")
                .and_then(|v| as_text(v).ok())
                .map(str::to_owned),
            data: JsonDocument::from_value(get(params, "data")?, &self.limits)
                .map_err(FailureCode::McpProtocol.redact())?,
        })
    }
}

type Requirements = (McpMessageKind, Option<&'static str>, Option<&'static str>);

fn requirements(method: &str) -> Option<Requirements> {
    Some(match method {
        "notifications/resources/updated" => (
            McpMessageKind::ResourceUpdated,
            Some("resources"),
            Some("subscribe"),
        ),
        "notifications/tools/list_changed" => (
            McpMessageKind::ToolsChanged,
            Some("tools"),
            Some("listChanged"),
        ),
        "notifications/prompts/list_changed" => (
            McpMessageKind::PromptsChanged,
            Some("prompts"),
            Some("listChanged"),
        ),
        "notifications/resources/list_changed" => (
            McpMessageKind::ResourcesChanged,
            Some("resources"),
            Some("listChanged"),
        ),
        "notifications/message" => (McpMessageKind::LoggingNotification, Some("logging"), None),
        "notifications/progress" => (McpMessageKind::ProgressNotification, None, None),
        _ => return None,
    })
}
