//! Translate between admitted node ports and the public Inspector. No storage queries.
use super::*;
use crate::{RuntimeError, failure::FailureCode};
use htlk_executable::InspectionQuery as Query;
use std::collections::BTreeMap;

mod input;
mod output;
use output::{object, position, snapshot};

struct Read<'a> {
    service: &'a Inspector,
    context: &'a InspectionContext,
    inputs: BTreeMap<&'a str, Value>,
    limits: &'a Limits,
    influence: &'a mut SecurityLabels,
}

impl Inspector {
    pub(crate) fn classify(
        &self,
        context: &InspectionContext,
        query: Query,
        influence: &mut SecurityLabels,
        limits: &Limits,
    ) -> std::result::Result<(), RuntimeError> {
        let labels = self
            .policy
            .workflow_labels(context, query)
            .filter(|l| !l.as_slice().is_empty())
            .ok_or_else(|| RuntimeError::failure(FailureCode::Policy))?;
        *influence = influence.union(&labels, limits)?;
        Ok(())
    }

    pub(crate) async fn observe(
        &self,
        context: &InspectionContext,
        query: Query,
        inputs: BTreeMap<&str, Value>,
        influence: &mut SecurityLabels,
        limits: &Limits,
    ) -> std::result::Result<Value, RuntimeError> {
        let mut read = Read {
            service: self,
            context,
            inputs,
            limits,
            influence,
        };
        read.execute(query).await.map_err(|error| {
            RuntimeError::failure(match error {
                InspectionError::Denied | InspectionError::Unknown => FailureCode::Policy,
                InspectionError::Corrupt => FailureCode::Digest,
                InspectionError::Limit => FailureCode::Budget,
                InspectionError::Storage(e) => return RuntimeError::Storage(e),
                InspectionError::InvalidRequest
                | InspectionError::InvalidCursor
                | InspectionError::InvalidReference => FailureCode::Input,
            })
        })
    }
}

impl Read<'_> {
    async fn execute(&mut self, query: Query) -> Result<Value> {
        match query {
            Query::OpenCaller | Query::OpenSnapshot => self.open(query).await,
            Query::ListRuns => self.runs().await,
            Query::ReadChanges => self.changes().await,
            Query::ResolveReference => self.resolve().await,
            Query::ReadContent | Query::ReadArtifact => self.content(query).await,
            Query::ReadOriginalArtifact => self.original().await,
            _ => self.pinned(query).await,
        }
    }

    async fn open(&self, query: Query) -> Result<Value> {
        let (service, context) = (self.service, self.context);
        let run = if query == Query::OpenCaller {
            RunSelector::Caller
        } else {
            RunSelector::Id(self.run(self.string("run_id")?)?)
        };
        let at = self.optional_position("at").await?;
        snapshot(&service.open_snapshot(context, run, at.as_ref()).await?)
    }

    async fn runs(&mut self) -> Result<Value> {
        let (service, context) = (self.service, self.context);
        let page = service
            .list_runs(context, self.filter()?, self.page_request()?)
            .await?;
        self.page(page, Self::summary)
    }

    async fn resolve(&mut self) -> Result<Value> {
        let (service, context) = (self.service, self.context);
        let (pin, entity) = service
            .resolve_reference(context, &self.reference()?)
            .await?;
        object(vec![
            ("snapshot", snapshot(&pin)?),
            ("entity", self.entity(entity)?),
        ])
    }

    async fn pinned(&mut self, query: Query) -> Result<Value> {
        let (s, c) = (self.service, self.context);
        let pin = self.pin().await?;
        match query {
            Query::RefreshSnapshot => snapshot(&s.refresh_snapshot(c, &pin).await?),
            Query::Select | Query::InspectEntity => self.lookup(query, &pin).await,
            Query::ListEntities => self.entities(&pin).await,
            Query::FollowRelations => self.relations(&pin).await,
            Query::ReadHistory => self.history_page(&pin).await,
            _ => Err(InspectionError::InvalidRequest),
        }
    }

    async fn lookup(&mut self, query: Query, pin: &Snapshot) -> Result<Value> {
        let (s, c) = (self.service, self.context);
        let entity = if query == Query::Select {
            s.select(c, pin, self.identity()?).await?
        } else {
            s.inspect_entity(c, pin, &self.reference()?).await?
        };
        self.entity(entity)
    }

    async fn entities(&mut self, pin: &Snapshot) -> Result<Value> {
        let (s, c) = (self.service, self.context);
        let page = s
            .list_entities(c, pin, self.kind()?, self.page_request()?)
            .await?;
        self.page(page, Self::entity)
    }

    async fn relations(&mut self, pin: &Snapshot) -> Result<Value> {
        let (s, c) = (self.service, self.context);
        let relation = self.relation_kind()?;
        let page = s
            .follow_relations(c, pin, &self.reference()?, relation, self.page_request()?)
            .await?;
        self.page(page, Self::relation)
    }

    async fn history_page(&mut self, pin: &Snapshot) -> Result<Value> {
        let (s, c) = (self.service, self.context);
        let reference = self
            .inputs
            .get("reference")
            .map(|_| self.reference())
            .transpose()?;
        let page = s
            .read_history(c, pin, reference.as_ref(), self.page_request()?)
            .await?;
        self.page(page, Self::history)
    }

    async fn changes(&self) -> Result<Value> {
        let after = self
            .token("after")?
            .map(|v| ChangeCursor::decode(v, self.limits))
            .transpose()?;
        let limit = self.page_size()?;
        let through = self.optional_position("through").await?;
        let page = self
            .service
            .read_changes(self.context, after.as_ref(), through.as_ref(), limit)
            .await?;
        let items = page
            .items
            .into_iter()
            .map(|change| {
                object(vec![
                    (
                        "reference",
                        Value::Bytes(change.reference.encode(self.limits)?),
                    ),
                    ("position", position(&change.position)?),
                    ("cursor", Value::Integer(change.cursor)),
                    ("sequence", Value::Integer(change.sequence)),
                ])
            })
            .collect::<Result<_>>()?;
        object(vec![
            ("position", position(&page.through)?),
            ("items", Value::Array(items)),
            ("next", Value::Bytes(page.next.encode(self.limits)?)),
        ])
    }

    async fn original(&mut self) -> Result<Value> {
        let (s, c) = (self.service, self.context);
        let bound = self.byte_bound()?;
        let reference = self.reference()?;
        let pin = self.pin().await?;
        match s.read_original_artifact(c, &pin, &reference, bound).await? {
            OriginalArtifactResult::Unavailable(reason) => output::unavailable(reason),
            OriginalArtifactResult::Available(a) => {
                self.available(Value::Bytes(a.bytes), &a.protection)
            },
        }
    }

    fn content_kind(&self) -> Result<ContentKind> {
        Ok(match self.string("kind")? {
            "payload" => ContentKind::Payload,
            "artifact_value" => ContentKind::ArtifactValue,
            _ => return Err(InspectionError::InvalidRequest),
        })
    }

    async fn content(&mut self, query: Query) -> Result<Value> {
        let (s, c) = (self.service, self.context);
        let bound = self.byte_bound()?;
        let reference = self.reference()?;
        let kind = if query == Query::ReadArtifact {
            ContentKind::ArtifactValue
        } else {
            self.content_kind()?
        };
        let pin = self.pin().await?;
        match s.read_content(c, &pin, &reference, kind, bound).await? {
            ContentResult::Unavailable(reason) => output::unavailable(reason),
            ContentResult::Available(content) => self.payload(*content, query),
        }
    }

    fn payload(&mut self, content: ProtectedContent, query: Query) -> Result<Value> {
        let value = match content.value {
            ContentValue::Run(r) => tokens::header_value(&r),
            ContentValue::Definition(v) => v,
            ContentValue::Record(r) => tokens::record_value(&r),
            ContentValue::Event(e) => tokens::event_value(&e),
            ContentValue::Artifact(a) if query == Query::ReadArtifact => {
                return self.available(a.value, &content.protection);
            },
            ContentValue::Artifact(a) => a.value,
        };
        let data = cbor::encode(&value, self.limits).map_err(|_| InspectionError::Limit)?;
        self.available(Value::Bytes(data), &content.protection)
    }
}
