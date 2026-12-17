use super::super::*;

fn module(source: &str) -> Result<Module> {
    parse(source, SourceLocation::Inline, 128, 16, &Limits::default())
}

#[test]
fn prompt_parameters_and_authored_template_bytes_survive_adjacent_declarations() {
    let header = r#"ir_version = "0.1" import lib from "lib.htlk""#;
    let short = r#"export prompt greeting = "Hello {name}\n""#;
    let typed = "prompt notice(count = integer,) = \"\"\"雪\r\n{count}\"\"\"";
    let source = format!("{header}\n{short}\n{typed}");
    let parsed = module(&source).unwrap();
    assert_eq!(parsed.imports.len(), 1);
    assert_eq!(parsed.imports[0].value, ("lib".into(), "lib.htlk".into()));
    let [first, second] = parsed.declarations.as_slice() else {
        panic!("expected both prompts");
    };
    for (decl, text) in [(first, short), (second, typed)] {
        assert_eq!(&source[decl.span.start_byte..decl.span.end_byte], text);
    }
    assert!(first.exported && !second.exported);
    assert_eq!(first.name, "greeting");
    assert!(matches!(&first.kind, DeclKind::Prompt(None, s) if s == "Hello {name}\n"));
    let DeclKind::Prompt(Some(params), body) = &second.kind else {
        panic!("expected explicit parameters");
    };
    assert_eq!(body, "雪\r\n{count}");
    assert!(
        matches!(params.as_slice(), [(name, Ty::Name(t))] if name == "count" && t == "integer")
    );
    for suffix in ["", "42", "other", "\"x\" \"y\""] {
        assert!(module(&format!("{header} prompt p = {suffix}")).is_err());
    }
}

fn expression(source: &str, max_depth: usize) -> Result<Expr> {
    let location = SourceLocation::Inline;
    let mut parser = Parser {
        tokens: lexer::lex(source, location.clone(), 128, &Limits::default())?,
        location,
        pos: 0,
        len: source.len(),
        depth: 0,
        max_depth,
    };
    let result = parser.expr(0)?;
    assert_eq!(parser.pos, parser.tokens.len(), "{source}");
    assert_eq!(parser.depth, 0);
    Ok(result)
}

#[test]
fn comparison_operands_are_primary_and_negation_binds_before_boolean_operators() {
    for (symbol, expected) in [
        ("==", Op::Eq),
        ("!=", Op::Ne),
        ("<", Op::Lt),
        ("<=", Op::Le),
        (">", Op::Gt),
        (">=", Op::Ge),
    ] {
        let source = format!("not a {symbol} not.field and b or c");
        let parsed = expression(&source, 16).unwrap();
        let ExprKind::Binary(Op::Or, left, _) = parsed.value else {
            panic!("{source}")
        };
        let ExprKind::Binary(Op::And, negated, _) = left.value else {
            panic!("{source}")
        };
        let ExprKind::Not(inner) = negated.value else {
            panic!("{source}")
        };
        assert!(matches!(inner.value, ExprKind::Binary(op, _, _) if op == expected));
        assert_eq!(
            &source[inner.span.start_byte..inner.span.end_byte],
            format!("a {symbol} not.field")
        );
        for rhs in ["not b", "b == c"] {
            let error = expression(&format!("a {symbol} {rhs}"), 16).unwrap_err();
            assert_eq!(error.diagnostics[0].code, "C_SYNTAX");
        }
        expression(&format!("a {symbol} (not b)"), 16).unwrap();
    }
}

#[test]
fn recursive_and_flat_expression_chains_share_an_inclusive_depth_limit() {
    for source in ["a and b and c", "not not a", "((a))", "a[0].key", "f(g(a))"] {
        let parsed = expression(source, 3).unwrap();
        assert_eq!(
            (parsed.span.start_byte, parsed.span.end_byte),
            (0, source.len())
        );
        let error = expression(source, 2).unwrap_err();
        assert_eq!(error.diagnostics[0].code, "C_SOURCE_LIMIT", "{source}");
    }
}
