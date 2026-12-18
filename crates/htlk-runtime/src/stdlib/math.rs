use super::support::*;
library!("htlk.math","math.rs",
    add_integer(integer,integer) -> integer = |a,_,_| binary(a,i64::checked_add);
    subtract_integer(integer,integer) -> integer = |a,_,_| binary(a,i64::checked_sub);
    multiply_integer(integer,integer) -> integer = |a,_,_| binary(a,i64::checked_mul);
    integer_divide(integer,integer) -> integer = |a,_,_| binary(a,i64::checked_div);
    modulo(integer,integer) -> integer = |a,_,_| binary(a,i64::checked_rem_euclid);
    add_float(float,float) -> float = |a,_,_| float(real(a,0)?+real(a,1)?);
    subtract_float(float,float) -> float = |a,_,_| float(real(a,0)?-real(a,1)?);
    multiply_float(float,float) -> float = |a,_,_| float(real(a,0)?*real(a,1)?);
    divide(float,float) -> float = |a,_,_| float(real(a,0)?/real(a,1)?);
    increment(integer) -> integer = |a,_,_| checked(integer(a,0)?.checked_add(1));
    decrement(integer) -> integer = |a,_,_| checked(integer(a,0)?.checked_sub(1));
    negate_integer(integer) -> integer = |a,_,_| checked(integer(a,0)?.checked_neg());
    negate_float(float) -> float = |a,_,_| float(-real(a,0)?);
    abs_integer(integer) -> integer = |a,_,_| checked(integer(a,0)?.checked_abs());
    abs_float(float) -> float = |a,_,_| float(real(a,0)?.abs());
    sign(t) -> integer = |a,_,_| number(sign(a)?);
    power(integer,integer) -> integer = |a,_,m| {
        let exponent=u32::try_from(integer(a,1)?).map_err(|_|E::OperandType)?;
        m.charge(32)?;
        checked(integer(a,0)?.checked_pow(exponent))
    };
    sqrt(float) -> float = |a,_,_| float(real(a,0)?.sqrt());
    floor(float) -> integer = |a,_,_| rounded(real(a,0)?.floor());
    ceil(float) -> integer = |a,_,_| rounded(real(a,0)?.ceil());
    round(float) -> integer = |a,_,_| rounded(real(a,0)?.round());
    truncate(float) -> integer = |a,_,_| rounded(real(a,0)?.trunc());
    round_to(float,integer) -> float = |a,_,_| {
        let places=index(a,1)?;
        if places>15{return Err(E::OperandType)}
        let scale=10_u64.pow(places as u32) as f64;
        let x=real(a,0)?;
        float(if x.abs()>f64::MAX/scale {x} else {(x*scale).round()/scale})
    };
    clamp_integer(integer,integer,integer) -> integer = |a,_,_| {
        let (lo,hi)=(integer(a,1)?,integer(a,2)?);
        if lo>hi{return Err(E::OperandType)}
        number(integer(a,0)?.clamp(lo,hi))
    };
    clamp_float(float,float,float) -> float = |a,_,_| {
        let (lo,hi)=(real(a,1)?,real(a,2)?);
        if lo>hi{return Err(E::OperandType)}
        float(real(a,0)?.clamp(lo,hi))
    };
    is_zero(t) -> boolean = |a,_,_| boolean(sign(a)?==0);
    is_positive(t) -> boolean = |a,_,_| boolean(sign(a)?>0);
    is_negative(t) -> boolean = |a,_,_| boolean(sign(a)?<0);
    is_non_negative(t) -> boolean = |a,_,_| boolean(sign(a)?>=0);
    is_non_positive(t) -> boolean = |a,_,_| boolean(sign(a)?<=0);
    is_even(integer) -> boolean = |a,_,_| boolean(integer(a,0)?%2==0);
    is_odd(integer) -> boolean = |a,_,_| boolean(integer(a,0)?%2!=0);
    is_divisible_by(integer,integer) -> boolean = |a,_,_| {
        let divisor=integer(a,1)?;
        boolean(divisor == -1 || integer(a,0)?.checked_rem(divisor).ok_or(E::OperandType)?==0)
    };
    is_whole(float) -> boolean = |a,_,_| boolean(real(a,0)?.fract()==0.0);
    percentage(float,float) -> float = |a,_,_| float(real(a,0)?/real(a,1)?*100.0);
    percentage_change(float,float) -> float = |a,_,_| float((real(a,1)?-real(a,0)?)/real(a,0)?.abs()*100.0);
    distance_integer(integer,integer) -> integer = |a,_,_| checked(integer(a,0)?.abs_diff(integer(a,1)?).try_into().ok());
    distance_float(float,float) -> float = |a,_,_| float((real(a,0)?-real(a,1)?).abs());
);

fn checked(n: Option<i64>) -> Output {
    number(n.ok_or(E::OperandType)?)
}

fn binary(a: &[Arg], op: fn(i64, i64) -> Option<i64>) -> Output {
    checked(op(integer(a, 0)?, integer(a, 1)?))
}

fn sign(a: &[Arg]) -> Result<i64, E> {
    match value(a, 0)? {
        Value::Integer(n) => Ok(n.signum()),
        Value::Float(n) => Ok(n.get().total_cmp(&0.0) as i64),
        _ => Err(E::OperandType),
    }
}

fn rounded(x: f64) -> Output {
    if (i64::MIN as f64..-(i64::MIN as f64)).contains(&x) {
        number(x as i64)
    } else {
        Err(E::OperandType)
    }
}
