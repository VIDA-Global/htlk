use super::*;

#[test]
fn structured_values_and_edits_preserve_their_types() {
    Cases::new().cases(r#"
        json.is_object [{},true]
        json.is_array [[],true]
        json.is_integer [1.2,false]
        json.is_number [1.2,true]
        json.is_boolean [false,true]
        json.is_string ["",true]
        json.is_null [null,true]
        json.type_of [null,"null"]
        json.type_of [[],"array"]
        json.type_of [{},"object"]
        json.type_of [1.5,"number"]
        json.type_of ["","string"]
        json.checked [1,1]
        json.set [1,"",2,2]
        json.set [null,"",{},{}]
        json.merge_patch [1,{"z":3},{"z":3}]
        json.merge_patch [{"a":1},false,false]
        json.apply_patch [{"a":1},[{"op":"replace","path":"/a","value":2}],{"a":2}]
        json.apply_patch [{"a":1},[{"op":"move","from":"/a","path":"/a"}],{"a":1}]
        json.apply_patch [[1],[{"op":"add","path":"/0","value":2}],[2,1]]
        json.remove [{"a":1},"/a",{}]
        schema.has_required_fields [{"name":"Ada"},"https://example.com/person",true]
        schema.has_extra_fields [{"name":"Ada"},"https://example.com/person",false]
        schema.errors [{"name":1},"https://example.com/person",[{"instance":"/name","schema":"/properties/name/type"}]]
        schema.validate [{"name":1},"https://example.com/person",{"valid":false,"errors":[{"instance":"/name","schema":"/properties/name/type"}]}]
        encoding.json_escape ["a\nb","a\\nb"]
        encoding.json_unescape ["a\\nb","a\nb"]
        encoding.url_encode ["%/","%25%2F"]
        encoding.url_decode ["%25%2F","%/"]
        convert.to_string ["false","false"]
        digest.sha256_json [{}, "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"]
        digest.hex ["sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a","44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"]
    "#);
}

#[test]
fn selections_skip_non_text_blocks_and_distinguish_missing_data() {
    Cases::new().cases(r#"
        content.has_kind [{"protocol_result":{"content":[{"type":"image"}]}},"image",true]
        content.text_at [{"protocol_result":{"content":[{"type":"image"},{"type":"text","text":"b"}]}},0,"b"]
        content.joined_text [{"protocol_result":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}},",","a,b"]
        content.structured_at [{"protocol_result":{"structuredContent":{"a":null}}},"/a",null]
        content.resource_uris [{"protocol_result":{"content":[{"type":"resource","resource":{"uri":"file:///a"}},{"type":"resource_link","uri":"file:///b"},{"type":"text","text":"c"}]}},["file:///a","file:///b"]]
        content.media_types [{"protocol_result":{"content":[{"type":"resource","resource":{"mimeType":"text/plain"}},{"type":"image","mimeType":"image/png"}]}},["text/plain","image/png"]]
        validation.has_required_data [{},["/x"],false]
        validation.has_required_data [{"data":{"x":null}},["/x"],true]
        validation.has_required_data [{"data":{"x":null}},["/y"],false]
        validation.data_matches_schema [{},"https://example.com/person",false]
        validation.data_matches_schema [{"data":{"name":"Ada"}},"https://example.com/person",true]
        validation.validation_errors [{"validation":{"declared_schema":{"status":"missing"}}},[{"status":"missing"}]]
        validation.is_text_source [{"extraction":{}},false]
        validation.is_text_source [{"extraction":{"selected_candidate_id":"b","candidates":[{"id":"a"},{"id":"b","sources":[{"origin":"text"}]}]}},true]
        errors.message_matches [null,{"pattern":"abc","flags":""},false]
        errors.message_matches [{"message":"abc"},{"pattern":"ABC","flags":"i"},true]
        errors.has_any_code [null,["E_TIMEOUT"],false]
        presence.is_not_null [null,false]
        presence.has_value [null,false]
        presence.has_value ["",false]
        logic.implies [true,false,false]
        logic.nand [false,true,true]
        logic.nor [true,false,false]
        logic.all [[true,false],false]
        logic.any [[false,true],true]
        logic.none [[false,true],false]
    "#);
}

#[test]
fn malformed_projections_are_rejected() {
    reject(&[
        (
            "content.has_content",
            r#"[{"protocol_result":{"content":{}}}]"#,
        ),
        (
            "content.candidate_count",
            r#"[{"extraction":{"candidates":null}}]"#,
        ),
        (
            "validation.has_unique_candidate",
            r#"[{"extraction":{"candidates":{}}}]"#,
        ),
        (
            "validation.selection_source",
            r#"[{"extraction":{"selected_candidate_id":"a","candidates":[]}}]"#,
        ),
        (
            "validation.selection_source",
            r#"[{"extraction":{"selected_candidate_id":"a","candidates":[{"id":"a","sources":{}}]}}]"#,
        ),
        ("json.remove", r#"[{},"/missing"]"#),
        ("json.remove", r#"[1,"/a"]"#),
        (
            "json.apply_patch",
            r#"[[1],[{"op":"add","path":"/2","value":1}]]"#,
        ),
        ("json.apply_patch", r#"[{},[{"op":"invalid","path":""}]]"#),
        ("json.apply_patch", r#"[{},[{"op":"remove","path":""}]]"#),
        (
            "json.apply_patch",
            r#"[{},[{"op":"add","path":"/a/b","value":0}]]"#,
        ),
    ]);
}

#[test]
fn invalid_numeric_and_text_domains_are_rejected() {
    reject(&[
        ("math.clamp_integer", "[1,2,1]"),
        ("math.clamp_float", "[1.5,2.5,1.5]"),
        ("math.sign", "[null]"),
        ("math.round_to", "[1.25,16]"),
        ("convert.format_float", "[1.5,325]"),
        ("convert.to_string", "[{}]"),
        ("text.pad_end", r#"["a",3,"xy"]"#),
        ("text.substring", r#"["ab",2,1]"#),
        ("text.substring", r#"["ab",1,3]"#),
        (
            "regex.regex_capture",
            r#"["aa",{"pattern":"a","flags":""},0]"#,
        ),
        (
            "regex.regex_capture",
            r#"["aa",{"pattern":"a","flags":""},1]"#,
        ),
        ("presence.require_non_null", "[null]"),
        ("stats.mean", r#"[["a"]]"#),
        ("list.sort", "[[true,false]]"),
        ("encoding.hex_decode", r#"["fff"]"#),
        ("encoding.url_decode", r#"["%ff"]"#),
        ("encoding.url_decode", r#"["%"]"#),
        ("duration.parse_ms", r#"["3w"]"#),
    ]);
}

fn reject(rows: &[(&str, &str)]) {
    let cases = Cases::new();
    for &(name, args) in rows {
        let Value::Array(row) = json(args) else {
            panic!()
        };
        assert!(
            cases.invoke(name, &row, &budget()).is_err(),
            "{name}: {args}"
        );
    }
}

#[test]
fn finite_operands_do_not_authorize_overflow() {
    use htlk_executable::cbor::FiniteFloat;
    let cases = Cases::new();
    let float = |n| Value::Float(FiniteFloat::new(n).unwrap());
    let huge = float(f64::MAX);
    let weights = Value::Array(vec![huge.clone(); 2]);
    assert!(
        cases
            .invoke("stats.weighted_mean", &[json("[1,2]"), weights], &budget())
            .is_err()
    );
    assert!(
        cases
            .invoke("math.ceil", std::slice::from_ref(&huge), &budget())
            .is_err()
    );
    for (name, args, expected) in [
        ("math.round_to", vec![huge.clone(), Value::Integer(1)], huge),
        ("math.percentage", vec![float(1.0), float(4.0)], float(25.0)),
        (
            "math.percentage_change",
            vec![float(-2.0), float(-1.0)],
            float(50.0),
        ),
        (
            "compare.within_percent",
            vec![float(0.0), float(0.0), float(1.0)],
            Value::Bool(true),
        ),
        (
            "compare.within_percent",
            vec![float(1.0), float(0.0), float(1.0)],
            Value::Bool(false),
        ),
    ] {
        assert_eq!(
            cases.invoke(name, &args, &budget()).unwrap(),
            V::Present(expected),
            "{name}"
        );
    }
}

#[test]
fn optional_and_empty_results_remain_distinct() {
    let cases = Cases::new();
    for (name, args) in [
        ("content.data_at", r#"[{},"/missing"]"#),
        ("uri.query_param", r#"["?a=1","b"]"#),
        ("execution.success_ratio", "[[]]"),
        ("stats.min", "[[]]"),
    ] {
        let Value::Array(args) = json(args) else {
            panic!()
        };
        assert_eq!(cases.invoke(name, &args, &budget()).unwrap(), V::Absent);
    }
    let empty = Value::Bytes(vec![]);
    let word = Value::Bytes(b"abc".to_vec());
    for (name, args, expected) in [
        ("bytes.is_empty", vec![empty.clone()], Value::Bool(true)),
        (
            "bytes.equals",
            vec![word.clone(), empty.clone()],
            Value::Bool(false),
        ),
        (
            "bytes.index_of",
            vec![word.clone(), empty.clone()],
            Value::Integer(0),
        ),
        ("presence.is_empty", vec![empty.clone()], Value::Bool(true)),
        ("types.is_json", vec![empty], Value::Bool(false)),
        ("convert.to_bytes", vec![json("\"abc\"")], word.clone()),
        ("convert.from_bytes", vec![word.clone()], json("\"abc\"")),
        (
            "digest.matches_sha256",
            vec![
                word.clone(),
                json("\"sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\""),
            ],
            Value::Bool(true),
        ),
        (
            "digest.matches_sha512",
            vec![word, json("\"invalid\"")],
            Value::Bool(false),
        ),
    ] {
        assert_eq!(
            cases.invoke(name, &args, &budget()).unwrap(),
            V::Present(expected),
            "{name}"
        );
    }
}

#[test]
fn lexical_validators_discriminate_components_and_ranges() {
    Cases::new().cases(
        r#"
        format.is_ulid ["",false]
        format.is_ulid ["81ARZ3NDEKTSV4RRFFQ69G5FAV",false]
        format.is_ulid ["01ARZ3NDEKTSV4RRFFQ69G5FAI",false]
        format.is_type_identifier ["item",false]
        format.is_slug ["item-2",true]
        format.is_slug ["Item",false]
        format.is_e164 ["+",false]
        format.is_e164 ["+0123",false]
        format.is_sha256 ["44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",true]
        format.is_uuid ["",false]
        format.is_uuid_v7 ["00000000-0000-4000-8000-000000000000",false]
        net.in_cidr ["::1","127.0.0.0/8",false]
        net.is_domain ["localhost",false]
        net.is_domain ["a..b",false]
        net.is_domain ["127.0.0.1",false]
        net.is_subdomain ["a..b","b",false]
        net.is_subdomain ["a.b","-b",false]
        net.is_hostname ["-bad",false]
        net.is_hostname ["bad!",false]
        net.is_cidr ["10.0.0.0/+8",false]
        path.is_within ["a","a",true]
        path.is_within ["/a",".",false]
        path.is_within ["..",".",false]
        path.join ["","a","a"]
        path.join ["a","/b","/b"]
        path.stem ["..",".."]
        time.is_iso8601 ["1970-01-01T00:00:00Z",true]
        time.is_fresh ["1970-01-01T00:00:01Z","1970-01-01T00:00:00Z",1000,false]
        time.is_leap_year [1900,false]
        time.is_leap_year [2024,true]
        time.is_leap_year [2023,false]
        version.between ["0.1.0","1.0.0","2.0.0",false]
        uri.same_origin ["ftp://x","ftp://y",false]
        list.range [3,1,1,[]]
        list.sort [[],[]]
        stats.is_within_tolerance [[],0.5,true]
        math.is_divisible_by [3,-1,true]
        compare.between [1,2,3,false]
        compare.between_exclusive [3,2,4,true]
        compare.within_percent [1.5,2.5,-1.5,false]
    "#,
    );
}
