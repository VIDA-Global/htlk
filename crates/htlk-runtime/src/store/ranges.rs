//! Layout 22 borrows exact canonical values from the same transaction's
//! immutable journal. No offsets, payloads or digests are supplied by callers.
use super::*;
use htlk_executable::digest::hash_bytes;

#[cfg(feature = "sqlite")]
pub(super) fn register(db: &::rusqlite::Connection) -> ::rusqlite::Result<()> {
    use ::rusqlite::functions::FunctionFlags as Flags;
    let flags = Flags::SQLITE_UTF8 | Flags::SQLITE_DETERMINISTIC | Flags::SQLITE_INNOCUOUS;
    db.create_scalar_function("htlk_checkpoint", 4, flags, |ctx| {
        let raw = ctx.get_raw(0).as_blob()?;
        let start = ctx.get::<usize>(1)?;
        let length = ctx.get::<usize>(2)?;
        let expected = ctx.get_raw(3).as_str()?;
        let value =
            checked_slice(raw, start, length, expected).ok_or(::rusqlite::Error::InvalidQuery)?;
        Ok(value.to_vec())
    })
}

#[cfg(feature = "sqlite")]
fn checked_slice<'a>(
    raw: &'a [u8],
    start: usize,
    length: usize,
    expected: &str,
) -> Option<&'a [u8]> {
    let value = raw.get(start..start.checked_add(length)?)?;
    if value.is_empty() || hash_bytes(value).to_string() != expected {
        return None;
    }
    Some(value)
}

// Canonical CBOR unsigned integer, text-length and array-length headers
// use the same width. Offsets are computed only for the closed, typed
// records_committed envelope and checked against each separately encoded value.
fn width(n: u64) -> usize {
    match n {
        0..=23 => 1,
        24..=255 => 2,
        256..=65535 => 3,
        65536..=4294967295 => 5,
        _ => 9,
    }
}

fn text_size(s: &str) -> usize {
    width(s.len() as u64) + s.len()
}

pub(super) struct Cursor<'a> {
    event: &'a [u8],
    entry: i64,
    sequence: i64,
    offset: usize,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(
        event: &'a [u8],
        lease: &RunLease,
        count: usize,
        entry: i64,
        sequence: i64,
    ) -> Self {
        // [owner, fence, [writes, status, root, expected]]
        let offset =
            1 + text_size(&lease.owner) + width(lease.fence as u64) + 1 + width(count as u64);
        Self {
            event,
            entry,
            sequence,
            offset,
        }
    }

    fn start(&mut self, write: &RecordWrite, bytes: &[u8]) -> Result<usize, StoreError> {
        // [family, id, expected_revision_or_null, final, value]
        let revision = write.expected_revision.map_or(1, |v| width(v as u64));
        let prefix =
            1 + text_size(write.key.family.as_str()) + text_size(&write.key.id) + revision + 1;
        let start = self.offset.checked_add(prefix).ok_or(StoreError::Invalid)?;
        self.offset = start.checked_add(bytes.len()).ok_or(StoreError::Invalid)?;
        if self.event.get(start..self.offset) != Some(bytes) {
            return Err(StoreError::Corrupt);
        }
        Ok(start)
    }

    pub(super) fn save(
        &mut self,
        tx: &rusqlite::Transaction<'_>,
        run: &RunId,
        write: &RecordWrite,
        revision: i64,
        bytes: &[u8],
    ) -> Result<(), StoreError> {
        let start = self.start(write, bytes)?;
        let digest = hash_bytes(bytes).to_string();
        tx.execute(
            "INSERT INTO record_heads(run_id,family,record_id,revision,final,payload_digest,event_id,event_sequence,payload_start,payload_size)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(run_id,family,record_id) DO UPDATE SET
             revision=excluded.revision,final=excluded.final,payload_digest=excluded.payload_digest,
             event_id=excluded.event_id,event_sequence=excluded.event_sequence,
             payload_start=excluded.payload_start,payload_size=excluded.payload_size",
            params![run.as_str(),write.key.family.as_str(),write.key.id,revision,write.final_record,digest,self.entry,self.sequence,start as i64,bytes.len() as i64],
        )?;
        Ok(())
    }
}
