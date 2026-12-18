# Standard function signatures

See the [function library guide](function-library.md) for linking, examples and evaluation rules. `T` and `U` are type parameters. `fn` requires a static callback. All names below assume the bundle alias `std`.

## htlk.mcp-content (version 2)

| Function | Signature | Class |
|---|---|---|
| `std.content.candidate_count` | `(McpToolResult) -> integer` | aggregation |
| `std.content.candidates` | `(McpToolResult) -> list(json)` | accessor |
| `std.content.checked` | `(json) -> T` | conversion |
| `std.content.content_count` | `(McpToolResult) -> integer` | aggregation |
| `std.content.content_kinds` | `(McpToolResult) -> list(string)` | accessor |
| `std.content.data` | `(McpToolResult) -> optional(json)` | accessor |
| `std.content.data_at` | `(McpToolResult, string) -> optional(json)` | accessor |
| `std.content.first_text` | `(McpToolResult) -> optional(string)` | accessor |
| `std.content.has_audio` | `(McpToolResult) -> boolean` | predicate |
| `std.content.has_candidates` | `(McpToolResult) -> boolean` | predicate |
| `std.content.has_content` | `(McpToolResult) -> boolean` | predicate |
| `std.content.has_data` | `(McpToolResult) -> boolean` | predicate |
| `std.content.has_image` | `(McpToolResult) -> boolean` | predicate |
| `std.content.has_kind` | `(McpToolResult, string) -> boolean` | predicate |
| `std.content.has_resource` | `(McpToolResult) -> boolean` | predicate |
| `std.content.has_resource_link` | `(McpToolResult) -> boolean` | predicate |
| `std.content.has_structured_content` | `(McpToolResult) -> boolean` | predicate |
| `std.content.has_text` | `(McpToolResult) -> boolean` | predicate |
| `std.content.join_text` | `(list(string), string) -> string` | transformation |
| `std.content.joined_text` | `(McpToolResult, string) -> string` | transformation |
| `std.content.json_at` | `(json, string) -> optional(json)` | accessor |
| `std.content.last_text` | `(McpToolResult) -> optional(string)` | accessor |
| `std.content.media_types` | `(McpToolResult) -> list(string)` | accessor |
| `std.content.parse_json` | `(string) -> json` | conversion |
| `std.content.regex_capture` | `(string, regex, integer) -> optional(string)` | accessor |
| `std.content.resource_uris` | `(McpToolResult) -> list(string)` | accessor |
| `std.content.select_candidate` | `(McpToolResult, string) -> optional(json)` | accessor |
| `std.content.structured_at` | `(McpToolResult, string) -> optional(json)` | accessor |
| `std.content.structured_content` | `(McpToolResult) -> optional(json)` | accessor |
| `std.content.text_at` | `(McpToolResult, integer) -> optional(string)` | accessor |
| `std.content.text_blocks` | `(McpToolResult) -> list(string)` | accessor |
| `std.content.text_contains` | `(string, string) -> boolean` | predicate |
| `std.content.text_count` | `(McpToolResult) -> integer` | aggregation |
| `std.content.validation` | `(McpToolResult) -> json` | accessor |

## htlk.mcp-validation (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.validation.data_matches_schema` | `(McpToolResult, string) -> boolean` | predicate |
| `std.validation.declared_schema_invalid` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.declared_schema_valid` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.has_declared_schema` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.has_multiple_candidates` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.has_required_data` | `(McpToolResult, list(string)) -> boolean` | predicate |
| `std.validation.has_selected_candidate` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.has_unique_candidate` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.has_validation_errors` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.is_ambiguous` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.is_recovered` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.is_structured_source` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.is_text_source` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.is_tool_error` | `(McpToolResult) -> boolean` | predicate |
| `std.validation.selected_candidate_id` | `(McpToolResult) -> optional(string)` | accessor |
| `std.validation.selection_source` | `(McpToolResult) -> optional(string)` | accessor |
| `std.validation.validation_error_count` | `(McpToolResult) -> integer` | aggregation |
| `std.validation.validation_errors` | `(McpToolResult) -> list(json)` | accessor |

## htlk.list (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.list.all` | `(list(T), fn(T) -> boolean) -> boolean` | predicate |
| `std.list.any` | `(list(T), fn(T) -> boolean) -> boolean` | predicate |
| `std.list.append` | `(list(T), T) -> list(T)` | transformation |
| `std.list.chunk` | `(list(T), integer) -> list(list(T))` | transformation |
| `std.list.concat` | `(list(T), list(T)) -> list(T)` | transformation |
| `std.list.contains` | `(list(T), T) -> boolean` | predicate |
| `std.list.contains_all` | `(list(T), list(T)) -> boolean` | predicate |
| `std.list.contains_any` | `(list(T), list(T)) -> boolean` | predicate |
| `std.list.contains_none` | `(list(T), list(T)) -> boolean` | predicate |
| `std.list.count` | `(list(T), T) -> integer` | aggregation |
| `std.list.count_where` | `(list(T), fn(T) -> boolean) -> integer` | aggregation |
| `std.list.distinct` | `(list(T)) -> list(T)` | transformation |
| `std.list.drop` | `(list(T), integer) -> list(T)` | transformation |
| `std.list.duplicates` | `(list(T)) -> list(T)` | transformation |
| `std.list.exactly_one` | `(list(T), fn(T) -> boolean) -> boolean` | predicate |
| `std.list.filter` | `(list(T), fn(T) -> boolean) -> list(T)` | transformation |
| `std.list.find` | `(list(T), fn(T) -> boolean) -> optional(T)` | accessor |
| `std.list.find_index` | `(list(T), fn(T) -> boolean) -> optional(integer)` | accessor |
| `std.list.first` | `(list(T)) -> optional(T)` | accessor |
| `std.list.flatten` | `(list(list(T))) -> list(T)` | transformation |
| `std.list.get` | `(list(T), integer) -> optional(T)` | accessor |
| `std.list.has_duplicates` | `(list(T)) -> boolean` | predicate |
| `std.list.index_of` | `(list(T), T) -> optional(integer)` | accessor |
| `std.list.is_empty` | `(list(T)) -> boolean` | predicate |
| `std.list.is_not_empty` | `(list(T)) -> boolean` | predicate |
| `std.list.is_sorted` | `(list(T)) -> boolean` | predicate |
| `std.list.is_sorted_desc` | `(list(T)) -> boolean` | predicate |
| `std.list.is_unique` | `(list(T)) -> boolean` | predicate |
| `std.list.last` | `(list(T)) -> optional(T)` | accessor |
| `std.list.last_index_of` | `(list(T), T) -> optional(integer)` | accessor |
| `std.list.map` | `(list(T), fn(T) -> U) -> list(U)` | transformation |
| `std.list.none` | `(list(T), fn(T) -> boolean) -> boolean` | predicate |
| `std.list.partition` | `(list(T), fn(T) -> boolean) -> record { other = list(T), matching = list(T) }` | transformation |
| `std.list.prepend` | `(list(T), T) -> list(T)` | transformation |
| `std.list.range` | `(integer, integer, integer) -> list(integer)` | transformation |
| `std.list.reject` | `(list(T), fn(T) -> boolean) -> list(T)` | transformation |
| `std.list.reverse` | `(list(T)) -> list(T)` | transformation |
| `std.list.slice` | `(list(T), integer, integer) -> list(T)` | transformation |
| `std.list.sort` | `(list(T)) -> list(T)` | transformation |
| `std.list.sort_desc` | `(list(T)) -> list(T)` | transformation |
| `std.list.take` | `(list(T), integer) -> list(T)` | transformation |
| `std.list.zip` | `(list(T), list(U)) -> list(record { first = T, second = U })` | transformation |

## htlk.logic (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.logic.all` | `(list(boolean)) -> boolean` | predicate |
| `std.logic.any` | `(list(boolean)) -> boolean` | predicate |
| `std.logic.at_least` | `(list(boolean), integer) -> boolean` | predicate |
| `std.logic.at_most` | `(list(boolean), integer) -> boolean` | predicate |
| `std.logic.count_false` | `(list(boolean)) -> integer` | aggregation |
| `std.logic.count_true` | `(list(boolean)) -> integer` | aggregation |
| `std.logic.equivalent` | `(boolean, boolean) -> boolean` | predicate |
| `std.logic.exactly` | `(list(boolean), integer) -> boolean` | predicate |
| `std.logic.exactly_one` | `(list(boolean)) -> boolean` | predicate |
| `std.logic.implies` | `(boolean, boolean) -> boolean` | predicate |
| `std.logic.majority` | `(list(boolean)) -> boolean` | predicate |
| `std.logic.nand` | `(boolean, boolean) -> boolean` | predicate |
| `std.logic.none` | `(list(boolean)) -> boolean` | predicate |
| `std.logic.nor` | `(boolean, boolean) -> boolean` | predicate |
| `std.logic.xor` | `(boolean, boolean) -> boolean` | predicate |

## htlk.compare (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.compare.approx_equal` | `(float, float, float) -> boolean` | predicate |
| `std.compare.between` | `(T, T, T) -> boolean` | predicate |
| `std.compare.between_exclusive` | `(T, T, T) -> boolean` | predicate |
| `std.compare.changed` | `(T, T) -> boolean` | predicate |
| `std.compare.compare` | `(T, T) -> integer` | transformation |
| `std.compare.deep_equal` | `(T, T) -> boolean` | predicate |
| `std.compare.deep_not_equal` | `(T, T) -> boolean` | predicate |
| `std.compare.maximum` | `(T, T) -> T` | transformation |
| `std.compare.minimum` | `(T, T) -> T` | transformation |
| `std.compare.none_of` | `(T, list(T)) -> boolean` | predicate |
| `std.compare.one_of` | `(T, list(T)) -> boolean` | predicate |
| `std.compare.outside` | `(T, T, T) -> boolean` | predicate |
| `std.compare.unchanged` | `(T, T) -> boolean` | predicate |
| `std.compare.within_percent` | `(float, float, float) -> boolean` | predicate |

## htlk.presence (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.presence.absent` | `(optional(T)) -> boolean` | predicate |
| `std.presence.coalesce` | `(optional(T), T) -> T` | transformation |
| `std.presence.default_if_absent` | `(optional(T), T) -> T` | transformation |
| `std.presence.default_if_empty` | `(T, T) -> T` | transformation |
| `std.presence.default_if_null` | `(T, T) -> T` | transformation |
| `std.presence.has_value` | `(optional(T)) -> boolean` | predicate |
| `std.presence.is_empty` | `(T) -> boolean` | predicate |
| `std.presence.is_not_empty` | `(T) -> boolean` | predicate |
| `std.presence.is_not_null` | `(optional(T)) -> boolean` | predicate |
| `std.presence.is_null` | `(optional(T)) -> boolean` | predicate |
| `std.presence.is_nullish` | `(optional(T)) -> boolean` | predicate |
| `std.presence.require_non_null` | `(optional(T)) -> T` | transformation |
| `std.presence.require_present` | `(optional(T)) -> T` | transformation |

## htlk.type (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.types.is_boolean` | `(T) -> boolean` | predicate |
| `std.types.is_bytes` | `(T) -> boolean` | predicate |
| `std.types.is_collection` | `(T) -> boolean` | predicate |
| `std.types.is_float` | `(T) -> boolean` | predicate |
| `std.types.is_homogeneous` | `(list(T)) -> boolean` | predicate |
| `std.types.is_integer` | `(T) -> boolean` | predicate |
| `std.types.is_json` | `(T) -> boolean` | predicate |
| `std.types.is_list` | `(T) -> boolean` | predicate |
| `std.types.is_map` | `(T) -> boolean` | predicate |
| `std.types.is_number` | `(T) -> boolean` | predicate |
| `std.types.is_object` | `(T) -> boolean` | predicate |
| `std.types.is_record` | `(T) -> boolean` | predicate |
| `std.types.is_regex` | `(T) -> boolean` | predicate |
| `std.types.is_scalar` | `(T) -> boolean` | predicate |
| `std.types.is_string` | `(T) -> boolean` | predicate |
| `std.types.same_type` | `(T, U) -> boolean` | predicate |
| `std.types.type_of` | `(T) -> string` | accessor |

## htlk.math (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.math.abs_float` | `(float) -> float` | transformation |
| `std.math.abs_integer` | `(integer) -> integer` | transformation |
| `std.math.add_float` | `(float, float) -> float` | transformation |
| `std.math.add_integer` | `(integer, integer) -> integer` | transformation |
| `std.math.ceil` | `(float) -> integer` | transformation |
| `std.math.clamp_float` | `(float, float, float) -> float` | transformation |
| `std.math.clamp_integer` | `(integer, integer, integer) -> integer` | transformation |
| `std.math.decrement` | `(integer) -> integer` | transformation |
| `std.math.distance_float` | `(float, float) -> float` | transformation |
| `std.math.distance_integer` | `(integer, integer) -> integer` | transformation |
| `std.math.divide` | `(float, float) -> float` | transformation |
| `std.math.floor` | `(float) -> integer` | transformation |
| `std.math.increment` | `(integer) -> integer` | transformation |
| `std.math.integer_divide` | `(integer, integer) -> integer` | transformation |
| `std.math.is_divisible_by` | `(integer, integer) -> boolean` | predicate |
| `std.math.is_even` | `(integer) -> boolean` | predicate |
| `std.math.is_negative` | `(T) -> boolean` | predicate |
| `std.math.is_non_negative` | `(T) -> boolean` | predicate |
| `std.math.is_non_positive` | `(T) -> boolean` | predicate |
| `std.math.is_odd` | `(integer) -> boolean` | predicate |
| `std.math.is_positive` | `(T) -> boolean` | predicate |
| `std.math.is_whole` | `(float) -> boolean` | predicate |
| `std.math.is_zero` | `(T) -> boolean` | predicate |
| `std.math.modulo` | `(integer, integer) -> integer` | transformation |
| `std.math.multiply_float` | `(float, float) -> float` | transformation |
| `std.math.multiply_integer` | `(integer, integer) -> integer` | transformation |
| `std.math.negate_float` | `(float) -> float` | transformation |
| `std.math.negate_integer` | `(integer) -> integer` | transformation |
| `std.math.percentage` | `(float, float) -> float` | transformation |
| `std.math.percentage_change` | `(float, float) -> float` | transformation |
| `std.math.power` | `(integer, integer) -> integer` | transformation |
| `std.math.round` | `(float) -> integer` | transformation |
| `std.math.round_to` | `(float, integer) -> float` | transformation |
| `std.math.sign` | `(T) -> integer` | transformation |
| `std.math.sqrt` | `(float) -> float` | transformation |
| `std.math.subtract_float` | `(float, float) -> float` | transformation |
| `std.math.subtract_integer` | `(integer, integer) -> integer` | transformation |
| `std.math.truncate` | `(float) -> integer` | transformation |

## htlk.convert (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.convert.format_float` | `(float, integer) -> string` | conversion |
| `std.convert.format_integer` | `(integer, integer) -> string` | conversion |
| `std.convert.from_bytes` | `(bytes) -> string` | conversion |
| `std.convert.parse_integer` | `(string, integer) -> integer` | conversion |
| `std.convert.to_boolean` | `(string) -> boolean` | conversion |
| `std.convert.to_bytes` | `(string) -> bytes` | conversion |
| `std.convert.to_float` | `(string) -> float` | conversion |
| `std.convert.to_integer` | `(string) -> integer` | conversion |
| `std.convert.to_json` | `(T) -> json` | conversion |
| `std.convert.to_string` | `(T) -> string` | conversion |
| `std.convert.try_boolean` | `(string) -> optional(boolean)` | conversion |
| `std.convert.try_float` | `(string) -> optional(float)` | conversion |
| `std.convert.try_integer` | `(string) -> optional(integer)` | conversion |

## htlk.text (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.text.after` | `(string, string) -> optional(string)` | accessor |
| `std.text.before` | `(string, string) -> optional(string)` | accessor |
| `std.text.between` | `(string, string, string) -> optional(string)` | accessor |
| `std.text.byte_length` | `(string) -> integer` | aggregation |
| `std.text.case_fold` | `(string) -> string` | transformation |
| `std.text.concat` | `(string, string) -> string` | transformation |
| `std.text.contains` | `(string, string) -> boolean` | predicate |
| `std.text.contains_all` | `(string, list(string)) -> boolean` | predicate |
| `std.text.contains_any` | `(string, list(string)) -> boolean` | predicate |
| `std.text.contains_ignore_case` | `(string, string) -> boolean` | predicate |
| `std.text.contains_none` | `(string, list(string)) -> boolean` | predicate |
| `std.text.count` | `(string, string) -> integer` | aggregation |
| `std.text.ends_with` | `(string, string) -> boolean` | predicate |
| `std.text.ends_with_any` | `(string, list(string)) -> boolean` | predicate |
| `std.text.equals_ignore_case` | `(string, string) -> boolean` | predicate |
| `std.text.has_control_characters` | `(string) -> boolean` | predicate |
| `std.text.has_whitespace` | `(string) -> boolean` | predicate |
| `std.text.index_of` | `(string, string) -> optional(integer)` | accessor |
| `std.text.is_alphabetic` | `(string) -> boolean` | predicate |
| `std.text.is_alphanumeric` | `(string) -> boolean` | predicate |
| `std.text.is_ascii` | `(string) -> boolean` | predicate |
| `std.text.is_blank` | `(string) -> boolean` | predicate |
| `std.text.is_digits` | `(string) -> boolean` | predicate |
| `std.text.is_empty` | `(string) -> boolean` | predicate |
| `std.text.is_lowercase` | `(string) -> boolean` | predicate |
| `std.text.is_not_blank` | `(string) -> boolean` | predicate |
| `std.text.is_uppercase` | `(string) -> boolean` | predicate |
| `std.text.join_text` | `(list(string), string) -> string` | transformation |
| `std.text.last_index_of` | `(string, string) -> optional(integer)` | accessor |
| `std.text.line_count` | `(string) -> integer` | aggregation |
| `std.text.lines` | `(string) -> list(string)` | transformation |
| `std.text.lowercase` | `(string) -> string` | transformation |
| `std.text.normalize_unicode` | `(string, string) -> string` | transformation |
| `std.text.normalize_whitespace` | `(string) -> string` | transformation |
| `std.text.pad_end` | `(string, integer, string) -> string` | transformation |
| `std.text.pad_start` | `(string, integer, string) -> string` | transformation |
| `std.text.repeat` | `(string, integer) -> string` | transformation |
| `std.text.replace` | `(string, string, string) -> string` | transformation |
| `std.text.replace_first` | `(string, string, string) -> string` | transformation |
| `std.text.reverse` | `(string) -> string` | transformation |
| `std.text.split` | `(string, string) -> list(string)` | transformation |
| `std.text.starts_with` | `(string, string) -> boolean` | predicate |
| `std.text.starts_with_any` | `(string, list(string)) -> boolean` | predicate |
| `std.text.strip_prefix` | `(string, string) -> optional(string)` | accessor |
| `std.text.strip_suffix` | `(string, string) -> optional(string)` | accessor |
| `std.text.substring` | `(string, integer, integer) -> string` | transformation |
| `std.text.text_contains` | `(string, string) -> boolean` | predicate |
| `std.text.trim` | `(string) -> string` | transformation |
| `std.text.trim_end` | `(string) -> string` | transformation |
| `std.text.trim_start` | `(string) -> string` | transformation |
| `std.text.truncate` | `(string, integer) -> string` | transformation |
| `std.text.uppercase` | `(string) -> string` | transformation |
| `std.text.word_count` | `(string) -> integer` | aggregation |
| `std.text.words` | `(string) -> list(string)` | transformation |

## htlk.regex (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.regex.capture_all` | `(string, regex, integer) -> list(string)` | transformation |
| `std.regex.capture_named` | `(string, regex, string) -> optional(string)` | accessor |
| `std.regex.count` | `(string, regex) -> integer` | aggregation |
| `std.regex.escape` | `(string) -> string` | transformation |
| `std.regex.find` | `(string, regex) -> optional(string)` | accessor |
| `std.regex.find_all` | `(string, regex) -> list(string)` | transformation |
| `std.regex.matches` | `(string, regex) -> boolean` | predicate |
| `std.regex.matches_all` | `(string, list(regex)) -> boolean` | predicate |
| `std.regex.matches_any` | `(string, list(regex)) -> boolean` | predicate |
| `std.regex.matches_none` | `(string, list(regex)) -> boolean` | predicate |
| `std.regex.matches_once` | `(string, regex) -> boolean` | predicate |
| `std.regex.regex_capture` | `(string, regex, integer) -> optional(string)` | accessor |
| `std.regex.replace` | `(string, regex, string) -> string` | transformation |
| `std.regex.replace_first` | `(string, regex, string) -> string` | transformation |
| `std.regex.search` | `(string, regex) -> boolean` | predicate |
| `std.regex.split` | `(string, regex) -> list(string)` | transformation |

## htlk.set (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.set.cardinality` | `(list(T)) -> integer` | aggregation |
| `std.set.contains` | `(list(T), T) -> boolean` | predicate |
| `std.set.difference` | `(list(T), list(T)) -> list(T)` | transformation |
| `std.set.equals` | `(list(T), list(T)) -> boolean` | predicate |
| `std.set.intersection` | `(list(T), list(T)) -> list(T)` | transformation |
| `std.set.intersects` | `(list(T), list(T)) -> boolean` | predicate |
| `std.set.is_disjoint` | `(list(T), list(T)) -> boolean` | predicate |
| `std.set.is_proper_subset` | `(list(T), list(T)) -> boolean` | predicate |
| `std.set.is_proper_superset` | `(list(T), list(T)) -> boolean` | predicate |
| `std.set.is_subset` | `(list(T), list(T)) -> boolean` | predicate |
| `std.set.is_superset` | `(list(T), list(T)) -> boolean` | predicate |
| `std.set.jaccard_similarity` | `(list(T), list(T)) -> float` | aggregation |
| `std.set.symmetric_difference` | `(list(T), list(T)) -> list(T)` | transformation |
| `std.set.union` | `(list(T), list(T)) -> list(T)` | transformation |

## htlk.map (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.map.added_keys` | `(map(T), map(T)) -> list(string)` | transformation |
| `std.map.changed_keys` | `(map(T), map(T)) -> list(string)` | transformation |
| `std.map.entries` | `(map(T)) -> list(record { key = string, value = T })` | accessor |
| `std.map.equals` | `(map(T), map(T)) -> boolean` | predicate |
| `std.map.get` | `(map(T), string) -> optional(T)` | accessor |
| `std.map.get_or_default` | `(map(T), string, T) -> T` | transformation |
| `std.map.has_any_key` | `(map(T), list(string)) -> boolean` | predicate |
| `std.map.has_exact_keys` | `(map(T), list(string)) -> boolean` | predicate |
| `std.map.has_key` | `(map(T), string) -> boolean` | predicate |
| `std.map.has_keys` | `(map(T), list(string)) -> boolean` | predicate |
| `std.map.has_only_keys` | `(map(T), list(string)) -> boolean` | predicate |
| `std.map.has_value` | `(map(T), T) -> boolean` | predicate |
| `std.map.is_empty` | `(map(T)) -> boolean` | predicate |
| `std.map.keys` | `(map(T)) -> list(string)` | accessor |
| `std.map.merge` | `(map(T), map(T)) -> map(T)` | transformation |
| `std.map.omit` | `(map(T), list(string)) -> map(T)` | transformation |
| `std.map.pick` | `(map(T), list(string)) -> map(T)` | transformation |
| `std.map.put` | `(map(T), string, T) -> map(T)` | transformation |
| `std.map.remove` | `(map(T), string) -> map(T)` | transformation |
| `std.map.removed_keys` | `(map(T), map(T)) -> list(string)` | transformation |
| `std.map.values` | `(map(T)) -> list(T)` | accessor |

## htlk.json (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.json.apply_patch` | `(json, json) -> json` | transformation |
| `std.json.canonicalize` | `(json) -> string` | transformation |
| `std.json.checked` | `(json) -> T` | conversion |
| `std.json.contains` | `(json, json) -> boolean` | predicate |
| `std.json.depth` | `(json) -> integer` | aggregation |
| `std.json.diff` | `(json, json) -> json` | transformation |
| `std.json.equals` | `(json, json) -> boolean` | predicate |
| `std.json.has_pointer` | `(json, string) -> boolean` | predicate |
| `std.json.is_array` | `(json) -> boolean` | predicate |
| `std.json.is_boolean` | `(json) -> boolean` | predicate |
| `std.json.is_integer` | `(json) -> boolean` | predicate |
| `std.json.is_null` | `(json) -> boolean` | predicate |
| `std.json.is_number` | `(json) -> boolean` | predicate |
| `std.json.is_object` | `(json) -> boolean` | predicate |
| `std.json.is_string` | `(json) -> boolean` | predicate |
| `std.json.is_valid` | `(string) -> boolean` | predicate |
| `std.json.json_at` | `(json, string) -> optional(json)` | accessor |
| `std.json.keys` | `(json) -> list(string)` | accessor |
| `std.json.merge` | `(json, json) -> json` | transformation |
| `std.json.merge_patch` | `(json, json) -> json` | transformation |
| `std.json.parse_json` | `(string) -> json` | conversion |
| `std.json.remove` | `(json, string) -> json` | transformation |
| `std.json.set` | `(json, string, json) -> json` | transformation |
| `std.json.size` | `(json) -> integer` | aggregation |
| `std.json.stringify` | `(json) -> string` | conversion |
| `std.json.try_parse` | `(string) -> optional(json)` | conversion |
| `std.json.type_of` | `(json) -> string` | accessor |
| `std.json.values` | `(json) -> list(json)` | accessor |

## htlk.schema (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.schema.error_count` | `(json, string) -> integer` | aggregation |
| `std.schema.errors` | `(json, string) -> list(json)` | transformation |
| `std.schema.has_extra_fields` | `(json, string) -> boolean` | predicate |
| `std.schema.has_required_fields` | `(json, string) -> boolean` | predicate |
| `std.schema.invalid_paths` | `(json, string) -> list(string)` | transformation |
| `std.schema.is_valid` | `(json, string) -> boolean` | predicate |
| `std.schema.matches_all` | `(json, list(string)) -> boolean` | predicate |
| `std.schema.matches_any` | `(json, list(string)) -> boolean` | predicate |
| `std.schema.matches_enum` | `(json, list(json)) -> boolean` | predicate |
| `std.schema.matches_one` | `(json, list(string)) -> boolean` | predicate |
| `std.schema.missing_fields` | `(json, string) -> list(string)` | transformation |
| `std.schema.validate` | `(json, string) -> json` | transformation |

## htlk.execution (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.execution.all_failed` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate |
| `std.execution.all_succeeded` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate |
| `std.execution.any_failed` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate |
| `std.execution.any_succeeded` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate |
| `std.execution.cancelled` | `(enum(cancelled, failed, skipped, succeeded)) -> boolean` | predicate |
| `std.execution.failed` | `(enum(cancelled, failed, skipped, succeeded)) -> boolean` | predicate |
| `std.execution.failure_count` | `(list(enum(cancelled, failed, skipped, succeeded))) -> integer` | aggregation |
| `std.execution.none_failed` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate |
| `std.execution.quorum` | `(list(enum(cancelled, failed, skipped, succeeded)), integer) -> boolean` | predicate |
| `std.execution.skipped` | `(enum(cancelled, failed, skipped, succeeded)) -> boolean` | predicate |
| `std.execution.succeeded` | `(enum(cancelled, failed, skipped, succeeded)) -> boolean` | predicate |
| `std.execution.success_count` | `(list(enum(cancelled, failed, skipped, succeeded))) -> integer` | aggregation |
| `std.execution.success_ratio` | `(list(enum(cancelled, failed, skipped, succeeded))) -> optional(float)` | aggregation |

## htlk.error (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.errors.category` | `(union(null, Error)) -> string` | accessor |
| `std.errors.exists` | `(union(null, Error)) -> boolean` | predicate |
| `std.errors.has_any_code` | `(union(null, Error), list(string)) -> boolean` | predicate |
| `std.errors.has_code` | `(union(null, Error), string) -> boolean` | predicate |
| `std.errors.has_prefix` | `(union(null, Error), string) -> boolean` | predicate |
| `std.errors.is_authorization_error` | `(union(null, Error)) -> boolean` | predicate |
| `std.errors.is_contract_error` | `(union(null, Error)) -> boolean` | predicate |
| `std.errors.is_expression_error` | `(union(null, Error)) -> boolean` | predicate |
| `std.errors.is_limit_error` | `(union(null, Error)) -> boolean` | predicate |
| `std.errors.is_mcp_error` | `(union(null, Error)) -> boolean` | predicate |
| `std.errors.is_timeout` | `(union(null, Error)) -> boolean` | predicate |
| `std.errors.is_validation_error` | `(union(null, Error)) -> boolean` | predicate |
| `std.errors.message_contains` | `(union(null, Error), string) -> boolean` | predicate |
| `std.errors.message_matches` | `(union(null, Error), regex) -> boolean` | predicate |

## htlk.time (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.time.add_ms` | `(string, integer) -> string` | transformation |
| `std.time.between` | `(string, string, string) -> boolean` | predicate |
| `std.time.day` | `(string) -> integer` | accessor |
| `std.time.day_of_week` | `(string) -> integer` | accessor |
| `std.time.difference_ms` | `(string, string) -> integer` | transformation |
| `std.time.from_unix_ms` | `(integer) -> string` | conversion |
| `std.time.hour` | `(string) -> integer` | accessor |
| `std.time.is_after` | `(string, string) -> boolean` | predicate |
| `std.time.is_before` | `(string, string) -> boolean` | predicate |
| `std.time.is_date` | `(string) -> boolean` | predicate |
| `std.time.is_datetime` | `(string) -> boolean` | predicate |
| `std.time.is_expired` | `(string, string) -> boolean` | predicate |
| `std.time.is_fresh` | `(string, string, integer) -> boolean` | predicate |
| `std.time.is_iso8601` | `(string) -> boolean` | predicate |
| `std.time.is_leap_year` | `(integer) -> boolean` | predicate |
| `std.time.is_rfc3339` | `(string) -> boolean` | predicate |
| `std.time.is_same_day` | `(string, string) -> boolean` | predicate |
| `std.time.is_same_instant` | `(string, string) -> boolean` | predicate |
| `std.time.is_time` | `(string) -> boolean` | predicate |
| `std.time.is_weekday` | `(string) -> boolean` | predicate |
| `std.time.is_weekend` | `(string) -> boolean` | predicate |
| `std.time.minute` | `(string) -> integer` | accessor |
| `std.time.month` | `(string) -> integer` | accessor |
| `std.time.second` | `(string) -> integer` | accessor |
| `std.time.subtract_ms` | `(string, integer) -> string` | transformation |
| `std.time.to_unix_ms` | `(string) -> integer` | conversion |
| `std.time.to_utc` | `(string) -> string` | transformation |
| `std.time.year` | `(string) -> integer` | accessor |

## htlk.duration (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.duration.days` | `(integer) -> integer` | transformation |
| `std.duration.format_ms` | `(integer) -> string` | conversion |
| `std.duration.hours` | `(integer) -> integer` | transformation |
| `std.duration.is_longer` | `(integer, integer) -> boolean` | predicate |
| `std.duration.is_shorter` | `(integer, integer) -> boolean` | predicate |
| `std.duration.is_valid` | `(string) -> boolean` | predicate |
| `std.duration.minutes` | `(integer) -> integer` | transformation |
| `std.duration.parse_ms` | `(string) -> integer` | conversion |
| `std.duration.remaining` | `(integer, integer) -> integer` | transformation |
| `std.duration.seconds` | `(integer) -> integer` | transformation |
| `std.duration.within` | `(integer, integer) -> boolean` | predicate |

## htlk.format (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.format.is_base64` | `(string) -> boolean` | predicate |
| `std.format.is_base64url` | `(string) -> boolean` | predicate |
| `std.format.is_boolean` | `(string) -> boolean` | predicate |
| `std.format.is_country_code` | `(string) -> boolean` | predicate |
| `std.format.is_currency_code` | `(string) -> boolean` | predicate |
| `std.format.is_decimal` | `(string) -> boolean` | predicate |
| `std.format.is_e164` | `(string) -> boolean` | predicate |
| `std.format.is_email` | `(string) -> boolean` | predicate |
| `std.format.is_hex` | `(string) -> boolean` | predicate |
| `std.format.is_htlk_digest` | `(string) -> boolean` | predicate |
| `std.format.is_identifier` | `(string) -> boolean` | predicate |
| `std.format.is_integer` | `(string) -> boolean` | predicate |
| `std.format.is_json_pointer` | `(string) -> boolean` | predicate |
| `std.format.is_language_tag` | `(string) -> boolean` | predicate |
| `std.format.is_media_type` | `(string) -> boolean` | predicate |
| `std.format.is_semver` | `(string) -> boolean` | predicate |
| `std.format.is_sha256` | `(string) -> boolean` | predicate |
| `std.format.is_slug` | `(string) -> boolean` | predicate |
| `std.format.is_type_identifier` | `(string) -> boolean` | predicate |
| `std.format.is_ulid` | `(string) -> boolean` | predicate |
| `std.format.is_uuid` | `(string) -> boolean` | predicate |
| `std.format.is_uuid_v4` | `(string) -> boolean` | predicate |
| `std.format.is_uuid_v7` | `(string) -> boolean` | predicate |

## htlk.uri (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.uri.fragment` | `(string) -> optional(string)` | accessor |
| `std.uri.has_credentials` | `(string) -> boolean` | predicate |
| `std.uri.has_fragment` | `(string) -> boolean` | predicate |
| `std.uri.has_host` | `(string, string) -> boolean` | predicate |
| `std.uri.has_port` | `(string, integer) -> boolean` | predicate |
| `std.uri.has_query` | `(string) -> boolean` | predicate |
| `std.uri.has_scheme` | `(string, string) -> boolean` | predicate |
| `std.uri.host` | `(string) -> optional(string)` | accessor |
| `std.uri.is_absolute` | `(string) -> boolean` | predicate |
| `std.uri.is_http` | `(string) -> boolean` | predicate |
| `std.uri.is_https` | `(string) -> boolean` | predicate |
| `std.uri.is_relative` | `(string) -> boolean` | predicate |
| `std.uri.is_valid` | `(string) -> boolean` | predicate |
| `std.uri.normalize` | `(string) -> string` | transformation |
| `std.uri.path` | `(string) -> string` | accessor |
| `std.uri.percent_decode` | `(string) -> string` | transformation |
| `std.uri.percent_encode` | `(string) -> string` | transformation |
| `std.uri.port` | `(string) -> optional(integer)` | accessor |
| `std.uri.query` | `(string) -> optional(string)` | accessor |
| `std.uri.query_param` | `(string, string) -> optional(string)` | accessor |
| `std.uri.resolve` | `(string, string) -> string` | transformation |
| `std.uri.same_origin` | `(string, string) -> boolean` | predicate |
| `std.uri.scheme` | `(string) -> string` | accessor |

## htlk.net (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.net.in_cidr` | `(string, string) -> boolean` | predicate |
| `std.net.is_cidr` | `(string) -> boolean` | predicate |
| `std.net.is_domain` | `(string) -> boolean` | predicate |
| `std.net.is_hostname` | `(string) -> boolean` | predicate |
| `std.net.is_ip` | `(string) -> boolean` | predicate |
| `std.net.is_ipv4` | `(string) -> boolean` | predicate |
| `std.net.is_ipv6` | `(string) -> boolean` | predicate |
| `std.net.is_link_local` | `(string) -> boolean` | predicate |
| `std.net.is_loopback` | `(string) -> boolean` | predicate |
| `std.net.is_multicast` | `(string) -> boolean` | predicate |
| `std.net.is_port` | `(integer) -> boolean` | predicate |
| `std.net.is_private` | `(string) -> boolean` | predicate |
| `std.net.is_subdomain` | `(string, string) -> boolean` | predicate |
| `std.net.is_unspecified` | `(string) -> boolean` | predicate |
| `std.net.normalize_ip` | `(string) -> string` | transformation |

## htlk.path (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.path.basename` | `(string) -> string` | accessor |
| `std.path.components` | `(string) -> list(string)` | accessor |
| `std.path.dirname` | `(string) -> string` | accessor |
| `std.path.extension` | `(string) -> optional(string)` | accessor |
| `std.path.has_extension` | `(string, string) -> boolean` | predicate |
| `std.path.has_parent_reference` | `(string) -> boolean` | predicate |
| `std.path.is_absolute` | `(string) -> boolean` | predicate |
| `std.path.is_normalized` | `(string) -> boolean` | predicate |
| `std.path.is_relative` | `(string) -> boolean` | predicate |
| `std.path.is_within` | `(string, string) -> boolean` | predicate |
| `std.path.join` | `(string, string) -> string` | transformation |
| `std.path.matches_glob` | `(string, string) -> boolean` | predicate |
| `std.path.normalize` | `(string) -> string` | transformation |
| `std.path.stem` | `(string) -> string` | accessor |

## htlk.encoding (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.encoding.base64_decode` | `(string) -> bytes` | conversion |
| `std.encoding.base64_encode` | `(bytes) -> string` | conversion |
| `std.encoding.base64url_decode` | `(string) -> bytes` | conversion |
| `std.encoding.base64url_encode` | `(bytes) -> string` | conversion |
| `std.encoding.hex_decode` | `(string) -> bytes` | conversion |
| `std.encoding.hex_encode` | `(bytes) -> string` | conversion |
| `std.encoding.is_utf8` | `(bytes) -> boolean` | predicate |
| `std.encoding.json_escape` | `(string) -> string` | conversion |
| `std.encoding.json_unescape` | `(string) -> string` | conversion |
| `std.encoding.url_decode` | `(string) -> string` | conversion |
| `std.encoding.url_encode` | `(string) -> string` | conversion |
| `std.encoding.utf8_decode` | `(bytes) -> string` | conversion |
| `std.encoding.utf8_encode` | `(string) -> bytes` | conversion |

## htlk.bytes (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.bytes.concat` | `(bytes, bytes) -> bytes` | transformation |
| `std.bytes.contains` | `(bytes, bytes) -> boolean` | predicate |
| `std.bytes.ends_with` | `(bytes, bytes) -> boolean` | predicate |
| `std.bytes.equals` | `(bytes, bytes) -> boolean` | predicate |
| `std.bytes.from_list` | `(list(integer)) -> bytes` | conversion |
| `std.bytes.get` | `(bytes, integer) -> optional(integer)` | accessor |
| `std.bytes.index_of` | `(bytes, bytes) -> optional(integer)` | accessor |
| `std.bytes.is_empty` | `(bytes) -> boolean` | predicate |
| `std.bytes.slice` | `(bytes, integer, integer) -> bytes` | transformation |
| `std.bytes.starts_with` | `(bytes, bytes) -> boolean` | predicate |
| `std.bytes.to_list` | `(bytes) -> list(integer)` | conversion |

## htlk.digest (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.digest.algorithm` | `(string) -> string` | accessor |
| `std.digest.hex` | `(string) -> string` | accessor |
| `std.digest.is_valid` | `(string) -> boolean` | predicate |
| `std.digest.matches_sha256` | `(bytes, string) -> boolean` | predicate |
| `std.digest.matches_sha512` | `(bytes, string) -> boolean` | predicate |
| `std.digest.sha256` | `(bytes) -> string` | transformation |
| `std.digest.sha256_json` | `(json) -> string` | transformation |
| `std.digest.sha256_text` | `(string) -> string` | transformation |
| `std.digest.sha512` | `(bytes) -> string` | transformation |

## htlk.version (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.version.at_least` | `(string, string) -> boolean` | predicate |
| `std.version.at_most` | `(string, string) -> boolean` | predicate |
| `std.version.between` | `(string, string, string) -> boolean` | predicate |
| `std.version.build` | `(string) -> optional(string)` | accessor |
| `std.version.compare` | `(string, string) -> integer` | accessor |
| `std.version.equals` | `(string, string) -> boolean` | predicate |
| `std.version.greater_than` | `(string, string) -> boolean` | predicate |
| `std.version.is_prerelease` | `(string) -> boolean` | predicate |
| `std.version.is_stable` | `(string) -> boolean` | predicate |
| `std.version.is_valid` | `(string) -> boolean` | predicate |
| `std.version.less_than` | `(string, string) -> boolean` | predicate |
| `std.version.major` | `(string) -> integer` | accessor |
| `std.version.minor` | `(string) -> integer` | accessor |
| `std.version.patch` | `(string) -> integer` | accessor |
| `std.version.prerelease` | `(string) -> optional(string)` | accessor |
| `std.version.satisfies` | `(string, string) -> boolean` | predicate |

## htlk.stats (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.stats.frequency` | `(list(T), T) -> integer` | aggregation |
| `std.stats.is_constant` | `(list(T)) -> boolean` | predicate |
| `std.stats.is_decreasing` | `(list(T)) -> boolean` | predicate |
| `std.stats.is_increasing` | `(list(T)) -> boolean` | predicate |
| `std.stats.is_within_tolerance` | `(list(T), float) -> boolean` | predicate |
| `std.stats.max` | `(list(T)) -> optional(T)` | aggregation |
| `std.stats.mean` | `(list(T)) -> optional(float)` | aggregation |
| `std.stats.median` | `(list(T)) -> optional(float)` | aggregation |
| `std.stats.min` | `(list(T)) -> optional(T)` | aggregation |
| `std.stats.modes` | `(list(T)) -> list(T)` | aggregation |
| `std.stats.percentile` | `(list(T), float) -> optional(float)` | aggregation |
| `std.stats.product_float` | `(list(float)) -> float` | aggregation |
| `std.stats.product_integer` | `(list(integer)) -> integer` | aggregation |
| `std.stats.range` | `(list(T)) -> optional(float)` | aggregation |
| `std.stats.ratio` | `(float, float) -> float` | aggregation |
| `std.stats.stddev` | `(list(T)) -> optional(float)` | aggregation |
| `std.stats.sum_float` | `(list(float)) -> float` | aggregation |
| `std.stats.sum_integer` | `(list(integer)) -> integer` | aggregation |
| `std.stats.variance` | `(list(T)) -> optional(float)` | aggregation |
| `std.stats.weighted_mean` | `(list(T), list(float)) -> optional(float)` | aggregation |

## htlk.template (version 1)

| Function | Signature | Class |
|---|---|---|
| `std.template.arguments_match` | `(string, T) -> boolean` | predicate |
| `std.template.escape_braces` | `(string) -> string` | transformation |
| `std.template.extra_arguments` | `(string, T) -> list(string)` | accessor |
| `std.template.has_placeholder` | `(string, string) -> boolean` | predicate |
| `std.template.has_unresolved_placeholders` | `(string) -> boolean` | predicate |
| `std.template.missing_arguments` | `(string, T) -> list(string)` | accessor |
| `std.template.placeholder_count` | `(string) -> integer` | aggregation |
| `std.template.placeholders` | `(string) -> list(string)` | accessor |
