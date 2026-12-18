//! Immutable, bounded list operations.
use super::support::*;
use htlk_executable::cbor::Map;

library!("htlk.list", "list.rs",
    is_empty(list_t) -> boolean = |a,_,m| boolean(array(a,0,m)?.is_empty());
    is_not_empty(list_t) -> boolean = |a,_,m| boolean(!array(a,0,m)?.is_empty());
    first(list_t) -> opt_t = |a,_,m| optional(array(a,0,m)?.first(),m);
    last(list_t) -> opt_t = |a,_,m| optional(array(a,0,m)?.last(),m);
    get(list_t,integer) -> opt_t = |a,_,m| optional(array(a,0,m)?.get(index(a,1)?),m);
    append(list_t,t) -> list_t = |a,_,m| collect(array(a,0,m)?.iter().chain([value(a,1)?]),m);
    prepend(list_t,t) -> list_t = |a,_,m| collect(std::iter::once(value(a,1)?).chain(array(a,0,m)?),m);
    concat(list_t,list_t) -> list_t = |a,_,m| collect(array(a,0,m)?.iter().chain(array(a,1,m)?),m);
    reverse(list_t) -> list_t = |a,_,m| collect(array(a,0,m)?.iter().rev(),m);
    slice(list_t,integer,integer) -> list_t = |a,_,m| collect(array(a,0,m)?.get(index(a,1)?..index(a,2)?).ok_or(E::InvalidProjection)?,m);
    take(list_t,integer) -> list_t = |a,_,m| collect(array(a,0,m)?.iter().take(index(a,1)?),m);
    drop(list_t,integer) -> list_t = |a,_,m| collect(array(a,0,m)?.iter().skip(index(a,1)?),m);
    contains(list_t,t) -> boolean = |a,_,m| boolean(positions(a,m)?.next().is_some());
    index_of(list_t,t) -> opt_integer = |a,_,m| position(positions(a,m)?.next());
    last_index_of(list_t,t) -> opt_integer = |a,_,m| position(positions(a,m)?.next_back());
    count(list_t,t) -> integer = |a,_,m| number(positions(a,m)?.count() as i64);
    contains_all(list_t,list_t) -> boolean = |a,_,m| membership(a,m,"all");
    contains_any(list_t,list_t) -> boolean = |a,_,m| membership(a,m,"any");
    contains_none(list_t,list_t) -> boolean = |a,_,m| membership(a,m,"none");
    distinct(list_t) -> list_t = |a,_,m| unique(a,m,"distinct");
    duplicates(list_t) -> list_t = |a,_,m| unique(a,m,"duplicates");
    is_unique(list_t) -> boolean = |a,_,m| unique(a,m,"unique");
    has_duplicates(list_t) -> boolean = |a,_,m| unique(a,m,"repeated");
    sort(list_t) -> list_t = |a,_,m| ordered(a,m,false,false);
    sort_desc(list_t) -> list_t = |a,_,m| ordered(a,m,true,false);
    is_sorted(list_t) -> boolean = |a,_,m| ordered(a,m,false,true);
    is_sorted_desc(list_t) -> boolean = |a,_,m| ordered(a,m,true,true);
    all(list_t,predicate) -> boolean = |a,c,m| higher(a,c,m,"all");
    any(list_t,predicate) -> boolean = |a,c,m| higher(a,c,m,"any");
    none(list_t,predicate) -> boolean = |a,c,m| higher(a,c,m,"none");
    exactly_one(list_t,predicate) -> boolean = |a,c,m| higher(a,c,m,"one");
    count_where(list_t,predicate) -> integer = |a,c,m| higher(a,c,m,"count");
    find(list_t,predicate) -> opt_t = |a,c,m| higher(a,c,m,"find");
    find_index(list_t,predicate) -> opt_integer = |a,c,m| higher(a,c,m,"index");
    filter(list_t,predicate) -> list_t = |a,c,m| higher(a,c,m,"filter");
    reject(list_t,predicate) -> list_t = |a,c,m| higher(a,c,m,"reject");
    map(list_t,transform) -> list_u = |a,c,m| higher(a,c,m,"map");
    partition(list_t,predicate) -> partition = |a,c,m| higher(a,c,m,"partition");
    range(integer,integer,integer) -> list_integer = range;
    flatten(list_list_t) -> list_t = flatten;
    chunk(list_t,integer) -> list_list_t = chunk;
    zip(list_t,list_u) -> list_pair = zip;
);

fn position(i: Option<usize>) -> Output {
    i.map_or(Ok(V::Absent), |i| number(i as i64))
}

fn positions<'a>(
    a: &'a [Arg],
    m: &mut Meter<'_>,
) -> Result<impl DoubleEndedIterator<Item = usize> + 'a, E> {
    let xs = array(a, 0, m)?;
    let needle = value(a, 1)?;
    m.inspect(value(a, 0)?)?;
    Ok(xs
        .iter()
        .enumerate()
        .filter_map(move |(i, x)| (x == needle).then_some(i)))
}

fn membership(a: &[Arg], m: &mut Meter<'_>, op: &str) -> Output {
    let xs = array(a, 0, m)?;
    let ys = array(a, 1, m)?;
    let size = m.inspect(value(a, 0)?)?;
    for y in ys {
        m.charge(size as u64)?;
        if xs.contains(y) != (op == "all") {
            return boolean(op == "any");
        }
    }
    boolean(op != "any")
}

fn unique(a: &[Arg], m: &mut Meter<'_>, op: &str) -> Output {
    let xs = array(a, 0, m)?;
    let mut seen = std::collections::BTreeMap::new();
    let mut out = Items::default();
    for x in xs {
        let key = member_key(x, xs.len(), m)?;
        let count = seen.entry(key).or_insert(0usize);
        *count += 1;
        match (op, *count) {
            ("unique", 2) => return boolean(false),
            ("repeated", 2) => return boolean(true),
            ("distinct", 1) | ("duplicates", 2) => out.push(x, m)?,
            _ => {},
        }
    }
    finish_unique(op, out)
}

fn member_key(x: &Value, n: usize, m: &mut Meter<'_>) -> Result<Vec<u8>, E> {
    let key = htlk_executable::cbor::encode(x, m.codec_limits())?;
    m.charge((key.len() as u64).saturating_mul(u64::from(n.ilog2()) + 1))?;
    Ok(key)
}

fn finish_unique(op: &str, out: Items) -> Output {
    match op {
        "unique" => boolean(true),
        "repeated" => boolean(false),
        _ => out.finish(),
    }
}

fn ordered(a: &[Arg], m: &mut Meter<'_>, desc: bool, check: bool) -> Output {
    let xs = array(a, 0, m)?;
    let bytes = m.inspect(value(a, 0)?)?;
    if let Some(first) = xs.first() {
        for x in xs {
            compare(first, x)?;
        }
    }
    let cmp = |x: &Value, y: &Value| {
        let order = compare(x, y).expect("validated scalar type");
        if desc {
            order.reverse()
        } else {
            order
        }
    };
    if check {
        return boolean(xs.is_sorted_by(|x, y| !cmp(x, y).is_gt()));
    }
    m.charge((bytes as u64).saturating_mul(u64::from(xs.len().max(1).ilog2()) + 1))?;
    let mut sorted = xs.iter().collect::<Vec<_>>();
    sorted.sort_by(|x, y| cmp(x, y));
    collect(sorted, m)
}

fn higher(a: &[Arg], c: &Context<'_>, m: &mut Meter<'_>, op: &str) -> Output {
    let mut out = Items::default();
    let mut other = Items::default();
    let mut count = 0;
    for (i, x) in array(a, 0, m)?.iter().enumerate() {
        let V::Present(result) = c.invoke_callback(1, &[V::Present(m.copy_value(x)?)], m)? else {
            return Err(E::AbsentOperand);
        };
        if op == "map" {
            out.push(&result, m)?;
            continue;
        }
        let Value::Bool(matches) = result else {
            return Err(E::OperandType);
        };
        count += i64::from(matches);
        if let Some(answer) = short_circuit(op, matches, count, i, x, m) {
            return answer;
        }
        accumulate(op, matches, x, &mut out, &mut other, m)?;
    }
    finish_higher(op, count, out, other)
}

fn short_circuit(
    op: &str,
    matched: bool,
    count: i64,
    i: usize,
    x: &Value,
    m: &mut Meter<'_>,
) -> Option<Output> {
    Some(match (op, matched) {
        ("any", true) => boolean(true),
        ("all", false) | ("none", true) => boolean(false),
        ("one", true) if count > 1 => boolean(false),
        ("find", true) => optional(Some(x), m),
        ("index", true) => position(Some(i)),
        _ => return None,
    })
}

fn accumulate(
    op: &str,
    matched: bool,
    x: &Value,
    out: &mut Items,
    other: &mut Items,
    m: &mut Meter<'_>,
) -> Result<(), E> {
    match (op, matched) {
        ("filter" | "partition", true) | ("reject", false) => out.push(x, m),
        ("partition", false) => other.push(x, m),
        _ => Ok(()),
    }
}

fn finish_higher(op: &str, count: i64, out: Items, other: Items) -> Output {
    match op {
        "all" | "none" => boolean(true),
        "any" => boolean(false),
        "one" => boolean(count == 1),
        "count" => number(count),
        "find" | "index" => Ok(V::Absent),
        "partition" => partition(out, other),
        _ => out.finish(),
    }
}

fn partition(out: Items, other: Items) -> Output {
    let (V::Present(left), V::Present(right)) = (out.finish()?, other.finish()?) else {
        return Err(E::OperandType);
    };
    Ok(V::Present(Value::Map(Map::try_from_entries([
        ("matching".into(), left),
        ("other".into(), right),
    ])?)))
}

fn range(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    let (mut x, end, step) = (integer(a, 0)?, integer(a, 1)?, integer(a, 2)?);
    if step == 0 {
        return Err(E::InvalidProjection);
    }
    let mut out = Items::default();
    while x.cmp(&end) == 0.cmp(&step) {
        m.visit(1)?;
        out.push(&Value::Integer(x), m)?;
        let Some(next) = x.checked_add(step) else {
            break;
        };
        x = next;
    }
    out.finish()
}

fn flatten(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    let mut out = Items::default();
    for x in array(a, 0, m)? {
        let Value::Array(xs) = x else {
            return Err(E::OperandType);
        };
        m.visit(xs.len() as u64)?;
        for item in xs {
            out.push(item, m)?;
        }
    }
    out.finish()
}

fn chunk(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    let n = index(a, 1)?;
    if n == 0 {
        return Err(E::InvalidProjection);
    }
    let mut out = Items::default();
    m.inspect(value(a, 0)?)?;
    for xs in array(a, 0, m)?.chunks(n) {
        out.push(&Value::Array(xs.to_vec()), m)?;
    }
    out.finish()
}

fn zip(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    let mut out = Items::default();
    for (x, y) in array(a, 0, m)?.iter().zip(array(a, 1, m)?) {
        let row = Map::try_from_entries([
            ("first".into(), m.copy_value(x)?),
            ("second".into(), m.copy_value(y)?),
        ])?;
        out.push(&Value::Map(row), m)?;
    }
    out.finish()
}
