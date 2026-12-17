//! Lexical contracts for exact source spans and unvisited module headers.
use super::lexer::{Token, check_header, lex};
use crate::{DiagnosticLocation, SourceLocation, SourceSpan, executable::cbor::Limits};
mod grammar;

#[test]
fn spans_count_authored_utf8_bytes_including_escapes_and_excluding_trivia() {
    let prefix = "-- café\r\n--[[雪]]\t";
    let literals = [
        (r#""é\u0061""#, Token::String("éa".into())),
        (r#""雪\"π""#, Token::String("雪\"π".into())),
        (
            "\"\"\"a\r\n\"b\"\"\"",
            Token::TripleString("a\r\n\"b".into()),
        ),
        (r"/[\/]\d/ims", Token::Regex(r"[/]\d".into(), "ims".into())),
        (r"/雪\/π/i", Token::Regex("雪/π".into(), "i".into())),
        ("-0.75E+01", Token::Number("-0.75E+01".into())),
        ("a_12", Token::Word("a_12".into())),
        ("!=", Token::Symbol("!=".into())),
    ];
    let mut source = prefix.to_owned();
    let mut expected = Vec::new();
    for (literal, token) in literals {
        let start = source.len();
        source.push_str(literal);
        expected.push((start, source.len(), token));
        source.push(' ');
    }
    source.push_str("-- trailing");
    let tokens = lex(
        &source,
        SourceLocation::Inline,
        expected.len(),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(tokens.len(), expected.len());
    for (actual, (start, end, value)) in tokens.iter().zip(expected) {
        assert_eq!(actual.value, value);
        assert_eq!((actual.span.start_byte, actual.span.end_byte), (start, end));
    }
}

#[test]
fn literal_line_endings_require_triple_quotes_but_escapes_decode_in_both_forms() {
    for (raw, escape) in [("\n", r"\n"), ("\r", r"\r"), ("\r\n", r"\r\n")] {
        let scan = |input: &str| lex(input, SourceLocation::Inline, 1, &Limits::default());
        let value = format!("π{raw}雪");
        assert!(scan(&format!("\"{value}\"")).is_err());
        let escaped = format!("π{escape}雪");
        let plain = scan(&format!("\"{escaped}\"")).unwrap();
        assert_eq!(plain[0].value, Token::String(value.clone()));
        for body in [&escaped, &value] {
            let triple = scan(&format!("\"\"\"{body}\"\"\"")).unwrap();
            assert_eq!(triple[0].value, Token::TripleString(value.clone()));
        }
    }
}

#[test]
fn incomplete_tokens_report_the_exact_consumed_byte_range() {
    let prefix = "--雪\n";
    for (input, code) in [
        ("--[[never", "C_SYNTAX"),
        ("\"truncated", "C_SYNTAX"),
        ("\"escape\\", "C_SYNTAX"),
        ("/x\\", "C_SYNTAX"),
        ("/x\n", "C_SYNTAX"),
        ("/x\\\r", "C_SYNTAX"),
        ("/x/ii", "C_REGEX"),
        ("/x/u", "C_REGEX"),
        ("-1e-", "C_SYNTAX"),
        ("2E", "C_SYNTAX"),
        ("雪", "C_SYNTAX"),
    ] {
        let source = format!("{prefix}{input}");
        let error = lex(&source, SourceLocation::Inline, 1, &Limits::default()).unwrap_err();
        let diagnostic = &error.diagnostics[0];
        assert_eq!(diagnostic.code, code);
        assert_eq!(
            diagnostic.location,
            DiagnosticLocation::SourceSpan(SourceSpan {
                source: SourceLocation::Inline,
                start_byte: prefix.len(),
                end_byte: source.len()
            })
        );
    }
}

#[test]
fn header_only_admission_stops_at_the_version_but_full_lexing_enforces_the_budget() {
    let limits = Limits::default();
    let header = r#"ir_version="0.1""#;
    let malformed = format!("{header} \"");
    check_header(&malformed, SourceLocation::Inline, &limits).unwrap();
    assert!(lex(&malformed, SourceLocation::Inline, 4, &limits).is_err());
    for bad in [
        r#"other="0.1""#,
        r#"ir_version=="0.1""#,
        r#"ir_version="0.2""#,
        "ir_version=",
    ] {
        let error = check_header(bad, SourceLocation::Inline, &limits).unwrap_err();
        assert_eq!(error.diagnostics[0].code, "C_VERSION");
    }
    let source = format!("{header} graph");
    let failure = lex(&source, SourceLocation::Inline, 3, &limits).unwrap_err();
    assert_eq!(failure.diagnostics[0].code, "C_SOURCE_LIMIT");
    assert_eq!(
        lex(&source, SourceLocation::Inline, 4, &limits)
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn numeric_suffixes_cannot_be_split_into_valid_adjacent_tokens() {
    let limits = Limits::default();
    for token in ["01", "-01", "0a", "1_0", "1e3x", "-1.5_0", "2E+", "-"] {
        assert!(
            lex(token, SourceLocation::Inline, 8, &limits).is_err(),
            "{token}"
        );
    }
    for token in ["-0", "12", "0.5", "1e-2", "1e0", "2E+3"] {
        let tokens = lex(token, SourceLocation::Inline, 1, &limits).unwrap();
        assert_eq!(tokens[0].value, Token::Number(token.into()));
    }
}
