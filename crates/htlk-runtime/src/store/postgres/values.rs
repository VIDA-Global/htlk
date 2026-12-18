//! Preserve opaque identifiers as bytes across the PostgreSQL boundary.
use super::*;

pub(super) fn decode_row(row: &postgres::Row) -> store_db::Result<Vec<Value>> {
    row.columns()
        .iter()
        .enumerate()
        .map(|(index, column)| match *column.type_() {
            Type::BOOL | Type::INT8 | Type::INT4 => numeric(row, index, column.type_()),
            Type::BYTEA => bytes(row, index, column.name()),
            Type::TEXT | Type::VARCHAR | Type::NAME => Ok(row
                .try_get::<_, Option<String>>(index)
                .map_err(pg_error)?
                .map_or(Value::Null, Value::Text)),
            _ => Err(Error::Invalid),
        })
        .collect::<store_db::Result<Vec<_>>>()
}

fn numeric(row: &postgres::Row, index: usize, ty: &Type) -> store_db::Result<Value> {
    Ok(match *ty {
        Type::BOOL => row
            .try_get::<_, Option<bool>>(index)
            .map_err(pg_error)?
            .map_or(Value::Null, |v| Value::Integer(i64::from(v))),
        Type::INT8 => row
            .try_get::<_, Option<i64>>(index)
            .map_err(pg_error)?
            .map_or(Value::Null, Value::Integer),
        Type::INT4 => row
            .try_get::<_, Option<i32>>(index)
            .map_err(pg_error)?
            .map_or(Value::Null, |v| Value::Integer(i64::from(v))),
        _ => return Err(Error::Invalid),
    })
}

fn bytes(row: &postgres::Row, index: usize, name: &str) -> store_db::Result<Value> {
    Ok(
        match row.try_get::<_, Option<Vec<u8>>>(index).map_err(pg_error)? {
            None => Value::Null,
            Some(bytes) if opaque_column(name) => {
                Value::Text(String::from_utf8(bytes).map_err(|_| Error::Invalid)?)
            },
            Some(bytes) => Value::Blob(bytes),
        },
    )
}

fn opaque_column(name: &str) -> bool {
    matches!(
        name,
        "run_id"
            | "owner"
            | "actor"
            | "causation"
            | "command_id"
            | "record_id"
            | "graph_id"
            | "principal"
            | "name"
            | "target"
            | "idempotency_key"
            | "producer_id"
            | "port"
            | "subscriber_key"
            | "uri"
            | "origin_run"
            | "task_id"
    )
}

pub(super) fn parameters(
    types: &[Type],
    values: Vec<Value>,
) -> store_db::Result<Vec<Box<dyn ToSql + Sync>>> {
    if types.len() != values.len() {
        return Err(Error::Invalid);
    }
    types
        .iter()
        .zip(values)
        .map(|(ty, value)| parameter(ty, value))
        .collect()
}

fn parameter(ty: &Type, value: Value) -> store_db::Result<Box<dyn ToSql + Sync>> {
    Ok(match value {
        Value::Null => null(ty),
        Value::Text(value) if *ty == Type::BYTEA => Box::new(value.into_bytes()),
        Value::Text(value) => Box::new(value),
        Value::Blob(value) => Box::new(value),
        Value::Integer(value) if *ty == Type::INT4 => {
            Box::new(i32::try_from(value).map_err(|_| Error::Invalid)?)
        },
        Value::Integer(value) => Box::new(value),
        Value::Real(value) => Box::new(value),
    })
}

fn null(ty: &Type) -> Box<dyn ToSql + Sync> {
    match *ty {
        Type::BYTEA => Box::new(None::<Vec<u8>>),
        Type::INT8 => Box::new(None::<i64>),
        Type::INT4 => Box::new(None::<i32>),
        _ => Box::new(None::<String>),
    }
}
