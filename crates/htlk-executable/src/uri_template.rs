//! RFC 6570 syntax and variable discovery, without expansion or URI resolution.

use crate::DocumentError;
use crate::cbor as htlk_cbor;
use htlk_cbor::{LimitKind, Limits};
use std::collections::BTreeSet;

/// Checks RFC 6570 syntax and discovers exact variable names under codec limits.
///
/// # Errors
/// Returns malformed syntax, unsupported limits, or bounded input/index failures.
pub fn variables<'a>(
    template: &'a str,
    limits: &Limits,
) -> Result<BTreeSet<&'a str>, DocumentError> {
    limits.validate()?;
    if template.len() > limits.max_document_bytes {
        return Err(DocumentError::LimitExceeded {
            limit: LimitKind::DocumentBytes,
            maximum: limits.max_document_bytes,
        });
    }
    let mut names = BTreeSet::new();
    let mut pos = 0;
    while pos < template.len() {
        let c = template[pos..].chars().next().expect("remaining character");
        let next = match c {
            '{' => expression(template, pos, &mut names)?,
            '%' if percent(template.as_bytes(), pos) => pos + 3,
            _ if literal(c) => pos + c.len_utf8(),
            _ => return Err(invalid(pos)),
        };
        if template.get(pos..next).is_none_or(str::is_empty) {
            return Err(invalid(pos));
        }
        pos = next;
    }
    Ok(names)
}

fn expression<'a>(
    template: &'a str,
    open: usize,
    names: &mut BTreeSet<&'a str>,
) -> Result<usize, DocumentError> {
    let mut offset = open + 1;
    let end = offset + template[offset..].find('}').ok_or_else(|| invalid(open))?;
    if template[offset..end].starts_with(['+', '#', '.', '/', ';', '?', '&']) {
        offset += 1;
    }
    for spec in template[offset..end].split(',') {
        names.insert(variable_name(spec).ok_or_else(|| invalid(offset))?);
        offset += spec.len() + 1;
    }
    Ok(end + 1)
}

fn variable_name(spec: &str) -> Option<&str> {
    let name = if let Some((name, prefix)) = spec.split_once(':') {
        if !matches!(prefix.as_bytes(), [b'1'..=b'9', rest @ ..]
            if rest.len() <= 3 && rest.iter().all(u8::is_ascii_digit))
        {
            return None;
        }
        name
    } else {
        spec.strip_suffix('*').unwrap_or(spec)
    };
    valid_name(name).then_some(name)
}

fn invalid(offset: usize) -> DocumentError {
    DocumentError::InvalidUriTemplate { offset }
}

fn percent(bytes: &[u8], pos: usize) -> bool {
    bytes
        .get(pos + 1..pos + 3)
        .is_some_and(|v| v.iter().all(u8::is_ascii_hexdigit))
}

fn valid_name(name: &str) -> bool {
    name.split('.').all(|part| {
        if part.is_empty() {
            return false;
        }
        // The two digits of each valid percent triplet are themselves alphanumeric.
        part.bytes().enumerate().all(|(pos, byte)| {
            byte.is_ascii_alphanumeric()
                || byte == b'_'
                || byte == b'%' && percent(part.as_bytes(), pos)
        })
    })
}

fn literal(c: char) -> bool {
    let n = c as u32;
    matches!(n, 0x21 | 0x23..=0x24 | 0x26 | 0x28..=0x3b | 0x3d | 0x3f..=0x5b |
        0x5d | 0x5f | 0x61..=0x7a | 0x7e | 0xa0..=0xd7ff | 0xe000..=0xfdcf |
        0xfdf0..=0xffef | 0xe1000..=0xefffd)
        || ((0x10000..=0xdfffd).contains(&n) || (0xf0000..=0x10fffd).contains(&n))
            && n & 0xffff <= 0xfffd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjacent_expressions_keep_encoded_names_and_exact_utf8_fault_offsets() {
        let limits = Limits::default();
        let prefix = "雪%20{a}{?b,%2F._0}";
        assert_eq!(
            variables(prefix, &limits).unwrap(),
            BTreeSet::from(["a", "b", "%2F._0"])
        );
        for bad in ["a%", "%f", "%GG", "%fg", "%gF", "x.%2", "a..b"] {
            let start = format!("{prefix}{{+first,x:3,");
            let template = format!("{start}{bad}}}");
            assert!(
                matches!(
                    variables(&template, &limits),
                    Err(DocumentError::InvalidUriTemplate { offset }) if offset == start.len()
                ),
                "{template}"
            );
        }
    }

    #[test]
    fn rfc_operators_modifiers_and_exact_names() {
        for op in ["", "+", "#", ".", "/", ";", "?", "&"] {
            let t = format!(
                "https://example.test/{{{op}Name:9999,a.b*,%61,a,%6A,%6a,Name}}/{{Name:1}}"
            );
            let names = variables(&t, &Limits::default()).unwrap();
            assert_eq!(
                names.into_iter().collect::<Vec<_>>(),
                ["%61", "%6A", "%6a", "Name", "a", "a.b"]
            );
        }
        for t in [
            "",
            "relative/path",
            "https://例.test/é",
            "%7bnot_a_variable%7D",
            "\u{e000}",
            "\u{10fffd}",
        ] {
            assert!(variables(t, &Limits::default()).unwrap().is_empty());
        }
    }

    #[test]
    fn malformed_syntax_and_reserved_extensions_fail() {
        for t in [
            "{",
            "}",
            "{}",
            "{?}",
            "{{x}}",
            "{x,}",
            "{,x}",
            "{x,,y}",
            "{x..y}",
            "{x.}",
            "{x-y}",
            "{é}",
            "{x:0}",
            "{x:01}",
            "{x:10000}",
            "{x:}",
            "{x:1*}",
            "{x**}",
            "{x%}",
            "{x%0g}",
            "{!x}",
            "{@x}",
            "{=x}",
            "{|x}",
            "{(x)}",
            "a b",
            "a'b",
            "%",
            "%gg",
            "\u{7f}",
            "\u{9f}",
            "\u{fdd0}",
            "\u{ffff}",
            "\u{1ffff}",
            "\u{e0000}",
        ] {
            assert!(
                matches!(
                    variables(t, &Limits::default()),
                    Err(DocumentError::InvalidUriTemplate { .. })
                ),
                "{t:?}"
            );
        }
    }

    #[test]
    fn variable_discovery_is_bounded_by_template_bytes() {
        let l = Limits {
            max_document_bytes: 6,
            ..Limits::default()
        };
        assert!(variables("{x}{x}", &l).is_ok());
        assert_eq!(variables("{x}{y}", &l).unwrap().len(), 2);
        assert!(matches!(
            variables("{x}{x}{x}", &l),
            Err(DocumentError::LimitExceeded {
                limit: LimitKind::DocumentBytes,
                ..
            })
        ));
    }
}
