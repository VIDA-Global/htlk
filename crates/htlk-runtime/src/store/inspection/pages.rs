//! Account for the serialized page before advancing its continuation.
use super::*;
use crate::store::db::{Connection, Row, Rows};
pub(super) fn runs(
    db: &Connection,
    rows: &mut Rows<'_>,
    pin: StorePosition,
    filter: InspectionRunFilter,
    count: i64,
    limits: &Limits,
) -> Result<InspectionRunPage, StoreError> {
    let mut runs = Vec::new();
    let mut next = None;
    let mut budget = PageBudget::new(limits);
    let mut exhausted = false;
    let mut scanned = 0;
    loop {
        let Some(row) = rows.next()? else {
            exhausted = true;
            break;
        };
        let ordinal: i64 = row.get(0)?;
        let header = run_header(db, row, pin.position, limits)?;
        if filter.matches(&header) {
            if !budget.add(&header_value(&header))? {
                break;
            }
            runs.push(header);
        }
        next = Some(ordinal);
        scanned += 1;
        if scanned == count {
            break;
        }
    }
    if exhausted {
        next = None;
    }
    Ok(InspectionRunPage {
        position: pin,
        runs,
        next,
    })
}
fn run_header(
    db: &Connection,
    row: &Row<'_>,
    position: i64,
    limits: &Limits,
) -> Result<RunHeader, StoreError> {
    let run = RunId::new(text(row, 1, limits)?, limits).map_err(|_| StoreError::Corrupt)?;
    let (_, header) = historical_header(db, &run, position, limits)?;
    Ok(header)
}
pub(super) fn records(
    db: &Connection,
    rows: &mut Rows<'_>,
    family: RecordFamily,
    position: i64,
    limits: &Limits,
) -> Result<Vec<HistoricalRecord>, StoreError> {
    let mut result = Vec::new();
    let mut budget = PageBudget::new(limits);
    while let Some(row) = rows.next()? {
        let cursor = row.get(0)?;
        let key = RecordKey {
            family,
            id: text(row, 1, limits)?,
        };
        let record = historical_record(db, cursor, key, position, limits)?;
        let item = HistoricalRecord { cursor, record };
        if !budget.add(&Value::Array(vec![
            Value::Integer(cursor),
            record_value(&item.record),
        ]))? {
            break;
        }
        result.push(item);
    }
    Ok(result)
}
pub(super) fn changes(
    rows: &mut Rows<'_>,
    pin: StorePosition,
    limits: &Limits,
) -> Result<Vec<InspectionChange>, StoreError> {
    let mut result = Vec::new();
    let mut budget = PageBudget::new(limits);
    while let Some(row) = rows.next()? {
        let Some(change) = change(row, &pin, &mut budget, limits)? else {
            break;
        };
        result.push(change);
    }
    Ok(result)
}
fn change(
    row: &Row<'_>,
    pin: &StorePosition,
    budget: &mut PageBudget<'_>,
    limits: &Limits,
) -> Result<Option<InspectionChange>, StoreError> {
    let run = text(row, 2, limits)?;
    let key = change_key(row, limits)?;
    let (cursor, number, sequence) = ordinals(row)?;
    let value = Value::Array(vec![
        Value::Integer(cursor),
        Value::Integer(number),
        Value::Text(run.clone()),
        key.as_ref().map_or(Value::Null, |k| {
            Value::Array(vec![
                Value::Text(k.family.as_str().into()),
                Value::Text(k.id.clone()),
            ])
        }),
        Value::Integer(sequence),
    ]);
    if !budget.add(&value)? {
        return Ok(None);
    }
    Ok(Some(InspectionChange {
        cursor,
        position: StorePosition {
            namespace: pin.namespace.clone(),
            position: number,
        },
        run_id: RunId::new(run, limits).map_err(|_| StoreError::Corrupt)?,
        key,
        sequence,
    }))
}
fn change_key(row: &Row<'_>, limits: &Limits) -> Result<Option<RecordKey>, StoreError> {
    let key = if matches!(row.get_ref(3)?, rusqlite::types::ValueRef::Null) {
        None
    } else {
        Some(RecordKey {
            family: RecordFamily::parse(&text(row, 3, limits)?)?,
            id: text(row, 4, limits)?,
        })
    };
    Ok(key)
}
fn ordinals(row: &Row<'_>) -> Result<(i64, i64, i64), StoreError> {
    let cursor = row.get(0)?;
    let number = row.get(1)?;
    let sequence = row.get(5)?;
    if cursor < 1 || number < 1 || sequence < 1 {
        return Err(StoreError::Corrupt);
    }
    Ok((cursor, number, sequence))
}
