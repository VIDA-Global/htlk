use super::*;
use htlk_executable::JsonDocument;

fn report(origin: &str, span: &str) -> Value {
    let provenance = hash_bytes(b"source");
    let raw = format!(
        r#"{{
        "provenance":"{provenance}",
        "entries":[{{"canonical_path":"/a~1b/~0","origin":{origin},"span":{span},
                    "declaration_name":"worker","description":"π"}}]
    }}"#
    );
    JsonDocument::new(raw.as_bytes(), &Limits::default())
        .unwrap()
        .value()
        .clone()
}

#[test]
fn authored_offsets_and_generated_origins_keep_distinct_evidence_at_the_same_pointer() {
    let limits = &Limits::default();
    let package = hash_bytes(b"package");
    let module = format!(r#"["module","{package}","pkg.worker","src/worker.htlk"]"#);
    let mut sidecar = SourceSidecar {
        provenance: hash_bytes(b"source"),
        entries: vec![],
    };
    for (origin, span, expected, range) in [
        (r#"["inline"]"#, "[0,0]", SourceOrigin::Inline, Some((0, 0))),
        (
            &module,
            "[2,17]",
            SourceOrigin::Module {
                package_digest: package,
                module_path: "pkg.worker".into(),
                source_path: "src/worker.htlk".into(),
            },
            Some((2, 17)),
        ),
        (
            r#"["synthetic","join"]"#,
            "null",
            SourceOrigin::Synthetic {
                reason: "join".into(),
            },
            None,
        ),
    ] {
        let value = report(origin, span);
        let decoded = SourceSidecar::from_value(&value, limits).unwrap();
        assert_eq!(decoded.to_value(limits).unwrap(), value);
        let [entry] = decoded.entries.as_slice() else {
            panic!()
        };
        assert_eq!(entry.origin, expected);
        assert_eq!(entry.span, range);
        assert_eq!(entry.canonical_path.tokens(), &["a/b", "~"]);
        sidecar.entries.extend(decoded.entries);
    }
    // The native CBOR representation can exceed JSON's exact integer range.
    sidecar.entries[1].span = Some((2, i64::MAX as u64 + 1));
    assert!(sidecar.to_value(limits).is_err());
    sidecar.entries[1].span = Some((2, i64::MAX as u64));
    let encoded = sidecar.to_value(limits).unwrap();
    let mut exact = limits.clone();
    exact.max_document_bytes = cbor::encode(&encoded, limits).unwrap().len();
    assert_eq!(
        SourceSidecar::from_value(&encoded, &exact).unwrap(),
        sidecar
    );
    exact.max_document_bytes -= 1;
    assert!(sidecar.to_value(&exact).is_err());
    assert!(SourceSidecar::from_value(&encoded, &exact).is_err());
}

#[test]
fn invalid_or_missing_ranges_are_not_repaired_or_assigned_to_synthetic_entries() {
    let decode =
        |origin, span| SourceSidecar::from_value(&report(origin, span), &Limits::default());
    for span in [
        "null", "[]", "[1]", "[-1,2]", "[3,2]", "[1,2,3]", "[0,true]", "{}",
    ] {
        assert_eq!(
            decode(r#"["inline"]"#, span).unwrap_err().code(),
            FailureCode::Digest
        );
    }
    for origin in [
        r#"["inline",0]"#,
        r#"["synthetic","generated"]"#,
        r#"["module","bad","m","p"]"#,
    ] {
        assert_eq!(
            decode(origin, "[0,1]").unwrap_err().code(),
            FailureCode::Digest
        );
    }
}
