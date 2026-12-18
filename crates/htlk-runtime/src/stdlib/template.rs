//! Inspect decoded prompt text using the language's doubled-brace escapes.
use super::support::*;
use std::collections::BTreeSet;
library!("htlk.template","template.rs",
    has_placeholder(string,string) -> boolean = |a,_,m| boolean(slots(a,m)?.contains(text(a,1,m)?));
    placeholders(string) -> list_string = |a,_,m| strings(slots(a,m)?,m);
    placeholder_count(string) -> integer = |a,_,m| number(slots(a,m)?.len() as i64);
    missing_arguments(string,t) -> list_string = |a,_,m| arguments(a,m,"missing");
    extra_arguments(string,t) -> list_string = |a,_,m| arguments(a,m,"extra");
    arguments_match(string,t) -> boolean = |a,_,m| arguments(a,m,"exact");
    has_unresolved_placeholders(string) -> boolean = |a,_,m| boolean(!slots(a,m)?.is_empty());
    escape_braces(string) -> string = |a,_,m| {
        let s=text(a,0,m)?;
        bounded(s.len()+s.matches(['{','}']).count(),m)?;
        string(s.replace('{',"{{").replace('}',"}}"))
    };
);

fn slots<'a>(a: &'a [Arg], m: &mut Meter<'_>) -> Result<BTreeSet<&'a str>, E> {
    let mut s = text(a, 0, m)?;
    let mut names = BTreeSet::new();
    while let Some(i) = s.find(['{', '}']) {
        s = &s[i..];
        if s.starts_with("{{") || s.starts_with("}}") {
            s = &s[2..];
            continue;
        }
        let (name, tail) = s
            .strip_prefix('{')
            .and_then(|s| s.split_once('}'))
            .ok_or(E::TemplateArguments)?;
        name.parse::<htlk_executable::Identifier>()
            .map_err(|_| E::TemplateArguments)?;
        m.visit(1)?;
        names.insert(name);
        s = tail;
    }
    Ok(names)
}

fn arguments(a: &[Arg], m: &mut Meter<'_>, mode: &str) -> Output {
    let names = slots(a, m)?;
    let record = object(value(a, 1)?)?;
    m.visit(record.len() as u64)?;
    let keys = record.iter().map(|(k, _)| k).collect::<BTreeSet<_>>();
    match mode {
        "missing" => strings(names.difference(&keys).copied(), m),
        "extra" => strings(keys.difference(&names).copied(), m),
        _ => boolean(keys == names),
    }
}
