//! Map normalized expression children to their original operands.
use crate::{
    SourceMapEntry,
    executable::{Expression, ExpressionKind},
    parser::ast::{Expr, ExprKind},
};

pub(crate) fn expression(path: &str, e: &Expression, source: &Expr, out: &mut Vec<SourceMapEntry>) {
    out.push(SourceMapEntry {
        canonical_path: path.into(),
        span: source.span.clone(),
        declaration_name: None,
    });
    match (e.kind(), &source.value) {
        (ExpressionKind::Binary { left, right, .. }, ExprKind::Binary(_, a, b)) => {
            expression(&format!("{path}/1"), left, a, out);
            expression(&format!("{path}/2"), right, b, out);
        },
        (ExpressionKind::Not(value), ExprKind::Not(s)) => {
            expression(&format!("{path}/1"), value, s, out)
        },
        (ExpressionKind::Get { value, .. }, ExprKind::Get(..)) => {
            let mut base = source;
            while let ExprKind::Get(s, _) = &base.value {
                base = s;
            }
            expression(&format!("{path}/1"), value, base, out);
        },
        (ExpressionKind::List(values), ExprKind::List(sources)) => {
            positional(path, 1, values, sources, out);
        },
        (ExpressionKind::Record(fields), ExprKind::Record(sources)) => {
            record(path, fields, sources, out);
        },
        (ExpressionKind::Call { arguments, .. }, ExprKind::Call(_, sources)) => {
            positional(path, 2, arguments, sources, out);
        },
        (ExpressionKind::Render { arguments, .. }, ExprKind::Call(_, sources)) => {
            render(path, arguments, sources, out);
        },
        _ => {},
    }
}

fn positional(
    path: &str,
    field: usize,
    values: &[Expression],
    sources: &[Expr],
    out: &mut Vec<SourceMapEntry>,
) {
    for (i, (e, s)) in values.iter().zip(sources).enumerate() {
        expression(&format!("{path}/{field}/{i}"), e, s, out)
    }
}

fn record(
    path: &str,
    fields: &[(String, Expression)],
    sources: &[(String, Expr)],
    out: &mut Vec<SourceMapEntry>,
) {
    for (i, (name, e)) in fields.iter().enumerate() {
        if let Some((_, s)) = sources.iter().find(|(n, _)| n == name) {
            expression(&format!("{path}/1/{i}/1"), e, s, out)
        }
    }
}

fn render(
    path: &str,
    arguments: &[(crate::executable::Identifier, Expression)],
    sources: &[Expr],
    out: &mut Vec<SourceMapEntry>,
) {
    if let Some(Expr {
        value: ExprKind::Record(sources),
        ..
    }) = sources.get(1)
    {
        for (name, e) in arguments {
            if let Some((_, s)) = sources.iter().find(|(n, _)| n == name.as_str()) {
                let key = name.as_str().replace('~', "~0").replace('/', "~1");
                expression(&format!("{path}/2/{key}"), e, s, out);
            }
        }
    }
}
