//! Charge matches in source order, giving structured content priority in unique mode.
use super::*;

impl State<'_> {
    pub(super) fn select(
        &mut self,
        schemas: Option<&NativeSchemas>,
    ) -> Result<(), ExtractionError> {
        let mut selected = None;
        let mut count = 0;
        for index in 0..self.report.candidates.len() {
            if !self.charge_match(index) {
                return Ok(());
            }
            if matches!(self.policy.selection, CandidateSelection::Unique)
                && self.report.candidates[index]
                    .sources
                    .contains(&ExtractionSource::StructuredContent)
            {
                self.report.selected = Some(index);
                self.report.status = ExtractionStatus::Selected;
                return Ok(());
            }
            if self.matches(index, schemas)? {
                selected = Some(index);
                count += 1;
            }
        }
        self.finish_selection(selected, count);
        Ok(())
    }

    fn finish_selection(&mut self, selected: Option<usize>, count: usize) {
        self.report.status = match count {
            0 => ExtractionStatus::None,
            1 => ExtractionStatus::Selected,
            _ => ExtractionStatus::Ambiguous,
        };
        self.report.selected = if count == 1 {
            selected
        } else {
            None
        };
    }

    fn charge_match(&mut self, index: usize) -> bool {
        if !self.reserve(
            "work",
            self.report.candidates[index]
                .sources
                .len()
                .saturating_add(1),
        ) {
            return false;
        }
        if matches!(self.policy.selection, CandidateSelection::Schema(_))
            && !self.reserve(
                "work",
                self.report.candidates[index]
                    .document
                    .as_bytes()
                    .len()
                    .saturating_mul(4),
            )
        {
            return false;
        }
        true
    }

    fn matches(
        &self,
        index: usize,
        schemas: Option<&NativeSchemas>,
    ) -> Result<bool, ExtractionError> {
        let candidate = &self.report.candidates[index];
        let matches = match &self.policy.selection {
CandidateSelection::Unique=>true,
                CandidateSelection::Candidate(id) => *id == format!("candidate_{index}"),
                CandidateSelection::Block(block) => candidate.sources.iter().any(|source| matches!(source, ExtractionSource::Text { block: origin, .. } if origin == block)),
                CandidateSelection::Schema(schema) => schemas.ok_or(ExtractionError::SchemaUnavailable)?
                    .validate_schema_document(schema, &candidate.document, self.codec).map_err(ExtractionError::Schema)?,
            };
        Ok(matches)
    }
}
