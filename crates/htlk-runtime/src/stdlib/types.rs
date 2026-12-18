use super::support::*;
use htlk_executable::{JsonDocument, JsonError};
library!("htlk.type","types.rs",
    type_of(t) -> string = |a,_,_| string(kind(value(a,0)?));
    is_string(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Text(_)));
    is_integer(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Integer(_)));
    is_float(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Float(_)));
    is_number(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Float(_)|Value::Integer(_)));
    is_boolean(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Bool(_)));
    is_bytes(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Bytes(_)));
    is_list(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Array(_)));
    is_map(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Map(_)));
    is_object(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Map(_)));
    is_record(t) -> boolean = |_,c,_| boolean(matches!(c.parameters()[0].value_type().kind(),htlk_executable::ValueTypeKind::Record(_)));
    is_regex(t) -> boolean = |_,c,_| boolean(matches!(c.parameters()[0].value_type().kind(),htlk_executable::ValueTypeKind::Builtin(htlk_executable::BuiltinType::Regex)));
    is_collection(t) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Array(_)|Value::Map(_)));
    is_scalar(t) -> boolean = |a,_,_| boolean(!matches!(value(a,0)?,Value::Array(_)|Value::Map(_)|Value::Bytes(_)));
    same_type(t,u) -> boolean = |a,_,_| boolean(kind(value(a,0)?)==kind(value(a,1)?));
    is_homogeneous(list_t) -> boolean = |a,_,m| boolean(array(a,0,m)?.windows(2).all(|x|kind(&x[0])==kind(&x[1])));
    is_json(t) -> boolean = |a,_,m| {
        let x=value(a,0)?;
        m.inspect(x)?;
        match JsonDocument::from_value(x,m.codec_limits()){
            Ok(_)=>boolean(true),
            Err(JsonError::UnsupportedValue|JsonError::UnsafeNumber)=>boolean(false),
            Err(e)=>Err(E::Json(e))
        }
    };
);
