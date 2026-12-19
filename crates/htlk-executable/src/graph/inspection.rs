//! Closed inspection vocabulary and structural contracts shared by both ingress paths.
use super::{GraphRecordError, Identifier, Limits, Port, PortTable};
use crate::{BuiltinType, TypeContext, ValueType, ValueTypeKind};

/// A statically selected, non-repeatable runtime observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InspectionQuery {
    /// Discover visible runs.
    ListRuns,
    /// Pin the actual executing run.
    OpenCaller,
    /// Pin an explicitly selected run.
    OpenSnapshot,
    /// Capture a fresh pin.
    RefreshSnapshot,
    /// Enumerate one entity category.
    ListEntities,
    /// Look up an exact typed identity.
    Select,
    /// Inspect a reference at a supplied pin.
    InspectEntity,
    /// Traverse one relationship category.
    FollowRelations,
    /// Obtain explicitly authorized payload or artifact content.
    ReadContent,
    /// Read a decoded artifact with the node's declared result type.
    ReadArtifact,
    /// Obtain verified stored artifact bytes.
    ReadOriginalArtifact,
    /// Read one pinned history page.
    ReadHistory,
    /// Read one independent change page.
    ReadChanges,
    /// Restore the original snapshot and inspect a reference.
    ResolveReference,
}

type Result<T> = std::result::Result<T, GraphRecordError>;
type Fields = Vec<(&'static str, Port)>;

impl InspectionQuery {
    const NAMES: &[(Self, &'static str)] = &[
        (Self::ListRuns, "list_runs"),
        (Self::OpenCaller, "open_caller"),
        (Self::OpenSnapshot, "open_snapshot"),
        (Self::RefreshSnapshot, "refresh_snapshot"),
        (Self::ListEntities, "list_entities"),
        (Self::Select, "select"),
        (Self::InspectEntity, "inspect_entity"),
        (Self::FollowRelations, "follow_relations"),
        (Self::ReadContent, "read_content"),
        (Self::ReadArtifact, "read_artifact"),
        (Self::ReadOriginalArtifact, "read_original_artifact"),
        (Self::ReadHistory, "read_history"),
        (Self::ReadChanges, "read_changes"),
        (Self::ResolveReference, "resolve_reference"),
    ];

    /// Recognizes only canonical executable names.
    pub fn parse(name: &str) -> Option<Self> {
        Self::NAMES
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(q, _)| *q)
    }

    /// Stable wire name.
    pub fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(q, _)| *q == self)
            .expect("complete query inventory")
            .1
    }

    /// Derives exact input and output port tables without runtime state.
    ///
    /// # Errors
    /// Returns a graph error if the contract exceeds codec limits or a decoded
    /// artifact needs an explicit type via [`Self::artifact_ports`].
    pub fn ports(self, limits: &Limits) -> Result<(PortTable, PortTable)> {
        let contract = Contract(limits);
        let (inputs, output) = contract.query(self)?;
        contract.ports(inputs, output)
    }

    /// Derives the ports of `inspect.read_content(T)` for the checked value T.
    /// A type annotation cannot change the stored artifact or grant access.
    ///
    /// # Errors
    /// Returns invalid value types or codec/resource failures.
    pub fn artifact_ports(data: ValueType, limits: &Limits) -> Result<(PortTable, PortTable)> {
        let contract = Contract(limits);
        let (inputs, output) = contract.content(Self::ReadArtifact, required(data))?;
        contract.ports(inputs, output)
    }

    pub(super) fn expected_ports(
        self,
        outputs: &PortTable,
        limits: &Limits,
    ) -> Result<(PortTable, PortTable)> {
        if self != Self::ReadArtifact {
            return self.ports(limits);
        }
        let invalid = GraphRecordError::InvalidPorts("typed inspection result");
        let Some(ValueTypeKind::Record(fields)) =
            outputs.get("value").map(|p| p.value_type().kind())
        else {
            return Err(invalid);
        };
        let (_, data) = fields
            .iter()
            .find(|(name, _)| name == "data")
            .ok_or(invalid)?;
        Self::artifact_ports(data.value_type().clone(), limits)
    }
}

impl Contract<'_> {
    fn ports(&self, inputs: Fields, output: Port) -> Result<(PortTable, PortTable)> {
        Ok((self.table(inputs)?, self.table(vec![("value", output)])?))
    }
}

struct Contract<'a>(&'a Limits);

fn required(ty: ValueType) -> Port {
    Port::new(ty, true)
}

fn optional(port: Port) -> Port {
    Port::new(port.value_type().clone(), false)
}

fn string() -> Port {
    required(ValueType::builtin(BuiltinType::String))
}

fn integer() -> Port {
    required(ValueType::builtin(BuiltinType::Integer))
}

fn bytes() -> Port {
    required(ValueType::builtin(BuiltinType::Bytes))
}

impl Contract<'_> {
    fn table(&self, fields: Fields) -> Result<PortTable> {
        let entries = fields
            .into_iter()
            .map(|(k, p)| Ok((Identifier::new(k.into())?, p)))
            .collect::<Result<_>>()?;
        PortTable::new(entries, self.0)
    }

    fn record(&self, fields: Fields) -> Result<Port> {
        let fields = fields.into_iter().map(|(k, p)| (k.into(), p)).collect();
        Ok(required(ValueType::new(
            ValueTypeKind::Record(fields),
            TypeContext::Value,
            self.0,
        )?))
    }

    fn position(&self) -> Result<Port> {
        self.record(vec![("namespace", string()), ("number", integer())])
    }

    fn snapshot(&self) -> Result<Port> {
        self.record(vec![("run_id", string()), ("position", self.position()?)])
    }

    fn selector(&self) -> Result<Port> {
        self.record(vec![
            ("kind", string()),
            ("family", optional(string())),
            ("id", optional(string())),
            ("sequence", optional(integer())),
            ("executable", optional(string())),
            ("scope", optional(string())),
        ])
    }

    fn entity(&self) -> Result<Port> {
        let mut fields = vec![
            ("reference", bytes()),
            ("entity", self.selector()?),
            ("protection", bytes()),
            (
                "final_record",
                optional(required(ValueType::builtin(BuiltinType::Boolean))),
            ),
            ("definition", optional(bytes())),
            ("scope_use", optional(bytes())),
        ];
        for key in ["run_status", "status", "event"] {
            fields.push((key, optional(string())));
        }
        for key in [
            "sequence",
            "revision",
            "iteration",
            "extension_number",
            "expired_at_ms",
            "attempt_number",
            "generation",
            "deadline_ms",
        ] {
            fields.push((key, optional(integer())));
        }
        self.record(fields)
    }

    fn query(&self, q: InspectionQuery) -> Result<(Fields, Port)> {
        use InspectionQuery as Q;
        let snapshot = self.snapshot()?;
        let at = ("at", optional(self.position()?));
        Ok(match q {
            Q::OpenCaller => (vec![at], snapshot),
            Q::OpenSnapshot => (vec![("run_id", string()), at], snapshot),
            Q::RefreshSnapshot => (vec![("snapshot", snapshot.clone())], snapshot),
            Q::ReadContent | Q::ReadOriginalArtifact => return self.content(q, bytes()),
            Q::ReadArtifact => return Err(GraphRecordError::InvalidPorts("missing artifact type")),
            _ => return self.navigation(q),
        })
    }

    fn navigation(&self, q: InspectionQuery) -> Result<(Fields, Port)> {
        use InspectionQuery as Q;
        let pin = ("snapshot", self.snapshot()?);
        let reference = ("reference", bytes());
        Ok(match q {
            Q::Select => (vec![pin, ("entity", self.selector()?)], self.entity()?),
            Q::InspectEntity => (vec![pin, reference], self.entity()?),
            Q::ResolveReference => (
                vec![reference],
                self.record(vec![pin, ("entity", self.entity()?)])?,
            ),
            _ => return self.page(q),
        })
    }

    fn content(&self, q: InspectionQuery, data: Port) -> Result<(Fields, Port)> {
        let pin = ("snapshot", self.snapshot()?);
        let reference = ("reference", bytes());
        let mut inputs = vec![pin, reference, ("max_bytes", integer())];
        if q == InspectionQuery::ReadContent {
            inputs.push(("kind", string()));
        }
        Ok((
            inputs,
            self.record(vec![
                ("availability", string()),
                ("data", optional(data)),
                ("protection", optional(bytes())),
            ])?,
        ))
    }

    fn page_item(&self, q: InspectionQuery) -> Result<(Fields, Port)> {
        use InspectionQuery as Q;
        let pin = ("snapshot", self.snapshot()?);
        Ok(match q {
            Q::ListRuns => (
                vec![
                    ("run_id", optional(string())),
                    ("status", optional(string())),
                    ("fingerprint", optional(string())),
                    ("since_ms", optional(integer())),
                    ("until_ms", optional(integer())),
                ],
                self.record(vec![
                    ("run_id", string()),
                    ("reference", bytes()),
                    ("status", string()),
                ])?,
            ),
            Q::ListEntities => (vec![pin, ("kind", string())], self.entity()?),
            Q::FollowRelations => (
                vec![pin, ("reference", bytes()), ("relation", string())],
                self.record(vec![
                    ("source", bytes()),
                    ("target", bytes()),
                    ("relation", string()),
                ])?,
            ),
            _ => return self.journal_item(q),
        })
    }

    fn journal_item(&self, q: InspectionQuery) -> Result<(Fields, Port)> {
        use InspectionQuery as Q;
        let pin = ("snapshot", self.snapshot()?);
        Ok(match q {
            Q::ReadHistory => (
                vec![pin, ("reference", optional(bytes()))],
                self.record(vec![
                    ("reference", bytes()),
                    ("sequence", integer()),
                    ("timestamp_ms", integer()),
                    ("event", string()),
                    ("protection", bytes()),
                ])?,
            ),
            Q::ReadChanges => (
                vec![("through", optional(self.position()?))],
                self.record(vec![
                    ("reference", bytes()),
                    ("position", self.position()?),
                    ("cursor", integer()),
                    ("sequence", integer()),
                ])?,
            ),
            _ => return Err(GraphRecordError::UnknownOperation),
        })
    }

    fn page(&self, q: InspectionQuery) -> Result<(Fields, Port)> {
        let (mut inputs, item) = self.page_item(q)?;
        let changes = q == InspectionQuery::ReadChanges;
        inputs.push(("page_size", optional(integer())));
        inputs.push((
            if changes {
                "after"
            } else {
                "cursor"
            },
            optional(bytes()),
        ));
        let items = ValueType::new(
            ValueTypeKind::List(Box::new(item.value_type().clone())),
            TypeContext::Value,
            self.0,
        )?;
        Ok((
            inputs,
            self.record(vec![
                ("position", self.position()?),
                ("items", required(items)),
                (
                    "next",
                    if changes {
                        bytes()
                    } else {
                        optional(bytes())
                    },
                ),
            ])?,
        ))
    }
}
