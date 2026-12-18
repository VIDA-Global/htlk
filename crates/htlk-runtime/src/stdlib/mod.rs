//! Trusted standard function libraries. Discovery never installs native code.
use crate::{NativeRegistry, NativeRegistryError as Error};
use htlk_executable::{Library, cbor::Limits, digest::Digest};
use std::collections::{BTreeMap, BTreeSet};
#[macro_use]
mod support;
mod binary;
mod compare;
mod content;
mod convert;
mod digest;
mod duration;
mod encoding;
mod errors;
mod execution;
mod format;
mod json;
mod list;
mod logic;
mod maps;
mod math;
mod net;
mod path;
mod patterns;
mod presence;
mod schema;
mod sets;
mod stats;
mod strings;
mod template;
mod temporal;
mod types;
mod uri;
mod validation;
mod version;

macro_rules! inventory {
    ($($variant:ident => ($id:literal, $alias:literal, $link:path)),+ $(,)?) => {
        /// Individually pinnable shipped function libraries.
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
        pub enum StandardLibrary {
            $(#[doc = $id] $variant,)+
        }

        impl StandardLibrary {
            /// Every shipped category, in catalog order.
            pub const fn all() -> &'static [Self] {
                &[$(Self::$variant,)+]
            }
            /// Canonical manifest identifier.
            pub const fn id(self) -> &'static str {
                match self { $(Self::$variant => $id,)+ }
            }
            /// Canonical source namespace within the standard bundle.
            pub const fn alias(self) -> &'static str {
                match self { $(Self::$variant => $alias,)+ }
            }
            pub(crate) fn stage(self, registry: &mut NativeRegistry, limits: &Limits)
                -> Result<Library, Error> {
                match self { $(Self::$variant => $link(registry, limits),)+ }
            }
        }
    }
}

inventory! {
    McpContent => ("htlk.mcp-content", "content", content::link),
    McpValidation => ("htlk.mcp-validation", "validation", validation::link),
    List => ("htlk.list", "list", list::link),
    Logic => ("htlk.logic", "logic", logic::link),
    Compare => ("htlk.compare", "compare", compare::link),
    Presence => ("htlk.presence", "presence", presence::link),
    Type => ("htlk.type", "types", types::link),
    Math => ("htlk.math", "math", math::link),
    Convert => ("htlk.convert", "convert", convert::link),
    Text => ("htlk.text", "text", strings::link),
    Regex => ("htlk.regex", "regex", patterns::link),
    Set => ("htlk.set", "set", sets::link),
    Map => ("htlk.map", "map", maps::link),
    Json => ("htlk.json", "json", json::link),
    Schema => ("htlk.schema", "schema", schema::link),
    Execution => ("htlk.execution", "execution", execution::link),
    Error => ("htlk.error", "errors", errors::link),
    Time => ("htlk.time", "time", temporal::link),
    Duration => ("htlk.duration", "duration", duration::link),
    Format => ("htlk.format", "format", format::link),
    Uri => ("htlk.uri", "uri", uri::link),
    Net => ("htlk.net", "net", net::link),
    Path => ("htlk.path", "path", path::link),
    Encoding => ("htlk.encoding", "encoding", encoding::link),
    Bytes => ("htlk.bytes", "bytes", binary::link),
    Digest => ("htlk.digest", "digest", digest::link),
    Version => ("htlk.version", "version", version::link),
    Stats => ("htlk.stats", "stats", stats::link),
    Template => ("htlk.template", "template", template::link),
}

/// A selected value can fill the unused fallback slot with the correct type.
/// This retains checked dispatch and result validation without touching that
/// expression, its dependencies or their security labels.
pub(crate) fn selected_fallback<'a>(
    library: &str,
    name: &str,
    args: &'a [crate::EvaluationArgument],
) -> Option<&'a htlk_executable::cbor::Value> {
    use htlk_executable::cbor::Value;
    let first = support::value(args, 0).ok()?;
    match (library, name, args.len()) {
        ("htlk.presence", "default_if_absent", 1) => Some(first),
        ("htlk.presence", "default_if_null" | "coalesce", 1) if *first != Value::Null => {
            Some(first)
        }
        ("htlk.presence", "default_if_empty", 1) if !presence::empty(first) => Some(first),
        ("htlk.logic", "implies", 1) if *first == Value::Bool(false) => Some(first),
        ("htlk.map", "get_or_default", 2) => support::object(first)
            .ok()?
            .get(support::as_text(support::value(args, 1).ok()?).ok()?),
        _ => None,
    }
}

impl StandardLibrary {
    /// Build and validate the exact manifest without modifying a host registry.
    ///
    /// # Errors
    /// Returns metadata or admission limit errors.
    pub fn manifest(self, limits: &Limits) -> Result<Library, Error> {
        self.stage(&mut NativeRegistry::new(limits)?, limits)
    }
}

/// Explicit host selection. The default leaves only the evaluator core.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StandardLibrarySelection {
    /// No standard implementations.
    #[default]
    None,
    /// The specified subset.
    Only(BTreeSet<StandardLibrary>),
    /// All categories shipped by this build.
    All,
}

/// Validated manifest set for compiler configuration and source pins.
#[derive(Debug, Default)]
pub struct StandardLibraryCatalog(pub(crate) BTreeMap<StandardLibrary, Library>);

impl StandardLibraryCatalog {
    /// Digest of the complete standard namespace. Partial selections cannot
    /// produce a pin for `functions.standard()`.
    pub fn bundle_digest(&self) -> Option<Digest> {
        if self.0.len() != StandardLibrary::all().len() {
            return None;
        }
        let mut ordered: Vec<_> = self.iter().collect();
        ordered.sort_unstable_by_key(|(category, _)| category.alias());
        let mut bytes = b"htlk.standard/1\n".to_vec();
        for (category, manifest) in ordered {
            for field in [category.alias(), manifest.library_id(), manifest.version()] {
                bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
                bytes.extend_from_slice(field.as_bytes());
            }
            bytes.extend_from_slice(manifest.implementation_digest().as_bytes());
        }
        Some(htlk_executable::digest::hash_bytes(&bytes))
    }
    /// Discover selected manifests without requiring a runtime host.
    ///
    /// # Errors
    /// Returns metadata or cumulative admission limit errors.
    pub fn discover(selection: StandardLibrarySelection, limits: &Limits) -> Result<Self, Error> {
        Self::stage(selection, limits).map(|(catalog, _)| catalog)
    }

    pub(crate) fn stage(
        selection: StandardLibrarySelection,
        limits: &Limits,
    ) -> Result<(Self, NativeRegistry), Error> {
        let selected = match selection {
            StandardLibrarySelection::None => BTreeSet::new(),
            StandardLibrarySelection::All => StandardLibrary::all().iter().copied().collect(),
            StandardLibrarySelection::Only(categories) => categories,
        };
        let mut staging = NativeRegistry::new(limits)?;
        let mut catalog = Self::default();
        for category in selected {
            let library = category.stage(&mut staging, limits)?;
            if library.library_id() != category.id() {
                return Err(Error::ManifestMismatch);
            }
            catalog.0.insert(category, library);
        }
        Ok((catalog, staging))
    }

    /// Iterate over the category and exact manifest in stable order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (StandardLibrary, &Library)> {
        self.0
            .iter()
            .map(|(category, library)| (*category, library))
    }

    /// Export the selected manifests for the compiler's library map.
    pub fn by_digest(&self) -> impl Iterator<Item = (Digest, Library)> + '_ {
        self.0
            .values()
            .map(|library| (library.implementation_digest(), library.clone()))
    }
}
