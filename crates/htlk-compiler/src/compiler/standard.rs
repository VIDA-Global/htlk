//! Source-only namespace; the runtime sees only reached individual manifests.
use super::{Compiler, CompilerConfig};
use htlk_executable::digest::{Digest, hash_bytes};
use std::collections::BTreeMap;

// Independently check the compiler's expected category IDs and aliases.
const CATEGORIES: &[(&str, &str)] = &[
    ("content", "htlk.mcp-content"),
    ("validation", "htlk.mcp-validation"),
    ("list", "htlk.list"),
    ("logic", "htlk.logic"),
    ("compare", "htlk.compare"),
    ("presence", "htlk.presence"),
    ("types", "htlk.type"),
    ("math", "htlk.math"),
    ("convert", "htlk.convert"),
    ("text", "htlk.text"),
    ("regex", "htlk.regex"),
    ("set", "htlk.set"),
    ("map", "htlk.map"),
    ("json", "htlk.json"),
    ("schema", "htlk.schema"),
    ("execution", "htlk.execution"),
    ("errors", "htlk.error"),
    ("time", "htlk.time"),
    ("duration", "htlk.duration"),
    ("format", "htlk.format"),
    ("uri", "htlk.uri"),
    ("net", "htlk.net"),
    ("path", "htlk.path"),
    ("encoding", "htlk.encoding"),
    ("bytes", "htlk.bytes"),
    ("digest", "htlk.digest"),
    ("version", "htlk.version"),
    ("stats", "htlk.stats"),
    ("template", "htlk.template"),
];

pub(crate) struct Bundle {
    pin: Digest,
    pub(crate) members: BTreeMap<&'static str, Digest>,
}

impl Bundle {
    pub(super) fn resolve(config: &CompilerConfig) -> Option<Self> {
        let mut members = BTreeMap::new();
        for &(alias, id) in CATEGORIES {
            let version = if id == "htlk.mcp-content" {
                "2"
            } else {
                "1"
            };
            let mut candidates = config
                .libraries
                .values()
                .filter(|l| l.library_id() == id && l.version() == version);
            let manifest = candidates.next()?;
            if candidates.next().is_some() {
                return None;
            }
            members.insert(alias, manifest.implementation_digest());
        }
        let mut bytes = b"htlk.standard/1\n".to_vec();
        for (alias, digest) in &members {
            let library = &config.libraries[digest];
            for field in [*alias, library.library_id(), library.version()] {
                bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
                bytes.extend_from_slice(field.as_bytes());
            }
            bytes.extend_from_slice(digest.as_bytes());
        }
        Some(Self {
            pin: hash_bytes(&bytes),
            members,
        })
    }
}

impl Compiler {
    /// Pin for `functions.standard()` version 1. Missing or ambiguous category
    /// selections disable the bundle without affecting explicit declarations.
    pub fn standard_bundle_digest(&self) -> Option<Digest> {
        self.standard.as_ref().map(|bundle| bundle.pin)
    }
}
