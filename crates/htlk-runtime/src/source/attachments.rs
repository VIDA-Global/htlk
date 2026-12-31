//! Apply current source grants before decoding a report or copying annotations.
use super::*;

impl Runtime {
    /// Attaches source diagnostics to an already registered graph without changing
    /// its envelope/fingerprint, producer trust, execution records or error values.
    ///
    /// # Errors
    /// Returns policy, invalid pointer/span/report, unknown graph or integrity errors.
    pub async fn attach_source(
        &self,
        context: &HostContext,
        fingerprint: Digest,
        source: &SourceSidecar,
    ) -> Result<Digest, RuntimeError> {
        self.attach_source_with_labels(context, fingerprint, source, &SecurityLabels::default())
            .await
    }

    async fn attach_source_with_labels(
        &self,
        context: &HostContext,
        fingerprint: Digest,
        source: &SourceSidecar,
        inherited: &SecurityLabels,
    ) -> Result<Digest, RuntimeError> {
        let encoded = source.to_value(&self.config.limits)?;
        let labels = self
            .policy
            .source_labels(context, fingerprint, source)?
            .union(inherited, &self.config.limits)?;
        self.policy.authorize(
            context,
            Authorization::AttachSource {
                fingerprint,
                source,
                labels: &labels,
            },
        )?;
        self.check_targets(fingerprint, source).await?;
        let payload = object([
            ("kind", Value::Text("htlk.source-map".into())),
            ("version", Value::Text("0.1".into())),
            ("fingerprint", Value::Text(fingerprint.to_string())),
            ("attached_by", Value::Text(context.principal().into())),
            ("labels", labels.to_value(&self.config.limits)?),
            ("source", encoded),
        ])?;
        self.publish_source(fingerprint, payload).await
    }

    async fn publish_source(
        &self,
        fingerprint: Digest,
        payload: Value,
    ) -> Result<Digest, RuntimeError> {
        let id = hash_bytes(&cbor::encode(&payload, &self.config.limits)?);
        self.registrations()?
            .attach_provenance(fingerprint, id, &payload)
            .await?;
        Ok(id)
    }

    async fn check_targets(
        &self,
        fingerprint: Digest,
        source: &SourceSidecar,
    ) -> Result<(), RuntimeError> {
        let (_, document) = self.registered_document(fingerprint).await?;
        let wire = document
            .to_value(&self.config.limits)
            .map_err(RuntimeError::invalid_input)?;
        for entry in &source.entries {
            entry
                .canonical_path
                .resolve_value(&wire)
                .map_err(RuntimeError::invalid_input)?;
        }
        Ok(())
    }

    /// Inspects a bounded source page under current graph/source grants. Historical
    /// source reports do not require loading their original native implementations.
    ///
    /// # Errors
    /// Returns graph denial, invalid bounds/cursor, malformed metadata or storage errors.
    pub async fn inspect_sources(
        &self,
        context: &HostContext,
        fingerprint: Digest,
        after: Option<Digest>,
        page_size: usize,
    ) -> Result<SourcePage, RuntimeError> {
        self.policy
            .authorize(context, Authorization::InspectGraph { fingerprint })?;
        let records = self
            .registrations()?
            .provenance(fingerprint, after, page_size)
            .await?;
        let next = records.last().map(|(id, _)| *id);
        let mut sources = Vec::new();
        for (id, value) in records {
            if let Some(source) = self.visible_source(context, fingerprint, id, &value)? {
                sources.push(source);
            }
        }
        Ok(SourcePage { sources, next })
    }

    fn visible_source(
        &self,
        context: &HostContext,
        fingerprint: Digest,
        id: Digest,
        value: &Value,
    ) -> Result<Option<SourceAttachment>, RuntimeError> {
        let Some(fields) = source_fields(value, fingerprint)? else {
            return Ok(None);
        };
        let labels = SecurityLabels::from_value(field(fields, "labels")?, &self.config.limits)?;
        if self
            .policy
            .authorize(
                context,
                Authorization::ReadSource {
                    fingerprint,
                    provenance: id,
                    labels: &labels,
                },
            )
            .is_err()
        {
            return Ok(None);
        }
        Ok(Some(SourceAttachment {
            id,
            attached_by: text(field(fields, "attached_by")?)?.into(),
            labels,
            sidecar: SourceSidecar::from_value(field(fields, "source")?, &self.config.limits)?,
        }))
    }

    /// Carries authorized source annotations for byte-identical canonical targets
    /// into another registered graph, preserving their original protection. Changed
    /// roots/ports are excluded; hosts explicitly attach generated wrapper markers.
    ///
    /// # Errors
    /// Returns graph/source denial, target mismatch, bounds or storage failures.
    pub async fn inherit_sources(
        &self,
        context: &HostContext,
        from: Digest,
        to: Digest,
    ) -> Result<Vec<Digest>, RuntimeError> {
        self.policy
            .authorize(context, Authorization::InspectGraph { fingerprint: from })?;
        self.policy
            .authorize(context, Authorization::InspectGraph { fingerprint: to })?;
        if from == to {
            self.registered_document(from).await?;
            return Ok(vec![]);
        }
        let (_, old) = self.registered_document(from).await?;
        let (_, new) = self.registered_document(to).await?;
        let old = old
            .to_value(&self.config.limits)
            .map_err(RuntimeError::corrupt)?;
        let new = new
            .to_value(&self.config.limits)
            .map_err(RuntimeError::corrupt)?;
        self.copy_sources(context, from, to, &old, &new).await
    }

    async fn copy_sources(
        &self,
        context: &HostContext,
        from: Digest,
        to: Digest,
        old: &Value,
        new: &Value,
    ) -> Result<Vec<Digest>, RuntimeError> {
        let mut after = None;
        let mut ids = Vec::new();
        let mut accounting = RecordAccounting::new(&self.config.limits)?;
        let page_size = self.registrations()?.config().max_page_size;
        loop {
            let page = self
                .inspect_sources(context, from, after, page_size)
                .await?;
            for attachment in page.sources {
                let mut sidecar = attachment.sidecar;
                sidecar.entries.retain(|entry| unchanged(entry, old, new));
                if !sidecar.entries.is_empty() {
                    let id = self
                        .attach_source_with_labels(context, to, &sidecar, &attachment.labels)
                        .await?;
                    accounting
                        .text(&id.to_string(), 0)
                        .map_err(RuntimeError::invalid_input)?;
                    ids.push(id);
                }
            }
            if page.next.is_none() {
                break;
            }
            after = page.next;
        }
        Ok(ids)
    }
}

fn unchanged(entry: &SourceEntry, old: &Value, new: &Value) -> bool {
    match (
        entry.canonical_path.resolve_value(old),
        entry.canonical_path.resolve_value(new),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn source_fields(value: &Value, fingerprint: Digest) -> Result<Option<&Map>, RuntimeError> {
    let Value::Map(fields) = value else {
        return Ok(None);
    };
    if fields.get("kind") != Some(&Value::Text("htlk.source-map".into())) {
        return Ok(None);
    }
    if fields.get("version") != Some(&Value::Text("0.1".into()))
        || fields.get("fingerprint") != Some(&Value::Text(fingerprint.to_string()))
    {
        return Err(corrupt());
    }
    Ok(Some(fields))
}
