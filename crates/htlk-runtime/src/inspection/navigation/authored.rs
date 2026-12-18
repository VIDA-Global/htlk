//! Traverse only the canonical document for authored relations.
use super::*;
use htlk_executable::{EdgeDestination, EdgeSource, Operation};
pub(super) fn executable(entity: &EntityId) -> Option<Digest> {
    match entity {
        EntityId::Graph(id) => Some(*id),
        EntityId::ScopeDefinition { executable, .. }
        | EntityId::NodeDefinition { executable, .. }
        | EntityId::EdgeDefinition { executable, .. } => Some(*executable),
        _ => None,
    }
}
impl Inspector {
    pub(super) async fn authored_targets(
        &self,
        entity: &EntityId,
        relation: RelationKind,
    ) -> Result<Vec<EntityId>> {
        let Some(executable) = executable(entity) else {
            return Ok(Vec::new());
        };
        let doc = self.document(executable).await?;
        let mut targets = Vec::new();
        match (entity, relation) {
            (EntityId::Graph(_), RelationKind::AuthoredChild) => {
                targets.extend(
                    doc.fields()
                        .scopes
                        .keys()
                        .map(|scope| EntityId::ScopeDefinition {
                            executable,
                            scope: *scope,
                        }),
                );
            }
            (EntityId::ScopeDefinition { scope, .. }, RelationKind::AuthoredChild) => {
                children(&doc, executable, scope, &mut targets)?;
            }
            (EntityId::NodeDefinition { scope, node, .. }, RelationKind::DefinitionUse) => {
                definition_use(&doc, executable, scope, node, &mut targets)?;
            }
            (
                EntityId::EdgeDefinition { scope, edge, .. },
                RelationKind::AuthoredDataflow(endpoint),
            ) => {
                targets.push(dataflow(&doc, executable, *scope, edge, endpoint)?);
            }
            _ => {}
        }
        Ok(targets)
    }
}
fn children(
    doc: &CanonicalDocument,
    executable: Digest,
    scope: &Digest,
    targets: &mut Vec<EntityId>,
) -> Result<()> {
    let definition = doc
        .fields()
        .scopes
        .get(scope)
        .ok_or(InspectionError::Unknown)?;
    targets.extend(
        definition
            .fields()
            .nodes
            .iter()
            .map(|node| EntityId::NodeDefinition {
                executable,
                scope: *scope,
                node: node.id().clone(),
            }),
    );
    targets.extend(
        definition
            .fields()
            .edges
            .iter()
            .map(|edge| EntityId::EdgeDefinition {
                executable,
                scope: *scope,
                edge: edge.id().clone(),
            }),
    );
    Ok(())
}
fn definition_use(
    doc: &CanonicalDocument,
    executable: Digest,
    scope: &Digest,
    node: &Identifier,
    targets: &mut Vec<EntityId>,
) -> Result<()> {
    let definition = doc
        .fields()
        .scopes
        .get(scope)
        .ok_or(InspectionError::Unknown)?;
    let node = definition
        .fields()
        .nodes
        .iter()
        .find(|n| n.id() == node)
        .ok_or(InspectionError::Unknown)?;
    if let Operation::Scope(body) | Operation::Loop { body, .. } = &node.fields().operation {
        targets.push(EntityId::ScopeDefinition {
            executable,
            scope: *body,
        });
    }
    Ok(())
}
fn dataflow(
    doc: &CanonicalDocument,
    executable: Digest,
    scope: Digest,
    edge: &Identifier,
    endpoint: DataflowEnd,
) -> Result<EntityId> {
    let definition = doc
        .fields()
        .scopes
        .get(&scope)
        .ok_or(InspectionError::Unknown)?;
    let edge = definition
        .fields()
        .edges
        .iter()
        .find(|e| e.id() == edge)
        .ok_or(InspectionError::Unknown)?;
    Ok(match endpoint {
        DataflowEnd::Source => match edge.source() {
            EdgeSource::Output { node, .. } => EntityId::NodeDefinition {
                executable,
                scope,
                node: node.clone(),
            },
            _ => EntityId::ScopeDefinition { executable, scope },
        },
        DataflowEnd::Destination => match edge.destination() {
            EdgeDestination::Input { node, .. } => EntityId::NodeDefinition {
                executable,
                scope,
                node: node.clone(),
            },
            _ => EntityId::ScopeDefinition { executable, scope },
        },
    })
}
