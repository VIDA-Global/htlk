use super::*;

#[test]
fn audit_retention_covers_the_idempotency_window_and_both_fit_the_store_clock() {
    let max = i64::MAX as u64;
    let profile = |cache, receipts, audit, grace| {
        RuntimeConfig {
            max_cached_executables: cache,
            idempotency_retention_ms: receipts,
            audit_retention_ms: audit,
            cancellation_grace_ms: grace,
            ..Default::default()
        }
        .validate()
        .map_err(|error| error.code())
    };
    profile(1024, max, max, 1).unwrap();
    profile(0, 1, 2, 1).unwrap();
    for (cache, receipts, audit, grace) in [
        (1025, 1, 1, 1),
        (1026, 1, 1, 1),
        (1, 0, 1, 1),
        (1, 2, 1, 1),
        (1, 1, max + 1, 1),
        (1, 1, 1, 0),
        (1, 1, 1, max + 1),
    ] {
        assert_eq!(
            profile(cache, receipts, audit, grace),
            Err(FailureCode::Profile)
        );
    }
}

#[test]
fn public_failure_codes_distinguish_inference_capacity_and_document_integrity() {
    use htlk_analyzer::InferenceError;
    use htlk_executable::DocumentError;
    for (error, code) in [
        (InferenceError::AllocationFailed, FailureCode::Budget),
        (
            InferenceError::Limit {
                resource: "samples",
                selected_samples: 4,
            },
            FailureCode::Budget,
        ),
        (InferenceError::ConflictingSample, FailureCode::Input),
    ] {
        assert_eq!(RuntimeError::from(error).code(), code);
    }
    for (error, code) in [
        (DocumentError::DigestMismatch("secret"), FailureCode::Digest),
        (
            DocumentError::MissingField("secret"),
            FailureCode::Executable,
        ),
    ] {
        let error = RuntimeError::from(ExecutableVerificationError::Document(Box::new(error)));
        assert_eq!(error.code(), code);
        assert!(!error.to_string().contains("secret"));
    }
}
