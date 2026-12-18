use super::support::*;
library!("htlk.bytes","binary.rs",
    equals(bytes,bytes) -> boolean = |a,_,m| boolean(bytes(a,0,m)?==bytes(a,1,m)?);
    is_empty(bytes) -> boolean = |a,_,m| boolean(bytes(a,0,m)?.is_empty());
    contains(bytes,bytes) -> boolean = |a,_,m| boolean(position(a,m)?.is_some());
    starts_with(bytes,bytes) -> boolean = |a,_,m| boolean(bytes(a,0,m)?.starts_with(bytes(a,1,m)?));
    ends_with(bytes,bytes) -> boolean = |a,_,m| boolean(bytes(a,0,m)?.ends_with(bytes(a,1,m)?));
    get(bytes,integer) -> opt_integer = |a,_,m| bytes(a,0,m)?.get(index(a,1)?).map_or(Ok(V::Absent),|b|number(i64::from(*b)));
    slice(bytes,integer,integer) -> bytes = |a,_,m| {
        let s=bytes(a,0,m)?.get(index(a,1)?..index(a,2)?).ok_or(E::InvalidProjection)?;
        Ok(V::Present(Value::Bytes(s.to_vec())))
    };
    concat(bytes,bytes) -> bytes = |a,_,m| {
        let (x,y)=(bytes(a,0,m)?,bytes(a,1,m)?);
        bounded(x.len()+y.len(),m)?;
        Ok(V::Present(Value::Bytes([x,y].concat())))
    };
    index_of(bytes,bytes) -> opt_integer = |a,_,m| position(a,m)?.map_or(Ok(V::Absent),|i|number(i as i64));
    to_list(bytes) -> list_integer = |a,_,m| {
        let xs=bytes(a,0,m)?;
        m.visit(xs.len() as u64)?;
        let mut out=Items::default();
        for &x in xs {out.push(&Value::Integer(i64::from(x)),m)?;}
        out.finish()
    };
    from_list(list_integer) -> bytes = |a,_,m| {
        let xs=array(a,0,m)?;
        let bs=xs.iter().map(|x|match x{Value::Integer(n)=>u8::try_from(*n).map_err(|_|E::OperandType),_=>Err(E::OperandType)}).collect::<Result<_,_>>()?;
        Ok(V::Present(Value::Bytes(bs)))
    };
);

fn position(a: &[Arg], m: &mut Meter<'_>) -> Result<Option<usize>, E> {
    let (x, y) = (bytes(a, 0, m)?, bytes(a, 1, m)?);
    if y.is_empty() {
        return Ok(Some(0));
    }
    m.charge((x.len() as u64).saturating_mul(y.len() as u64))?;
    Ok(x.windows(y.len()).position(|s| s == y))
}
