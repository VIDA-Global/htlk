//! Regex operations share the evaluator's pinned compiler and work meter.
use super::support::*;
use regex::Regex;
library!("htlk.regex","patterns.rs",
    matches(string,regex) -> boolean = |a,_,m| boolean(compile(value(a,1)?,text(a,0,m)?,true,m)?.is_match(as_text(value(a,0)?)?));
    search(string,regex) -> boolean = |a,_,m| {let (s,r)=pair(a,m)?;boolean(r.is_match(s))};
    matches_once(string,regex) -> boolean = |a,_,m| {let (s,r)=pair(a,m)?;boolean(r.find_iter(s).take(2).count()==1)};
    matches_any(string,list_regex) -> boolean = |a,_,m| multi(a,m,"any");
    matches_all(string,list_regex) -> boolean = |a,_,m| multi(a,m,"all");
    matches_none(string,list_regex) -> boolean = |a,_,m| multi(a,m,"none");
    find(string,regex) -> opt_string = |a,_,m| {let (s,r)=pair(a,m)?;optional_text(r.find(s).map(|v|v.as_str()))};
    find_all(string,regex) -> list_string = |a,_,m| {let (s,r)=pair(a,m)?;strings(r.find_iter(s).map(|v|v.as_str()),m)};
    regex_capture(string,regex,integer) -> opt_string = |a,_,m| capture(a,m,false,false);
    capture_named(string,regex,string) -> opt_string = |a,_,m| capture(a,m,true,false);
    capture_all(string,regex,integer) -> list_string = |a,_,m| capture(a,m,false,true);
    count(string,regex) -> integer = |a,_,m| {let (s,r)=pair(a,m)?;number(r.find_iter(s).count() as i64)};
    split(string,regex) -> list_string = |a,_,m| {let (s,r)=pair(a,m)?;strings(r.split(s),m)};
    replace(string,regex,string) -> string = |a,_,m| replace(a,m,usize::MAX);
    replace_first(string,regex,string) -> string = |a,_,m| replace(a,m,1);
    escape(string) -> string = |a,_,m| {
        let x=text(a,0,m)?;
        bounded(x.len().saturating_add(x.chars().filter(|&c|regex_syntax::is_meta_character(c)).count()),m)?;
        string(regex::escape(x))
    };
);

fn compile(v: &Value, s: &str, full: bool, m: &mut Meter<'_>) -> Result<Regex, E> {
    let Value::Map(record) = v else {
        return Err(E::OperandType);
    };
    let p = as_text(record.get("pattern").ok_or(E::OperandType)?)?;
    let flags = as_text(record.get("flags").ok_or(E::OperandType)?)?;
    m.charge(
        (p.len() as u64 + 1)
            .saturating_mul(s.len() as u64 + 1)
            .saturating_mul(2),
    )?;
    let anchored;
    let pattern = if full {
        anchored = format!(r"\A(?:{p})\z");
        &anchored
    } else {
        p
    };
    crate::evaluate::compile_regex_for_match(pattern, flags, m)
}

fn pair<'a>(a: &'a [Arg], m: &mut Meter<'_>) -> Result<(&'a str, Regex), E> {
    let s = text(a, 0, m)?;
    Ok((s, compile(value(a, 1)?, s, false, m)?))
}

fn multi(a: &[Arg], m: &mut Meter<'_>, mode: &str) -> Output {
    let s = text(a, 0, m)?;
    for x in array(a, 1, m)? {
        if compile(x, s, true, m)?.is_match(s) != (mode == "all") {
            return boolean(mode == "any");
        }
    }
    boolean(mode != "any")
}

fn capture(a: &[Arg], m: &mut Meter<'_>, named: bool, all: bool) -> Output {
    let (s, r) = pair(a, m)?;
    let i = if named {
        let name = text(a, 2, m)?;
        r.capture_names()
            .position(|v| v == Some(name))
            .ok_or(E::InvalidProjection)?
    } else {
        index(a, 2)?
    };
    if i >= r.captures_len() {
        return Err(E::InvalidProjection);
    }
    let mut iter = r
        .captures_iter(s)
        .map(|v| v.get(i).map(|group| group.as_str()));
    if all {
        return strings(iter.flatten(), m);
    }
    let first = iter.next().flatten();
    if iter.next().is_some() {
        return Err(E::OperandType);
    }
    optional_text(first)
}

fn replace(a: &[Arg], m: &mut Meter<'_>, limit: usize) -> Output {
    let (s, r) = pair(a, m)?;
    let replacement = text(a, 2, m)?;
    let mut out = String::new();
    let mut last = 0;
    for found in r.find_iter(s).take(limit) {
        push(&mut out, &s[last..found.start()], m)?;
        push(&mut out, replacement, m)?;
        last = found.end();
    }
    push(&mut out, &s[last..], m)?;
    string(out)
}
