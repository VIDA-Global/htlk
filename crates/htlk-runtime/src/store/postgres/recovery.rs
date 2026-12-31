//! Bounded ordered reads inside the existing fenced recovery transaction.
//! Only a complete positive page is usable. Missing evidence goes through
//! the single-slot reducer, including its diagnostics and repair rules.
use super::*;
use crate::artifact::ArtifactMetadata;
use crate::identity::{ArtifactId, RunId};

use crate::store::artifacts::RECOVERY_PAGE as PAGE;

#[derive(Default)]
pub(in crate::store) struct Dependencies {
    runs: Vec<Vec<u8>>,
    ids: Vec<String>,
    blobs: Vec<String>,
    profiles: Vec<String>,
    kinds: Vec<&'static str>,
    producers: Vec<Vec<u8>>,
    extensions: Vec<i64>,
    ports: Vec<Vec<u8>>,
    parents: Vec<Vec<u8>>,
}

impl Dependencies {
    pub(in crate::store) fn add(
        &mut self,
        run: &RunId,
        metadata: &ArtifactMetadata,
        (kind, producer, extension, port): (&'static str, String, i64, &str),
    ) {
        self.runs.push(run.as_str().as_bytes().to_vec());
        self.ids.push(metadata.artifact_id().to_string());
        self.blobs.push(metadata.storage_reference().to_string());
        self.profiles
            .push(metadata.validation_profile().to_string());
        self.kinds.push(kind);
        self.producers.push(producer.into_bytes());
        self.extensions.push(extension);
        self.ports.push(port.as_bytes().to_vec());
        self.parents.extend(
            metadata
                .input_artifact_ids()
                .iter()
                .map(|id| id.to_string().into_bytes()),
        );
    }
}

impl Database {
    fn page(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> store_db::Result<Vec<postgres::Row>> {
        self.deadline()?;
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, sql)?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        client.query_page(&statement, params).map_err(pg_error)
    }

    pub(in crate::store) fn recovery_records(
        &self,
        ids: &[ArtifactId],
    ) -> store_db::Result<Vec<(String, Vec<u8>)>> {
        if ids.len() > PAGE {
            return Err(Error::Invalid);
        }
        let keys: Vec<_> = ids.iter().map(|id| id.to_string().into_bytes()).collect();
        // The partial unique index on artifact identity makes a full
        // ordered page a one-to-one correspondence with the requested ids.
        let rows = self.page(
            "SELECT htlk_field(a.run_id,$2::bigint),htlk_field(a.payload,$2)
            FROM unnest($1::bytea[]) WITH ORDINALITY w(id,ord)
            JOIN records a ON a.family='artifact' AND a.record_key=sha256(w.id)
                AND a.record_id=w.id AND a.final=1 AND a.payload IS NOT NULL ORDER BY w.ord",
            &[&keys, &self.maximum_field_bytes],
        )?;
        rows.into_iter()
            .map(|row| {
                let run: Vec<u8> = row.try_get(0).map_err(pg_error)?;
                Ok((
                    String::from_utf8(run).map_err(|_| Error::Invalid)?,
                    row.try_get(1).map_err(pg_error)?,
                ))
            })
            .collect()
    }

    pub(in crate::store) fn recovery_evidence(
        &self,
        w: &Dependencies,
    ) -> store_db::Result<Vec<ArtifactEvidence>> {
        if w.ids.len() > PAGE {
            return Err(Error::Invalid);
        }
        // All producer slot fields and all parents come from accepted
        // metadata, never the derived index. A missing parent rejects the page.
        let rows=self.page("SELECT htlk_field(b.value_bytes,$10::bigint), htlk_field(i.payload,$10)
            FROM unnest($1::bytea[], $2::text[], $3::text[], $4::text[], $5::text[],
                         $6::bytea[], $7::bigint[], $8::bytea[]) WITH ORDINALITY
              w(run_id,id,blob,profile,kind,producer,ext,port,ord)
            JOIN artifact_producers p ON p.artifact_id=w.id AND p.run_id=w.run_id
                AND p.producer_kind=w.kind AND p.producer_id=w.producer
                AND p.extension_number=w.ext AND p.port=w.port
            JOIN value_blobs b ON b.blob_digest=w.blob
            JOIN graphs g ON g.fingerprint=w.profile
            LEFT JOIN records i ON w.kind='node_output' AND i.family='invocation'
                AND i.run_key=sha256(w.run_id) AND i.run_id=w.run_id
                AND i.record_key=sha256(w.producer) AND i.record_id=w.producer AND i.final=1
            WHERE (w.kind='run_input' OR i.payload IS NOT NULL)
                AND NOT EXISTS (SELECT FROM record_heads t WHERE t.family='tombstone'
                    AND t.record_key=sha256(htlk_utf8(w.id)) AND t.record_id=htlk_utf8(w.id))
                AND NOT EXISTS (SELECT FROM unnest($9::bytea[]) parent(id)
                    WHERE (SELECT true FROM record_heads a WHERE a.family='artifact'
                        AND a.record_key=sha256(parent.id) AND a.record_id=parent.id AND a.final=1 LIMIT 1) IS NOT TRUE)
            ORDER BY w.ord",
            &[&w.runs,&w.ids,&w.blobs,&w.profiles,&w.kinds,&w.producers,&w.extensions,&w.ports,&w.parents,&self.maximum_field_bytes])?;
        rows.into_iter()
            .map(|row| {
                Ok(ArtifactEvidence {
                    value: row.try_get(0).map_err(pg_error)?,
                    invocation: row.try_get(1).map_err(pg_error)?,
                })
            })
            .collect()
    }
}
