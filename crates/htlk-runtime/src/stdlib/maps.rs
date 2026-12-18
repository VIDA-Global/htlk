use super::support::*;
use htlk_executable::cbor::Map;
use std::collections::{BTreeMap, BTreeSet};
library!("htlk.map","maps.rs",
    is_empty(map_t) -> boolean = |a,_,m| boolean(entries(a,0,m)?.is_empty());
    has_key(map_t,string) -> boolean = |a,_,m| boolean(entries(a,0,m)?.contains_key(text(a,1,m)?));
    has_keys(map_t,list_string) -> boolean = |a,_,m| selection(a,m,"all");
    has_any_key(map_t,list_string) -> boolean = |a,_,m| selection(a,m,"any");
    has_only_keys(map_t,list_string) -> boolean = |a,_,m| selection(a,m,"only");
    has_exact_keys(map_t,list_string) -> boolean = |a,_,m| selection(a,m,"exact");
    has_value(map_t,t) -> boolean = |a,_,m| {
        let v=value(a,1)?;
        boolean(entries(a,0,m)?.values().any(|x|*x==v))
    };
    get(map_t,string) -> opt_t = |a,_,m| optional(entries(a,0,m)?.get(text(a,1,m)?).copied(),m);
    get_or_default(map_t,string,t) -> t = |a,_,m| optional(Some(entries(a,0,m)?.get(text(a,1,m)?).copied().unwrap_or(value(a,2)?)),m);
    keys(map_t) -> list_string = |a,_,m| strings(entries(a,0,m)?.into_keys(),m);
    values(map_t) -> list_t = |a,_,m| collect(entries(a,0,m)?.into_values(),m);
    entries(map_t) -> list_entry = |a,_,m| {
        let mut out=Items::default();
        for (k,v) in entries(a,0,m)?{
            out.push(&Value::Map(Map::try_from_entries([("key".into(),Value::Text(k.into())),("value".into(),v.clone())])?),m)?;
        }
        out.finish()
    };
    put(map_t,string,t) -> map_t = |a,_,m| {
        let mut map=entries(a,0,m)?;
        map.insert(text(a,1,m)?,value(a,2)?);
        build(map,m)
    };
    remove(map_t,string) -> map_t = |a,_,m| {
        let mut map=entries(a,0,m)?;
        map.remove(text(a,1,m)?);
        build(map,m)
    };
    pick(map_t,list_string) -> map_t = |a,_,m| selection(a,m,"pick");
    omit(map_t,list_string) -> map_t = |a,_,m| selection(a,m,"omit");
    merge(map_t,map_t) -> map_t = |a,_,m| {
        let mut map=entries(a,0,m)?;
        map.extend(entries(a,1,m)?);
        build(map,m)
    };
    equals(map_t,map_t) -> boolean = |a,_,m| boolean(entries(a,0,m)?==entries(a,1,m)?);
    changed_keys(map_t,map_t) -> list_string = |a,_,m| difference(a,m,"changed");
    added_keys(map_t,map_t) -> list_string = |a,_,m| difference(a,m,"added");
    removed_keys(map_t,map_t) -> list_string = |a,_,m| difference(a,m,"removed");
);
type Entries<'a> = BTreeMap<&'a str, &'a Value>;

fn entries<'a>(a: &'a [Arg], i: usize, m: &mut Meter<'_>) -> Result<Entries<'a>, E> {
    let Value::Map(map) = value(a, i)? else {
        return Err(E::OperandType);
    };
    let size = m.inspect(value(a, i)?)?;
    m.visit(map.len() as u64)?;
    m.charge((size as u64).saturating_mul(u64::from(map.len().max(1).ilog2())))?;
    Ok(map.iter().collect())
}

fn build(xs: Entries<'_>, m: &mut Meter<'_>) -> Output {
    let mut size = 0usize;
    for (k, x) in &xs {
        size = size.saturating_add(k.len()).saturating_add(m.inspect(x)?);
    }
    bounded(size, m)?;
    Ok(V::Present(Value::Map(Map::try_from_entries(
        xs.into_iter().map(|(k, v)| (k.into(), v.clone())),
    )?)))
}

pub(super) fn lookup(a: &[Arg]) -> Result<Option<&Value>, E> {
    Ok(object(value(a, 0)?)?.get(as_text(value(a, 1)?)?))
}

fn key_set<'a>(a: &'a [Arg], m: &mut Meter<'_>) -> Result<BTreeSet<&'a str>, E> {
    m.inspect(value(a, 1)?)?;
    array(a, 1, m)?.iter().map(as_text).collect()
}

fn selection(a: &[Arg], m: &mut Meter<'_>, op: &str) -> Output {
    let mut map = entries(a, 0, m)?;
    let keys = key_set(a, m)?;
    match op {
        "all" => boolean(keys.iter().all(|k| map.contains_key(k))),
        "any" => boolean(keys.iter().any(|k| map.contains_key(k))),
        "only" => boolean(map.keys().all(|k| keys.contains(k))),
        "exact" => boolean(map.keys().eq(keys.iter())),
        _ => {
            map.retain(|k, _| keys.contains(k) == (op == "pick"));
            build(map, m)
        },
    }
}

fn difference(a: &[Arg], m: &mut Meter<'_>, op: &str) -> Output {
    let (mut x, mut y) = (entries(a, 0, m)?, entries(a, 1, m)?);
    if op == "added" {
        std::mem::swap(&mut x, &mut y);
    }
    strings(
        x.into_iter().filter_map(|(k, v)| {
            let selected = if op == "changed" {
                y.get(k).is_some_and(|w| *w != v)
            } else {
                !y.contains_key(k)
            };
            selected.then_some(k)
        }),
        m,
    )
}
