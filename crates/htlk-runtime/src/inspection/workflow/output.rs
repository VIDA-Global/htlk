//! Native result records; only opaque token and canonical content fields use bytes.
use super::*;

type Fields = Vec<(&'static str, Value)>;

pub(super) fn text(s: impl ToString) -> Value {
    Value::Text(s.to_string())
}

pub(super) fn object(fields: Fields) -> Result<Value> {
    cbor::Map::try_from_entries(fields.into_iter().map(|(k, v)| (k.into(), v)))
        .map(Value::Map)
        .map_err(|_| InspectionError::Limit)
}

pub(super) fn position(p: &StorePosition) -> Result<Value> {
    object(vec![
        ("namespace", text(p.namespace())),
        ("number", Value::Integer(p.number())),
    ])
}

pub(super) fn snapshot(s: &Snapshot) -> Result<Value> {
    object(vec![
        ("position", position(s.position())?),
        ("run_id", text(s.run_id())),
    ])
}

pub(super) fn unavailable(reason: UnavailableReason) -> Result<Value> {
    let status = match reason {
        UnavailableReason::Expired => "expired",
        UnavailableReason::NotRetained => "not_retained",
        UnavailableReason::TooLarge => "too_large",
    };
    object(vec![("availability", text(status))])
}

fn selector(id: &EntityId) -> Result<Value> {
    let mut fields = vec![];
    let kind = match id {
        EntityId::Run => "run",
        EntityId::Event(n) => {
            fields.push(("sequence", Value::Integer(*n)));
            "event"
        },
        EntityId::Graph(g) => {
            fields.push(("executable", text(g)));
            "graph"
        },
        EntityId::Record(k) => {
            fields.extend([("family", text(k.family.as_str())), ("id", text(&k.id))]);
            "record"
        },
        EntityId::ScopeDefinition { executable, scope } => {
            fields.extend([("executable", text(executable)), ("scope", text(scope))]);
            "scope_definition"
        },
        EntityId::NodeDefinition { executable, scope, node } => {
            fields.extend([
                ("executable", text(executable)),
                ("scope", text(scope)),
                ("id", text(node)),
            ]);
            "node_definition"
        },
        EntityId::EdgeDefinition { executable, scope, edge } => {
            fields.extend([
                ("executable", text(executable)),
                ("scope", text(scope)),
                ("id", text(edge)),
            ]);
            "edge_definition"
        },
    };
    fields.push(("kind", text(kind)));
    object(fields)
}

impl Read<'_> {
    fn protected(&mut self, protection: &Protection) -> Result<Value> {
        *self.influence = self
            .influence
            .union(&protection.labels, self.limits)
            .map_err(|_| InspectionError::Limit)?;
        self.encoded(&tokens::protection_value(protection, self.limits)?)
    }

    fn encoded(&self, value: &Value) -> Result<Value> {
        cbor::encode(value, self.limits)
            .map(Value::Bytes)
            .map_err(|_| InspectionError::Limit)
    }

    pub(super) fn available(&mut self, data: Vec<u8>, protection: &Protection) -> Result<Value> {
        object(vec![
            ("availability", text("available")),
            ("data", Value::Bytes(data)),
            ("protection", self.protected(protection)?),
        ])
    }

    pub(super) fn page<T>(
        &mut self,
        page: Page<T>,
        convert: fn(&mut Self, T) -> Result<Value>,
    ) -> Result<Value> {
        let items = page
            .items
            .into_iter()
            .map(|i| convert(self, i))
            .collect::<Result<_>>()?;
        let mut fields = vec![
            ("position", position(&page.position)?),
            ("items", Value::Array(items)),
        ];
        if let Some(cursor) = page.next {
            fields.push(("next", Value::Bytes(cursor.encode(self.limits)?)));
        }
        object(fields)
    }

    pub(super) fn summary(&mut self, run: RunSummary) -> Result<Value> {
        object(vec![
            ("run_id", text(run.reference.run_id())),
            ("status", text(run.status.as_str())),
            (
                "reference",
                Value::Bytes(run.reference.encode(self.limits)?),
            ),
        ])
    }

    pub(super) fn relation(&mut self, r: Relation) -> Result<Value> {
        object(vec![
            ("relation", text(tokens::relation_name(r.kind)?)),
            ("source", Value::Bytes(r.source.encode(self.limits)?)),
            ("target", Value::Bytes(r.target.encode(self.limits)?)),
        ])
    }

    pub(super) fn history(&mut self, h: HistoryEntry) -> Result<Value> {
        object(vec![
            ("reference", Value::Bytes(h.reference.encode(self.limits)?)),
            ("sequence", Value::Integer(h.sequence)),
            ("timestamp_ms", Value::Integer(h.timestamp_ms)),
            ("event", text(tokens::event_name(h.event))),
            ("protection", self.protected(&h.protection)?),
        ])
    }

    pub(super) fn entity(&mut self, i: EntityInspection) -> Result<Value> {
        let mut fields = vec![
            ("reference", Value::Bytes(i.reference.encode(self.limits)?)),
            ("entity", selector(i.reference.entity())?),
            ("protection", self.protected(&i.protection)?),
        ];
        Self::counters(&mut fields, &i)?;
        if let Some(d) = &i.definition {
            let definition = object(vec![
                ("executable", text(d.executable)),
                ("digest", d.digest.map_or(Value::Null, text)),
                ("definition", selector(&d.definition)?),
                ("canonical_path", text(&d.canonical_path)),
            ])?;
            fields.push(("definition", self.encoded(&definition)?));
        }
        if let Some(site) = i.scope_use {
            let site = match site {
                htlk_analyzer::ScopeUse::Root => vec![text("root")],
                htlk_analyzer::ScopeUse::Node { scope, node } => {
                    vec![text("node"), text(scope), text(node)]
                },
            };
            fields.push(("scope_use", self.encoded(&Value::Array(site))?));
        }
        fields.extend(
            [
                ("run_status", i.run_status.map(|s| text(s.as_str()))),
                ("status", i.status.map(text)),
                ("event", i.event.map(|e| text(tokens::event_name(e)))),
                ("sequence", i.sequence.map(Value::Integer)),
                ("revision", i.revision.map(Value::Integer)),
                ("final_record", i.final_record.map(Value::Bool)),
                ("expired_at_ms", i.expired_at_ms.map(Value::Integer)),
            ]
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v))),
        );
        object(fields)
    }

    fn counters(fields: &mut Fields, i: &EntityInspection) -> Result<()> {
        for (k, v) in [
            ("iteration", i.iteration),
            ("extension_number", i.extension_number),
            ("attempt_number", i.attempt_number),
            ("generation", i.generation),
            ("deadline_ms", i.deadline_ms),
        ] {
            if let Some(n) = v {
                fields.push((
                    k,
                    Value::Integer(n.try_into().map_err(|_| InspectionError::Limit)?),
                ));
            }
        }
        Ok(())
    }
}
