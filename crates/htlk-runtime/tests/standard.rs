//! Standard library registration and provenance checks.
use htlk_executable::cbor::Limits;
use htlk_runtime::{
    NativeRegistry, NativeRegistryError, StandardLibrary, StandardLibraryCatalog,
    StandardLibrarySelection, link_mcp_content_library,
};

#[test]
fn selective_then_all_is_idempotent_and_matches_compiler_discovery() {
    let limits = Limits::default();
    let mut registry = NativeRegistry::new(&limits).unwrap();
    let expected =
        StandardLibraryCatalog::discover(StandardLibrarySelection::All, &limits).unwrap();
    let category = StandardLibrary::McpContent;
    let single = category.manifest(&limits).unwrap();
    assert!(registry.verify_library(&single).is_err());
    assert_eq!(registry.link_standard_library(category).unwrap(), single);
    let selected = registry
        .link_standard_libraries([category, StandardLibrary::List, category])
        .unwrap();
    assert_eq!(selected.iter().len(), 2);
    assert_eq!(selected.bundle_digest(), None);
    assert!(
        registry
            .verify_library(&StandardLibrary::Text.manifest(&limits).unwrap())
            .is_err()
    );
    for _ in 0..2 {
        let linked = registry.link_all_standard_libraries().unwrap();
        assert!(linked.by_digest().eq(expected.by_digest()));
        for (_, manifest) in expected.iter() {
            registry.verify_library(manifest).unwrap();
        }
    }
}

#[test]
fn matching_manifest_from_low_level_registration_does_not_grant_provenance() {
    let limits = Limits::default();
    let mut registry = NativeRegistry::new(&limits).unwrap();
    let legacy = link_mcp_content_library(&mut registry, &limits).unwrap();
    let extended = StandardLibrary::McpContent.manifest(&limits).unwrap();
    for (name, signature) in legacy.functions() {
        assert_eq!(extended.function(name.as_str()), Some(signature));
    }
    // Force a conflict at the end of staging to catch partial registrations.
    let conflict = *StandardLibrary::all().last().unwrap();
    let existing = conflict.manifest(&limits).unwrap();
    let functions = existing
        .functions()
        .iter()
        .map(|(name, _)| {
            (
                name.clone(),
                htlk_runtime::NativeFunction::new(
                    |_, _, _| Err(htlk_runtime::EvaluationError::OperandType),
                    1,
                )
                .unwrap(),
            )
        })
        .collect();
    registry.register(existing.clone(), functions).unwrap();
    assert!(matches!(
        registry.link_all_standard_libraries(),
        Err(NativeRegistryError::DuplicateLibrary)
    ));
    registry.verify_library(&existing).unwrap();
    for &category in StandardLibrary::all() {
        if category != conflict {
            assert!(
                registry
                    .verify_library(&category.manifest(&limits).unwrap())
                    .is_err()
            );
        }
    }
}
