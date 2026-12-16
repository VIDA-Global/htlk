use super::*;
/// Trusted policy-assigned sorted unique opaque label strings. Merely constructing
/// this set grants no authority; untrusted data fields cannot assign labels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecurityLabels(Arc<[String]>);
impl SecurityLabels {
    /// Bounds supplied labels before sorting/deduplicating without Unicode changes.
    ///
    /// # Errors
    /// Returns codec or complete label-array limits.
    pub fn new(mut labels: Vec<String>, limits: &Limits) -> Result<Self, RuntimeRecordError> {
        let mut accounting = RecordAccounting::new(limits)?;
        accounting.collection(labels.len(), 0)?;
        for label in &labels {
            accounting.text(label, 1)?;
        }
        labels.sort();
        labels.dedup();
        Ok(Self(labels.into()))
    }
    /// Borrows canonical decoded UTF-8 order.
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }
    /// Produces the canonical label array.
    ///
    /// # Errors
    /// Returns codec or complete label-array limits.
    pub fn to_value(&self, limits: &Limits) -> Result<Value, RuntimeRecordError> {
        let mut accounting = RecordAccounting::new(limits)?;
        accounting.collection(self.0.len(), 0)?;
        for label in self.0.iter() {
            accounting.text(label, 1)?;
        }
        Ok(Value::Array(
            self.0.iter().cloned().map(Value::Text).collect(),
        ))
    }
    /// Reads canonical persisted labels, rejecting duplicate or unsorted spelling.
    ///
    /// # Errors
    /// Returns malformed labels or complete representation limits.
    pub fn from_value(value: &Value, limits: &Limits) -> Result<Self, RuntimeRecordError> {
        RecordAccounting::new(limits)?.value(value, 0)?;
        let Value::Array(values) = value else {
            return Err(RuntimeRecordError::Manifest);
        };
        let mut labels = Vec::new();
        let mut previous: Option<&str> = None;
        for value in values {
            let Value::Text(label) = value else {
                return Err(RuntimeRecordError::Manifest);
            };
            if previous.is_some_and(|p| p >= label.as_str()) {
                return Err(RuntimeRecordError::Manifest);
            }
            previous = Some(label);
            labels.push(label.clone());
        }
        Ok(Self(labels.into()))
    }
    /// Hashes the label set under the private `htlk.security_labels` 0.1 domain.
    ///
    /// # Errors
    /// Returns complete preimage limits or codec failures.
    pub fn digest(&self, limits: &Limits) -> Result<Digest, RuntimeRecordError> {
        Ok(identity::hash(
            "security_labels",
            &[&self.to_value(limits)?],
            limits,
        )?)
    }
    /// Conservatively unions trusted influence sets, preserving exact spelling.
    ///
    /// # Errors
    /// Returns limits before retaining an oversized union.
    pub fn union(&self, other: &Self, limits: &Limits) -> Result<Self, RuntimeRecordError> {
        let mut accounting = RecordAccounting::new(limits)?;
        let mut result = Vec::new();
        let (mut left, mut right) = (self.0.iter().peekable(), other.0.iter().peekable());
        // Charge each distinct item before copying; final conversion charges the
        // exact array header (whose width may grow with the union).
        while let Some(value) = next_label(&mut left, &mut right) {
            accounting.text(value, 1)?;
            result.push(value.clone());
        }
        Self::new(result, limits)
    }
    /// Combines many immutable sets in one bounded traversal/sort. Each supplied
    /// set header is charged even when empty, preventing input-count amplification.
    /// Clone shares label storage; representation and digests remain unchanged.
    ///
    /// # Errors
    /// Returns aggregate traversal/label limits before copying oversized metadata.
    pub fn combine<'a>(
        sets: impl IntoIterator<Item = &'a Self>,
        limits: &Limits,
    ) -> Result<Self, RuntimeRecordError> {
        let mut accounting = RecordAccounting::new(limits)?;
        let mut labels = Vec::new();
        for set in sets {
            accounting.collection(set.0.len(), 0)?;
            for label in set.0.iter() {
                accounting.text(label, 1)?;
                labels.push(label.clone());
            }
        }
        Self::new(labels, limits)
    }
}

type Labels<'a> = std::iter::Peekable<std::slice::Iter<'a, String>>;
fn next_label<'a>(left: &mut Labels<'a>, right: &mut Labels<'a>) -> Option<&'a String> {
    match (left.peek(), right.peek()) {
        (Some(a), Some(b)) => match a.cmp(b) {
            std::cmp::Ordering::Less => left.next(),
            std::cmp::Ordering::Greater => right.next(),
            std::cmp::Ordering::Equal => {
                right.next();
                left.next()
            }
        },
        (Some(_), None) => left.next(),
        _ => right.next(),
    }
}
