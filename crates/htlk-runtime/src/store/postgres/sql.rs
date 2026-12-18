//! Translate only the closed store vocabulary, retaining exact key comparisons.
use super::*;
// The private statement vocabulary is deliberately bounded: parameter markers,
// conflict targets for generated lookup keys, and three SQLite scalar spellings.
// Schema DDL is independently authored PostgreSQL SQL, never translated here.
pub(super) fn dialect(sql: &str) -> store_db::Result<String> {
    let mut result = markers(sql)?;
    if result.starts_with("INSERT OR IGNORE INTO ") {
        result = result.replacen("INSERT OR IGNORE INTO ", "INSERT INTO ", 1);
        result.push_str(" ON CONFLICT DO NOTHING");
    }
    result = result.replace("ON CONFLICT(run_id,family,record_id)", "ON CONFLICT(run_key,family,record_key)")
        .replace("$3 IS NULL OR record_id>$3", "$3::bytea IS NULL OR record_id>$3")
        .replace("$1 IS NULL OR run_id>$1", "$1::bytea IS NULL OR run_id>$1")
        .replace("$1 IS NULL OR blob_digest>$1", "$1::text IS NULL OR blob_digest>$1")
        .replace("$2 IS NULL OR provenance_digest>$2", "$2::text IS NULL OR provenance_digest>$2")
        .replace("$2 IS NULL OR origin_invocation=$2", "$2::text IS NULL OR origin_invocation=$2")
        .replace("$3 IS NULL OR origin_attempt=$3", "$3::text IS NULL OR origin_attempt=$3")
        .replace("INSERT INTO mcp_receipts VALUES", "INSERT INTO mcp_receipts(owner_key,principal,idempotency_key,interaction_id,reply_digest,work_delivery) VALUES")
        .replace("INSERT INTO mcp_url_receipts VALUES", "INSERT INTO mcp_url_receipts(owner_key,principal,idempotency_key,url_id,result_digest) VALUES")
        .replace("INSERT INTO mcp_subscription_consumers VALUES", "INSERT INTO mcp_subscription_consumers(subscription_id,subscriber_key,desired) VALUES")
        .replace("ON CONFLICT(principal,method,target,idempotency_key)", "ON CONFLICT(principal_key,method,target_key,idempotency_key_hash)")
        .replace("ON CONFLICT(subscription_id,subscriber_key)", "ON CONFLICT(subscription_id,subscriber_key_hash)")
        .replace("CAST(uri AS BLOB)", "uri")
        .replace("CAST(c.subscriber_key AS BLOB)", "c.subscriber_key")
        .replace("last_time_ms=max(last_time_ms,excluded.last_time_ms)", "last_time_ms=greatest(mcp_owners.last_time_ms,excluded.last_time_ms)")
        .replace("r.record_id LIKE 'client:%'", "convert_from(r.record_id,'UTF8') LIKE 'client:%'")
        .replace("r.record_id='client:'||i.interaction_id", "r.record_id=convert_to('client:'||i.interaction_id,'UTF8')")
        .replace("SELECT lower(hex(randomblob(32)))", "SELECT encode(sha256(convert_to(gen_random_uuid()::text || gen_random_uuid()::text,'UTF8')),'hex')");
    Ok(indexed_predicates(&cast_sums(&result)?))
}
fn markers(sql: &str) -> store_db::Result<String> {
    let mut result = String::with_capacity(sql.len());
    let mut quoted = false;
    for ch in sql.chars() {
        if ch == '\'' {
            quoted = !quoted;
        }
        if ch == '?' && !quoted {
            result.push('$');
        } else {
            result.push(ch);
        }
    }
    if quoted {
        return Err(Error::Invalid);
    }
    Ok(result)
}
// PostgreSQL sum(bigint) is NUMERIC; retained counts must fit signed i64.
// Consume only original input. A generated cast is never part of the scan.
fn cast_sums(sql: &str) -> store_db::Result<String> {
    let mut output = String::with_capacity(sql.len());
    let mut input = sql.chars();
    let mut quoted = false;
    while let Some(ch) = input.next() {
        output.push(ch);
        if ch == '\'' {
            quoted = !quoted;
        }
        if !quoted && ch == '(' && output.ends_with("sum(") {
            copy_sum(&mut input, &mut output)?;
            output.push_str("::bigint");
        }
    }
    Ok(output)
}
fn copy_sum(input: &mut std::str::Chars<'_>, output: &mut String) -> store_db::Result<()> {
    let mut nesting = Nesting {
        depth: 1,
        quoted: false,
    };
    for ch in input {
        output.push(ch);
        if nesting.top_level(ch)? {
            return Ok(());
        }
    }
    Err(Error::Invalid)
}
fn indexed_predicates(sql: &str) -> String {
    let Some(where_at) = sql.find(" WHERE ") else {
        return sql.into();
    };
    let (prefix, predicates) = sql.split_at(where_at);
    static KEYS: OnceLock<regex::Regex> = OnceLock::new();
    let pattern = KEYS.get_or_init(|| regex::Regex::new(r"\b([a-zA-Z_][a-zA-Z_0-9]*\.)?(run_id|record_id|producer_id|port|command_id|principal|target|idempotency_key|subscriber_key|uri|task_id|origin_run)=\$([0-9]+)\b").expect("fixed internal key vocabulary"));
    let optimized = pattern
        .replace_all(predicates, |capture: &regex::Captures<'_>| {
            let alias = capture.get(1).map_or("", |m| m.as_str());
            let key = match &capture[2] {
                "origin_run" if sql.contains("mcp_interactions") => {
                    return format!(
                        "(sha256({alias}origin_run)=sha256(${}) AND {})",
                        &capture[3], &capture[0]
                    );
                }
                "command_id" if sql.contains("FROM commands") => "command_key",
                "command_id" if sql.contains("FROM journal WHERE pure_receipt=1") => {
                    return format!(
                        "(sha256({alias}command_id)=sha256(${}) AND {})",
                        &capture[3], &capture[0]
                    );
                }
                name => match lookup_key(sql, name) {
                    Some(key) => key,
                    None => return capture[0].to_owned(),
                },
            };
            format!(
                "({alias}{key}=sha256(${}) AND {})",
                &capture[3], &capture[0]
            )
        })
        .into_owned();
    format!("{prefix}{optimized}")
}
fn lookup_key(sql: &str, name: &str) -> Option<&'static str> {
    Some(match name {
        "run_id" => "run_key",
        "record_id" => "record_key",
        "producer_id" => "producer_key",
        "port" => "port_key",
        "idempotency_key" => "idempotency_key_hash",
        "subscriber_key" => "subscriber_key_hash",
        _ => return table_key(sql, name),
    })
}
fn table_key(sql: &str, name: &str) -> Option<&'static str> {
    Some(match name {
        "principal" if sql.contains("receipts") => "principal_key",
        "target" if sql.contains("host_receipts") => "target_key",
        "uri" if sql.contains("mcp_resource_subscriptions") => "uri_key",
        "task_id" if sql.contains("mcp_remote_tasks") => "task_key",
        _ => return None,
    })
}
// Only simple fields in the closed SELECT vocabulary are guarded. Expressions
// (counts, comparisons, fixed-size generated identities) retain their SQL meaning.
pub(super) fn bounded_projection(sql: &str, maximum: i64) -> store_db::Result<String> {
    let Some(body) = sql.strip_prefix("SELECT ") else {
        return Err(Error::Invalid);
    };
    let Some(from) = projection_end(body)? else {
        return Ok(sql.into());
    };
    let guarded = guard_fields(&body[..from], maximum)?;
    Ok(format!("SELECT {}{}", guarded.join(","), &body[from..]))
}
#[derive(Default)]
struct Nesting {
    depth: usize,
    quoted: bool,
}
impl Nesting {
    fn top_level(&mut self, ch: char) -> store_db::Result<bool> {
        match ch {
            '\'' => self.quoted = !self.quoted,
            '(' if !self.quoted => self.depth += 1,
            ')' if !self.quoted => self.depth = self.depth.checked_sub(1).ok_or(Error::Invalid)?,
            _ => {}
        }
        Ok(!self.quoted && self.depth == 0)
    }
}
fn projection_end(body: &str) -> store_db::Result<Option<usize>> {
    let mut nesting = Nesting::default();
    for (index, ch) in body.char_indices() {
        if nesting.top_level(ch)? && body[index..].starts_with(" FROM ") {
            return Ok(Some(index));
        }
    }
    Ok(None)
}
fn guard_fields(fields: &str, maximum: i64) -> store_db::Result<Vec<String>> {
    let mut nesting = Nesting::default();
    let mut guarded = Vec::new();
    let mut start = 0;
    for (index, ch) in fields
        .char_indices()
        .chain(std::iter::once((fields.len(), ',')))
    {
        if nesting.top_level(ch)? && ch == ',' {
            let field = fields[start..index].trim();
            guarded.push(guard(field, maximum)?);
            start = index + 1;
        }
    }
    Ok(guarded)
}
fn guard(field: &str, maximum: i64) -> store_db::Result<String> {
    if field
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && field
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
    {
        let name = field.rsplit('.').next().ok_or(Error::Invalid)?;
        Ok(format!("htlk_field({field},{maximum}) AS {name}"))
    } else {
        Ok(field.into())
    }
}
