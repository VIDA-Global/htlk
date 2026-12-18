//! Checked integer folds and finite ordered binary64 reductions.
use super::support::*;
library!("htlk.stats","stats.rs",
    sum_integer(list_integer) -> integer = |a,_,m| fold(a,m,0,i64::checked_add);
    product_integer(list_integer) -> integer = |a,_,m| fold(a,m,1,i64::checked_mul);
    sum_float(list_float) -> float = |a,_,m| float(samples(a,0,m)?.iter().sum());
    product_float(list_float) -> float = |a,_,m| float(samples(a,0,m)?.iter().product());
    min(list_t) -> opt_t = |a,_,m| extreme(a,m,false);
    max(list_t) -> opt_t = |a,_,m| extreme(a,m,true);
    mean(list_t) -> opt_float = |a,_,m| aggregate(a,m,"mean");
    median(list_t) -> opt_float = |a,_,m| aggregate(a,m,"median");
    modes(list_t) -> list_t = modes;
    range(list_t) -> opt_float = |a,_,m| aggregate(a,m,"range");
    variance(list_t) -> opt_float = |a,_,m| aggregate(a,m,"variance");
    stddev(list_t) -> opt_float = |a,_,m| aggregate(a,m,"stddev");
    percentile(list_t,float) -> opt_float = |a,_,m| aggregate(a,m,"percentile");
    weighted_mean(list_t,list_float) -> opt_float = |a,_,m| aggregate(a,m,"weighted");
    frequency(list_t,t) -> integer = |a,_,m| {
        m.inspect(value(a,0)?)?;
        let item=value(a,1)?;
        number(array(a,0,m)?.iter().filter(|x|*x==item).count() as i64)
    };
    ratio(float,float) -> float = |a,_,_| float(real(a,0)?/real(a,1)?);
    is_increasing(list_t) -> boolean = |a,_,m| sequence(a,m,std::cmp::Ordering::Less);
    is_decreasing(list_t) -> boolean = |a,_,m| sequence(a,m,std::cmp::Ordering::Greater);
    is_constant(list_t) -> boolean = |a,_,m| {m.inspect(value(a,0)?)?;boolean(array(a,0,m)?.windows(2).all(|x|x[0]==x[1]))};
    is_within_tolerance(list_t,float) -> boolean = |a,_,m| aggregate(a,m,"tolerance");
);

fn fold(a: &[Arg], m: &mut Meter<'_>, init: i64, op: fn(i64, i64) -> Option<i64>) -> Output {
    let mut n = init;
    for v in array(a, 0, m)? {
        let Value::Integer(x) = v else {
            return Err(E::OperandType);
        };
        n = op(n, *x).ok_or(E::OperandType)?;
    }
    number(n)
}

fn samples(a: &[Arg], i: usize, m: &mut Meter<'_>) -> Result<Vec<f64>, E> {
    array(a, i, m)?
        .iter()
        .map(|v| match v {
            Value::Integer(x) => Ok(*x as f64),
            Value::Float(x) => Ok(x.get()),
            _ => Err(E::OperandType),
        })
        .collect()
}

fn sequence(a: &[Arg], m: &mut Meter<'_>, order: std::cmp::Ordering) -> Output {
    m.inspect(value(a, 0)?)?;
    for xs in array(a, 0, m)?.windows(2) {
        if compare(&xs[0], &xs[1])? != order {
            return boolean(false);
        }
    }
    boolean(true)
}

fn extreme(a: &[Arg], m: &mut Meter<'_>, max: bool) -> Output {
    let xs = array(a, 0, m)?;
    m.inspect(value(a, 0)?)?;
    let Some(mut best) = xs.first() else {
        return Ok(V::Absent);
    };
    for x in xs {
        if compare(x, best)?.is_gt() == max {
            best = x;
        }
    }
    optional(Some(best), m)
}

fn modes(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    let xs = array(a, 0, m)?;
    let mut counts = std::collections::BTreeMap::new();
    let size = m.inspect(value(a, 0)?)?;
    m.charge((size as u64).saturating_mul(1 + u64::from(xs.len().max(1).ilog2())))?;
    for (i, x) in xs.iter().enumerate() {
        let key = htlk_executable::cbor::encode(x, m.codec_limits())?;
        counts.entry(key).or_insert((i, 0usize)).1 += 1;
    }
    let high = counts.values().map(|x| x.1).max().unwrap_or_default();
    let mut ids = counts
        .into_values()
        .filter_map(|(i, n)| (n == high).then_some(i))
        .collect::<Vec<_>>();
    ids.sort_unstable();
    collect(ids.into_iter().map(|i| &xs[i]), m)
}

fn aggregate(a: &[Arg], m: &mut Meter<'_>, mode: &str) -> Output {
    let xs = samples(a, 0, m)?;
    if mode == "weighted" {
        return weighted(&xs, samples(a, 1, m)?);
    }
    if xs.is_empty() {
        return if mode == "tolerance" {
            boolean(true)
        } else {
            Ok(V::Absent)
        };
    }
    let n = xs.len() as f64;
    match mode {
        "mean" => float(xs.iter().sum::<f64>() / n),
        "variance" | "stddev" => dispersion(&xs, mode),
        "range" | "tolerance" => spread(&xs, a, mode),
        _ => percentile(xs, a, m, mode),
    }
}

fn weighted(xs: &[f64], weights: Vec<f64>) -> Output {
    if xs.len() != weights.len() || weights.iter().any(|w| *w < 0.0) {
        return Err(E::OperandType);
    }
    let total = weights.iter().sum::<f64>();
    if total == 0.0 {
        return Ok(V::Absent);
    }
    if !total.is_finite() {
        return Err(E::OperandType);
    }
    float(xs.iter().zip(weights).map(|(x, w)| x * w).sum::<f64>() / total)
}

fn dispersion(xs: &[f64], mode: &str) -> Output {
    let n = xs.len() as f64;
    let mean = xs.iter().sum::<f64>() / n;
    let variance = xs.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / n;
    float(if mode == "variance" {
        variance
    } else {
        variance.sqrt()
    })
}

fn spread(xs: &[f64], a: &[Arg], mode: &str) -> Output {
    let lo = xs.iter().copied().fold(xs[0], f64::min);
    let hi = xs.iter().copied().fold(xs[0], f64::max);
    if mode == "range" {
        float(hi - lo)
    } else {
        boolean(hi - lo <= real(a, 1)?)
    }
}

fn percentile(mut xs: Vec<f64>, a: &[Arg], m: &mut Meter<'_>, mode: &str) -> Output {
    let n = xs.len() as f64;
    let p = if mode == "median" {
        50.0
    } else {
        real(a, 1)?
    };
    if !(0.0..=100.0).contains(&p) {
        return Err(E::OperandType);
    }
    m.charge((xs.len() as u64).saturating_mul(u64::from(xs.len().ilog2())))?;
    xs.sort_unstable_by(f64::total_cmp);
    let pos = p / 100.0 * (n - 1.0);
    let frac = pos.fract();
    float(xs[pos.floor() as usize] * (1.0 - frac) + xs[pos.ceil() as usize] * frac)
}
