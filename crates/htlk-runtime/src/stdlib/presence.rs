use super::support::*;
library!("htlk.presence","presence.rs",
    absent(opt_t) -> boolean = |a,_,_| boolean(maybe(a)?.is_none());
    is_null(opt_t) -> boolean = |a,_,_| boolean(matches!(maybe(a)?,Some(Value::Null)));
    is_not_null(opt_t) -> boolean = |a,_,_| boolean(matches!(maybe(a)?,Some(v) if *v!=Value::Null));
    is_nullish(opt_t) -> boolean = |a,_,_| boolean(matches!(maybe(a)?,None|Some(Value::Null)));
    is_empty(t) -> boolean = |a,_,_| boolean(empty(value(a,0)?));
    is_not_empty(t) -> boolean = |a,_,_| boolean(!empty(value(a,0)?));
    has_value(opt_t) -> boolean = |a,_,_| boolean(maybe(a)?.is_some_and(|v|*v!=Value::Null&&!empty(v)));
    require_present(opt_t) -> t = |a,_,m| optional(Some(value(a,0)?),m);
    default_if_absent(opt_t,t) -> t = |a,_,m| optional(Some(maybe(a)?.unwrap_or(value(a,1)?)),m);
    default_if_null(t,t) -> t = |a,_,m| optional(Some(value(a,usize::from(*value(a,0)?==Value::Null))?),m);
    default_if_empty(t,t) -> t = |a,_,m| optional(Some(value(a,usize::from(empty(value(a,0)?)))?),m);
    coalesce(opt_t,t) -> t = |a,_,m| optional(Some(maybe(a)?.filter(|v|**v!=Value::Null).unwrap_or(value(a,1)?)),m);
    require_non_null(opt_t) -> t = |a,_,m| {
        let x=value(a,0)?;
        if *x==Value::Null {return Err(E::OperandType);}
        optional(Some(x),m)
    };
);

fn maybe(a: &[Arg]) -> Result<Option<&Value>, E> {
    match value(a, 0) {
        Ok(v) => Ok(Some(v)),
        Err(E::AbsentOperand) => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn empty(x: &Value) -> bool {
    match x {
        Value::Array(v) => v.is_empty(),
        Value::Map(v) => v.is_empty(),
        Value::Bytes(v) => v.is_empty(),
        Value::Text(v) => v.is_empty(),
        _ => false,
    }
}
