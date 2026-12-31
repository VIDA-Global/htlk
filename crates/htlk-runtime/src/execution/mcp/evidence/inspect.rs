//! Authorize each selected record before returning bounded evidence.
use super::*;
#[cfg(all(test, feature = "sqlite"))]
mod tests;

struct Inspection<'a> {
    runtime: &'a Runtime,
    context: &'a HostContext,
    run: &'a RunId,
    attempt: AttemptId,
    invocation: InvocationId,
    remaining: usize,
}

impl Runtime {
    /// Resolves just the MCP binding used by an invocation for authorized
    /// consumers such as usage accounting. This is historical metadata, never
    /// proof of native availability or authority to dispatch.
    ///
    /// # Errors
    /// Returns current node or graph authorization denials, missing or corrupt
    /// registrations, mismatched definitions, and non-MCP selections.
    pub async fn inspect_mcp_binding(
        &self,
        context: &HostContext,
        run: &RunId,
        invocation: InvocationId,
    ) -> Result<McpBinding, RuntimeError> {
        let view = self.inspect_node(context, run, invocation).await?;
        let fingerprint = view.origin_executable;
        self.policy
            .authorize(context, Authorization::InspectGraph { fingerprint })?;
        // Read the current management registration even with a pinned execution
        // copy. Only the decode of byte-identical envelopes can be shared.
        let bytes = self.registrations()?.graph_bytes(fingerprint).await?;
        let document = self
            .store
            .documents
            .canonical(fingerprint, bytes, &self.config.limits)
            .map_err(RuntimeError::corrupt)?;
        binding_for_view(&document, &view, &self.config.limits).cloned()
    }

    /// Reads one explicitly selected MCP attempt's protected original evidence,
    /// with tool-specific extraction when applicable.
    /// Byte limits apply to returned raw/normalization representations, not exact heap
    /// usage. Reconstruction never dispatches, adopts schemas or changes the outcome.
    ///
    /// # Errors
    /// Returns current authorization denial, invalid selection/bounds, integrity,
    /// missing records or storage failure. Missing native implementations are reported
    /// separately while authorized original bytes remain inspectable.
    pub async fn inspect_mcp_evidence(
        &self,
        context: &HostContext,
        run: &RunId,
        invocation: InvocationId,
        attempt: AttemptId,
        maximum_bytes: usize,
    ) -> Result<McpEvidenceView, RuntimeError> {
        if maximum_bytes == 0 || maximum_bytes > self.config.limits.max_document_bytes {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let view = self.inspect_node(context, run, invocation).await?;
        let mut inspection = Inspection {
            runtime: self,
            context,
            run,
            attempt,
            invocation,
            remaining: maximum_bytes,
        };
        let selected = inspection.selected(&view)?;
        let document = self.source_document(view.origin_executable).await?;
        let binding = binding_for_view(&document, &view, &self.config.limits)?;
        let result = inspection.view(&view, selected, binding);
        if selected.dispatch_state != "response_recorded" || selected.delivery.is_none() {
            return Ok(result);
        }
        inspection
            .response(result, binding, view.origin_executable)
            .await
    }
}

impl Inspection<'_> {
    fn selected<'a>(&self, view: &'a NodeView) -> Result<&'a AttemptView, RuntimeError> {
        let Self { attempt, invocation, .. } = *self;
        let selected = view
            .attempts
            .iter()
            .find(|entry| entry.attempt_id == attempt)
            .ok_or_else(|| RuntimeError::failure(FailureCode::Input))?;
        if AttemptId::new(invocation, selected.number, &self.runtime.config.limits)
            .map_err(RuntimeError::invariant)?
            != attempt
        {
            return Err(RuntimeError::failure(FailureCode::Digest));
        }
        Ok(selected)
    }

    fn view(
        &self,
        view: &NodeView,
        selected: &AttemptView,
        binding: &McpBinding,
    ) -> McpEvidenceView {
        let Self {
            run, invocation, attempt, ..
        } = *self;
        let kind = match binding.kind() {
            McpBindingKind::Tool { .. } => McpEvidenceKind::Tool,
            McpBindingKind::Prompt { .. } => McpEvidenceKind::Prompt,
            McpBindingKind::Resource { .. } => McpEvidenceKind::Resource,
            McpBindingKind::Template { .. } => McpEvidenceKind::ResourceTemplate,
        };
        McpEvidenceView {
            kind,
            payload_kind: None,
            run_id: run.clone(),
            invocation_id: invocation,
            attempt_id: attempt,
            labels: view.labels.clone(),
            delivery: selected.delivery,
            response_received: selected.delivery == Some(McpDelivery::ResponseReceived),
            effect_outcome_uncertain: selected.dispatch_state == "possibly_sent"
                || selected.delivery == Some(McpDelivery::PossiblySent)
                || (selected.failure_code.is_some()
                    && selected.delivery == Some(McpDelivery::ResponseReceived)),
            recorded_normalization: None,
            raw_digest: None,
            raw_response: None,
            raw_truncated: false,
            normalized: None,
            normalized_truncated: false,
            failure_code: selected.failure_code,
            reconstruction_failure: None,
        }
    }

    async fn response(
        &mut self,
        mut result: McpEvidenceView,
        binding: &McpBinding,
        origin: Digest,
    ) -> Result<McpEvidenceView, RuntimeError> {
        let Self {
            runtime, run, attempt, ..
        } = *self;
        let response = runtime
            .store
            .record(run, &key(RecordFamily::Response, attempt))
            .await?;
        self.authorize(&mut result, &response)?;
        let protocol_error =
            crate::execution::mcp::protocol_error(&response.payload, &runtime.config.limits)?;
        let tool_result = result.kind == McpEvidenceKind::Tool && protocol_error.is_none();
        let normalization = if tool_result {
            self.observation(&mut result).await?
        } else {
            None
        };
        let Some(raw) = self.read(&mut result, &response.payload, protocol_error)? else {
            return Ok(result);
        };
        if tool_result {
            self.reconstruct(&mut result, binding, origin, raw, normalization.as_ref())
                .await?;
        }
        Ok(result)
    }

    fn authorize(
        &self,
        result: &mut McpEvidenceView,
        response: &StoredRecord,
    ) -> Result<(), RuntimeError> {
        let Self {
            runtime, context, run, ..
        } = *self;
        result.labels = result.labels.union(
            &labels(&response.payload, &runtime.config.limits)?,
            &runtime.config.limits,
        )?;
        runtime.policy.authorize(
            context,
            Authorization::InspectRun {
                run_id: run,
                labels: &result.labels,
            },
        )?;
        Ok(())
    }

    async fn observation(
        &self,
        result: &mut McpEvidenceView,
    ) -> Result<Option<StoredRecord>, RuntimeError> {
        let Self {
            runtime, run, attempt, ..
        } = *self;
        let normalization = match runtime
            .store
            .record(
                run,
                &key(RecordFamily::Observation, record_id(&attempt.to_string())),
            )
            .await
        {
            Ok(record) => Some(record),
            Err(crate::store::StoreError::Missing) => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(record) = &normalization {
            self.authorize(result, record)?;
        }
        Ok(normalization)
    }

    fn read<'a>(
        &mut self,
        result: &mut McpEvidenceView,
        payload: &'a Value,
        protocol_error: Option<&'a [u8]>,
    ) -> Result<Option<&'a [u8]>, RuntimeError> {
        let (raw, raw_digest, payload_kind) = if let Some(raw) = protocol_error {
            (
                raw,
                digest(payload, "protocol_error_digest")?,
                McpEvidencePayload::ProtocolError,
            )
        } else if let Some(Value::Bytes(raw)) = map(payload)?.get("raw") {
            (
                raw.as_slice(),
                digest(payload, "raw_digest")?,
                McpEvidencePayload::Result,
            )
        } else {
            return Ok(None);
        };
        if hash_bytes(raw) != raw_digest {
            return Err(RuntimeError::failure(FailureCode::Digest));
        }
        result.raw_digest = Some(raw_digest);
        result.payload_kind = Some(payload_kind);
        let take = raw.len().min(self.remaining);
        let mut returned = Vec::new();
        returned
            .try_reserve_exact(take)
            .map_err(RuntimeError::invariant)?;
        returned.extend_from_slice(&raw[..take]);
        result.raw_response = Some(returned);
        result.raw_truncated = take != raw.len();
        self.remaining -= take;
        Ok(Some(raw))
    }

    async fn reconstruct(
        &mut self,
        result: &mut McpEvidenceView,
        binding: &McpBinding,
        origin: Digest,
        raw: &[u8],
        normalization: Option<&StoredRecord>,
    ) -> Result<(), RuntimeError> {
        if let Some(record) = normalization {
            self.recorded(result, binding, record)?;
        }
        if result.raw_truncated {
            result.normalized_truncated = true;
            return Ok(());
        }
        let executable = match self.runtime.for_reconstruction(origin).await {
            Ok(executable) => executable,
            Err(error) => {
                result.reconstruction_failure = Some(error.code());
                return Ok(());
            },
        };
        match assess(self.runtime, &executable, binding, raw) {
            Ok(normalized) => self.normalized(result, normalized, normalization)?,
            Err(error) => result.reconstruction_failure = Some(error.code()),
        }
        Ok(())
    }

    fn recorded(
        &mut self,
        result: &mut McpEvidenceView,
        binding: &McpBinding,
        record: &StoredRecord,
    ) -> Result<(), RuntimeError> {
        let Self { invocation, attempt, .. } = *self;
        let raw_digest = result.raw_digest.ok_or_else(err)?;
        validate_record(
            record,
            invocation,
            attempt,
            binding,
            raw_digest,
            &self.runtime.config.limits,
        )?;
        let value = field(&record.payload, "normalization")?;
        recorded_status(result, value)?;
        let size = cbor::encode(value, &self.runtime.config.limits)?.len();
        if size <= self.remaining {
            result.recorded_normalization = Some(value.clone());
            self.remaining -= size;
        }
        Ok(())
    }

    fn normalized(
        &self,
        result: &mut McpEvidenceView,
        normalized: NormalizedToolResult,
        normalization: Option<&StoredRecord>,
    ) -> Result<(), RuntimeError> {
        result.effect_outcome_uncertain |=
            normalized.failure().is_some() && result.response_received;
        if let Some(record) = normalization {
            let stored = field(&record.payload, "normalization")?;
            if field(stored, "processing_failure")? == &Value::Bool(false)
                && digest(stored, "envelope_digest")? != normalized.envelope().document().digest()
            {
                return Err(RuntimeError::failure(FailureCode::Digest));
            }
        }
        if normalized.envelope().document().as_bytes().len() <= self.remaining {
            result.normalized = Some(normalized);
        } else {
            result.normalized_truncated = true;
        }
        Ok(())
    }
}

fn recorded_status(result: &mut McpEvidenceView, value: &Value) -> Result<(), RuntimeError> {
    result.failure_code = match map(value)?.get("failure_code") {
        Some(Value::Text(code)) => Some(code.parse().map_err(RuntimeError::invariant)?),
        Some(Value::Null) => None,
        _ => return Err(err()),
    };
    result.effect_outcome_uncertain = match field(value, "effect_outcome_uncertain")? {
        Value::Bool(value) => *value,
        _ => return Err(err()),
    };
    Ok(())
}
