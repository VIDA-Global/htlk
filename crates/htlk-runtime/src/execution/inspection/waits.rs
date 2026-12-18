//! Project open boundary requests only after their individual policy checks.
use super::*;

impl Runtime {
    pub(super) async fn open_waits(
        &self,
        context: &HostContext,
        run: &RunId,
    ) -> Result<Vec<WaitView>, RuntimeError> {
        let mut waits = Vec::new();
        for wait in wait_records(self, run).await? {
            if string(&wait.payload, "state")? != "open" {
                continue;
            }
            let protection = labels(&wait.payload, &self.config.limits)?;
            self.policy.authorize(
                context,
                Authorization::ReadBoundary {
                    run_id: run,
                    scope_instance_id: string(&wait.payload, "scope_instance_id")?
                        .parse()
                        .map_err(RuntimeError::invariant)?,
                    labels: &protection,
                },
            )?;
            waits.push(open_wait(&wait)?);
        }
        Ok(waits)
    }
}

pub(super) async fn wait_records(
    runtime: &Runtime,
    run: &RunId,
) -> Result<Vec<StoredRecord>, RuntimeError> {
    Ok(runtime
        .store
        .inspection_records(
            run,
            RecordFamily::Wait,
            &[
                "scope_instance_id",
                "invocation_id",
                "generation",
                "request_digest",
                "approval_request",
                "authorization_policy",
                "purpose",
                "topic",
                "request_artifact_id",
                "expires_at",
                "state",
            ],
        )
        .await?)
}

fn open_wait(wait: &StoredRecord) -> Result<WaitView, RuntimeError> {
    let fields = map(&wait.payload)?;
    view(
        wait,
        "open".into(),
        hint(fields.get("request_digest")),
        hint(fields.get("request_artifact_id")),
    )
}

fn hint<T: std::str::FromStr>(value: Option<&Value>) -> Option<T> {
    if let Some(Value::Text(s)) = value {
        s.parse().ok()
    } else {
        None
    }
}

pub(super) fn wait_view(wait: &StoredRecord) -> Result<WaitView, RuntimeError> {
    view(
        wait,
        string(&wait.payload, "state")?,
        optional_id(&wait.payload, "request_digest")?,
        optional_id(&wait.payload, "request_artifact_id")?,
    )
}

fn view(
    wait: &StoredRecord,
    state: String,
    request_digest: Option<Digest>,
    request_artifact_id: Option<crate::identity::ArtifactId>,
) -> Result<WaitView, RuntimeError> {
    let fields = map(&wait.payload)?;
    Ok(WaitView {
        invocation_id: parsed(&wait.payload, "invocation_id")?,
        scope_instance_id: parsed(&wait.payload, "scope_instance_id")?,
        generation: unsigned(&wait.payload, "generation")?,
        authorization_policy: fields.get("authorization_policy").cloned(),
        request_digest,
        approval_request: fields.get("approval_request").cloned(),
        wait_id: wait.key.id.parse().map_err(RuntimeError::invariant)?,
        purpose: string(&wait.payload, "purpose")?,
        topic: string(&wait.payload, "topic")?,
        request_artifact_id,
        expires_at: number(&wait.payload, "expires_at")?,
        state,
    })
}
