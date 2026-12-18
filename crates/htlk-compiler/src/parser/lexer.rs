//! Bounded lexical analysis with exact decoded literal semantics.
use crate::{
    SourceLocation, SourceSpan,
    diagnostic::{Result, fail},
    executable::{JsonDocument, cbor::Limits},
    parser::ast::Located,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Token {
    Word(String),
    String(String),
    TripleString(String),
    Number(String),
    Regex(String, String),
    Symbol(String),
}

pub(crate) fn lex(
    source: &str,
    location: SourceLocation,
    max_tokens: usize,
    limits: &Limits,
) -> Result<Vec<Located<Token>>> {
    lex_inner(source, location, max_tokens, limits, false)
}

pub(crate) fn check_header(source: &str, location: SourceLocation, limits: &Limits) -> Result<()> {
    let tokens = lex_inner(source, location.clone(), 3, limits, true)?;
    if matches!(tokens.as_slice(),[
        Located{value:Token::Word(name),..},Located{value:Token::Symbol(eq),..},Located{value:Token::String(version),..}
    ] if name=="ir_version" && eq=="=" && version=="0.1")
    {
        Ok(())
    } else {
        let mut e = at("source requires ir_version = \"0.1\"", location, 0, 0);
        e.diagnostics[0].code = "C_VERSION".into();
        Err(e)
    }
}

fn lex_inner(
    source: &str,
    location: SourceLocation,
    max_tokens: usize,
    limits: &Limits,
    header_only: bool,
) -> Result<Vec<Located<Token>>> {
    let mut scanner = Scanner {
        source,
        location,
        limits,
        pos: 0,
        start: 0,
    };
    let mut result = Vec::new();
    while scanner.pos < source.len() {
        scanner.start = scanner.pos;
        if scanner.skip_trivia()? {
            scanner.require_progress(scanner.start)?;
            continue;
        }
        let token = scanner.token()?;
        scanner.require_progress(scanner.start)?;
        if result.len() == max_tokens {
            let mut e = scanner.error("token limit exceeded");
            e.diagnostics[0].code = "C_SOURCE_LIMIT".into();
            return Err(e);
        }
        result.push(Located {
            value: token,
            span: SourceSpan {
                source: scanner.location.clone(),
                start_byte: scanner.start,
                end_byte: scanner.pos,
            },
        });
        if header_only && result.len() == 3 {
            break;
        }
    }
    Ok(result)
}

struct Scanner<'a> {
    source: &'a str,
    location: SourceLocation,
    limits: &'a Limits,
    pos: usize,
    start: usize,
}

impl<'a> Scanner<'a> {
    fn require_progress(&self, previous: usize) -> Result<()> {
        if self.pos <= previous || !self.source.is_char_boundary(self.pos) {
            return Err(self.error("invalid source cursor"));
        }
        Ok(())
    }

    fn error(&self, message: &str) -> crate::CompilationFailure {
        at(message, self.location.clone(), self.start, self.pos)
    }

    fn rest(&self) -> &'a str {
        &self.source[self.pos..]
    }

    fn current(&self) -> &'a str {
        &self.source[self.start..self.pos]
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.rest().chars().next()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn consume(&mut self, test: impl Fn(&u8) -> bool) {
        let count = self.rest().bytes().take_while(test).count();
        self.pos += count;
    }

    fn skip_trivia(&mut self) -> Result<bool> {
        let rest = self.rest();
        if matches!(rest.as_bytes()[0], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        } else if let Some(body) = rest.strip_prefix("--[[") {
            let Some(end) = body.find("]]") else {
                self.pos = self.source.len();
                return Err(self.error("unterminated block comment"));
            };
            self.pos += end + 6;
        } else if rest.starts_with("--") {
            self.pos += rest.find(['\r', '\n']).unwrap_or(rest.len());
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn token(&mut self) -> Result<Token> {
        match self.rest().as_bytes()[0] {
            b'"' => self.string(),
            b'/' => self.regex(),
            b if b.is_ascii_alphabetic() => {
                self.consume(word_byte);
                Ok(Token::Word(self.current().into()))
            },
            b'-' if self
                .rest()
                .as_bytes()
                .get(1)
                .is_some_and(u8::is_ascii_digit) =>
            {
                self.number()
            },
            b'0'..=b'9' => self.number(),
            _ => self.symbol(),
        }
    }

    fn string(&mut self) -> Result<Token> {
        let triple = self.rest().starts_with("\"\"\"");
        let delimiter = if triple {
            "\"\"\""
        } else {
            "\""
        };
        self.pos += delimiter.len();
        let mut encoded = String::from("\"");
        while !self.rest().starts_with(delimiter) {
            let previous = self.pos;
            self.string_char(&mut encoded, triple)?;
            self.require_progress(previous)?;
        }
        self.pos += delimiter.len();
        encoded.push('"');
        let doc = JsonDocument::new(encoded.as_bytes(), self.limits)
            .map_err(|e| self.error(&e.to_string()))?;
        let crate::executable::cbor::Value::Text(s) = doc.value() else {
            unreachable!("quoted JSON string")
        };
        Ok(if triple {
            Token::TripleString(s.clone())
        } else {
            Token::String(s.clone())
        })
    }

    fn string_char(&mut self, encoded: &mut String, triple: bool) -> Result<()> {
        let ch = self
            .bump()
            .ok_or_else(|| self.error("unterminated string"))?;
        match ch {
            '\\' => {
                encoded.push(ch);
                encoded.push(
                    self.bump()
                        .ok_or_else(|| self.error("unterminated escape"))?,
                );
            },
            '\n' if triple => encoded.push_str("\\n"),
            '\r' if triple => encoded.push_str("\\r"),
            // A plain string stops at its first unescaped quote.
            '"' => encoded.push_str("\\\""),
            _ => encoded.push(ch),
        }
        Ok(())
    }

    fn regex(&mut self) -> Result<Token> {
        self.pos += 1;
        let mut pattern = String::new();
        loop {
            let previous = self.pos;
            match self.regex_char()? {
                '/' => break,
                '\\' => {
                    let escaped = self.regex_char()?;
                    if escaped != '/' {
                        pattern.push('\\');
                    }
                    pattern.push(escaped);
                },
                ch => pattern.push(ch),
            }
            self.require_progress(previous)?;
        }
        let start = self.pos;
        self.consume(u8::is_ascii_alphabetic);
        let flags = &self.source[start..self.pos];
        if flags.chars().any(|c| !"ims".contains(c))
            || flags.chars().any(|c| flags.matches(c).count() != 1)
        {
            let mut e = self.error("invalid or repeated regex flag");
            e.diagnostics[0].code = "C_REGEX".into();
            return Err(e);
        }

        Ok(Token::Regex(pattern, flags.into()))
    }

    fn regex_char(&mut self) -> Result<char> {
        match self.bump() {
            None => Err(self.error("unterminated regex")),
            Some('\r' | '\n') => Err(self.error("line ending in regex")),
            Some(ch) => Ok(ch),
        }
    }

    fn number(&mut self) -> Result<Token> {
        if self.rest().starts_with('-') {
            self.pos += 1;
        }
        if self.rest().starts_with('0') {
            self.pos += 1;
        } else {
            self.consume(u8::is_ascii_digit);
        }
        if self.rest().starts_with('.')
            && self
                .rest()
                .as_bytes()
                .get(1)
                .is_some_and(u8::is_ascii_digit)
        {
            self.pos += 1;
            self.consume(u8::is_ascii_digit);
        }
        if self.rest().starts_with(['e', 'E']) {
            self.exponent()?;
        }
        if self.rest().as_bytes().first().is_some_and(word_byte) {
            return Err(self.error("invalid numeric token"));
        }
        Ok(Token::Number(self.current().into()))
    }

    fn exponent(&mut self) -> Result<()> {
        self.pos += 1;
        if self.rest().starts_with(['+', '-']) {
            self.pos += 1;
        }
        let digits = self.pos;
        self.consume(u8::is_ascii_digit);
        if digits == self.pos {
            return Err(self.error("missing exponent"));
        }
        Ok(())
    }

    fn symbol(&mut self) -> Result<Token> {
        if matches!(self.rest().get(..2), Some("==" | "!=" | "<=" | ">=")) {
            self.pos += 2;
        } else if b"{}()[]=,.&@<>".contains(&self.rest().as_bytes()[0]) {
            self.pos += 1;
        } else {
            self.bump();
            return Err(self.error("invalid source character"));
        }
        Ok(Token::Symbol(self.current().into()))
    }
}

fn word_byte(b: &u8) -> bool {
    b.is_ascii_alphanumeric() || *b == b'_'
}

pub(crate) fn at(
    message: &str,
    source: SourceLocation,
    start_byte: usize,
    end_byte: usize,
) -> crate::CompilationFailure {
    let mut error = fail("C_SYNTAX", message);
    error.diagnostics[0].location = crate::DiagnosticLocation::SourceSpan(SourceSpan {
        source,
        start_byte,
        end_byte,
    });
    error
}
