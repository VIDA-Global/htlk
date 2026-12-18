//! A signed decimal integer followed by ms, s, m, h or d. Days are 24 hours.
use super::support::*;
library!("htlk.duration","duration.rs",
    is_valid(string) -> boolean = |a,_,m| boolean(parse(text(a,0,m)?).is_some());
    parse_ms(string) -> integer = |a,_,m| number(parse(text(a,0,m)?).ok_or(E::OperandType)?);
    format_ms(integer) -> string = |a,_,_| string(format!("{}ms",integer(a,0)?));
    seconds(integer) -> integer = |a,_,_| scale(a,1000);
    minutes(integer) -> integer = |a,_,_| scale(a,60_000);
    hours(integer) -> integer = |a,_,_| scale(a,3_600_000);
    days(integer) -> integer = |a,_,_| scale(a,86_400_000);
    is_shorter(integer,integer) -> boolean = |a,_,_| boolean(integer(a,0)?<integer(a,1)?);
    is_longer(integer,integer) -> boolean = |a,_,_| boolean(integer(a,0)?>integer(a,1)?);
    within(integer,integer) -> boolean = |a,_,_| boolean(integer(a,0)?<=integer(a,1)?);
    remaining(integer,integer) -> integer = |a,_,_| number(integer(a,0)?.checked_sub(integer(a,1)?).ok_or(E::OperandType)?.max(0));
);

fn scale(a: &[Arg], factor: i64) -> Output {
    number(integer(a, 0)?.checked_mul(factor).ok_or(E::OperandType)?)
}

fn parse(s: &str) -> Option<i64> {
    for (unit, factor) in [
        ("ms", 1),
        ("s", 1000),
        ("m", 60_000),
        ("h", 3_600_000),
        ("d", 86_400_000),
    ] {
        if let Some(x) = s.strip_suffix(unit) {
            return x.parse::<i64>().ok()?.checked_mul(factor);
        }
    }
    None
}
