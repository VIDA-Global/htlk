use super::support::*;
use htlk_executable::{JsonDocument, cbor::FiniteFloat};
library!("htlk.convert","convert.rs",
    to_string(t) -> string = |a,_,m| match value(a,0)? {
        Value::Integer(n)=>string(n.to_string()),Value::Float(n)=>string(ryu_js::Buffer::new().format_finite(n.get())),
        Value::Bool(b)=>string(b.to_string()),Value::Null=>string("null"),
        Value::Text(s)=>{m.charge(s.len() as u64)?;string(s)},_=>Err(E::OperandType)
    };
    to_integer(string) -> integer = |a,_,m| number(text(a,0,m)?.parse().map_err(|_|E::OperandType)?);
    to_float(string) -> float = |a,_,m| float(text(a,0,m)?.parse().map_err(|_|E::OperandType)?);
    to_boolean(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.parse().map_err(|_|E::OperandType)?);
    try_integer(string) -> opt_integer = |a,_,m| parsed(text(a,0,m)?.parse().ok().map(Value::Integer));
    try_boolean(string) -> opt_boolean = |a,_,m| parsed(text(a,0,m)?.parse().ok().map(Value::Bool));
    try_float(string) -> opt_float = |a,_,m| parsed(text(a,0,m)?.parse().ok().and_then(|v|FiniteFloat::new(v).ok()).map(Value::Float));
    to_bytes(string) -> bytes = |a,_,m| Ok(V::Present(Value::Bytes(text(a,0,m)?.as_bytes().to_vec())));
    from_bytes(bytes) -> string = |a,_,m| string(std::str::from_utf8(bytes(a,0,m)?).map_err(|_|E::OperandType)?);
    to_json(t) -> json = |a,_,m| {
        let x=value(a,0)?;
        m.inspect(x)?;
        JsonDocument::from_value(x,m.codec_limits())?;
        optional(Some(x),m)
    };
    parse_integer(string,integer) -> integer = |a,_,m| number(i64::from_str_radix(text(a,0,m)?,radix(a)?).map_err(|_|E::OperandType)?);
    format_integer(integer,integer) -> string = |a,_,m| {
        let n=integer(a,0)?;
        let base=u64::from(radix(a)?);
        let mut x=n.unsigned_abs();
        let mut out=String::new();
        loop {
            out.push(char::from_digit((x%base) as u32,base as u32).ok_or(E::OperandType)?);
            x/=base;
            if x==0{break}
        }
        if n<0{out.push('-');}
        bounded(out.len(),m)?;
        string(out.chars().rev().collect::<String>())
    };
    format_float(float,integer) -> string = |a,_,m| {
        let precision=index(a,1)?;
        if precision>324 {return Err(E::OperandType)}
        m.charge(precision as u64+310)?;
        string(format!("{:.*}",precision,real(a,0)?))
    };
);

fn parsed(v: Option<Value>) -> Output {
    Ok(v.map_or(V::Absent, V::Present))
}

fn radix(a: &[Arg]) -> Result<u32, E> {
    let n = integer(a, 1)?;
    if (2..=36).contains(&n) {
        Ok(n as u32)
    } else {
        Err(E::OperandType)
    }
}
