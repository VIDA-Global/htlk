//! Charge each candidate before parsing and deduplicate only identical documents.
use super::*;
impl State<'_> {
    pub(super) fn parse(
        &mut self,
        text: &str,
        block: u32,
        start: usize,
        end: usize,
        method: TextExtractionMethod,
    ) -> Result<bool, ExtractionError> {
        if !self.reserve("work", end - start) {
            return Ok(false);
        }
        let (start, end) = trim_span(text, start, end);
        if start == end || self.exhausted() {
            return Ok(false);
        }
        let length = end - start;
        if !self.reserve_parse(length) {
            return Ok(false);
        }
        let limits = Limits {
            max_document_bytes: self
                .codec
                .max_document_bytes
                .min(self.policy.limits.output_bytes),
            max_depth: self.codec.max_depth.min(self.policy.limits.depth),
        };
        match JsonDocument::new(&text.as_bytes()[start..end], &limits) {
            Ok(document) => self.retain(
                document,
                ExtractionSource::Text {
                    block,
                    start,
                    end,
                    method,
                },
            ),
            Err(error) => self.parse_error(error, block, start, end),
        }
    }
    fn reserve_parse(&mut self, length: usize) -> bool {
        self.reserve("parsed_bytes", length)
            && self.reserve("work", length.saturating_mul(4))
            && self.reserve(
                "allocation_bytes",
                length.saturating_mul(64).saturating_add(256),
            )
    }
    fn parse_error(
        &mut self,
        error: JsonError,
        block: u32,
        start: usize,
        end: usize,
    ) -> Result<bool, ExtractionError> {
        match error {
            JsonError::LimitExceeded {
                limit: LimitKind::Depth,
                ..
            } => {
                self.exhaust("depth");
                Ok(false)
            }
            JsonError::LimitExceeded { .. } => {
                self.exhaust("output_bytes");
                Ok(false)
            }
            JsonError::AllocationFailed => Err(ExtractionError::AllocationFailed),
            JsonError::Codec(error) => Err(error.into()),
            error @ (JsonError::Syntax { .. }
            | JsonError::DuplicateKey { .. }
            | JsonError::UnsafeNumber
            | JsonError::InvalidUtf8 { .. }) => {
                self.diagnostic(error, block, start, end)?;
                Ok(false)
            }
            error => Err(ExtractionError::Json(error)),
        }
    }
    fn diagnostic(
        &mut self,
        error: JsonError,
        block: u32,
        start: usize,
        end: usize,
    ) -> Result<(), ExtractionError> {
        let category = match error {
            JsonError::DuplicateKey { .. } => "duplicate_key",
            JsonError::UnsafeNumber => "unsafe_number",
            _ => "invalid_json",
        };
        if self.reserve("diagnostic_bytes", 128) && self.reserve("allocation_bytes", 256) {
            self.report
                .diagnostics
                .try_reserve(1)
                .map_err(|_| ExtractionError::AllocationFailed)?;
            self.report.diagnostics.push(ExtractionDiagnostic {
                block,
                start,
                end,
                category,
            });
        }
        Ok(())
    }
    pub(super) fn retain(
        &mut self,
        document: JsonDocument,
        source: ExtractionSource,
    ) -> Result<bool, ExtractionError> {
        if self.exhausted() {
            return Ok(false);
        }
        if !self.reserve("work", document.as_bytes().len()) {
            return Ok(false);
        }
        let id = document.digest();
        if !self.reserve(
            "work",
            (usize::BITS - self.ids.len().leading_zeros()).max(1) as usize,
        ) {
            return Ok(false);
        }
        if let Some(index) = self.ids.get(&id).copied() {
            return self.add_source(index, &document, source);
        }
        self.add_candidate(id, document, source)
    }
    fn add_source(
        &mut self,
        index: usize,
        document: &JsonDocument,
        source: ExtractionSource,
    ) -> Result<bool, ExtractionError> {
        if !self.reserve("work", self.report.candidates[index].sources.len()) {
            return Ok(false);
        }
        if self.report.candidates[index].document.as_bytes() != document.as_bytes() {
            return Err(ExtractionError::Policy(McpResultError::Shape(
                "candidate digest collision",
            )));
        }
        if self.report.candidates[index].sources.contains(&source) {
            return Ok(true);
        }
        if !self.reserve("allocation_bytes", 512) || !self.reserve("output_bytes", 256) {
            return Ok(false);
        }
        self.report.candidates[index]
            .sources
            .try_reserve(1)
            .map_err(|_| ExtractionError::AllocationFailed)?;
        self.report.candidates[index].sources.push(source);
        Ok(true)
    }
    fn add_candidate(
        &mut self,
        id: Digest,
        document: JsonDocument,
        source: ExtractionSource,
    ) -> Result<bool, ExtractionError> {
        if self.report.candidates.len() >= self.policy.limits.candidates {
            self.exhaust("candidates");
            return Ok(false);
        }
        if !self.reserve(
            "allocation_bytes",
            document
                .as_bytes()
                .len()
                .saturating_mul(64)
                .saturating_add(1024),
        ) || !self.reserve(
            "output_bytes",
            document
                .as_bytes()
                .len()
                .saturating_mul(8)
                .saturating_add(512),
        ) {
            return Ok(false);
        }
        let index = self.report.candidates.len();
        self.report
            .candidates
            .try_reserve(1)
            .map_err(|_| ExtractionError::AllocationFailed)?;
        self.report.candidates.push(ExtractedCandidate {
            document,
            sources: vec![source],
        });
        self.ids.insert(id, index);
        Ok(true)
    }
}
fn trim_span(text: &str, mut start: usize, mut end: usize) -> (usize, usize) {
    while start < end && matches!(text.as_bytes()[start], b' ' | b'\t' | b'\r' | b'\n') {
        start += 1;
    }
    while end > start && matches!(text.as_bytes()[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
        end -= 1;
    }
    (start, end)
}
