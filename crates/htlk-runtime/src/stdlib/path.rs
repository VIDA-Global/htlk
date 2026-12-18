//! Slash-only lexical paths. A single star does not cross a separator.
use super::support::*;
library!("htlk.path","path.rs",
    is_absolute(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.starts_with('/'));
    is_relative(string) -> boolean = |a,_,m| boolean(!text(a,0,m)?.starts_with('/'));
    has_parent_reference(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.split('/').any(|x|x==".."));
    has_extension(string,string) -> boolean = |a,_,m| boolean(parts(text(a,0,m)?).1==Some(text(a,1,m)?));
    is_normalized(string) -> boolean = |a,_,m| {let s=text(a,0,m)?;boolean(normal(s)==s)};
    is_within(string,string) -> boolean = |a,_,m| {
        let (s,root)=(normal(text(a,0,m)?),normal(text(a,1,m)?));
        boolean(s==root||match root.as_str(){
            "/"=>s.starts_with('/'),"."=>!s.starts_with('/')&&s!=".."&&!s.starts_with("../"),
            _=>s.strip_prefix(&root).is_some_and(|rest|rest.starts_with('/'))
        })
    };
    basename(string) -> string = |a,_,m| string(base(text(a,0,m)?));
    dirname(string) -> string = |a,_,m| {
        let s=text(a,0,m)?;
        string(match s.trim_end_matches('/').rsplit_once('/'){Some(("",_))=>"/",Some((x,_))=>x,None if s.starts_with('/')=>"/",None=>"."})
    };
    stem(string) -> string = |a,_,m| string(parts(text(a,0,m)?).0);
    extension(string) -> opt_string = |a,_,m| optional_text(parts(text(a,0,m)?).1);
    normalize(string) -> string = |a,_,m| string(normal(text(a,0,m)?));
    components(string) -> list_string = |a,_,m| strings(text(a,0,m)?.split('/').filter(|x|!x.is_empty()),m);
    join(string,string) -> string = |a,_,m| {
        let (x,y)=(text(a,0,m)?,text(a,1,m)?);
        if x.is_empty()||y.starts_with('/'){return string(normal(y))}
        bounded(x.len()+y.len()+1,m)?;
        string(normal(&format!("{x}/{y}")))
    };
    matches_glob(string,string) -> boolean = glob;
);

fn base(s: &str) -> &str {
    s.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
}

fn parts(s: &str) -> (&str, Option<&str>) {
    let file = base(s);
    match file.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && file != ".." => (stem, Some(ext)),
        _ => (file, None),
    }
}

fn normal(s: &str) -> String {
    let mut parts = Vec::new();
    for part in s.split('/') {
        match part {
            "" | "." => {},
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            },
            ".." if s.starts_with('/') => {},
            _ => parts.push(part),
        }
    }
    if s.starts_with('/') {
        format!("/{}", parts.join("/"))
    } else if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

fn glob(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    let (s, p) = (text(a, 0, m)?, text(a, 1, m)?);
    m.charge((s.len() as u64 + 1).saturating_mul(p.len() as u64 + 1))?;
    let pattern = glob_pattern(p, m)?;
    boolean(crate::evaluate::compile_regex_for_match(&pattern, "s", m)?.is_match(s))
}

fn glob_pattern(p: &str, m: &mut Meter<'_>) -> Result<String, E> {
    let mut pattern = String::from(r"\A");
    let mut chars = p.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.next_if_eq(&'*').is_some() => push(&mut pattern, ".*", m),
            '*' => push(&mut pattern, "[^/]*", m),
            '?' => push(&mut pattern, "[^/]", m),
            _ => push(&mut pattern, &regex::escape(&c.to_string()), m),
        }?;
    }
    push(&mut pattern, r"\z", m)?;
    Ok(pattern)
}
