//! Set operations for ordinary checkpoint writes under the existing run lock.
//! Each logical revision remains in its journal entry and retains its payload.
use super::*;
use crate::store::RecordWrite;
use crate::store::artifacts::OutputGroup;

struct Head {
    expected: Option<i64>,
    revision: i64,
    closed: bool,
    digest: String,
}

#[derive(Default)]
struct Changes<'a> {
    heads: BTreeMap<&'a RecordKey, Head>,
    payloads: BTreeMap<String, &'a [u8]>,
}

impl<'a> Changes<'a> {
    fn add(&mut self, write: &'a RecordWrite, bytes: &'a [u8]) -> bool {
        let Some(revision) = write.expected_revision.unwrap_or(0).checked_add(1) else {
            return false;
        };
        let digest = htlk_executable::digest::hash_bytes(bytes).to_string();
        if self
            .payloads
            .insert(digest.clone(), bytes)
            .is_some_and(|v| v != bytes)
        {
            return false;
        }
        let head = self.heads.entry(&write.key).or_insert_with(|| Head {
            expected: write.expected_revision,
            revision: write.expected_revision.unwrap_or(0),
            closed: false,
            digest: String::new(),
        });
        if head.closed || revision <= 0 || head.revision != revision - 1 {
            return false;
        }
        head.closed = write.final_record;
        head.revision = revision;
        head.digest = digest;
        true
    }
}

impl Database {
    // Read all foreign dependencies before advancing any head in the
    // proposal. A positive tombstone or conflicting slot delegates to the
    // sequential reducer for diagnostics. SQL errors never authorize retry.
    pub(in crate::store) fn check_dependencies(
        &self,
        group: &OutputGroup,
    ) -> store_db::Result<bool> {
        if group.references.is_empty() && group.outputs.is_empty() {
            return Ok(true);
        }
        let references: Vec<_> = group.references.iter().map(Vec::as_slice).collect();
        let parents: Vec<_> = group.parents.iter().map(Vec::as_slice).collect();
        let profiles: Vec<_> = group.outputs.iter().map(|v| v.profile.as_str()).collect();
        let digests: Vec<_> = group.outputs.iter().map(|v| v.digest.as_str()).collect();
        let producers: Vec<_> = group
            .outputs
            .iter()
            .map(|v| v.invocation.as_bytes())
            .collect();
        let ports: Vec<_> = group.outputs.iter().map(|v| v.port.as_bytes()).collect();
        let ids: Vec<_> = group.outputs.iter().map(|v| v.id.as_str()).collect();
        const CHECK: &str = "SELECT NOT EXISTS (
          SELECT FROM unnest($1::bytea[]) w(id) WHERE
            (SELECT true FROM record_heads h WHERE h.family='tombstone'
              AND h.record_key=sha256(w.id) AND h.record_id=w.id LIMIT 1))
          AND NOT EXISTS (
            SELECT FROM unnest($2::bytea[]) w(id) WHERE
              (SELECT true FROM record_heads h WHERE h.family='artifact'
                AND h.record_key=sha256(w.id) AND h.record_id=w.id AND h.final=1 LIMIT 1) IS NOT TRUE)
          AND NOT EXISTS (
            SELECT FROM unnest($3::text[], $4::text[], $5::bytea[], $6::bytea[], $7::text[])
              AS w(profile,digest,producer,port,id)
            WHERE (SELECT true FROM graphs WHERE fingerprint=w.profile LIMIT 1) IS NOT TRUE
              OR (SELECT true FROM value_blobs WHERE blob_digest=w.digest LIMIT 1) IS NOT TRUE
              OR (SELECT true FROM artifact_producers p WHERE p.artifact_id=w.id LIMIT 1)
              OR (SELECT true FROM artifact_producers p WHERE p.producer_kind='node_output'
                AND p.producer_key=sha256(w.producer) AND p.producer_id=w.producer
                AND p.extension_number=0 AND p.port_key=sha256(w.port) AND p.port=w.port LIMIT 1))";
        self.check_group(
            CHECK,
            &[
                &references,
                &parents,
                &profiles,
                &digests,
                &producers,
                &ports,
                &ids,
            ],
        )
    }

    pub(in crate::store) fn publish_slots(
        &self,
        run: &str,
        group: &OutputGroup,
    ) -> store_db::Result<()> {
        if group.outputs.is_empty() {
            return Ok(());
        }
        let producers: Vec<_> = group
            .outputs
            .iter()
            .map(|v| v.invocation.as_bytes())
            .collect();
        let ports: Vec<_> = group.outputs.iter().map(|v| v.port.as_bytes()).collect();
        let ids: Vec<_> = group.outputs.iter().map(|v| v.id.as_str()).collect();
        const INSERT: &str = "INSERT INTO artifact_producers
          (producer_kind,producer_id,extension_number,port,artifact_id,run_id)
          SELECT 'node_output',producer,0,port,id,$1
          FROM unnest($2::bytea[], $3::bytea[], $4::text[]) AS w(producer,port,id)";
        if self.execute_group(INSERT, &[&run.as_bytes(), &producers, &ports, &ids])?
            != ids.len() as u64
        {
            return Err(Error::Database);
        }
        Ok(())
    }

    /// Return false before changing any heads if the original reducer must
    /// establish which revision or terminal-state error comes first.
    pub(crate) fn publish_checkpoints<'a>(
        &self,
        run: &str,
        writes: impl Iterator<Item = (&'a RecordWrite, &'a [u8])>,
    ) -> store_db::Result<bool> {
        let mut changes = Changes::default();
        for (write, bytes) in writes {
            if !changes.add(write, bytes) {
                return Ok(false);
            }
        }
        let ids: Vec<_> = changes.heads.keys().map(|key| key.id.as_bytes()).collect();
        let families: Vec<_> = changes
            .heads
            .keys()
            .map(|key| key.family.as_str())
            .collect();
        let expected: Vec<_> = changes.heads.values().map(|h| h.expected).collect();
        let run = run.as_bytes();
        let initial: &[&(dyn ToSql + Sync)] = &[&run, &ids, &families, &expected];
        // Restrict each probe to the composite key. In a generic plan a
        // hash join can otherwise reread every prior head for each small batch.
        const VALID: &str = "SELECT NOT EXISTS (
          SELECT FROM unnest($2::bytea[], $3::text[], $4::bigint[]) AS w(id,family,expected)
          LEFT JOIN LATERAL (
            SELECT final,revision FROM record_heads
            WHERE run_key=sha256($1::bytea) AND run_id=$1
              AND family=w.family AND record_key=sha256(w.id) AND record_id=w.id
            OFFSET 0
          ) h ON true
          WHERE h.final=1 OR h.revision IS DISTINCT FROM w.expected)";
        if !self.check_group(VALID, initial)? {
            return Ok(false);
        }
        self.retain_payloads(&changes)?;
        let revisions: Vec<_> = changes.heads.values().map(|h| h.revision).collect();
        let closed: Vec<_> = changes
            .heads
            .values()
            .map(|h| i64::from(h.closed))
            .collect();
        let digests: Vec<_> = changes.heads.values().map(|h| h.digest.as_str()).collect();
        // A writer cannot move this run between VALID and the upsert. Also
        // check exact identities so a generated-key collision never replaces
        // an unrelated record.
        const UPSERT: &str = "INSERT INTO record_heads AS h
          (run_id,record_id,family,revision,final,payload_digest)
          SELECT $1,id,family,revision,closed,digest
          FROM unnest($2::bytea[], $3::text[], $4::bigint[], $5::bigint[], $6::text[])
             AS w(id,family,revision,closed,digest)
          ON CONFLICT(run_key,family,record_key) DO UPDATE
             SET revision=excluded.revision,final=excluded.final,payload_digest=excluded.payload_digest
          WHERE h.run_id=excluded.run_id AND h.record_id=excluded.record_id AND h.final=0";
        let n = self.execute_group(
            UPSERT,
            &[&run, &ids, &families, &revisions, &closed, &digests],
        )?;
        if n != ids.len() as u64 {
            return Err(Error::Database);
        }
        Ok(true)
    }

    fn retain_payloads(&self, changes: &Changes<'_>) -> store_db::Result<()> {
        let digests: Vec<_> = changes.payloads.keys().map(String::as_str).collect();
        let payloads: Vec<_> = changes.payloads.values().copied().collect();
        let args: &[&(dyn ToSql + Sync)] = &[&digests, &payloads];
        const INSERT: &str = "INSERT INTO checkpoint_payloads(payload_digest,payload)
            SELECT * FROM unnest($1::text[], $2::bytea[]) ON CONFLICT DO NOTHING";
        // A concurrent run can intern an identical payload. Read back from
        // the same transaction after the insert, checking the actual bytes.
        const VERIFY: &str = "SELECT NOT EXISTS (
          SELECT FROM unnest($1::text[], $2::bytea[]) AS w(digest,bytes)
          LEFT JOIN checkpoint_payloads p ON p.payload_digest=w.digest
          WHERE p.payload IS DISTINCT FROM w.bytes)";
        if self.execute_group(INSERT, args)? != digests.len() as u64
            && !self.check_group(VERIFY, args)?
        {
            return Err(Error::Corrupt);
        }
        Ok(())
    }

    fn check_group(&self, sql: &str, args: &[&(dyn ToSql + Sync)]) -> store_db::Result<bool> {
        self.deadline()?;
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, sql)?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let row = client.query_one(&statement, args).map_err(pg_error)?;
        row.try_get(0).map_err(pg_error)
    }

    fn execute_group(&self, sql: &str, args: &[&(dyn ToSql + Sync)]) -> store_db::Result<u64> {
        self.deadline()?;
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, sql)?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let n = client.execute(&statement, args).map_err(pg_error)?;
        self.affected_rows
            .set(self.affected_rows.get().saturating_add(n));
        Ok(n)
    }
}
