use super::*;
/// Frozen declared-port entry. Pending is deliberately unrepresentable here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestEntry {
    /// Accepted artifact plus separately retained content/label facts.
    Value {
        /// Accepted provenance identity, retained in the manifest but not its hash.
        artifact_id: ArtifactId,
        /// Typed source content, independent of artifact provenance.
        content_digest: ValueDigest,
        /// Trusted artifact labels; control influence is retained separately.
        security_labels: SecurityLabels,
    },
    /// Settled legitimate absence, distinct from a present null artifact.
    Absent,
}

/// An immutable complete admitted input inventory. The coordinator must establish
/// that referenced artifacts are accepted, authorized, unchanged and type-valid
/// before constructing this representation. No API mutates/refreezes its entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputManifest {
    entries: Vec<(Identifier, ManifestEntry)>,
    influence: SecurityLabels,
    input_hash: Digest,
}
impl InputManifest {
    /// Checks exact declared coverage and presence and freezes the content hash.
    /// Optional absence must be explicitly supplied. Required absence belongs to
    /// admission's skipped result and cannot create an admitted manifest.
    ///
    /// # Errors
    /// Returns duplicate/unknown/missing ports, required absence, codec/type limits.
    pub fn freeze(
        ports: &PortTable,
        mut entries: Vec<(Identifier, ManifestEntry)>,
        influence: SecurityLabels,
        limits: &Limits,
    ) -> Result<Self, RuntimeRecordError> {
        // Bound retained metadata before sorting, including artifact IDs and labels.
        let mut accounting = account_entries(&entries, limits)?;
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        if entries.len() != ports.len() {
            return Err(RuntimeRecordError::Manifest);
        }
        let influence = SecurityLabels::combine(
            std::iter::once(&influence).chain(entries.iter().filter_map(
                |(_, entry)| match entry {
                    ManifestEntry::Value {
                        security_labels, ..
                    } => Some(security_labels),
                    ManifestEntry::Absent => None,
                },
            )),
            limits,
        )?;
        let inventory = inventory(ports, &entries, limits, &mut accounting)?;
        let influence_digest = Value::Text(influence.digest(limits)?.to_string());
        let input_hash = identity::hash(
            "input",
            &[&Value::Array(inventory), &influence_digest],
            limits,
        )?;
        Ok(Self {
            entries,
            influence,
            input_hash,
        })
    }
    /// Iterates every declared port in decoded UTF-8 order.
    pub fn entries(&self) -> impl ExactSizeIterator<Item = (&Identifier, &ManifestEntry)> {
        self.entries.iter().map(|(name, entry)| (name, entry))
    }
    /// Frozen input and guard control influence, including absence decisions.
    pub fn influence_labels(&self) -> &SecurityLabels {
        &self.influence
    }
    /// Content-equivalence hash; it grants no authorization or cache reuse.
    pub const fn input_hash(&self) -> Digest {
        self.input_hash
    }
    /// Encodes the specified port-to-value/absence inventory. Content and label
    /// metadata are deliberately separate from the logical manifest entry shape.
    ///
    /// # Errors
    /// Returns complete manifest representation limits.
    pub fn to_value(&self, limits: &Limits) -> Result<Value, RuntimeRecordError> {
        let mut accounting = RecordAccounting::new(limits)?;
        accounting.collection(self.entries.len(), 0)?;
        let mut entries = Vec::new();
        for (name, entry) in &self.entries {
            accounting.text(name.as_str(), 1)?;
            let value = entry_value(entry, false, limits)?;
            accounting.value(&value, 1)?;
            entries.push((name.to_string(), value));
        }
        Ok(Value::Map(Map::try_from_entries(entries)?))
    }
    /// Encodes a private version-0.1 input checkpoint with content/label facts and
    /// the frozen hash. Logical manifest entries remain available via `to_value`.
    ///
    /// # Errors
    /// Returns complete checkpoint limits or codec failures.
    pub fn encode(&self, limits: &Limits) -> Result<Vec<u8>, RuntimeRecordError> {
        let mut accounting = self.header(limits)?;
        let influence = self.influence.to_value(limits)?;
        accounting.value(&influence, 1)?;
        let entries = self.encode_entries(limits, &mut accounting)?;
        let record = Value::Map(Map::try_from_entries([
            ("record_version".into(), Value::Text("0.1".into())),
            (
                "input_hash".into(),
                Value::Text(self.input_hash.to_string()),
            ),
            ("influence_labels".into(), influence),
            (
                "entries".into(),
                Value::Map(Map::try_from_entries(entries)?),
            ),
        ])?);
        Ok(cbor::encode(&record, limits)?)
    }
    fn header<'a>(&self, limits: &'a Limits) -> Result<RecordAccounting<'a>, RuntimeRecordError> {
        let mut accounting = RecordAccounting::new(limits)?;
        accounting.collection(4, 0)?;
        for text in [
            "record_version",
            "0.1",
            "input_hash",
            &self.input_hash.to_string(),
        ] {
            accounting.text(text, 1)?;
        }
        accounting.text("influence_labels", 1)?;
        Ok(accounting)
    }
    fn encode_entries(
        &self,
        limits: &Limits,
        accounting: &mut RecordAccounting<'_>,
    ) -> Result<Vec<(String, Value)>, RuntimeRecordError> {
        accounting.text("entries", 1)?;
        accounting.collection(self.entries.len(), 1)?;
        let mut entries = Vec::new();
        for (name, entry) in &self.entries {
            accounting.text(name.as_str(), 2)?;
            let value = entry_value(entry, true, limits)?;
            accounting.value(&value, 2)?;
            entries.push((name.to_string(), value));
        }
        Ok(entries)
    }
    /// Restores a checkpoint against authoritative port declarations and recomputes
    /// its hash. Persisted bytes do not prove artifact authorization or integrity.
    ///
    /// # Errors
    /// Returns malformed/noncanonical/wrong-version records, changed hash or limits.
    pub fn decode(
        bytes: &[u8],
        ports: &PortTable,
        limits: &Limits,
    ) -> Result<Self, RuntimeRecordError> {
        let Value::Map(record) = cbor::decode(bytes, limits)? else {
            return Err(RuntimeRecordError::Manifest);
        };
        if record.len() != 4 || record.get("record_version") != Some(&Value::Text("0.1".into())) {
            return Err(RuntimeRecordError::Manifest);
        }
        let (parsed, influence, expected) = parse_record(&record, limits)?;
        let expected_influence = influence.clone();
        let restored = Self::freeze(ports, parsed, influence, limits)?;
        if restored.input_hash != expected || restored.influence != expected_influence {
            return Err(RuntimeRecordError::Integrity);
        }
        Ok(restored)
    }
}

type Entries = Vec<(Identifier, ManifestEntry)>;
fn parse_record(
    record: &Map,
    limits: &Limits,
) -> Result<(Entries, SecurityLabels, Digest), RuntimeRecordError> {
    let (Some(Value::Map(entries)), Some(influence), Some(Value::Text(expected))) = (
        record.get("entries"),
        record.get("influence_labels"),
        record.get("input_hash"),
    ) else {
        return Err(RuntimeRecordError::Manifest);
    };
    let influence = SecurityLabels::from_value(influence, limits)?;
    let mut parsed = Vec::new();
    for (name, value) in entries.iter() {
        let entry = parse_entry(value, limits)?;
        parsed.push((
            name.parse().map_err(|_| RuntimeRecordError::Manifest)?,
            entry,
        ));
    }
    let expected: Digest = expected.parse().map_err(|_| RuntimeRecordError::Manifest)?;
    Ok((parsed, influence, expected))
}
fn parse_entry(value: &Value, limits: &Limits) -> Result<ManifestEntry, RuntimeRecordError> {
    let Value::Map(fields) = value else {
        return Err(RuntimeRecordError::Manifest);
    };
    let entry = match fields.get("state") {
        Some(Value::Text(state)) if state == "absent" && fields.len() == 1 => ManifestEntry::Absent,
        Some(Value::Text(state)) if state == "value" && fields.len() == 4 => {
            parse_value(fields, limits)?
        }
        _ => return Err(RuntimeRecordError::Manifest),
    };
    Ok(entry)
}
fn parse_value(fields: &Map, limits: &Limits) -> Result<ManifestEntry, RuntimeRecordError> {
    let (Some(Value::Text(artifact)), Some(Value::Text(content)), Some(labels)) = (
        fields.get("artifact_id"),
        fields.get("content_digest"),
        fields.get("security_labels"),
    ) else {
        return Err(RuntimeRecordError::Manifest);
    };
    Ok(ManifestEntry::Value {
        artifact_id: artifact.parse().map_err(|_| RuntimeRecordError::Manifest)?,
        content_digest: content.parse().map_err(|_| RuntimeRecordError::Manifest)?,
        security_labels: SecurityLabels::from_value(labels, limits)?,
    })
}
fn account_entries<'a>(
    entries: &[(Identifier, ManifestEntry)],
    limits: &'a Limits,
) -> Result<RecordAccounting<'a>, RuntimeRecordError> {
    let mut accounting = RecordAccounting::new(limits)?;
    accounting.collection(entries.len(), 0)?;
    for (name, entry) in entries {
        accounting.collection(2, 1)?;
        accounting.text(name.as_str(), 2)?;
        accounting.value(&entry_value(entry, true, limits)?, 2)?;
    }
    Ok(accounting)
}
fn inventory(
    ports: &PortTable,
    entries: &[(Identifier, ManifestEntry)],
    limits: &Limits,
    accounting: &mut RecordAccounting<'_>,
) -> Result<Vec<Value>, RuntimeRecordError> {
    let mut inventory = Vec::new();
    for ((name, entry), (declared, port)) in entries.iter().zip(ports.iter()) {
        if name != declared || (port.required() && matches!(entry, ManifestEntry::Absent)) {
            return Err(RuntimeRecordError::Manifest);
        }
        let mut fields = vec![
            ("name".into(), Value::Text(name.to_string())),
            (
                "port".into(),
                port.to_value(htlk_executable::TypeContext::Value, limits)?,
            ),
        ];
        if let ManifestEntry::Value {
            content_digest,
            security_labels,
            ..
        } = entry
        {
            fields.push(("state".into(), Value::Text("value".into())));
            fields.push((
                "content_digest".into(),
                Value::Text(content_digest.to_string()),
            ));
            fields.push((
                "label_digest".into(),
                Value::Text(security_labels.digest(limits)?.to_string()),
            ));
        } else {
            fields.push(("state".into(), Value::Text("absent".into())));
        }
        let value = Value::Map(Map::try_from_entries(fields)?);
        // Bound the aggregate hash inventory as it is built.
        accounting.value(&value, 1)?;
        inventory.push(value);
    }
    Ok(inventory)
}
fn entry_value(
    entry: &ManifestEntry,
    metadata: bool,
    limits: &Limits,
) -> Result<Value, RuntimeRecordError> {
    let fields = match entry {
        ManifestEntry::Value {
            artifact_id,
            content_digest,
            security_labels,
        } => {
            let mut fields = vec![
                ("state".into(), Value::Text("value".into())),
                ("artifact_id".into(), Value::Text(artifact_id.to_string())),
            ];
            if metadata {
                fields.push((
                    "content_digest".into(),
                    Value::Text(content_digest.to_string()),
                ));
                fields.push(("security_labels".into(), security_labels.to_value(limits)?));
            }
            fields
        }
        ManifestEntry::Absent => vec![("state".into(), Value::Text("absent".into()))],
    };
    let value = Value::Map(Map::try_from_entries(fields)?);
    RecordAccounting::new(limits)?.value(&value, 0)?;
    Ok(value)
}
