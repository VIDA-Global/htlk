//! Recursive-descent source parser. All recursive entries enforce a finite depth.
pub(crate) mod ast;
mod block;
mod expression;
pub(crate) mod lexer;
#[cfg(test)]
mod tests;
mod types;
use crate::{
    SourceLocation, SourceSpan,
    diagnostic::{Result, fail},
    executable::{
        BinaryOperator as Op, PathStep, ScalarLiteral,
        cbor::{FiniteFloat, Limits},
    },
    input::catalogs::CatalogKind,
    parser::ast::*,
    parser::lexer::{Token, at},
};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn parse(
    source: &str,
    location: SourceLocation,
    max_tokens: usize,
    max_depth: usize,
    limits: &Limits,
) -> Result<Module> {
    let tokens = lexer::lex(source, location.clone(), max_tokens, limits)?;
    let mut p = Parser {
        tokens,
        pos: 0,
        location,
        len: source.len(),
        depth: 0,
        max_depth,
    };
    p.expect("ir_version")?;
    p.expect("=")?;
    if p.string()? != "0.1" {
        let mut e = p.error("unsupported source version");
        e.diagnostics[0].code = "C_VERSION".into();
        return Err(e);
    }
    let mut imports = vec![];
    while p.is("import") {
        imports.push(p.import()?);
    }
    let mut declarations = vec![];
    while p.pos < p.tokens.len() {
        declarations.push(p.declaration()?);
    }
    Ok(Module {
        tokens: p.tokens.len(),
        imports,
        declarations,
    })
}
struct Parser {
    tokens: Vec<Located<Token>>,
    pos: usize,
    location: SourceLocation,
    len: usize,
    depth: usize,
    max_depth: usize,
}
impl Parser {
    fn import(&mut self) -> Result<Located<(String, String)>> {
        let start = self.span();
        self.pos += 1;
        let alias = self.identifier()?;
        self.expect("from")?;
        Ok(Located {
            value: (alias, self.string()?),
            span: self.finish(start),
        })
    }
    fn span(&self) -> SourceSpan {
        self.tokens
            .get(self.pos)
            .map(|t| t.span.clone())
            .unwrap_or(SourceSpan {
                source: self.location.clone(),
                start_byte: self.len,
                end_byte: self.len,
            })
    }
    fn finish(&self, mut s: SourceSpan) -> SourceSpan {
        s.end_byte = self
            .tokens
            .get(self.pos.saturating_sub(1))
            .map_or(s.end_byte, |t| t.span.end_byte);
        s
    }
    fn error(&self, m: &str) -> crate::CompilationFailure {
        let s = self.span();
        at(m, s.source, s.start_byte, s.end_byte)
    }
    fn duplicate(&self, m: &str) -> crate::CompilationFailure {
        let mut e = self.error(m);
        e.diagnostics[0].code = "C_DUPLICATE".into();
        e
    }
    fn is(&self, s: &str) -> bool {
        matches!(self.tokens.get(self.pos).map(|t|&t.value),Some(Token::Word(w)|Token::Symbol(w)) if w==s)
    }
    fn eat(&mut self, s: &str) -> bool {
        if self.is(s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, s: &str) -> Result<()> {
        if self.eat(s) {
            Ok(())
        } else {
            Err(self.error(&format!("expected {s}")))
        }
    }
    fn word(&mut self) -> Result<String> {
        if let Some(Located {
            value: Token::Word(s),
            ..
        }) = self.tokens.get(self.pos)
        {
            let s = s.clone();
            self.pos += 1;
            Ok(s)
        } else {
            Err(self.error("expected name"))
        }
    }
    fn identifier(&mut self) -> Result<String> {
        let span = self.span();
        let s = self.word()?;
        s.parse::<crate::executable::Identifier>().map_err(|_| {
            at(
                "invalid identifier",
                span.source,
                span.start_byte,
                span.end_byte,
            )
        })?;
        Ok(s)
    }
    fn name(&mut self) -> Result<String> {
        let mut s = self.word()?;
        self.dotted_parts(Self::word, |part| {
            s.push('.');
            s.push_str(&part);
        })?;
        Ok(s)
    }
    fn dotted_parts(
        &mut self,
        read: fn(&mut Self) -> Result<String>,
        mut append: impl FnMut(String),
    ) -> Result<()> {
        // Each suffix consumes a separator and a name before growing the result.
        while self.is(".") {
            let start = self.pos;
            self.expect(".")?;
            let part = read(self)?;
            if self.pos <= start {
                return Err(self.error("expected name after dot"));
            }
            append(part);
        }
        Ok(())
    }
    fn string(&mut self) -> Result<String> {
        if let Some(Located {
            value: Token::String(s),
            ..
        }) = self.tokens.get(self.pos)
        {
            let s = s.clone();
            self.pos += 1;
            Ok(s)
        } else {
            Err(self.error("expected string literal"))
        }
    }
    fn integer(&mut self) -> Result<i64> {
        if let Some(Located {
            value: Token::Number(s),
            ..
        }) = self.tokens.get(self.pos)
        {
            let n = s
                .parse()
                .map_err(|_| self.error("expected signed-i64 integer"))?;
            self.pos += 1;
            Ok(n)
        } else {
            Err(self.error("expected integer"))
        }
    }
    fn template(&mut self) -> Result<String> {
        if let Some(Located {
            value: Token::TripleString(s),
            ..
        }) = self.tokens.get(self.pos)
        {
            let s = s.clone();
            self.pos += 1;
            Ok(s)
        } else {
            self.string()
        }
    }
    fn key(&mut self) -> Result<String> {
        if matches!(
            self.tokens.get(self.pos).map(|t| &t.value),
            Some(Token::String(_))
        ) {
            self.string()
        } else {
            self.identifier()
        }
    }
    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > self.max_depth {
            Err(fail("C_SOURCE_LIMIT", "frontend nesting limit exceeded"))
        } else {
            Ok(())
        }
    }

    /// Comma-separated items with an optional trailing comma.
    fn sequence<T>(
        &mut self,
        end: &str,
        mut item: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<Vec<T>> {
        let mut items = Vec::new();
        while !self.eat(end) {
            items.push(item(self)?);
            if self.eat(end) {
                break;
            }
            self.expect(",")?;
        }
        Ok(items)
    }
    fn declaration(&mut self) -> Result<Decl> {
        let start = self.span();
        let exported = self.eat("export");
        let kind = self.word()?;
        let name = self.name()?;
        let value = self.declaration_kind(&kind)?;
        if exported
            && matches!(
                value,
                DeclKind::Library(..) | DeclKind::Standard(..) | DeclKind::Graph(..)
            )
        {
            return Err(self.error("only type, prompt and task can be exported"));
        }
        Ok(Decl {
            name,
            exported,
            kind: value,
            span: self.finish(start),
        })
    }
    fn declaration_kind(&mut self, kind: &str) -> Result<DeclKind> {
        match kind {
            "type" => {
                self.expect("=")?;
                self.ty().map(DeclKind::Type)
            }
            "prompt" => self.prompt(),
            "predicate_library" => self.library("predicates"),
            "function_library" => self.library("functions"),
            "task" => self.block("scope").map(DeclKind::Task),
            "graph" => self.block("scope").map(DeclKind::Graph),
            _ => Err(self.error("expected declaration")),
        }
    }
    fn prompt(&mut self) -> Result<DeclKind> {
        let params = if self.eat("(") {
            Some(self.sequence(")", |p| {
                let name = p.identifier()?;
                p.expect("=")?;
                Ok((name, p.ty()?))
            })?)
        } else {
            None
        };
        self.expect("=")?;
        Ok(DeclKind::Prompt(params, self.template()?))
    }
    fn library(&mut self, namespace: &str) -> Result<DeclKind> {
        let id = self.library_target(namespace)?;
        let mut m = self.library_members()?;
        let version = m
            .remove("version")
            .ok_or_else(|| self.error("missing library version"))?;
        let digest = m
            .remove("digest")
            .ok_or_else(|| self.error("missing library digest"))?;
        Ok(match id {
            Some(id) => DeclKind::Library(id, version, digest),
            None => DeclKind::Standard(version, digest),
        })
    }
    fn library_target(&mut self, namespace: &str) -> Result<Option<String>> {
        for token in ["=", namespace, "."] {
            self.expect(token)?;
        }
        let standard = namespace == "functions" && self.eat("standard");
        if !standard {
            self.expect("library")?;
        }
        self.expect("(")?;
        let id = (!standard).then(|| self.string()).transpose()?;
        self.expect(")")?;
        self.expect("{")?;
        Ok(id)
    }
    fn library_members(&mut self) -> Result<BTreeMap<String, String>> {
        let mut m = BTreeMap::new();
        while !self.eat("}") {
            let k = self.word()?;
            self.expect("=")?;
            let v = self.string()?;
            if !matches!(k.as_str(), "version" | "digest") || m.insert(k, v).is_some() {
                return Err(self.error("unknown or duplicate library member"));
            }
        }
        Ok(m)
    }
}
