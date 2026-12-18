//! RFC 6570 variable identity and byte locations across expression boundaries.
use htlk_executable::{DocumentError, cbor::Limits, uri_template_variables};

#[test]
fn discovery_preserves_encoded_names_across_modifiers() {
    let template = "é/{+path:4}{?x,%78,path*,a.b}{#x}";
    let names = uri_template_variables(template, &Limits::default()).unwrap();
    assert_eq!(
        names.into_iter().collect::<Vec<_>>(),
        ["%78", "a.b", "path", "x"]
    );
}

#[test]
fn invalid_variable_offsets_count_source_bytes_not_scalar_values() {
    let prefix = "é/%20{+path}{?ok,";
    for invalid in ["x:0", "x:12345", "x:1*", "%GG", "a..b", ""] {
        let template = format!("{prefix}{invalid}}}");
        assert!(
            matches!(
                uri_template_variables(&template, &Limits::default()),
                Err(DocumentError::InvalidUriTemplate { offset }) if offset == prefix.len()
            ),
            "{template}"
        );
    }
}
