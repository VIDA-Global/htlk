//! Strict value-level checks for open structural records and dynamic selectors.
use super::*;
use InspectionError::InvalidRequest as Invalid;
use cbor::Map;

fn string(value: &Value) -> Result<&str> {
    match value {
        Value::Text(v) => Ok(v),
        _ => Err(Invalid),
    }
}

fn integer(value: &Value) -> Result<i64> {
    match value {
        Value::Integer(v) if *v >= 0 => Ok(*v),
        _ => Err(Invalid),
    }
}

fn record(value: &Value) -> Result<&Map> {
    match value {
        Value::Map(m) => Ok(m),
        _ => Err(Invalid),
    }
}

fn field<'a>(m: &'a Map, key: &str) -> Result<&'a str> {
    string(m.get(key).ok_or(Invalid)?)
}

fn family(name: &str) -> Result<RecordFamily> {
    navigation::FAMILIES
        .iter()
        .copied()
        .find(|f| f.as_str() == name)
        .ok_or(Invalid)
}

impl Read<'_> {
    pub(super) fn string(&self, name: &str) -> Result<&str> {
        string(self.inputs.get(name).ok_or(Invalid)?)
    }

    pub(super) fn run(&self, id: &str) -> Result<RunId> {
        RunId::new(id.into(), self.limits).map_err(|_| Invalid)
    }

    pub(super) fn token(&self, key: &str) -> Result<Option<&[u8]>> {
        match self.inputs.get(key) {
            Some(Value::Bytes(bytes)) => Ok(Some(bytes)),
            None => Ok(None),
            _ => Err(Invalid),
        }
    }

    pub(super) fn reference(&self) -> Result<Reference> {
        Reference::decode(self.token("reference")?.ok_or(Invalid)?, self.limits)
    }

    async fn position(&self, value: &Value) -> Result<StorePosition> {
        let m = record(value)?;
        if m.len() != 2 {
            return Err(Invalid);
        }
        self.service
            .resolve_position(
                field(m, "namespace")?,
                integer(m.get("number").ok_or(Invalid)?)?,
            )
            .await
    }

    pub(super) async fn optional_position(&self, key: &str) -> Result<Option<StorePosition>> {
        match self.inputs.get(key) {
            Some(v) => self.position(v).await.map(Some),
            None => Ok(None),
        }
    }

    pub(super) async fn pin(&self) -> Result<Snapshot> {
        let m = record(self.inputs.get("snapshot").ok_or(Invalid)?)?;
        if m.len() != 2 {
            return Err(Invalid);
        }
        let run = self.run(field(m, "run_id")?)?;
        let at = self.position(m.get("position").ok_or(Invalid)?).await?;
        self.service
            .open_snapshot(self.context, RunSelector::Id(run), Some(&at))
            .await
    }

    pub(super) fn page_size(&self) -> Result<usize> {
        let n = self
            .inputs
            .get("page_size")
            .map(integer)
            .transpose()?
            .unwrap_or(1);
        let n = usize::try_from(n).map_err(|_| Invalid)?;
        self.service.limit(n)?;
        Ok(n)
    }

    pub(super) fn page_request(&self) -> Result<PageRequest> {
        Ok(PageRequest {
            limit: self.page_size()?,
            cursor: self
                .token("cursor")?
                .map(|v| Cursor::decode(v, self.limits))
                .transpose()?,
        })
    }

    pub(super) fn byte_bound(&self) -> Result<usize> {
        let n = integer(self.inputs.get("max_bytes").ok_or(Invalid)?)?;
        let n = usize::try_from(n).map_err(|_| Invalid)?;
        if n == 0 || n > self.service.original_bytes || n > self.limits.max_document_bytes {
            return Err(Invalid);
        }
        Ok(n)
    }

    pub(super) fn filter(&self) -> Result<InspectionRunFilter> {
        let status = self
            .inputs
            .get("status")
            .map(|v| {
                let name = string(v)?;
                [
                    RunStatus::Running,
                    RunStatus::Succeeded,
                    RunStatus::Cancelled,
                    RunStatus::Failed,
                ]
                .into_iter()
                .find(|s| s.as_str() == name)
                .ok_or(Invalid)
            })
            .transpose()?;
        let filter = InspectionRunFilter {
            run_id: self
                .inputs
                .get("run_id")
                .map(|v| self.run(string(v)?))
                .transpose()?,
            status,
            fingerprint: self
                .inputs
                .get("fingerprint")
                .map(|v| string(v)?.parse().map_err(|_| Invalid))
                .transpose()?,
            since_ms: self.inputs.get("since_ms").map(integer).transpose()?,
            until_ms: self.inputs.get("until_ms").map(integer).transpose()?,
        };
        if matches!((filter.since_ms,filter.until_ms),(Some(a),Some(b)) if a>b) {
            return Err(Invalid);
        }
        Ok(filter)
    }

    pub(super) fn kind(&self) -> Result<EntityKind> {
        Ok(match self.string("kind")? {
            "run" => EntityKind::Run,
            "graph" => EntityKind::Graph,
            "definitions" => EntityKind::Definitions,
            "events" => EntityKind::Events,
            name => EntityKind::Records(family(name)?),
        })
    }

    pub(super) fn relation_kind(&self) -> Result<RelationKind> {
        let name = self.string("relation")?;
        tokens::RELATIONS
            .iter()
            .find_map(|(k, n)| (*n == name).then_some(*k))
            .ok_or(Invalid)
    }

    pub(super) fn identity(&self) -> Result<EntityId> {
        let m = record(self.inputs.get("entity").ok_or(Invalid)?)?;
        match (field(m, "kind")?, m.len()) {
            ("run", 1) => Ok(EntityId::Run),
            ("record", 3) => Self::record_identity(m),
            ("event", 2) => Self::event_identity(m),
            (kind, _) => Self::definition(m, kind),
        }
    }

    fn definition(m: &Map, kind: &str) -> Result<EntityId> {
        let executable = field(m, "executable")?.parse().map_err(|_| Invalid)?;
        if (kind, m.len()) == ("graph", 2) {
            return Ok(EntityId::Graph(executable));
        }
        let scope = field(m, "scope")?.parse().map_err(|_| Invalid)?;
        if (kind, m.len()) == ("scope_definition", 3) {
            return Ok(EntityId::ScopeDefinition { executable, scope });
        }
        Self::member(m, kind, executable, scope)
    }

    fn member(m: &Map, kind: &str, executable: Digest, scope: Digest) -> Result<EntityId> {
        let id = field(m, "id")?.parse().map_err(|_| Invalid)?;
        match (kind, m.len()) {
            ("node_definition", 4) => Ok(EntityId::NodeDefinition {
                executable,
                scope,
                node: id,
            }),
            ("edge_definition", 4) => Ok(EntityId::EdgeDefinition {
                executable,
                scope,
                edge: id,
            }),
            _ => Err(Invalid),
        }
    }

    fn record_identity(m: &Map) -> Result<EntityId> {
        Ok(EntityId::Record(RecordKey {
            family: family(field(m, "family")?)?,
            id: field(m, "id")?.into(),
        }))
    }

    fn event_identity(m: &Map) -> Result<EntityId> {
        let sequence = integer(m.get("sequence").ok_or(Invalid)?)?;
        if sequence == 0 {
            return Err(Invalid);
        }
        Ok(EntityId::Event(sequence))
    }
}
