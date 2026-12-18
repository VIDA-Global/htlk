//! Native known-answer tests. Caller type admission is covered by the separate
//! source-to-executable and checked callback tests.
use super::*;
use crate::{EvaluationFrame, EvaluationValue as V};
use htlk_analyzer::SchemaCatalog;
use htlk_executable::{JsonDocument, cbor::Value};
mod boundaries;
mod checked;

fn budget() -> EvaluatorLimits {
    EvaluatorLimits {
        max_expression_depth: 64,
        max_value_bytes: 65536,
        max_collection_visits: 10000,
        max_regex_bytes: 1024,
        max_regex_compiled_bytes: 4096,
        max_output_bytes: 65536,
        max_steps: 100_000,
    }
}

struct Cases {
    registry: NativeRegistry,
    catalog: StandardLibraryCatalog,
    schemas: NativeSchemas,
}

impl Cases {
    fn new() -> Self {
        let limits = Limits::default();
        let mut registry = NativeRegistry::new(&limits).unwrap();
        let catalog = registry.link_all_standard_libraries().unwrap();
        let document = JsonDocument::new(
            br#"{"type":"object","required":["name"],"properties":{"name":{"type":"string"}}}"#,
            &limits,
        )
        .unwrap();
        let schema = SchemaCatalog::new(
            vec![("https://example.com/person".into(), document)],
            &limits,
        )
        .unwrap();
        let schemas = NativeSchemas::compile(&schema, Default::default(), &limits).unwrap();
        Self {
            registry,
            catalog,
            schemas,
        }
    }

    fn invoke(
        &self,
        name: &str,
        args: &[Value],
        budget: &EvaluatorLimits,
    ) -> Result<V, EvaluationError> {
        let (alias, key) = name.split_once('.').unwrap();
        let (_, manifest) = self
            .catalog
            .iter()
            .find(|(k, _)| k.alias() == alias)
            .unwrap();
        let sig = manifest.function(key).unwrap();
        assert_eq!(sig.parameters().len(), args.len(), "{name}");
        let mut meter = EvaluationMeter::new(budget, &self.registry.limits)?;
        let function = self.registry.function(
            manifest.implementation_digest(),
            &key.parse().unwrap(),
            &mut meter,
        )?;
        let context = NativeCallContext {
            invocation: NativeInvocation::Callback {
                parameters: sig.parameters(),
                returns: sig.returns(),
                expression_path: &[],
            },
            context: &EvaluationFrame::default(),
            schemas: Some(&self.schemas),
        };
        let args = args
            .iter()
            .cloned()
            .map(|x| EvaluationArgument::Value(V::Present(x)))
            .collect::<Vec<_>>();
        (function.implementation)(&args, &context, &mut meter)
    }

    fn cases(&self, rows: &str) {
        for line in rows.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let (name, values) = line.split_once(' ').unwrap();
            let mut row = match json(values) {
                Value::Array(xs) => xs,
                _ => panic!("{line}"),
            };
            let expected = row.pop().unwrap();
            let result = self.invoke(name, &row, &budget());
            assert_eq!(
                result.unwrap_or_else(|e| panic!("{line}: {e:?}")),
                V::Present(expected),
                "{line}"
            );
        }
    }
}

fn json(s: &str) -> Value {
    JsonDocument::new(s.as_bytes(), &Limits::default())
        .unwrap()
        .value()
        .clone()
}

#[test]
fn set_membership_and_stable_collection_order() {
    Cases::new().cases(
        r#"
        set.contains [[2,3],3,true]
        set.equals [[3,2,3],[2,3],true]
        set.cardinality [[1,2,2],2]
        set.is_subset [[1],[1,1],true]
        set.is_proper_subset [[2,2],[2],false]
        set.is_superset [[1,2],[1],true]
        set.is_proper_superset [[1,2],[2],true]
        set.is_disjoint [[1,2],[3],true]
        set.intersects [[1,2],[2,3],true]
        set.intersection [[3,1,2],[1,3],[3,1]]
        set.difference [[3,2,1,2],[3],[2,1]]
        set.symmetric_difference [[3,3,1],[1,5,4],[3,5,4]]
        set.jaccard_similarity [[3,3,1],[1],0.5]
        list.is_empty [[],true]
        list.is_not_empty [[1],true]
        list.first [[2,3],2]
        list.last [[2,3],3]
        list.get [[1,2],1,2]
        list.prepend [[2],1,[1,2]]
        list.concat [[1,2],[3],[1,2,3]]
        list.reverse [[1,2],[2,1]]
        list.slice [[1,2,3],1,2,[2]]
        list.take [[1,2],4,[1,2]]
        list.drop [[1,2],4,[]]
        list.contains [[2,3],1,false]
        list.index_of [[2,3,2],2,0]
        list.last_index_of [[2,3,2],2,2]
        list.count [[2,3,2],2,2]
        list.contains_any [[2,3],[1,3],true]
        list.contains_all [[2,3],[1,3],false]
        list.contains_none [[2,3],[5,6],true]
        list.is_unique [[1,2],true]
        list.has_duplicates [[1,1],true]
        list.duplicates [[2,3,3,2,3],[3,2]]
        list.sort [[3,1,2],[1,2,3]]
        list.sort_desc [["B","a"],["a","B"]]
        list.is_sorted [[1,1,2],true]
        list.is_sorted_desc [[1,2],false]
        list.range [4,-1,-2,[4,2,0]]
        list.chunk [[1,2,3],2,[[1,2],[3]]]
        list.flatten [[[1],[2,3]],[1,2,3]]
        list.zip [[1,2],["x"],[{"first":1,"second":"x"}]]
    "#,
    );
}

#[test]
fn scalar_transforms_and_thresholds() {
    Cases::new().cases(
        r#"
        logic.xor [true,false,true]
        logic.nand [true,true,false]
        logic.nor [false,false,true]
        logic.equivalent [true,false,false]
        logic.implies [false,false,true]
        logic.all [[],true]
        logic.any [[],false]
        logic.none [[],true]
        logic.exactly_one [[true,false],true]
        logic.exactly [[true,false],1,true]
        logic.at_least [[true,false],1,true]
        logic.at_most [[true,false],0,false]
        logic.majority [[true,false],false]
        logic.count_true [[true,false,true],2]
        logic.count_false [[true,false,true],1]
        compare.between [3,3,4,true]
        compare.between_exclusive [3,3,4,false]
        compare.outside [5,3,4,true]
        compare.changed [[1],[2],true]
        compare.unchanged [[1],[2],false]
        compare.deep_not_equal [{"x":1},{"x":2},true]
        compare.one_of [1,[1,2],true]
        compare.none_of [3,[1,2],true]
        compare.minimum [3,1,1]
        compare.maximum [3,1,3]
        compare.compare ["a","b",-1]
        compare.approx_equal [1.25,1.5,0.25,true]
        compare.within_percent [1.25,1.5,20.5,true]
        presence.absent [null,false]
        presence.is_null [null,true]
        presence.is_not_null [0,true]
        presence.is_nullish [null,true]
        presence.is_empty [{},true]
        presence.is_not_empty [[null],true]
        presence.has_value [false,true]
        presence.default_if_empty ["","b","b"]
        presence.default_if_null [null,"b","b"]
        presence.coalesce [null,1,1]
        presence.require_non_null ["",""]
        presence.require_present [null,null]
        types.is_number [2.5,true]
        types.type_of [false,"boolean"]
        types.is_json [null,true]
        types.is_scalar [true,true]
        types.is_collection [{},true]
        types.is_object [{},true]
        types.is_map [{},true]
        types.is_bytes ["x",false]
        types.is_string ["",true]
        types.is_boolean [1,false]
        types.is_list [[],true]
        types.is_float [1.2,true]
        types.same_type [1,1.2,false]
        types.is_homogeneous [[1,1.2],false]
    "#,
    );
}

#[test]
fn numeric_boundaries_and_statistics() {
    Cases::new().cases(
        r#"
        math.add_integer [2,3,5]
        math.subtract_integer [3,5,-2]
        math.multiply_integer [3,5,15]
        math.integer_divide [-7,3,-2]
        math.modulo [-7,3,2]
        math.add_float [0.25,0.5,0.75]
        math.subtract_float [1.75,0.5,1.25]
        math.multiply_float [1.5,0.5,0.75]
        math.divide [0.25,0.5,0.5]
        math.increment [0,1]
        math.decrement [0,-1]
        math.negate_integer [-1,1]
        math.negate_float [1.5,-1.5]
        math.abs_integer [-1,1]
        math.abs_float [-1.5,1.5]
        math.sign [-1.5,-1]
        math.power [-2,3,-8]
        math.sqrt [2.25,1.5]
        math.floor [-1.5,-2]
        math.ceil [-1.5,-1]
        math.round [-1.5,-2]
        math.round_to [1.25,1,1.3]
        math.truncate [-1.5,-1]
        math.clamp_integer [8,3,5,5]
        math.clamp_float [0.5,1.5,2.5,1.5]
        math.is_zero [0,true]
        math.is_positive [0,false]
        math.is_negative [-1,true]
        math.is_non_positive [0,true]
        math.is_non_negative [0,true]
        math.is_even [-2,true]
        math.is_odd [-3,true]
        math.is_divisible_by [6,3,true]
        math.is_whole [1.25,false]
        math.distance_integer [2,-2,4]
        math.distance_float [1.25,0.5,0.75]
        convert.to_string [true,"true"]
        convert.to_string [null,"null"]
        convert.to_string [2.5,"2.5"]
        convert.to_string [2,"2"]
        convert.to_integer ["-10",-10]
        convert.to_boolean ["false",false]
        convert.to_float ["1.25",1.25]
        convert.try_integer ["42",42]
        convert.try_float ["2.5",2.5]
        convert.try_boolean ["true",true]
        convert.format_float [1.125,3,"1.125"]
        convert.to_json [{"a":1},{"a":1}]
        stats.sum_integer [[],0]
        stats.product_integer [[],1]
        stats.sum_float [[1.25,0.5],1.75]
        stats.product_float [[1.25,0.5],0.625]
        stats.max [[3,1,4,2],4]
        stats.min [[3,1,4,2],1]
        stats.mean [[1,2],1.5]
        stats.modes [[4,3,3,4,5],[4,3]]
        stats.range [[1.25,1.75],0.5]
        stats.variance [[1,2],0.25]
        stats.stddev [[1,2],0.5]
        stats.percentile [[1,2],12.5,1.125]
        stats.weighted_mean [[1,2],[0.5,1.5],1.75]
        stats.frequency [[3,1,3],3,2]
        stats.ratio [0.25,0.5,0.5]
        stats.is_increasing [[1,2,2],false]
        stats.is_decreasing [[3,2,1],true]
        stats.is_constant [[3,3],true]
        stats.is_within_tolerance [[1.5,2.5],0.5,false]
    "#,
    );
}

#[test]
fn text_scalar_and_literal_behavior() {
    Cases::new().cases(
        r#"
        text.contains ["éa","a",true]
        text.text_contains ["éa","A",false]
        text.equals_ignore_case ["Straße","STRASSE",true]
        text.contains_ignore_case ["ABc","bC",true]
        text.contains_any ["abc",["x","a"],true]
        text.contains_all ["abc",["a","c"],true]
        text.contains_none ["abc",["b"],false]
        text.starts_with_any ["abc",["d","a"],true]
        text.ends_with_any ["abc",["a","c"],true]
        text.starts_with ["abc","a",true]
        text.ends_with ["abc","c",true]
        text.is_empty ["",true]
        text.is_blank ["  ",true]
        text.is_not_blank ["  a",true]
        text.is_ascii ["é",false]
        text.is_alphabetic ["中国",true]
        text.is_alphanumeric ["abc1",true]
        text.is_digits ["",false]
        text.is_lowercase ["x2",true]
        text.is_uppercase ["X2",true]
        text.has_whitespace ["x y",true]
        text.has_control_characters ["x\ny",true]
        text.lowercase ["Ä","ä"]
        text.uppercase ["ß","SS"]
        text.case_fold ["ß","ss"]
        text.trim ["  x  ","x"]
        text.trim_start [" x ","x "]
        text.trim_end [" x "," x"]
        text.normalize_whitespace [" a\n  b ","a b"]
        text.normalize_unicode ["e\u0301","NFC","é"]
        text.normalize_unicode ["é","NFD","e\u0301"]
        text.normalize_unicode ["①","NFKC","1"]
        text.normalize_unicode ["①","NFKD","1"]
        text.concat ["a","b","ab"]
        text.split ["a..b",".",["a","","b"]]
        text.lines ["a\r\nb\n",["a","b"]]
        text.words [" a  b ",["a","b"]]
        text.join_text [["a","","b"],".","a..b"]
        text.substring ["éπz",1,2,"π"]
        text.before ["a:b:c",":","a"]
        text.after ["a:b:c",":","b:c"]
        text.between ["(item)","(",")","item"]
        text.index_of ["éππ","π",1]
        text.last_index_of ["éππ","π",2]
        text.count ["aaa","aa",1]
        text.replace ["aba","a","c","cbc"]
        text.replace_first ["aba","a","c","cba"]
        text.strip_prefix ["abc","a","bc"]
        text.strip_suffix ["abc","c","ab"]
        text.repeat ["a",3,"aaa"]
        text.reverse ["πx","xπ"]
        text.truncate ["éx",1,"é"]
        text.pad_start ["π",3,"x","xxπ"]
        text.pad_end ["π",3,"x","πxx"]
        text.byte_length ["é",2]
        text.word_count ["a b ",2]
        text.line_count ["a\nb",2]
        template.placeholders ["{b} {{x}} {a} {b}",["a","b"]]
        template.has_placeholder ["{{x}}","x",false]
        template.missing_arguments ["{a} {b}",{"b":1},["a"]]
        template.extra_arguments ["{a}",{"a":1,"x":2},["x"]]
        template.arguments_match ["{b}",{"b":true},true]
        template.has_unresolved_placeholders ["{x}",true]
        template.escape_braces ["{a}","{{a}}"]
    "#,
    );
}

#[test]
fn ordered_maps_and_json_edits() {
    Cases::new().cases(r#"
        map.is_empty [{},true]
        map.has_key [{"x":null},"x",true]
        map.has_keys [{"a":1},["a","b"],false]
        map.has_any_key [{"a":1},["a","b"],true]
        map.has_only_keys [{"a":1},["a","b"],true]
        map.has_exact_keys [{"a":1},["a","b"],false]
        map.has_value [{"a":1},1,true]
        map.get [{"a":1},"a",1]
        map.get_or_default [{"a":1},"b",42,42]
        map.keys [{"x":1,"aa":2},["aa","x"]]
        map.values [{"x":1,"aa":2},[2,1]]
        map.entries [{"a":2},[{"key":"a","value":2}]]
        map.put [{"a":1},"a",2,{"a":2}]
        map.remove [{"a":1},"a",{}]
        map.pick [{"a":1,"b":2},["a"],{"a":1}]
        map.omit [{"a":1,"b":2},["a"],{"b":2}]
        map.merge [{"a":1},{"a":2},{"a":2}]
        map.equals [{"a":1},{"a":2},false]
        map.added_keys [{"a":1},{"b":1},["b"]]
        map.removed_keys [{"a":1},{"b":1},["a"]]
        map.changed_keys [{"a":1,"b":2},{"a":2},["a"]]
        json.is_valid ["{\"x\":1,\"x\":2}",false]
        json.parse_json ["[true,null]",[true,null]]
        json.canonicalize [{"b":1,"a":2},"{\"a\":2,\"b\":1}"]
        json.stringify [[1,2],"[1,2]"]
        json.json_at [{"a/b":[42]},"/a~1b/0",42]
        json.has_pointer [{"x":null},"/x",true]
        json.depth [{"x":[{"a":2}]},3]
        json.size [{"a":2},1]
        json.keys [{"a":2},["a"]]
        json.values [{"a":2},[2]]
        json.contains [{"a":{"b":1,"c":2}},{"a":{"b":1}},true]
        json.merge [{"a":2},{"a":null},{"a":null}]
        json.merge_patch [{"a":{"b":1,"c":2}},{"a":{"b":null}},{"a":{"c":2}}]
        json.set [{"x":[1]},"/x/0",2,{"x":[2]}]
        json.remove [{"x":[1,2]},"/x/1",{"x":[1]}]
        json.apply_patch [{"a":[1,2]},[{"op":"add","path":"/a/-","value":3},{"op":"move","from":"/a/0","path":"/a/1"},{"op":"copy","from":"/a/0","path":"/b"},{"op":"test","path":"/b","value":2},{"op":"remove","path":"/a/0"}],{"a":[1,3],"b":2}]
    "#);
}

#[test]
fn lexical_and_temporal_boundaries() {
    Cases::new().cases(
        r#"
        net.is_ip ["::1",true]
        net.is_ipv4 ["127.0.0.1",true]
        net.is_ipv6 ["127.0.0.1",false]
        net.is_cidr ["::/129",false]
        net.in_cidr ["192.0.2.2","192.0.2.1/31",false]
        net.in_cidr ["::1","::1/128",true]
        net.is_private ["10.0.1.1",true]
        net.is_private ["fd00::",true]
        net.is_link_local ["169.254.1.1",true]
        net.is_link_local ["fe80::1",true]
        net.is_loopback ["::1",true]
        net.is_multicast ["224.0.0.1",true]
        net.is_unspecified ["::",true]
        net.is_port [65536,false]
        net.is_domain ["a.example",true]
        net.is_hostname ["a-.example",false]
        net.is_subdomain ["notexample.org","example.org",false]
        net.normalize_ip ["::0001","::1"]
        path.is_absolute ["/a",true]
        path.is_relative ["../a",true]
        path.has_parent_reference ["a/../b",true]
        path.is_normalized ["a/./b",false]
        path.is_within ["a/../b","a",false]
        path.is_within ["/tmp/a","/",true]
        path.is_within ["../a",".",false]
        path.extension ["a/b.txt","txt"]
        path.has_extension ["a/b.txt","txt",true]
        path.stem [".env",".env"]
        path.basename ["/tmp/a/","a"]
        path.dirname ["/a","/"]
        path.normalize ["/../../a/../x","/x"]
        path.join ["a","../b","b"]
        path.components ["/a/b/",["a","b"]]
        path.matches_glob ["src/a/b.rs","src/*.rs",false]
        path.matches_glob ["src/a/b.rs","src/**/?.rs",true]
        uri.is_valid ["https://example.org/a",true]
        uri.is_absolute ["/x",false]
        uri.is_relative ["../x",true]
        uri.is_http ["HTTP://example.org",true]
        uri.is_https ["http://example.org",false]
        uri.has_scheme ["ftp://x","FTP",true]
        uri.has_host ["https://x","X",true]
        uri.has_port ["http://x:8080",8080,true]
        uri.has_query ["/x?",true]
        uri.has_fragment ["/x#y",true]
        uri.has_credentials ["https://user@example.org",true]
        uri.same_origin ["https://x:443","https://X/y",true]
        uri.scheme ["HTTP://x","http"]
        uri.host ["https://x:999","x"]
        uri.port ["https://x:999",999]
        uri.path ["https://x:999/a?b","/a"]
        uri.query ["?q=2","q=2"]
        uri.fragment ["/#item","item"]
        uri.query_param ["?p=x&q=a%20b&q=z","q","a b"]
        uri.normalize ["https://X/a/../b","https://x/b"]
        uri.resolve ["https://x/a/b","../c","https://x/c"]
        uri.percent_encode ["a b/","a%20b%2F"]
        uri.percent_decode ["a%20b%2F","a b/"]
    "#,
    );
}

#[test]
fn time_and_version_precedence() {
    Cases::new().cases(
        r#"
        time.is_date ["1900-02-29",false]
        time.is_time ["23:59:59",true]
        time.is_datetime ["2024-02-29T00:00:00Z",true]
        time.is_rfc3339 ["2023-02-29T00:00:00Z",false]
        time.is_iso8601 ["2024-02-29",true]
        time.is_before ["1970-01-01T00:00:00Z","1970-01-01T00:00:01Z",true]
        time.is_after ["1970-01-01T00:00:01Z","1970-01-01T00:00:00Z",true]
        time.is_same_instant ["1970-01-01T00:00:00Z","1969-12-31T23:00:00-01:00",true]
        time.is_same_day ["1970-01-01","1969-12-31T23:00:00-01:00",true]
        time.between ["1970-01-01T00:00:00Z","1970-01-01T00:00:00Z","1970-01-01T00:00:01Z",true]
        time.is_expired ["1970-01-01T00:00:00Z","1970-01-01T00:00:00Z",true]
        time.is_fresh ["1970-01-01T00:00:00Z","1970-01-01T00:00:01Z",999,false]
        time.is_weekday ["1970-01-01",true]
        time.is_weekend ["1970-01-03",true]
        time.is_leap_year [2000,true]
        time.year ["2024-02-29",2024]
        time.month ["2024-02-29",2]
        time.day ["2024-02-29",29]
        time.hour ["2024-02-29T03:02:01Z",3]
        time.minute ["2024-02-29T03:02:01Z",2]
        time.second ["2024-02-29T03:02:01Z",1]
        time.day_of_week ["1970-01-01",4]
        time.to_unix_ms ["1969-12-31T23:59:59.999999Z",-1]
        time.from_unix_ms [-1,"1969-12-31T23:59:59.999Z"]
        time.to_utc ["1970-01-01T01:00:00+01:00","1970-01-01T00:00:00Z"]
        time.subtract_ms ["1970-01-01T00:00:00Z",1,"1969-12-31T23:59:59.999Z"]
        time.difference_ms ["1970-01-01T00:00:00Z","1970-01-01T00:00:01Z",-1000]
        duration.is_valid ["1month",false]
        duration.parse_ms ["-2ms",-2]
        duration.format_ms [3,"3ms"]
        duration.seconds [2,2000]
        duration.minutes [2,120000]
        duration.hours [1,3600000]
        duration.days [1,86400000]
        duration.is_shorter [1,2,true]
        duration.is_longer [1,1,false]
        duration.within [1,1,true]
        duration.remaining [2,3,0]
        version.is_valid ["01.2.3",false]
        version.equals ["1.0.0+a","1.0.0+b",true]
        version.greater_than ["1.0.0","1.0.0-rc",true]
        version.less_than ["1.0.0-rc.2","1.0.0-rc.10",true]
        version.at_least ["1.0.0","1.0.0",true]
        version.at_most ["1.0.0","1.0.0",true]
        version.between ["1.2.3","1.0.0","2.0.0",true]
        version.satisfies ["1.2.3","^1.0",true]
        version.is_prerelease ["1.0.0-rc",true]
        version.is_stable ["1.0.0+build",true]
        version.major ["1.2.3",1]
        version.minor ["1.2.3",2]
        version.patch ["1.2.3",3]
        version.prerelease ["1.0.0-rc+build","rc"]
        version.build ["1.0.0-rc+build","build"]
        version.compare ["1.0.0+build","1.0.0",0]
    "#,
    );
}

#[test]
fn patterns_and_formats() {
    Cases::new().cases(
        r#"
        regex.matches ["aa",{"pattern":"a","flags":""},false]
        regex.search ["aa",{"pattern":"A","flags":"i"},true]
        regex.matches_once ["aba",{"pattern":"a","flags":""},false]
        regex.matches_any ["b",[{"pattern":"b","flags":""}],true]
        regex.matches_all ["a",[{"pattern":"b","flags":""}],false]
        regex.matches_none ["a",[{"pattern":"b","flags":""}],true]
        regex.find ["abc",{"pattern":"b","flags":""},"b"]
        regex.find_all ["aa",{"pattern":"a","flags":""},["a","a"]]
        regex.regex_capture ["abc",{"pattern":"a(b)c","flags":""},1,"b"]
        regex.capture_named ["abc",{"pattern":"a(?P<letter>b)c","flags":""},"letter","b"]
        regex.capture_all ["aa",{"pattern":"(a)","flags":""},1,["a","a"]]
        regex.count ["aba",{"pattern":"a","flags":""},2]
        regex.split ["aba",{"pattern":"b","flags":""},["a","a"]]
        regex.replace ["aba",{"pattern":"a","flags":""},"$1","$1b$1"]
        regex.replace_first ["aba",{"pattern":"a","flags":""},"x","xba"]
        regex.escape ["a.b","a\\.b"]
        format.is_email ["test@example.org",true]
        format.is_uuid ["00000000-0000-0000-0000-000000000000",true]
        format.is_uuid_v4 ["00000000-0000-4000-8000-000000000000",true]
        format.is_uuid_v7 ["00000000-0000-7000-c000-000000000000",false]
        format.is_ulid ["01ARZ3NDEKTSV4RRFFQ69G5FAV",true]
        format.is_identifier ["bad__name",false]
        format.is_type_identifier ["Test1",true]
        format.is_slug ["a--b",false]
        format.is_hex ["deadbeef",true]
        format.is_base64 ["YQ==",true]
        format.is_base64url ["YQ",true]
        format.is_sha256 ["abc",false]
        format.is_htlk_digest ["sha256:abc",false]
        format.is_integer ["10.0",false]
        format.is_decimal ["10.0",true]
        format.is_boolean ["yes",false]
        format.is_e164 ["+14155552671",true]
        format.is_currency_code ["USD",true]
        format.is_country_code ["GB",true]
        format.is_language_tag ["en-GB",true]
        format.is_media_type ["application/json",true]
        format.is_json_pointer ["/~2",false]
        format.is_semver ["1.0.0",true]
    "#,
    );
}

#[test]
fn schema_results_are_limited_to_admitted_roots() {
    let cases = Cases::new();
    cases.cases(r#"
        schema.is_valid [{"name":"ok"},"https://example.com/person",true]
        schema.has_required_fields [{},"https://example.com/person",false]
        schema.has_extra_fields [{"id":1},"https://example.com/person",true]
        schema.missing_fields [{},"https://example.com/person",["name"]]
        schema.error_count [{"name":1},"https://example.com/person",1]
        schema.invalid_paths [{"name":1},"https://example.com/person",["/name"]]
        schema.validate [{"name":"ok"},"https://example.com/person",{"valid":true,"errors":[]}]
        schema.matches_any [{},["https://example.com/person"],false]
        schema.matches_all [{"name":"ok"},["https://example.com/person"],true]
        schema.matches_one [{"name":"ok"},["https://example.com/person","https://example.com/person"],false]
        schema.matches_enum [1,[1,2],true]
    "#);
    assert!(
        cases
            .invoke(
                "schema.is_valid",
                &[
                    Value::Null,
                    Value::Text("https://not-admitted.invalid".into())
                ],
                &budget()
            )
            .is_err()
    );
}

#[test]
fn negative_examples_and_boundary_values() {
    Cases::new().cases(r#"
        compare.deep_equal [{"a":1},{"a":1},true]
        compare.compare [1.25,1.75,-1]
        content.candidate_count [{"extraction":{"candidates":[]}},0]
        validation.selection_source [{"extraction":{"selected_candidate_id":"a","candidates":[{"id":"a","sources":[{"origin":"text"}]}]}},"text"]
        convert.parse_integer ["ff",16,255]
        convert.format_integer [-42,2,"-101010"]
        digest.sha256_text ["abc","sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"]
        digest.is_valid ["sha256:abc",false]
        digest.is_valid ["sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",false]
        digest.is_valid ["sha256:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",false]
        digest.algorithm ["sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad","sha256"]
        format.is_hex ["not-hex",false]
        format.is_hex ["",false]
        json.is_valid ["null",true]
        json.contains [{"a":1},{"a":2},false]
        json.diff [[1],[1],[]]
        json.diff [[1],[2],[{"op":"replace","path":"","value":[2]}]]
        list.is_unique [[2,2],false]
        list.has_duplicates [[1,2],false]
        net.is_hostname ["a-b.example",true]
        path.matches_glob ["a/b","**",true]
        path.matches_glob ["ab","*",true]
        presence.is_empty [[],true]
        schema.matches_one [{"name":"Ada"},["https://example.com/person"],true]
        schema.matches_one [{},["https://example.com/person"],false]
        schema.matches_all [{},["https://example.com/person"],false]
        schema.matches_any [{"name":"Ada"},["https://example.com/person"],true]
        set.equals [[1,2],[1],false]
        set.intersects [[1],[2],false]
        set.union [[4,2,4],[3,2,1],[4,2,3,1]]
        stats.weighted_mean [[1,2.5],[0,0.5],2.5]
        stats.percentile [[4,1,3,2],12.5,1.375]
        stats.is_within_tolerance [[0.5,1.5],1.5,true]
        text.is_lowercase ["xY",false]
        text.starts_with_any ["abc",["b"],false]
        text.ends_with_any ["abc",["b"],false]
        uri.same_origin ["http://a","http://b",false]
        uri.same_origin ["http://a","http://a:80",true]
        uri.same_origin ["/x","/x",false]
    "#);
}

#[test]
fn malformed_edits_weights_and_radices_never_produce_values() {
    let cases = Cases::new();
    let one = Value::Float(htlk_executable::cbor::FiniteFloat::new(1.0).unwrap());
    assert_eq!(
        cases
            .invoke(
                "set.jaccard_similarity",
                &[json("[]"), json("[]")],
                &budget()
            )
            .unwrap(),
        V::Present(one)
    );
    for (name, arguments) in [
        ("json.remove", r#"[[1],"/00"]"#),
        ("json.remove", r#"[[1],"/+0"]"#),
        ("json.remove", r#"[[1],"/-"]"#),
        (
            "json.apply_patch",
            r#"[[1],[{"op":"replace","path":"/1","value":2}]]"#,
        ),
        (
            "json.apply_patch",
            r#"[[1],[{"op":"test","path":"/0","value":2}]]"#,
        ),
        (
            "json.apply_patch",
            r#"[[1],[{"op":"move","from":"/0","path":"/0/x"}]]"#,
        ),
        ("stats.weighted_mean", "[[1,2],[1]]"),
        ("stats.weighted_mean", "[[1,2],[-0.5,1.5]]"),
        ("convert.parse_integer", r#"["12",1]"#),
        ("convert.format_integer", "[1,37]"),
        ("stats.percentile", "[[1],101.5]"),
        ("template.placeholders", r#"["{unfinished"]"#),
        ("template.placeholders", r#"["}"]"#),
    ] {
        let Value::Array(args) = json(arguments) else {
            panic!()
        };
        assert!(
            cases.invoke(name, &args, &budget()).is_err(),
            "{name}: {arguments}"
        );
    }
}

#[test]
fn bytes_and_external_encodings_preserve_octets() {
    let cases = Cases::new();
    let data = Value::Bytes(vec![0xfb, 0xff]);
    let text = |s: &str| Value::Text(s.into());
    for (format, representation) in [("base64", "+/8="), ("base64url", "-_8"), ("hex", "fbff")] {
        let encode = format!("encoding.{format}_encode");
        let decode = format!("encoding.{format}_decode");
        assert_eq!(
            cases
                .invoke(&encode, std::slice::from_ref(&data), &budget())
                .unwrap(),
            V::Present(text(representation))
        );
        assert_eq!(
            cases
                .invoke(&decode, &[text(representation)], &budget())
                .unwrap(),
            V::Present(data.clone())
        );
    }
}

#[test]
fn byte_offsets_and_conversions() {
    let cases = Cases::new();
    let data = Value::Bytes(vec![0xfb, 0xff]);
    let tail = Value::Bytes(vec![0xff]);
    let first = Value::Bytes(vec![0xfb]);
    for (name, args, expected) in [
        (
            "bytes.get",
            vec![data.clone(), Value::Integer(1)],
            Value::Integer(255),
        ),
        (
            "bytes.contains",
            vec![data.clone(), tail.clone()],
            Value::Bool(true),
        ),
        (
            "bytes.starts_with",
            vec![data.clone(), tail.clone()],
            Value::Bool(false),
        ),
        (
            "bytes.ends_with",
            vec![data.clone(), tail.clone()],
            Value::Bool(true),
        ),
        (
            "bytes.index_of",
            vec![data.clone(), tail.clone()],
            Value::Integer(1),
        ),
        (
            "bytes.slice",
            vec![data.clone(), Value::Integer(1), Value::Integer(2)],
            tail.clone(),
        ),
        ("bytes.concat", vec![first, tail], data.clone()),
        ("bytes.to_list", vec![data.clone()], json("[251,255]")),
        ("bytes.from_list", vec![json("[251,255]")], data),
    ] {
        assert_eq!(
            cases.invoke(name, &args, &budget()).unwrap(),
            V::Present(expected),
            "{name}"
        );
    }
}

#[test]
fn utf8_and_empty_digest_vectors() {
    let cases = Cases::new();
    let data = Value::Bytes(vec![0xfb, 0xff]);
    let text = |s: &str| Value::Text(s.into());
    for (name, args, expected) in [
        ("encoding.is_utf8", vec![data], Value::Bool(false)),
        (
            "encoding.utf8_decode",
            vec![Value::Bytes(vec![0xc3, 0xa9])],
            text("é"),
        ),
        (
            "encoding.utf8_encode",
            vec![text("é")],
            Value::Bytes(vec![0xc3, 0xa9]),
        ),
        (
            "digest.sha512",
            vec![Value::Bytes(vec![])],
            text(
                "sha512:cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
            ),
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
fn original_blocks_and_selected_evidence_are_distinct() {
    let cases = Cases::new();
    let envelope = json(
        r#"{
        "protocol_result":{"content":[{"type":"text","text":"one"},{"type":"text","text":"two"}],"structuredContent":{"x":null}},
        "data":{"x":null},
        "extraction":{"status":"selected","selected_candidate_id":"candidate_0","candidates":[{"id":"candidate_0","sources":[{"origin":"text"},{"origin":"structured_content"}]}]},
        "validation":{"declared_schema":{"status":"invalid"},"inferred_schema":{"status":"valid"},"application_schema":{"status":"not_configured"}}
    }"#,
    );
    for (name, expected) in [
        ("content.has_content", "true"),
        ("content.has_text", "true"),
        ("content.has_image", "false"),
        ("content.has_audio", "false"),
        ("content.has_resource", "false"),
        ("content.has_resource_link", "false"),
        ("content.has_structured_content", "true"),
        ("content.has_data", "true"),
        ("content.has_candidates", "true"),
        ("content.content_count", "2"),
        ("content.text_count", "2"),
        ("content.candidate_count", "1"),
        ("content.first_text", "\"one\""),
        ("content.last_text", "\"two\""),
        ("validation.is_tool_error", "false"),
        ("validation.has_declared_schema", "true"),
        ("validation.declared_schema_valid", "false"),
        ("validation.declared_schema_invalid", "true"),
        ("validation.has_validation_errors", "true"),
        ("validation.validation_error_count", "1"),
        ("validation.has_selected_candidate", "true"),
        ("validation.selected_candidate_id", "\"candidate_0\""),
        ("validation.has_multiple_candidates", "false"),
        ("validation.has_unique_candidate", "true"),
        ("validation.is_ambiguous", "false"),
        ("validation.is_recovered", "false"),
        ("validation.is_structured_source", "true"),
        ("validation.is_text_source", "false"),
        ("validation.selection_source", "\"structured_content\""),
    ] {
        assert_eq!(
            cases
                .invoke(name, std::slice::from_ref(&envelope), &budget())
                .unwrap(),
            V::Present(json(expected)),
            "{name}"
        );
    }
    for (pointer, expected) in [("/x", V::Present(Value::Null)), ("/missing", V::Absent)] {
        assert_eq!(
            cases
                .invoke(
                    "content.data_at",
                    &[envelope.clone(), Value::Text(pointer.into())],
                    &budget()
                )
                .unwrap(),
            expected
        );
    }
}

#[test]
fn outcome_classes_preserve_distinctions() {
    Cases::new().cases(
        r#"
        execution.succeeded ["succeeded",true]
        execution.failed ["skipped",false]
        execution.skipped ["skipped",true]
        execution.cancelled ["cancelled",true]
        execution.all_succeeded [["succeeded","skipped"],false]
        execution.any_succeeded [["succeeded","skipped"],true]
        execution.all_failed [["failed","cancelled"],false]
        execution.any_failed [["failed","cancelled"],true]
        execution.none_failed [["skipped","cancelled"],true]
        execution.success_count [["succeeded","skipped"],1]
        execution.failure_count [["failed","skipped"],1]
        execution.quorum [["succeeded","skipped"],2,false]
        execution.success_ratio [["succeeded","skipped"],0.5]
        errors.exists [null,false]
        errors.has_code [{"code":"E_TIMEOUT"},"E_TIMEOUT",true]
        errors.has_any_code [{"code":"E_TIMEOUT"},["E_INPUT","E_TIMEOUT"],true]
        errors.has_prefix [{"code":"E_INPUT"},"E_",true]
        errors.message_contains [{"message":"test"},"es",true]
        errors.is_timeout [{"code":"MCP_TIMEOUT"},true]
        errors.is_validation_error [{"code":"E_INPUT"},true]
        errors.is_contract_error [{"code":"E_PRECONDITIONS"},true]
        errors.is_expression_error [{"code":"E_EXPRESSION_LIMIT"},true]
        errors.is_limit_error [{"code":"E_EXPRESSION_LIMIT"},true]
        errors.is_authorization_error [{"code":"E_POLICY"},true]
        errors.is_mcp_error [{"code":"MCP_TIMEOUT"},true]
        errors.category [null,"none"]
        errors.category [{"code":"MCP_OTHER"},"mcp"]
        errors.category [{"code":"E_EXPRESSION"},"expression"]
        errors.category [{"code":"UNKNOWN"},"other"]
    "#,
    );
}

#[test]
fn growth_invalid_inputs_and_absence_are_distinct() {
    let cases = Cases::new();
    for (name, args) in [
        ("math.increment", vec![Value::Integer(i64::MAX)]),
        (
            "math.integer_divide",
            vec![Value::Integer(i64::MIN), Value::Integer(-1)],
        ),
        ("math.modulo", vec![Value::Integer(2), Value::Integer(0)]),
        (
            "list.range",
            vec![Value::Integer(1), Value::Integer(2), Value::Integer(0)],
        ),
        ("list.chunk", vec![json("[]"), Value::Integer(0)]),
        ("encoding.utf8_decode", vec![Value::Bytes(vec![255])]),
        ("encoding.hex_decode", vec![Value::Text("é".into())]),
        ("json.parse_json", vec![Value::Text("{".into())]),
        ("json.json_at", vec![json("[0]"), Value::Text("/00".into())]),
    ] {
        assert!(cases.invoke(name, &args, &budget()).is_err(), "{name}");
    }
    for (name, args) in [
        ("list.first", vec![json("[]")]),
        ("stats.median", vec![json("[]")]),
        ("map.get", vec![json("{}"), Value::Text("x".into())]),
        ("json.try_parse", vec![Value::Text("{".into())]),
        ("convert.try_float", vec![Value::Text("NaN".into())]),
    ] {
        assert_eq!(cases.invoke(name, &args, &budget()).unwrap(), V::Absent);
    }
    let small = EvaluatorLimits {
        max_collection_visits: 3,
        ..budget()
    };
    assert!(matches!(
        cases.invoke(
            "list.range",
            &[
                Value::Integer(0),
                Value::Integer(i64::MAX),
                Value::Integer(1)
            ],
            &small
        ),
        Err(EvaluationError::Limit(_))
    ));
    assert!(matches!(
        cases.invoke(
            "text.repeat",
            &[Value::Text("a".into()), Value::Integer(i64::MAX)],
            &budget()
        ),
        Err(EvaluationError::Limit(_))
    ));
}
