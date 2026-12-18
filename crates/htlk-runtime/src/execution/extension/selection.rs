//! Match each possible preserved operand against its accepted input identities.
use super::*;
type Entries = BTreeMap<Identifier, ManifestEntry>;

impl Attempt<'_> {
    pub(super) async fn select<'a>(
        &self,
        previous: &Previous,
        candidates: Vec<&'a Node>,
    ) -> Result<Selection<'a>, RuntimeError> {
        let original = &previous.original;
        let original_entries: BTreeMap<_, _> = original
            .entries()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut failure = invalid();
        for preserved in candidates {
            let Some(inherited) = inherit(self.root, preserved, &original_entries)? else {
                continue;
            };
            let (manifest, artifacts) = match self.inputs(previous, &inherited).await {
                Ok(result) => result,
                Err(error @ RuntimeError::Storage(_)) => return Err(error),
                Err(error) => {
                    failure = error;
                    continue;
                },
            };
            if compatible(self.root, preserved, &original_entries, &manifest) {
                return Ok(Selection {
                    preserved,
                    manifest,
                    artifacts,
                });
            }
            failure = invalid();
        }
        Err(failure)
    }
}

fn inherit(
    root: &Scope,
    preserved: &Node,
    original_entries: &Entries,
) -> Result<Option<Entries>, RuntimeError> {
    let mut inherited = BTreeMap::new();
    for edge in &root.fields().edges {
        if let EdgeDestination::Input { node, port } = edge.destination()
            && node == preserved.id()
        {
            let EdgeSource::Input(public) = edge.source() else {
                return Err(invalid());
            };
            let entry = original_entries.get(port).ok_or_else(err)?.clone();
            if inherited
                .insert(public.clone(), entry.clone())
                .is_some_and(|old| !same_entry(&old, &entry))
            {
                return Ok(None);
            }
        }
    }
    Ok(Some(inherited))
}

fn compatible(
    root: &Scope,
    preserved: &Node,
    original_entries: &Entries,
    manifest: &InputManifest,
) -> bool {
    let entries: BTreeMap<_, _> = manifest
        .entries()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (port, original_entry) in original_entries {
        let incoming = root
            .fields()
            .edges
            .iter()
            .find_map(|e| match (e.source(), e.destination()) {
                (EdgeSource::Input(public), EdgeDestination::Input { node, port: p })
                    if node == preserved.id() && p == port =>
                {
                    entries.get(public)
                },
                _ => None,
            })
            .unwrap_or(&ManifestEntry::Absent);
        if !same_entry(original_entry, incoming) {
            return false;
        }
    }
    true
}

fn same_entry(a: &ManifestEntry, b: &ManifestEntry) -> bool {
    match (a, b) {
        (ManifestEntry::Absent, ManifestEntry::Absent) => true,
        (
            ManifestEntry::Value {
                content_digest: a,
                security_labels: la,
                ..
            },
            ManifestEntry::Value {
                content_digest: b,
                security_labels: lb,
                ..
            },
        ) => a == b && la == lb,
        _ => false,
    }
}
