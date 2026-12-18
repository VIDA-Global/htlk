//! Explicit UTC instants only (time 0.3.55); no host clock or local timezone.
use super::support::*;
use time::{
    Date, Duration, OffsetDateTime, Time, format_description::well_known::Rfc3339,
    macros::format_description,
};
library!("htlk.time","temporal.rs",
    is_date(string) -> boolean = |a,_,m| boolean(date(text(a,0,m)?).is_ok());
    is_time(string) -> boolean = |a,_,m| boolean(Time::parse(text(a,0,m)?,format_description!("[hour]:[minute]:[second]")).is_ok());
    is_datetime(string) -> boolean = |a,_,m| boolean(parse(text(a,0,m)?).is_ok());
    is_rfc3339(string) -> boolean = |a,_,m| boolean(parse(text(a,0,m)?).is_ok());
    is_iso8601(string) -> boolean = |a,_,m| {let s=text(a,0,m)?;boolean(parse(s).is_ok()||date(s).is_ok())};
    is_before(string,string) -> boolean = |a,_,m| boolean(at(a,0,m)?<at(a,1,m)?);
    is_after(string,string) -> boolean = |a,_,m| boolean(at(a,0,m)?>at(a,1,m)?);
    is_same_instant(string,string) -> boolean = |a,_,m| boolean(at(a,0,m)?==at(a,1,m)?);
    is_same_day(string,string) -> boolean = |a,_,m| boolean(day(a,0,m)?==day(a,1,m)?);
    between(string,string,string) -> boolean = |a,_,m| boolean((at(a,1,m)?..=at(a,2,m)?).contains(&at(a,0,m)?));
    is_expired(string,string) -> boolean = |a,_,m| boolean(at(a,0,m)?<=at(a,1,m)?);
    is_fresh(string,string,integer) -> boolean = |a,_,m| {
        let age=at(a,1,m)?-at(a,0,m)?;
        boolean(age>=Duration::ZERO&&age<=Duration::milliseconds(integer(a,2)?))
    };
    is_weekday(string) -> boolean = |a,_,m| boolean(day(a,0,m)?.weekday().number_from_monday()<=5);
    is_weekend(string) -> boolean = |a,_,m| boolean(day(a,0,m)?.weekday().number_from_monday()>5);
    is_leap_year(integer) -> boolean = |a,_,_| {let y=integer(a,0)?;boolean(y%4==0&&(y%100!=0||y%400==0))};
    year(string) -> integer = |a,_,m| number(i64::from(day(a,0,m)?.year()));
    month(string) -> integer = |a,_,m| number(day(a,0,m)?.month() as i64);
    day(string) -> integer = |a,_,m| number(i64::from(day(a,0,m)?.day()));
    hour(string) -> integer = |a,_,m| number(i64::from(at(a,0,m)?.hour()));
    minute(string) -> integer = |a,_,m| number(i64::from(at(a,0,m)?.minute()));
    second(string) -> integer = |a,_,m| number(i64::from(at(a,0,m)?.second()));
    day_of_week(string) -> integer = |a,_,m| number(i64::from(day(a,0,m)?.weekday().number_from_monday()));
    to_unix_ms(string) -> integer = |a,_,m| number(at(a,0,m)?.unix_timestamp_nanos().div_euclid(1_000_000) as i64);
    from_unix_ms(integer) -> string = |a,_,_| stamp(OffsetDateTime::from_unix_timestamp_nanos(i128::from(integer(a,0)?)*1_000_000).map_err(|_|E::OperandType)?);
    to_utc(string) -> string = |a,_,m| stamp(at(a,0,m)?);
    add_ms(string,integer) -> string = |a,_,m| stamp(at(a,0,m)?.checked_add(Duration::milliseconds(integer(a,1)?)).ok_or(E::OperandType)?);
    subtract_ms(string,integer) -> string = |a,_,m| stamp(at(a,0,m)?.checked_sub(Duration::milliseconds(integer(a,1)?)).ok_or(E::OperandType)?);
    difference_ms(string,string) -> integer = |a,_,m| number((at(a,0,m)?-at(a,1,m)?).whole_milliseconds() as i64);
);

fn date(s: &str) -> Result<Date, E> {
    Date::parse(s, format_description!("[year]-[month]-[day]")).map_err(|_| E::OperandType)
}

fn parse(s: &str) -> Result<OffsetDateTime, E> {
    OffsetDateTime::parse(s, &Rfc3339)
        .map_err(|_| E::OperandType)?
        .checked_to_offset(time::UtcOffset::UTC)
        .ok_or(E::OperandType)
}

fn day(a: &[Arg], i: usize, m: &mut Meter<'_>) -> Result<Date, E> {
    let s = text(a, i, m)?;
    date(s).or_else(|_| parse(s).map(|v| v.date()))
}

fn at(a: &[Arg], i: usize, m: &mut Meter<'_>) -> Result<OffsetDateTime, E> {
    parse(text(a, i, m)?)
}

fn stamp(x: OffsetDateTime) -> Output {
    string(x.format(&Rfc3339).map_err(|_| E::OperandType)?)
}
