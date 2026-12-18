use super::support::*;
use std::collections::BTreeMap;
library!("htlk.set","sets.rs",
    contains(list_t,t) -> boolean = |a,_,m| {m.inspect(value(a,0)?)?;boolean(array(a,0,m)?.contains(value(a,1)?))};
    cardinality(list_t) -> integer = |a,_,m| number(members(a,0,m)?.len() as i64);
    equals(list_t,list_t) -> boolean = |a,_,m| operation(a,m,"equals");
    is_subset(list_t,list_t) -> boolean = |a,_,m| operation(a,m,"subset");
    is_proper_subset(list_t,list_t) -> boolean = |a,_,m| operation(a,m,"proper_subset");
    is_superset(list_t,list_t) -> boolean = |a,_,m| operation(a,m,"superset");
    is_proper_superset(list_t,list_t) -> boolean = |a,_,m| operation(a,m,"proper_superset");
    is_disjoint(list_t,list_t) -> boolean = |a,_,m| operation(a,m,"disjoint");
    intersects(list_t,list_t) -> boolean = |a,_,m| operation(a,m,"intersects");
    union(list_t,list_t) -> list_t = |a,_,m| operation(a,m,"union");
    intersection(list_t,list_t) -> list_t = |a,_,m| operation(a,m,"intersection");
    difference(list_t,list_t) -> list_t = |a,_,m| operation(a,m,"difference");
    symmetric_difference(list_t,list_t) -> list_t = |a,_,m| operation(a,m,"symmetric");
    jaccard_similarity(list_t,list_t) -> float = |a,_,m| operation(a,m,"jaccard");
);
type Members<'a> = BTreeMap<Vec<u8>, (usize, &'a Value)>;

fn members<'a>(a: &'a [Arg], i: usize, m: &mut Meter<'_>) -> Result<Members<'a>, E> {
    let mut set = Members::new();
    let xs = array(a, i, m)?;
    let size = m.inspect(value(a, i)?)?;
    m.charge((size as u64).saturating_mul(2 + u64::from(xs.len().max(1).ilog2())))?;
    for (i, x) in xs.iter().enumerate() {
        set.entry(htlk_executable::cbor::encode(x, m.codec_limits())?)
            .or_insert((i, x));
    }
    Ok(set)
}

fn operation(a: &[Arg], m: &mut Meter<'_>, op: &str) -> Output {
    let (left, right) = (members(a, 0, m)?, members(a, 1, m)?);
    let n = left.keys().filter(|k| right.contains_key(*k)).count();
    let (l, r) = (left.len(), right.len());
    match op {
        "union" | "intersection" | "difference" | "symmetric" => combine(&left, &right, op, m),
        _ => relation(op, l, r, n),
    }
}

fn relation(op: &str, l: usize, r: usize, n: usize) -> Output {
    match op {
        "equals" => boolean((n, n) == (l, r)),
        "subset" | "proper_subset" => subset(n, l, r, op == "proper_subset"),
        "superset" | "proper_superset" => subset(n, r, l, op == "proper_superset"),
        "intersects" => boolean(n > 0),
        "disjoint" => boolean(n == 0),
        "jaccard" => float(if l + r == 0 {
            1.0
        } else {
            n as f64 / (l + r - n) as f64
        }),
        _ => Err(E::OperandType),
    }
}

fn subset(common: usize, left: usize, right: usize, proper: bool) -> Output {
    boolean(common == left && (!proper || left < right))
}

fn combine<'a>(left: &Members<'a>, right: &Members<'a>, op: &str, m: &mut Meter<'_>) -> Output {
    let mut xs = left
        .iter()
        .filter(|(k, _)| op == "union" || right.contains_key(*k) == (op == "intersection"))
        .map(|(_, x)| *x)
        .collect::<Vec<_>>();
    if matches!(op, "union" | "symmetric") {
        let offset = left.values().map(|(i, _)| i + 1).max().unwrap_or_default();
        xs.extend(
            right
                .iter()
                .filter(|(k, _)| !left.contains_key(*k))
                .map(|(_, (i, x))| (i + offset, *x)),
        );
    }
    xs.sort_unstable_by_key(|(i, _)| *i);
    collect(xs.into_iter().map(|(_, x)| x), m)
}
