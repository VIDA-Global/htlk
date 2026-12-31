//! Packaged source contribution for shared semantic and schema implementations.
use htlk_executable::digest::Digest;
use sha2::{Digest as _, Sha256};

/// Hashes this package's semantic/backend sources and pinned protocol data.
/// Callers compose this contribution into host-linked native identities.
pub fn implementation_digest() -> Digest {
    static ANALYZER: std::sync::LazyLock<Digest> = std::sync::LazyLock::new(hash_sources);
    *ANALYZER
}

fn hash_sources() -> Digest {
    let model = htlk_executable::implementation_digest();
    let sources:&[&[u8]]=&[
        model.as_bytes(),
        include_bytes!("implementation.rs"),include_bytes!("lib.rs"),include_bytes!("analyzed.rs"),
        include_bytes!("error.rs"),include_bytes!("context.rs"),include_bytes!("diagnostic.rs"),include_bytes!("regex.rs"),include_bytes!("linkage/mod.rs"),include_bytes!("linked.rs"),
        include_bytes!("linkage/binding.rs"),include_bytes!("graph/mod.rs"),
        include_bytes!("graph/bindings.rs"),include_bytes!("graph/waits.rs"),
        include_bytes!("structure.rs"),include_bytes!("type_check/mod.rs"),
        include_bytes!("type_check/compatibility.rs"),include_bytes!("type_check/unification.rs"),include_bytes!("type_check/projection.rs"),
        include_bytes!("type_check/accounting.rs"),include_bytes!("type_check/resolution.rs"),
        include_bytes!("type_check/inference.rs"),include_bytes!("type_check/calls.rs"),
        include_bytes!("schema/mod.rs"),include_bytes!("schema/native.rs"),include_bytes!("schema/catalog.rs"),include_bytes!("schema/hints.rs"),
        include_bytes!("schema/locations.rs"),include_bytes!("schema/resources.rs"),include_bytes!("schema/projection.rs"),
        include_bytes!("schema/inference/mod.rs"),include_bytes!("schema/inference/merge.rs"),include_bytes!("schema/inference/wire.rs"),
        include_bytes!("mcp_protocol.rs"),include_bytes!("../assets/mcp-2025-11-25.schema.json"),
        b"jsonschema=0.62.0;regex=1.13.2;regex-automata=0.4.19;regex-syntax=0.8.12;iri-string=0.7.14;serde=1.0.230;serde_json=1.0.157",
    ];
    let mut hash = Sha256::new();
    hash.update(b"htlk.analyzer-implementation/0.1\n");
    for source in sources {
        hash.update((source.len() as u64).to_be_bytes());
        hash.update(source);
    }
    Digest::from_bytes(hash.finalize().into())
}
