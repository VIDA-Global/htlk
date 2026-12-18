//! Bound JSON responses and drain complete events before committing a resume cursor.
use super::*;

impl Http {
    pub(super) async fn receive(
        &self,
        response: Response,
        wire: &Arc<Wire>,
        id: Option<&McpRequestId>,
        cursor: &mut Option<String>,
        retry: &mut u64,
    ) -> Result<(), RuntimeFailure> {
        let mime = response
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(str::trim)
            .ok_or_else(FailureCode::McpProtocol.on_missing())?;
        if mime.eq_ignore_ascii_case("application/json") && id.is_some() {
            return json(response, wire, id).await;
        }
        if !mime.eq_ignore_ascii_case("text/event-stream") {
            return Err(fail(FailureCode::McpProtocol));
        }
        events(response, wire, id, cursor, retry).await
    }
}

async fn json(
    mut response: Response,
    wire: &Arc<Wire>,
    id: Option<&McpRequestId>,
) -> Result<(), RuntimeFailure> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(FailureCode::McpTransport.redact())?
    {
        if bytes
            .len()
            .checked_add(chunk.len())
            .is_none_or(|n| n > wire.limits.max_document_bytes)
        {
            return Err(fail(FailureCode::McpProtocol));
        }
        bytes.extend_from_slice(&chunk);
    }
    wire.route(&bytes, id, true).await
}

async fn events(
    mut response: Response,
    wire: &Arc<Wire>,
    id: Option<&McpRequestId>,
    cursor: &mut Option<String>,
    retry: &mut u64,
) -> Result<(), RuntimeFailure> {
    let mut decoder = sse::Decoder::new(wire.limits.max_document_bytes);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(FailureCode::McpTransport.redact())?
    {
        for byte in chunk {
            if let Some(event) = decoder.byte(byte)? {
                admit(event, wire, id, cursor, retry).await?;
            }
        }
        // Drain every complete frame already received in this chunk, including
        // completion notifications following a correlated response. The caller
        // retains this exchange until this bounded chunk has been admitted.
        if let Some(id) = id
            && !wire
                .pending
                .lock()
                .map_err(FailureCode::Invariant.redact())?
                .contains_key(id)
        {
            return Ok(());
        }
    }
    decoder.finish()
}

async fn admit(
    event: sse::Event,
    wire: &Arc<Wire>,
    id: Option<&McpRequestId>,
    cursor: &mut Option<String>,
    retry: &mut u64,
) -> Result<(), RuntimeFailure> {
    if let Some(delay) = event.retry {
        if delay > i64::MAX as u64
            || std::time::Instant::now()
                .checked_add(Duration::from_millis(delay))
                .is_none()
        {
            return Err(fail(FailureCode::McpProtocol));
        }
        *retry = delay;
    }
    if !event.data.is_empty() {
        wire.route(&event.data, id, id.is_some()).await?;
    }
    // Advance only after successful admission of this event.
    if let Some(event_id) = event.id {
        *cursor = Some(event_id);
    }
    Ok(())
}
