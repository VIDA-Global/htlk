//! Identities for the shipped native core and engines.
mod registry;
use crate::{EngineIdentity, ExecutionProfile, NativeSchemas, PolicyDocument, digest::Digest};
use htlk_cbor::Limits;
use htlk_executable::cbor as htlk_cbor;
pub use registry::{
    NativeCallContext, NativeFunction, NativeFunctionImpl, NativeRegistry, NativeRegistryError,
};
use sha2::{Digest as _, Sha256};

// Ordered source contributions, independently enumerated by the fixture checker.
const CORE: &[&[u8]] = &[
    include_bytes!("../lib.rs"),
    include_bytes!("mod.rs"),
    include_bytes!("../evaluate/mod.rs"),
    include_bytes!("../evaluate/binary.rs"),
    include_bytes!("../evaluate/call.rs"),
    include_bytes!("../evaluate/collection.rs"),
    include_bytes!("../evaluate/projection.rs"),
    include_bytes!("../evaluate/checked/mod.rs"),
    include_bytes!("../evaluate/checked/callback.rs"),
    include_bytes!("../runtime_type/mod.rs"),
    include_bytes!("../runtime_type/builtin.rs"),
    include_bytes!("../runtime_type/projection.rs"),
    include_bytes!("../runtime_type/schema.rs"),
    include_bytes!("registry.rs"),
    include_bytes!("../verified.rs"),
    include_bytes!("../identity.rs"),
    include_bytes!("../failure.rs"),
    include_bytes!("../records/mod.rs"),
    include_bytes!("../records/labels.rs"),
    include_bytes!("../records/manifest.rs"),
    include_bytes!("../store/mod.rs"),
    include_bytes!("../store/schema.rs"),
    include_bytes!("../store/ownership.rs"),
    include_bytes!("../store/tests.rs"),
    include_bytes!("../store/worker/mod.rs"),
    include_bytes!("../store/db.rs"),
    include_bytes!("../store/postgres/mod.rs"),
    include_bytes!("../store/postgres/schema.rs"),
    include_bytes!("../store/postgres/values.rs"),
    include_bytes!("../store/postgres/sql.rs"),
    include_bytes!("../store/postgres/tests.rs"),
    include_bytes!("../store/postgres/client.rs"),
    include_bytes!("../store_postgres.sql"),
    include_bytes!("../store/transitions/mod.rs"),
    include_bytes!("../store/transitions/batch.rs"),
    include_bytes!("../store/transitions/response.rs"),
    include_bytes!("../store/transitions/delivery.rs"),
    include_bytes!("../store_replay.rs"),
    include_bytes!("../store_inspection.rs"),
    include_bytes!("../store_inspection.sql"),
    include_bytes!("../store/partitions.rs"),
    include_bytes!("../inspection.rs"),
    include_bytes!("../inspection_navigation.rs"),
    include_bytes!("../inspection_tokens.rs"),
    include_bytes!("../store.sql"),
    include_bytes!("../runtime.rs"),
    include_bytes!("../store/registration.rs"),
    include_bytes!("../store_registration.sql"),
    include_bytes!("../artifact/mod.rs"),
    include_bytes!("../store/artifacts/mod.rs"),
    include_bytes!("../store/artifacts/publication.rs"),
    include_bytes!("../store/artifacts/recovery.rs"),
    include_bytes!("../store/artifacts/tests.rs"),
    include_bytes!("../store_artifacts.sql"),
    include_bytes!("../clock.rs"),
    include_bytes!("../run/mod.rs"),
    include_bytes!("../run/inputs.rs"),
    include_bytes!("../run/initial.rs"),
    include_bytes!("../store/runs/mod.rs"),
    include_bytes!("../store/runs/publication.rs"),
    include_bytes!("../store_runs.sql"),
    include_bytes!("../binding/mod.rs"),
    include_bytes!("../binding/admission.rs"),
    include_bytes!("../influence.rs"),
    include_bytes!("../store/execution/mod.rs"),
    include_bytes!("../store/execution/checkpoints.rs"),
    include_bytes!("../store/execution/deadlines.rs"),
    include_bytes!("../store/execution/receipts.rs"),
    include_bytes!("../execution/mod.rs"),
    include_bytes!("../execution/discovery.rs"),
    include_bytes!("../execution/coordinator.rs"),
    include_bytes!("../execution/model.rs"),
    include_bytes!("../execution/checkpoint.rs"),
    include_bytes!("../execution/frame.rs"),
    include_bytes!("../execution/step/mod.rs"),
    include_bytes!("../execution/step/operation.rs"),
    include_bytes!("../execution/step/accept.rs"),
    include_bytes!("../execution/step/close.rs"),
    include_bytes!("../execution/step/admission.rs"),
    include_bytes!("../execution/step/diagnostics.rs"),
    include_bytes!("../execution/step/schedule.rs"),
    include_bytes!("../execution/step/batch.rs"),
    include_bytes!("../execution/step/selection.rs"),
    include_bytes!("../execution/working.rs"),
    include_bytes!("../execution/composite/mod.rs"),
    include_bytes!("../execution/composite/child.rs"),
    include_bytes!("../execution/composite/iteration.rs"),
    include_bytes!("../execution/control/mod.rs"),
    include_bytes!("../execution/control/stop.rs"),
    include_bytes!("../execution/waits.rs"),
    include_bytes!("../execution/host/mod.rs"),
    include_bytes!("../execution/host/wake.rs"),
    include_bytes!("../execution/host/approval.rs"),
    include_bytes!("../execution/host/reply.rs"),
    include_bytes!("../execution/host/cancel.rs"),
    include_bytes!("../execution/inspection.rs"),
    include_bytes!("../execution/mcp/evidence/mod.rs"),
    include_bytes!("../execution/mcp/evidence/inspect.rs"),
    include_bytes!("../execution/mcp/evidence/record.rs"),
    include_bytes!("../execution/mcp/samples.rs"),
    include_bytes!("../mcp/mod.rs"),
    include_bytes!("../mcp/client.rs"),
    include_bytes!("../mcp/client/auth.rs"),
    include_bytes!("../mcp/client/protocol.rs"),
    include_bytes!("../mcp/client/notifications.rs"),
    include_bytes!("../mcp/client/services.rs"),
    include_bytes!("../mcp/client/tasks.rs"),
    include_bytes!("../mcp/client/task_receiver.rs"),
    include_bytes!("../mcp/client/subscriptions.rs"),
    include_bytes!("../mcp/client/interactions.rs"),
    include_bytes!("../mcp/client/url_interactions.rs"),
    include_bytes!("../mcp/client/workers.rs"),
    include_bytes!("../mcp/client/work.rs"),
    include_bytes!("../mcp/client/session.rs"),
    include_bytes!("../mcp/client/session/wire.rs"),
    include_bytes!("../mcp/client/session/wire/callbacks.rs"),
    include_bytes!("../mcp/client/session/wire/tasks.rs"),
    include_bytes!("../mcp/client/session/wire/notifications.rs"),
    include_bytes!("../mcp/client/session/wire/http.rs"),
    include_bytes!("../mcp/client/session/wire/payload.rs"),
    include_bytes!("../mcp/client/session/wire/sse.rs"),
    include_bytes!("../mcp/native_sessions.rs"),
    include_bytes!("../mcp/control.rs"),
    include_bytes!("../execution/mcp/mod.rs"),
    include_bytes!("../execution/mcp/prepare.rs"),
    include_bytes!("../execution/mcp/dispatch.rs"),
    include_bytes!("../execution/mcp/recorded.rs"),
    include_bytes!("../execution/mcp/normalize.rs"),
    include_bytes!("../execution/mcp/capacity.rs"),
    include_bytes!("../execution/mcp/outcome.rs"),
    include_bytes!("../execution/mcp/failure.rs"),
    include_bytes!("../execution/mcp/recovery.rs"),
    include_bytes!("../execution/approval.rs"),
    include_bytes!("../execution/extension/mod.rs"),
    include_bytes!("../execution/extension/shape.rs"),
    include_bytes!("../execution/extension/selection.rs"),
    include_bytes!("../execution/extension/inputs.rs"),
    include_bytes!("../execution/extension/mount.rs"),
    include_bytes!("../execution/extension/transaction.rs"),
    include_bytes!("../store_late.sql"),
    include_bytes!("../retention.rs"),
    include_bytes!("../source.rs"),
    include_bytes!("../store_retention.rs"),
    include_bytes!("../execution/recovery/mod.rs"),
    include_bytes!("../execution/recovery/origins.rs"),
    include_bytes!("../execution/recovery/artifacts.rs"),
    include_bytes!("../execution/recovery/attempts.rs"),
    include_bytes!("../execution/recovery/waits.rs"),
    include_bytes!("../mcp/protocol.rs"),
    include_bytes!("../mcp/extract.rs"),
    include_bytes!("../mcp/normalize.rs"),
    include_bytes!("../uri_template.rs"),
    include_bytes!("../artifact/access.rs"),
    include_bytes!("../execution/artifacts.rs"),
    include_bytes!("../execution/boundary.rs"),
    include_bytes!("../execution/retry.rs"),
    include_bytes!("../store_mcp.rs"),
    include_bytes!("../store_mcp_run.rs"),
    include_bytes!("../store_mcp.sql"),
    include_bytes!("../store_mcp_tasks.rs"),
    include_bytes!("../store_mcp_tasks.sql"),
    include_bytes!("../store_mcp_remote_tasks.rs"),
    include_bytes!("../store_mcp_remote_tasks.sql"),
    include_bytes!("../store_mcp_subscriptions.rs"),
    include_bytes!("../store_mcp_subscriptions.sql"),
    include_bytes!("../store_mcp_url.rs"),
    include_bytes!("../store_mcp_url_state.rs"),
    include_bytes!("../store_mcp_url.sql"),
    b"rusqlite=0.43.0;features=bundled,cache,fallible_uint",
    b"postgres=0.19.14;tokio-postgres=0.7.18;postgres-native-tls=0.5.3;native-tls=0.2.18",
];
/// Constructs the shipped native profile for an exact bounded policy document.
/// Engine implementation identities include adapter source; regex implementation
/// and Unicode-data dependencies are pinned in the published package manifest.
/// Libraries are separately admitted against a host-owned NativeRegistry.
///
/// # Errors
/// Returns policy/metadata/codec bounds or invalid policy configuration.
pub fn native_profile(
    policy: &PolicyDocument,
    limits: &Limits,
) -> Result<ExecutionProfile, NativeRegistryError> {
    PolicyDocument::decode(policy.document().as_bytes(), limits)?;

    let executable = htlk_executable::implementation_digest();
    let analyzer = htlk_analyzer::implementation_digest();
    let dependencies: [&[u8]; 2] = [executable.as_bytes(), analyzer.as_bytes()];
    let core = identity(dependencies.into_iter().chain(CORE.iter().copied()));
    let regex = EngineIdentity::new(
        "htlk.native-regex".into(),
        "1.13.2/automata-0.4.19/syntax-0.8.12/adapter-0.1".into(),
        "Unicode-16.0.0".into(),
        engine_identity(&[
            include_bytes!("mod.rs"),
            include_bytes!("../evaluate/mod.rs"),
            include_bytes!("../evaluate/binary.rs"),
            include_bytes!("../evaluate/call.rs"),
            include_bytes!("../evaluate/collection.rs"),
            include_bytes!("../evaluate/projection.rs"),
            analyzer.as_bytes(),
        ]),
        limits,
    )?;
    let uri = EngineIdentity::new(
        "htlk.native-uri-template".into(),
        "0.7.14/adapter-0.1".into(),
        "RFC6570-scalar".into(),
        engine_identity(&[
            include_bytes!("mod.rs"),
            include_bytes!("../uri_template.rs"),
            executable.as_bytes(),
        ]),
        limits,
    )?;
    Ok(ExecutionProfile::new(
        core,
        regex,
        NativeSchemas::identity(limits)?,
        uri,
        policy.digest(),
        limits,
    )?)
}

fn engine_identity(sources: &[&[u8]]) -> Digest {
    identity(sources.iter().copied())
}
fn identity<'a>(sources: impl Iterator<Item = &'a [u8]>) -> Digest {
    let mut hash = Sha256::new();
    hash.update(b"htlk.native-implementation/0.1\n");
    for source in sources {
        hash.update((source.len() as u64).to_be_bytes());
        hash.update(source);
    }
    Digest::from_bytes(hash.finalize().into())
}
