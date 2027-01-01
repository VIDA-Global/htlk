//! Publish one ordered boundary at physical commit while holding the clock lock.
use super::*;
use crate::store::db::Connection;

pub(crate) fn flush_projection(db: &Connection) -> rusqlite::Result<()> {
    let Some(queue) = db.projection() else {
        return Ok(());
    };
    let ProjectionBatch { events, .. } = std::mem::take(&mut *queue.borrow_mut());
    if events.is_empty() {
        return Ok(());
    }
    let position = advance(db, queue)?;
    for (run, keys, _) in ordered(events) {
        publish(db, position, run, keys)?;
    }
    db.execute("INSERT INTO inspection_commits(position,run_upper,record_upper,change_upper) VALUES(?1,(SELECT coalesce(max(run_number),0) FROM inspection_runs),(SELECT coalesce(max(record_number),0) FROM inspection_record_keys),(SELECT coalesce(max(change_id),0) FROM inspection_changes))",[position])?;
    Ok(())
}

fn advance(db: &Connection, _queue: &std::cell::RefCell<ProjectionBatch>) -> rusqlite::Result<i64> {
    // Serialize publication until physical commit, after independent work
    // has already run under its own run lock.
    let sql = "SELECT position FROM inspection_clock WHERE singleton=1";
    #[cfg(feature = "postgres")]
    let sql = if db.is_postgres() {
        "SELECT position FROM inspection_clock WHERE singleton=1 FOR UPDATE"
    } else {
        sql
    };
    #[cfg(feature = "postgres")]
    let timing = db.publication_clock();
    let previous: i64 = db.query_row(sql, [], |r| r.get(0))?;
    #[cfg(feature = "postgres")]
    if let Some((started, before)) = timing {
        _queue.borrow_mut().publication = Some((started, std::time::Instant::now(), before));
    }
    let position = previous.checked_add(1).ok_or(rusqlite::Error::Invalid)?;
    db.execute(
        "UPDATE inspection_clock SET position=?1 WHERE singleton=1",
        [position],
    )?;
    Ok(position)
}

type RunWrites = (
    String,
    Vec<RecordKey>,
    std::collections::BTreeSet<RecordKey>,
);

fn ordered(events: Vec<(String, Vec<RecordKey>)>) -> Vec<RunWrites> {
    let mut runs = Vec::<RunWrites>::new();
    let mut indexes = std::collections::BTreeMap::new();
    for (run, keys) in events {
        let index = *indexes.entry(run.clone()).or_insert_with(|| {
            runs.push((run, Vec::new(), Default::default()));
            runs.len() - 1
        });
        let (_, ordered, seen) = &mut runs[index];
        for key in keys {
            if seen.insert(key.clone()) {
                ordered.push(key);
            }
        }
    }
    runs
}

fn ordinal(db: &Connection, position: i64, run: &str) -> rusqlite::Result<i64> {
    // The publication clock excludes another publisher until commit. Resolve
    // existing ordinals without speculative inserts or sequence allocation.
    let run_number = db
        .query_row(
            "SELECT run_number FROM inspection_runs WHERE run_id=?1",
            [run],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let run_number = match run_number {
        Some(number) => number,
        None => {
            db.execute(
                "INSERT INTO inspection_runs(run_id,created_position) VALUES(?1,?2)",
                params![run, position],
            )?;
            db.last_insert_rowid()
        },
    };
    Ok(run_number)
}

fn publish(
    db: &Connection,
    position: i64,
    run: String,
    keys: Vec<RecordKey>,
) -> rusqlite::Result<()> {
    let run_number = ordinal(db, position, &run)?;
    let sequence: i64 = db.query_row("SELECT sequence FROM runs WHERE run_id=?1", [&run], |r| {
        r.get(0)
    })?;
    db.execute("INSERT INTO inspection_headers(run_number,position,fingerprint,root_scope,status,sequence,owner,fence,lease_expires_ms,last_time_ms) SELECT ?1,?2,fingerprint,root_scope,status,sequence,owner,fence,lease_expires_ms,last_time_ms FROM runs WHERE run_id=?3",params![run_number,position,run])?;
    db.execute(
        "INSERT INTO inspection_changes(position,run_number,sequence) VALUES(?1,?2,?3)",
        params![position, run_number, sequence],
    )?;
    #[cfg(feature = "postgres")]
    if db.is_postgres() {
        db.project_postgres_records(&run, position, run_number, sequence, &keys)?;
        return Ok(());
    }
    for key in keys {
        publish_record(db, position, &run, run_number, sequence, key)?;
    }
    Ok(())
}

fn copy_sql(db: &Connection) -> &'static str {
    if db.journal_ranges() {
        "INSERT INTO inspection_changes(record_number,position,run_number,sequence,revision,final,payload_digest,event_id,event_sequence,payload_start,payload_size)
             SELECT record_number,?1,?2,?3,revision,final,payload_digest,event_id,event_sequence,payload_start,payload_size
             FROM record_heads WHERE run_id=?4 AND family=?5 AND record_id=?6"
    } else {
        "INSERT INTO inspection_changes(record_number,position,run_number,sequence,revision,final,payload_digest)
             SELECT record_number,?1,?2,?3,revision,final,payload_digest FROM record_heads
             WHERE run_id=?4 AND family=?5 AND record_id=?6"
    }
}

fn publish_record(
    db: &Connection,
    position: i64,
    run: &str,
    run_number: i64,
    sequence: i64,
    key: RecordKey,
) -> rusqlite::Result<()> {
    let RecordKey { family, id } = key;
    let family = family.as_str();
    if db.layout() != schema::Layout::Separate {
        let copied = db.execute(
            copy_sql(db),
            params![position, run_number, sequence, run, family, id],
        )?;
        return if copied == 1 {
            Ok(())
        } else {
            Err(rusqlite::Error::Database)
        };
    }
    let existing = db.query_row("SELECT record_number FROM inspection_record_keys WHERE run_id=?1 AND family=?2 AND record_id=?3",params![run,family,id],|r| r.get::<_, i64>(0)).optional()?;
    let record_number = match existing {
        Some(number) => number,
        None => {
            db.execute("INSERT INTO inspection_record_keys(run_id,family,record_id,created_position) VALUES(?1,?2,?3,?4)",params![run,family,id,position])?;
            db.last_insert_rowid()
        },
    };
    let copied = db.execute("INSERT INTO inspection_changes(record_number,position,run_number,sequence,revision,final,payload_digest) SELECT ?1,?2,?3,?4,revision,final,payload_digest FROM record_heads WHERE run_id=?5 AND family=?6 AND record_id=?7",params![record_number,position,run_number,sequence,run,family,id])?;
    if copied != 1 {
        return Err(rusqlite::Error::Database);
    }
    Ok(())
}
