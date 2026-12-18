//! Scalar offsets; case folding uses unicode-casefold 0.2.0 and normalization 0.1.26.
use super::support::*;
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

library!("htlk.text","strings.rs",
    contains(string,string) -> boolean = |a,_,m| boolean(text(a,0,m)?.contains(text(a,1,m)?));
    text_contains(string,string) -> boolean = |a,_,m| boolean(text(a,0,m)?.contains(text(a,1,m)?));
    equals_ignore_case(string,string) -> boolean = |a,_,m| boolean(text(a,0,m)?.case_fold().eq(text(a,1,m)?.case_fold()));
    contains_ignore_case(string,string) -> boolean = |a,_,m| boolean(text(a,0,m)?.case_fold().collect::<String>().contains(&text(a,1,m)?.case_fold().collect::<String>()));
    contains_any(string,list_string) -> boolean = |a,_,m| multi(a,m,"any");
    contains_all(string,list_string) -> boolean = |a,_,m| multi(a,m,"all");
    contains_none(string,list_string) -> boolean = |a,_,m| multi(a,m,"none");
    starts_with_any(string,list_string) -> boolean = |a,_,m| multi(a,m,"start");
    ends_with_any(string,list_string) -> boolean = |a,_,m| multi(a,m,"end");
    starts_with(string,string) -> boolean = |a,_,m| boolean(text(a,0,m)?.starts_with(text(a,1,m)?));
    ends_with(string,string) -> boolean = |a,_,m| boolean(text(a,0,m)?.ends_with(text(a,1,m)?));
    is_empty(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.is_empty());
    is_blank(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.trim().is_empty());
    is_not_blank(string) -> boolean = |a,_,m| boolean(!text(a,0,m)?.trim().is_empty());
    is_ascii(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.is_ascii());
    is_alphabetic(string) -> boolean = |a,_,m| every(text(a,0,m)?,char::is_alphabetic);
    is_alphanumeric(string) -> boolean = |a,_,m| every(text(a,0,m)?,char::is_alphanumeric);
    is_digits(string) -> boolean = |a,_,m| every(text(a,0,m)?,|c|c.is_ascii_digit());
    is_lowercase(string) -> boolean = |a,_,m| case(text(a,0,m)?,true);
    is_uppercase(string) -> boolean = |a,_,m| case(text(a,0,m)?,false);
    has_whitespace(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.contains(char::is_whitespace));
    has_control_characters(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.contains(char::is_control));
    lowercase(string) -> string = |a,_,m| transform(text(a,0,m)?.chars().flat_map(char::to_lowercase),m);
    uppercase(string) -> string = |a,_,m| transform(text(a,0,m)?.chars().flat_map(char::to_uppercase),m);
    case_fold(string) -> string = |a,_,m| transform(text(a,0,m)?.case_fold(),m);
    trim(string) -> string = |a,_,m| string(text(a,0,m)?.trim());
    trim_start(string) -> string = |a,_,m| string(text(a,0,m)?.trim_start());
    trim_end(string) -> string = |a,_,m| string(text(a,0,m)?.trim_end());
    normalize_whitespace(string) -> string = |a,_,m| string(text(a,0,m)?.split_whitespace().collect::<Vec<_>>().join(" "));
    normalize_unicode(string,string) -> string = |a,_,m| {
        let x=text(a,0,m)?;
        match text(a,1,m)? {
            "NFC"=>transform(x.nfc(),m),"NFD"=>transform(x.nfd(),m),
            "NFKC"=>transform(x.nfkc(),m),"NFKD"=>transform(x.nfkd(),m),_=>Err(E::OperandType)
        }
    };
    concat(string,string) -> string = |a,_,m| {
        let mut out=text(a,0,m)?.to_owned();
        push(&mut out,text(a,1,m)?,m)?;
        string(out)
    };
    split(string,string) -> list_string = |a,_,m| strings(text(a,0,m)?.split(text(a,1,m)?),m);
    lines(string) -> list_string = |a,_,m| strings(text(a,0,m)?.lines(),m);
    words(string) -> list_string = |a,_,m| strings(text(a,0,m)?.split_whitespace(),m);
    join_text(list_string,string) -> string = join;
    substring(string,integer,integer) -> string = |a,_,m| {
        let (s,start,end)=(text(a,0,m)?,index(a,1)?,index(a,2)?);
        if end<start || end>s.chars().count(){return Err(E::InvalidProjection)}
        string(s.chars().skip(start).take(end-start).collect::<String>())
    };
    before(string,string) -> opt_string = |a,_,m| optional_text(text(a,0,m)?.split_once(text(a,1,m)?).map(|p|p.0));
    after(string,string) -> opt_string = |a,_,m| optional_text(text(a,0,m)?.split_once(text(a,1,m)?).map(|p|p.1));
    between(string,string,string) -> opt_string = |a,_,m| {
        let right=text(a,2,m)?;
        optional_text(text(a,0,m)?.split_once(text(a,1,m)?).and_then(|p|p.1.split_once(right)).map(|p|p.0))
    };
    index_of(string,string) -> opt_integer = |a,_,m| find(a,m,false);
    last_index_of(string,string) -> opt_integer = |a,_,m| find(a,m,true);
    count(string,string) -> integer = |a,_,m| number(text(a,0,m)?.matches(text(a,1,m)?).count() as i64);
    replace(string,string,string) -> string = |a,_,m| replace(a,m,usize::MAX);
    replace_first(string,string,string) -> string = |a,_,m| replace(a,m,1);
    strip_prefix(string,string) -> opt_string = |a,_,m| optional_text(text(a,0,m)?.strip_prefix(text(a,1,m)?));
    strip_suffix(string,string) -> opt_string = |a,_,m| optional_text(text(a,0,m)?.strip_suffix(text(a,1,m)?));
    repeat(string,integer) -> string = |a,_,m| {
        let (x,n)=(text(a,0,m)?,index(a,1)?);
        bounded(x.len().saturating_mul(n),m)?;
        string(x.repeat(n))
    };
    reverse(string) -> string = |a,_,m| string(text(a,0,m)?.chars().rev().collect::<String>());
    truncate(string,integer) -> string = |a,_,m| string(text(a,0,m)?.chars().take(index(a,1)?).collect::<String>());
    pad_start(string,integer,string) -> string = |a,_,m| pad(a,m,true);
    pad_end(string,integer,string) -> string = |a,_,m| pad(a,m,false);
    byte_length(string) -> integer = |a,_,m| number(text(a,0,m)?.len() as i64);
    word_count(string) -> integer = |a,_,m| number(text(a,0,m)?.split_whitespace().count() as i64);
    line_count(string) -> integer = |a,_,m| number(text(a,0,m)?.lines().count() as i64);
);

fn every(s: &str, f: fn(char) -> bool) -> Output {
    boolean(!s.is_empty() && s.chars().all(f))
}

fn case(s: &str, lower: bool) -> Output {
    boolean(s.contains(char::is_lowercase) == lower && s.contains(char::is_uppercase) != lower)
}

fn transform(it: impl Iterator<Item = char>, m: &mut Meter<'_>) -> Output {
    let mut out = String::new();
    for c in it {
        push(&mut out, c.encode_utf8(&mut [0; 4]), m)?;
    }
    string(out)
}

fn multi(a: &[Arg], m: &mut Meter<'_>, mode: &str) -> Output {
    let input = text(a, 0, m)?;
    for v in array(a, 1, m)? {
        let needle = as_text(v)?;
        m.charge((input.len() + needle.len()) as u64)?;
        let found = match mode {
            "start" => input.starts_with(needle),
            "end" => input.ends_with(needle),
            _ => input.contains(needle),
        };
        if found != (mode == "all") {
            return boolean(!matches!(mode, "all" | "none"));
        }
    }
    boolean(matches!(mode, "all" | "none"))
}

fn join(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    let mut out = String::new();
    let sep = text(a, 1, m)?;
    for (i, x) in array(a, 0, m)?.iter().enumerate() {
        if i > 0 {
            push(&mut out, sep, m)?;
        }
        push(&mut out, as_text(x)?, m)?;
    }
    string(out)
}

fn find(a: &[Arg], m: &mut Meter<'_>, last: bool) -> Output {
    let (s, p) = (text(a, 0, m)?, text(a, 1, m)?);
    let found = if last {
        s.rfind(p)
    } else {
        s.find(p)
    };
    found.map_or(Ok(V::Absent), |i| number(s[..i].chars().count() as i64))
}

fn replace(a: &[Arg], m: &mut Meter<'_>, n: usize) -> Output {
    let (s, old, new) = (text(a, 0, m)?, text(a, 1, m)?, text(a, 2, m)?);
    let count = s.matches(old).take(n).count();
    bounded(
        (s.len() - count * old.len()).saturating_add(count.saturating_mul(new.len())),
        m,
    )?;
    string(s.replacen(old, new, n))
}

fn pad(a: &[Arg], m: &mut Meter<'_>, left: bool) -> Output {
    let (s, n, fill) = (text(a, 0, m)?, index(a, 1)?, text(a, 2, m)?);
    if fill.chars().count() != 1 {
        return Err(E::OperandType);
    }
    let count = n.saturating_sub(s.chars().count());
    bounded(s.len().saturating_add(count.saturating_mul(fill.len())), m)?;
    let padding = fill.repeat(count);
    string(if left {
        padding + s
    } else {
        s.to_owned() + &padding
    })
}
