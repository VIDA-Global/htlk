use super::super::*;

fn module(source: &str) -> Result<Module> {
    parse(source, SourceLocation::Inline, 128, 16, &Limits::default())
}

#[test]
fn unqualified_arguments_preserve_literal_types_and_regex_flags() {
    let call = expression(r"check(true,false,null,/π\/x/im)", 2).unwrap();
    let ExprKind::Call(_, args) = call.value else {
        panic!()
    };
    let [yes, no, null, regex] = args.as_slice() else {
        panic!()
    };
    assert!(matches!(
        yes.value,
        ExprKind::Literal(ScalarLiteral::Boolean(true))
    ));
    assert!(matches!(
        no.value,
        ExprKind::Literal(ScalarLiteral::Boolean(false))
    ));
    assert!(matches!(null.value, ExprKind::Literal(ScalarLiteral::Null)));
    assert!(matches!(&regex.value, ExprKind::Regex(p,f) if p=="π/x" && f=="im"));
}

#[test]
fn qualified_heads_are_names_even_when_the_first_word_can_be_a_literal() {
    for head in ["true", "false", "null", "not"] {
        let expr = expression(&format!(r#"{head}.call("π", """雪""")"#), 2).unwrap();
        let ExprKind::Call(path, args) = expr.value else {
            panic!("{head}")
        };
        assert_eq!(path, [head, "call"]);
        assert_eq!(args.len(), 2);
        for (arg, text) in args.iter().zip(["π", "雪"]) {
            assert!(matches!(&arg.value, ExprKind::Literal(ScalarLiteral::String(s)) if s == text));
        }
    }
    let expr = expression("a or b and c and d", 5).unwrap();
    let ExprKind::Binary(Op::Or, _, right) = expr.value else {
        panic!()
    };
    let ExprKind::Binary(Op::And, first, _) = right.value else {
        panic!()
    };
    assert!(matches!(first.value, ExprKind::Binary(Op::And, _, _)));
}

#[test]
fn record_keys_decode_before_uniqueness_and_optional_marks_only_the_field() {
    let source = r#"ir_version="0.1" type T = record {
        "na\u006de"=optional(list(map(enum("a","b",)))),
        other=union(string,integer,),
    }"#;
    let parsed = parse(source, SourceLocation::Inline, 128, 4, &Limits::default()).unwrap();
    let DeclKind::Type(Ty::Record(fields)) = &parsed.declarations[0].kind else {
        panic!()
    };
    let [(name, first), (other, second)] = fields.as_slice() else {
        panic!()
    };
    assert_eq!(name, "name");
    assert_eq!(other, "other");
    assert!(!first.required && second.required);
    let Ty::List(item) = &first.ty else { panic!() };
    let Ty::Map(value) = item.as_ref() else {
        panic!()
    };
    assert!(matches!(value.as_ref(), Ty::Enum(values) if values == &["a", "b"]));
    assert!(matches!(&second.ty, Ty::Union(types) if types.len() == 2));
    let duplicate = module(&source.replace("other", "name")).unwrap_err();
    assert_eq!(duplicate.diagnostics[0].code, "C_DUPLICATE");
    for invalid in [
        source.replace("map(enum(\"a\",\"b\",))", "optional"),
        source.replace("map(", "optional("),
        source.replace("integer,", ",integer"),
    ] {
        assert_eq!(
            module(&invalid).unwrap_err().diagnostics[0].code,
            "C_SYNTAX"
        );
    }
}

#[test]
fn predicate_library_selection_requires_both_unique_pins_and_no_extra_members() {
    let source = |body| {
        format!(
            r#"ir_version="0.1" predicate_library p = predicates.library("org.test") {{ {body} }}"#
        )
    };
    let parsed = module(&source(r#"digest="pin" version="v1""#)).unwrap();
    assert!(
        matches!(&parsed.declarations[0].kind, DeclKind::Library(id, version, digest)
        if id == "org.test" && version == "v1" && digest == "pin")
    );
    for body in [
        r#"version="v1""#,
        r#"digest="pin""#,
        r#"version="v1" digest="pin" version="v1""#,
        r#"version="v1" digest="pin" source="local""#,
    ] {
        assert_eq!(
            module(&source(body)).unwrap_err().diagnostics[0].code,
            "C_SYNTAX"
        );
    }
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
