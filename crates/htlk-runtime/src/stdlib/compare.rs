use super::support::*;
library!("htlk.compare","compare.rs",
    deep_equal(t,t) -> boolean = |a,_,m| boolean(equal(a,m)?);
    deep_not_equal(t,t) -> boolean = |a,_,m| boolean(!equal(a,m)?);
    changed(t,t) -> boolean = |a,_,m| boolean(!equal(a,m)?);
    unchanged(t,t) -> boolean = |a,_,m| boolean(equal(a,m)?);
    between(t,t,t) -> boolean = |a,_,m| boolean(between(a,m,false)?);
    between_exclusive(t,t,t) -> boolean = |a,_,m| boolean(between(a,m,true)?);
    outside(t,t,t) -> boolean = |a,_,m| boolean(!between(a,m,false)?);
    one_of(t,list_t) -> boolean = |a,_,m| boolean(member(a,m)?);
    none_of(t,list_t) -> boolean = |a,_,m| boolean(!member(a,m)?);
    compare(t,t) -> integer = |a,_,m| number(order(a,m)? as i64);
    minimum(t,t) -> t = |a,_,m| optional(Some(value(a,usize::from(order(a,m)?.is_gt()))?),m);
    maximum(t,t) -> t = |a,_,m| optional(Some(value(a,usize::from(order(a,m)?.is_lt()))?),m);
    approx_equal(float,float,float) -> boolean = |a,_,_| boolean((real(a,0)?-real(a,1)?).abs()<=real(a,2)?);
    within_percent(float,float,float) -> boolean = |a,_,_| {
        let (x,y,p)=(real(a,0)?,real(a,1)?,real(a,2)?);
        boolean(if y==0.0 {x==y && p>=0.0} else {(x/y-1.0).abs()<=p/100.0})
    };
);

fn equal(a: &[Arg], m: &mut Meter<'_>) -> Result<bool, E> {
    m.inspect(value(a, 0)?)?;
    Ok(value(a, 0)? == value(a, 1)?)
}

fn member(a: &[Arg], m: &mut Meter<'_>) -> Result<bool, E> {
    m.inspect(value(a, 1)?)?;
    Ok(array(a, 1, m)?.contains(value(a, 0)?))
}

fn order(a: &[Arg], m: &mut Meter<'_>) -> Result<std::cmp::Ordering, E> {
    m.inspect(value(a, 0)?)?;
    compare(value(a, 0)?, value(a, 1)?)
}

fn between(a: &[Arg], m: &mut Meter<'_>, exclusive: bool) -> Result<bool, E> {
    let left = order(a, m)?;
    let right = compare(value(a, 0)?, value(a, 2)?)?;
    Ok(if exclusive {
        left.is_gt() && right.is_lt()
    } else {
        !left.is_lt() && !right.is_gt()
    })
}
