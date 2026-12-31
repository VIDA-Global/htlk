//! Source resolution and canonical record construction. Shared analysis owns typing.
mod budget;
mod document;
mod expression;
mod mcp;
mod node;
mod prompt;
mod provenance;
mod scope;
#[cfg(test)]
mod tests;
mod types;
use crate::executable::{
    cbor::{Limits, Map, Value},
    digest::Digest,
};
use crate::{
    Compiler, Diagnostic, DiagnosticLocation, MCPCatalogInputs, SourceMapEntry,
    diagnostic::{Result, fail},
    executable::*,
    input::catalogs::CatalogKind,
    parser::ast::*,
};
use budget::FrontendBudget;
use std::collections::{BTreeMap, BTreeSet};

const RESERVED: &[&str] = &[
    "inputs",
    "outputs",
    "carried",
    "next",
    "length",
    "present",
    "status",
    "error",
    "render",
    "mcp",
    "predicates",
];

pub(crate) fn identifier(s: &str) -> Result<Identifier> {
    s.parse().map_err(|e| fail("C_NAME", e))
}

fn local_name(s: &str) -> Result<()> {
    identifier(s)?;
    if RESERVED.contains(&s) {
        return Err(fail("C_NAME", "reserved name"));
    }
    Ok(())
}

fn value_name(s: &str) -> Result<()> {
    for part in s.split('.') {
        identifier(part)?;
    }
    local_name(s.split('.').next().unwrap_or(""))
}

fn type_name(s: &str) -> Result<()> {
    let mut parts = s.rsplitn(2, '.');
    let last = parts.next().unwrap_or("");
    if !last.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        || !last.bytes().all(|c| c.is_ascii_alphanumeric())
    {
        return Err(fail("C_NAME", "invalid type declaration name"));
    }
    if let Some(prefix) = parts.next() {
        value_name(prefix)?;
    }
    if builtin(last).is_some() {
        return Err(fail("C_NAME", "built-in type cannot be redeclared"));
    }
    Ok(())
}

fn builtin(s: &str) -> Option<BuiltinType> {
    Some(match s {
        "string" | "text" => BuiltinType::String,
        "integer" => BuiltinType::Integer,
        "float" => BuiltinType::Float,
        "boolean" => BuiltinType::Boolean,
        "null" => BuiltinType::Null,
        "bytes" => BuiltinType::Bytes,
        "json" => BuiltinType::Json,
        "regex" => BuiltinType::Regex,
        _ => return result_type(s),
    })
}

fn result_type(s: &str) -> Option<BuiltinType> {
    Some(match s {
        "McpResourceResult" => BuiltinType::McpResourceResult,
        "McpPromptResult" => BuiltinType::McpPromptResult,
        "McpToolResult" => BuiltinType::McpToolResult,
        "Error" => BuiltinType::Error,
        _ => return None,
    })
}

pub(crate) fn located(
    mut e: crate::CompilationFailure,
    span: &crate::SourceSpan,
) -> crate::CompilationFailure {
    for d in &mut e.diagnostics {
        if matches!(&d.location,DiagnosticLocation::CanonicalRecordPath(p) if p.is_empty()) {
            d.location = DiagnosticLocation::SourceSpan(span.clone());
        }
    }
    e
}

pub(crate) struct Session<'a> {
    pub compiler: &'a Compiler,
    pub catalogs: &'a MCPCatalogInputs,
    pub modules: Vec<Module>,
    pub imports: Vec<BTreeMap<String, usize>>,
    pub symbols: Vec<BTreeMap<String, Decl>>,
    types: BTreeMap<(usize, String), ValueType>,
    prompts: BTreeMap<(usize, String), Digest>,
    tasks: BTreeMap<(usize, String), Digest>,
    active: BTreeSet<(usize, String)>,
    pub pool: DocumentFields,
    pub source_map: Vec<SourceMapEntry>,
    pub documentation: BTreeMap<String, String>,
    pub diagnostics: Vec<Diagnostic>,
    analysis: crate::analyzer::AnalysisSession,
    budget: FrontendBudget<'a>,
    diagnostic_bytes: usize,
}

impl<'a> Session<'a> {
    pub fn new(
        compiler: &'a Compiler,
        catalogs: &'a MCPCatalogInputs,
        modules: Vec<Module>,
        imports: Vec<BTreeMap<String, usize>>,
    ) -> Result<Self> {
        catalogs.check_limits(&compiler.config.limits)?;
        let mut symbols = vec![];
        for (i, m) in modules.iter().enumerate() {
            symbols.push(Self::module_symbols(m, &imports[i])?);
        }
        let mut pool = DocumentFields::new(
            "compiler.validation".into(),
            compiler.config.profile.clone(),
            Digest::from_bytes([0; 32]),
        );
        pool.documents.insert(
            compiler.config.policy.digest(),
            compiler.config.policy.document().clone(),
        );
        Ok(Self {
            compiler,
            catalogs,
            modules,
            imports,
            symbols,
            types: BTreeMap::new(),
            prompts: BTreeMap::new(),
            tasks: BTreeMap::new(),
            active: BTreeSet::new(),
            pool,
            source_map: vec![],
            documentation: BTreeMap::new(),
            diagnostics: Vec::new(),
            analysis: crate::analyzer::AnalysisSession::new(
                compiler.config.schema_options,
                &compiler.config.limits,
            ),
            budget: FrontendBudget::new(&compiler.config.frontend),
            diagnostic_bytes: 0,
        })
    }

    fn module_symbols(
        m: &Module,
        imports: &BTreeMap<String, usize>,
    ) -> Result<BTreeMap<String, Decl>> {
        let mut names = BTreeMap::new();
        for d in &m.declarations {
            let checked = match &d.kind {
                DeclKind::Type(_) => type_name(&d.name),
                DeclKind::Library(..) | DeclKind::Standard(..) => local_name(&d.name),
                _ => value_name(&d.name),
            };
            checked.map_err(|e| located(e, &d.span))?;
            if let Some(previous) = names.insert(d.name.clone(), d.clone()) {
                return Err(located(
                    crate::diagnostic::related(
                        "C_DUPLICATE",
                        "duplicate declaration",
                        &previous.span,
                    ),
                    &d.span,
                ));
            }
        }
        for alias in imports.keys() {
            local_name(alias)?;
            if names
                .keys()
                .any(|n| n.split('.').next() == Some(alias.as_str()))
            {
                return Err(fail(
                    "C_IMPORT",
                    "import shadows local declaration namespace",
                ));
            }
        }
        Ok(names)
    }

    fn l(&self) -> &Limits {
        &self.compiler.config.limits
    }

    fn charge(&mut self) -> Result<()> {
        self.charge_amount(1)
    }

    fn charge_amount(&mut self, amount: usize) -> Result<()> {
        self.budget.charge(amount)
    }

    fn account(&mut self, bytes: usize) -> Result<()> {
        self.budget.account(bytes)
    }

    fn report_limit(&mut self) -> Result<()> {
        self.charge_amount(
            self.source_map
                .len()
                .saturating_add(self.documentation.len()),
        )?;
        let bytes = self
            .diagnostic_bytes
            .saturating_add(crate::diagnostic::provenance_bytes(
                &self.source_map,
                &self.documentation,
            ));
        if bytes > self.compiler.config.frontend.max_report_bytes {
            return Err(fail(
                "C_SOURCE_LIMIT",
                "compiler provenance/report limit exceeded",
            ));
        }
        Ok(())
    }

    fn enter(&mut self) -> Result<()> {
        self.budget.enter()
    }

    fn resolve(&self, module: usize, name: &str) -> Result<(usize, Decl)> {
        if let Some((alias, rest)) = name.split_once('.')
            && let Some(target) = self.imports[module].get(alias)
        {
            let d = self.symbols[*target]
                .get(rest)
                .ok_or_else(|| fail("C_NAME", format!("unknown imported declaration {name}")))?;
            if !d.exported {
                return Err(crate::diagnostic::related(
                    "C_VISIBILITY",
                    &format!("private imported declaration {name}"),
                    &d.span,
                ));
            }
            return Ok((*target, d.clone()));
        }
        self.symbols[module]
            .get(name)
            .cloned()
            .map(|d| (module, d))
            .ok_or_else(|| fail("C_NAME", format!("unknown declaration {name}")))
    }

    pub fn check_all(&mut self) -> Result<()> {
        for module in 0..self.modules.len() {
            let declarations = self.modules[module].declarations.clone();
            for d in declarations {
                self.charge()?;
                let result = self.check_declaration(module, &d);
                result.map_err(|e| self.source_error(located(e, &d.span)))?;
                self.report_limit()?;
            }
        }
        Ok(())
    }

    fn check_declaration(&mut self, module: usize, d: &Decl) -> Result<()> {
        match &d.kind {
            DeclKind::Type(t) => self.ty(module, t).map(|_| ()),
            DeclKind::Prompt(..) => self.prompt(module, &d.name).map(|_| ()),
            DeclKind::Library(..) => self.library(module, &d.name).map(|_| ()),
            DeclKind::Standard(..) => self.standard(module, &d.name),
            DeclKind::Task(_) | DeclKind::Graph(_) => {
                let id = self.scope_decl(module, &d.name)?;
                let doc = self.document("compiler.validation", id)?;
                let out =
                    self.compiler
                        .compile_checked(doc, self.catalogs, Some(&mut self.analysis))?;
                self.collect_diagnostics(out.diagnostics)
            },
        }
    }

    fn collect_diagnostics(&mut self, diagnostics: Vec<Diagnostic>) -> Result<()> {
        for diagnostic in diagnostics {
            self.charge_amount(self.diagnostics.len().saturating_add(1))?;
            if self.diagnostics.contains(&diagnostic) {
                continue;
            }
            self.diagnostic_bytes = self
                .diagnostic_bytes
                .saturating_add(crate::diagnostic::diagnostic_size(&diagnostic));
            self.report_limit()?;
            self.diagnostics.push(diagnostic);
        }
        Ok(())
    }

    fn standard(&self, module: usize, alias: &str) -> Result<()> {
        let (_, d) = self.resolve(module, alias)?;
        let DeclKind::Standard(version, pin) = d.kind else {
            return Err(fail("C_NAME", "expected standard bundle alias"));
        };
        let digest: Digest = pin.parse().map_err(crate::diagnostic::library)?;
        if version != "1" || self.compiler.standard_bundle_digest() != Some(digest) {
            return Err(fail(
                "C_LIBRARY",
                "standard bundle selection does not match linked registry",
            ));
        }
        Ok(())
    }

    fn library(&mut self, module: usize, alias: &str) -> Result<Library> {
        let (_, d) = self.resolve(module, alias)?;
        let DeclKind::Library(id, version, pin) = d.kind else {
            return Err(fail("C_NAME", "expected library alias"));
        };
        let digest: Digest = pin.parse().map_err(crate::diagnostic::library)?;
        let library = self
            .compiler
            .config
            .libraries
            .get(&digest)
            .filter(|l| l.library_id() == id && l.version() == version)
            .ok_or_else(|| {
                fail(
                    "C_LIBRARY",
                    "library selection does not match linked registry",
                )
            })?
            .clone();
        self.pool.libraries.insert(digest, library.clone());
        Ok(library)
    }

    fn condition(&mut self, m: usize, e: Option<&Expr>) -> Result<Expression> {
        match e {
            Some(e) => self.expr(m, e),
            None => Ok(Expression::literal(ScalarLiteral::Boolean(true))),
        }
    }

    fn limits(&self, b: &Block) -> Result<ExecutionLimits> {
        let values = b
            .limits
            .iter()
            .flat_map(|m| m.iter())
            .map(|(n, v)| (n.clone(), Value::Integer(*v)));
        let value = Value::Map(Map::try_from_entries(values).map_err(crate::diagnostic::policy)?);
        ExecutionLimits::from_value(&value, self.l()).map_err(crate::diagnostic::policy)
    }

    pub fn scope_decl(&mut self, module: usize, name: &str) -> Result<Digest> {
        self.enter()?;
        let result = self.scope_decl_inner(module, name);
        self.budget.leave();
        result
    }

    fn scope_decl_inner(&mut self, module: usize, name: &str) -> Result<Digest> {
        let (m, d) = self.resolve(module, name)?;
        let key = (m, d.name.clone());
        if let Some(id) = self.tasks.get(&key) {
            return Ok(*id);
        }
        if !self.active.insert(key.clone()) {
            return Err(located(
                fail("C_DEPENDENCY_CYCLE", "task containment cycle"),
                &d.span,
            ));
        }
        let block = match &d.kind {
            DeclKind::Task(b) | DeclKind::Graph(b) => b,
            _ => return Err(fail("C_NAME", "expected task declaration")),
        };
        let id = self.scope(m, block, None)?;
        self.active.remove(&key);
        self.tasks.insert(key, id);
        let path = format!("/scopes/{id}");
        self.source_map.push(SourceMapEntry {
            canonical_path: path.clone(),
            span: d.span.clone(),
            declaration_name: Some(d.name),
        });
        if let Some(description) = &block.description {
            self.documentation.insert(path, description.clone());
        }
        Ok(id)
    }

    pub fn source_error(&self, mut e: crate::CompilationFailure) -> crate::CompilationFailure {
        for d in &mut e.diagnostics {
            self.remap_diagnostic(d);
        }
        e
    }

    pub(crate) fn remap_diagnostic(&self, diagnostic: &mut Diagnostic) {
        for location in
            std::iter::once(&mut diagnostic.location).chain(&mut diagnostic.related_locations)
        {
            let DiagnosticLocation::CanonicalRecordPath(path) = location else {
                continue;
            };
            if let Some(entry) = self
                .source_map
                .iter()
                .filter(|e| {
                    *path == e.canonical_path
                        || path
                            .strip_prefix(&e.canonical_path)
                            .is_some_and(|s| s.starts_with('/'))
                })
                .max_by_key(|e| e.canonical_path.len())
            {
                *location = DiagnosticLocation::SourceSpan(entry.span.clone());
            }
        }
    }

    pub fn finish(&mut self, module: usize) -> Result<crate::CompilationSuccess> {
        let graphs = self.modules[module]
            .declarations
            .iter()
            .filter(|d| matches!(d.kind, DeclKind::Graph(_)))
            .cloned()
            .collect::<Vec<_>>();
        if graphs.len() != 1 {
            return Err(fail(
                "C_SCOPE",
                "entry source must contain exactly one graph",
            ));
        }
        self.check_all()?;
        let root = self.scope_decl(module, &graphs[0].name)?;
        let doc = self.document(&graphs[0].name, root)?;
        let mut success = self
            .compiler
            .compile_checked(doc, self.catalogs, Some(&mut self.analysis))
            .map_err(|e| self.source_error(e))?;
        for d in &mut success.diagnostics {
            self.remap_diagnostic(d);
        }
        let value = success
            .canonical_document
            .to_value(self.l())
            .map_err(crate::diagnostic::serialization)?;
        success.source_map = self
            .source_map
            .iter()
            .filter(|e| {
                JsonPointer::new(&e.canonical_path, self.l())
                    .is_ok_and(|p| p.resolve_value(&value).is_ok())
            })
            .cloned()
            .collect();
        success.source_map.sort_by(|a, b| {
            a.canonical_path
                .cmp(&b.canonical_path)
                .then(a.span.cmp(&b.span))
        });
        success.source_map.dedup();
        success.documentation = self
            .documentation
            .iter()
            .filter(|(p, _)| {
                JsonPointer::new(p, self.l()).is_ok_and(|p| p.resolve_value(&value).is_ok())
            })
            .map(|(p, d)| (p.clone(), d.clone()))
            .collect();
        success
            .diagnostics
            .extend(self.diagnostics.iter().cloned().map(|mut d| {
                self.remap_diagnostic(&mut d);
                d
            }));
        crate::diagnostic::sort(&mut success.diagnostics);
        let bytes =
            crate::diagnostic::provenance_bytes(&success.source_map, &success.documentation)
                .saturating_add(crate::diagnostic::diagnostic_bytes(&success.diagnostics));
        if bytes > self.compiler.config.frontend.max_report_bytes {
            return Err(fail("C_SOURCE_LIMIT", "compiler report limit exceeded"));
        }
        Ok(success)
    }
}

fn one_port(name: &str, t: ValueType, l: &Limits) -> Result<PortTable> {
    PortTable::new(vec![(identifier(name)?, Port::new(t, true))], l).map_err(|e| fail("C_TYPE", e))
}

fn type_error(e: TypeError) -> crate::CompilationFailure {
    let code = match &e {
        TypeError::DuplicateEnumMember => "C_DUPLICATE",
        TypeError::Codec(e) if matches!(e.kind(), cbor::ErrorKind::DuplicateMapKey) => {
            "C_DUPLICATE"
        },
        _ => "C_TYPE",
    };
    fail(code, e)
}

fn expression_error(e: ExpressionError) -> crate::CompilationFailure {
    let code = match &e {
        ExpressionError::DuplicateField => "C_DUPLICATE",
        ExpressionError::InvalidRegexFlags => "C_REGEX",
        ExpressionError::InvalidTemplateParameter | ExpressionError::TemplateParameterMismatch => {
            "C_PROMPT"
        },
        ExpressionError::Codec(e) if matches!(e.kind(), cbor::ErrorKind::DuplicateMapKey) => {
            "C_DUPLICATE"
        },
        _ => "C_TYPE",
    };
    fail(code, e)
}

fn graph_error(e: GraphRecordError) -> crate::CompilationFailure {
    match e {
        GraphRecordError::Type(e) => type_error(e),
        GraphRecordError::Expression(e) => expression_error(e),
        GraphRecordError::DuplicateId(_) => fail("C_DUPLICATE", e),
        GraphRecordError::InvalidBound("max_iterations") => fail("C_LOOP", e),
        GraphRecordError::Options(_) => fail("C_POLICY", e),
        GraphRecordError::Codec(ref c) if matches!(c.kind(), cbor::ErrorKind::DuplicateMapKey) => {
            fail("C_DUPLICATE", e)
        },
        _ => fail("C_SCOPE", e),
    }
}

fn literal_value(e: &Expr) -> Result<Value> {
    match &e.value {
        ExprKind::Literal(l) => Ok(match l {
            ScalarLiteral::String(s) => Value::Text(s.clone()),
            ScalarLiteral::Integer(n) => Value::Integer(*n),
            _ => return Err(fail("C_MCP", "invalid retry value")),
        }),
        ExprKind::List(es) => Ok(Value::Array(
            es.iter().map(literal_value).collect::<Result<_>>()?,
        )),
        _ => Err(fail("C_MCP", "retry members must be literal values")),
    }
}

impl Compiler {
    /// Compiles one complete standalone source string. Imports require a bundle.
    ///
    /// # Errors
    /// Returns source, resolution, catalog, semantic, limit or output diagnostics.
    pub fn compile_source(
        &self,
        source: &str,
        catalogs: &MCPCatalogInputs,
    ) -> Result<crate::CompilationSuccess> {
        if source.len() > self.config.frontend.max_source_bytes {
            return Err(fail("C_SOURCE_LIMIT", "source byte limit exceeded"));
        }
        let module = crate::parser::parse(
            source,
            crate::SourceLocation::Inline,
            self.config.frontend.max_tokens,
            self.config.frontend.max_depth,
            &self.config.limits,
        )?;
        if !module.imports.is_empty() {
            return Err(fail("C_IMPORT", "standalone source cannot import modules"));
        }
        let mut session = Session::new(self, catalogs, vec![module], vec![BTreeMap::new()])?;
        session.finish(0)
    }
}
