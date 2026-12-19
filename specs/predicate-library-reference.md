# Standard predicate library reference

This specification defines the entries classified as predicates in the
[standard catalog](../docs/function-signatures.md). Each returns `boolean`.
A Boolean conversion such as `std.convert.to_boolean` is outside this index.
The [language reference](htlk-ir-syntax-reference.md) defines where expressions
can appear. The [function library specification](function-library-spec.md) defines selection,
versioning, identity and evaluation.

## Index

- Conditions: [logic](#logic), [compare](#compare), [presence](#presence), [types](#types), [math](#math), [stats](#stats)
- Collections: [list](#list), [set](#set), [map](#map)
- Strings and documents: [text](#text), [regex](#regex), [template](#template), [json](#json), [schema](#schema)
- Time and formats: [time](#time), [duration](#duration), [format](#format), [version](#version)
- Locations: [uri](#uri), [net](#net), [path](#path)
- Binary data: [encoding](#encoding), [bytes](#bytes), [digest](#digest)
- Outcomes and MCP: [execution](#execution), [errors](#errors), [content](#content), [validation](#validation)

## Reading the tables

The tables use `std` as the standard bundle alias. For an individually linked category, replace
`std.category` with its declared alias. For example, `std.text.contains("cat","at")`
and `words.contains("cat","at")` have the same meaning when `words` names the
same `htlk.text` manifest.

Parameters appear in call order. `T` and `U` are type variables, `optional(T)`
permits absence and `fn(T) -> boolean` requires a static predicate callback.
Examples show argument tuples and expected results, not complete source programs.
They use JSON-like values, `0x` followed by hex pairs for bytes, slash-delimited
regexes and locally defined symbols. Empty lists assume the required element type.

## Conformance

- A conforming implementation must return true exactly under the listed condition
  and false otherwise for successfully evaluated inputs. Failure is distinct from
  false. Format checks return false for malformed text. An operation requiring
  a parsed value fails on malformed input unless specified otherwise.
- Calls must type check before evaluation. Required operands must be present.
  An optional result can be absent, whereas null is a present value. Unavailable
  inputs, errors in evaluated callbacks and exhausted expression budgets propagate
  as failures, including `E_EXPRESSION_LIMIT` for expression limits.
- Evaluate ordinary arguments before dispatch. Stopping a scan does not make
  argument expressions lazy. A skipped operand of trusted implication must still
  type check but must not be read. Tests are deterministic and leave inputs intact.
- Unless specified otherwise, equality is structural: compare representations,
  list positions and map entries by exact key. Text is case-sensitive without
  normalization. Generic ordering requires two integers, two floats in total
  order or two strings in UTF-8 byte order. Unsupported comparisons fail.
- Over an empty collection, every and none are true, some and exactly one are
  false. A count over an empty collection is zero.

## logic

For a list, count true entries, including repetitions. A negative count threshold fails.
Only the trusted `implies` skips evaluation of its second argument when the first is false.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.logic.all` | `(list(boolean))` | Every entry is true | `([])` → true |
| `std.logic.any` | `(list(boolean))` | At least one entry is true | `([])` → false |
| `std.logic.none` | `(list(boolean))` | No entry is true | `([])` → true |
| `std.logic.exactly_one` | `(list(boolean))` | The count is one | `([true,false])` → true |
| `std.logic.exactly` | `(list(boolean), integer)` | The count equals the threshold | `([],0)` → true |
| `std.logic.at_least` | `(list(boolean), integer)` | The count meets or exceeds the threshold | `([true],1)` → true |
| `std.logic.at_most` | `(list(boolean), integer)` | The count does not exceed the threshold | `([false],0)` → true |
| `std.logic.majority` | `(list(boolean))` | More than half the entries are true | `([true,false])` → false |
| `std.logic.equivalent` | `(boolean, boolean)` | The operands agree | `(false,false)` → true |
| `std.logic.xor` | `(boolean, boolean)` | The operands differ | `(true,false)` → true |
| `std.logic.nand` | `(boolean, boolean)` | At least one operand is false | `(true,true)` → false |
| `std.logic.nor` | `(boolean, boolean)` | Both operands are false | `(false,false)` → true |
| `std.logic.implies` | `(boolean, boolean)` | The premise is false or the consequent is true | `(false,false)` → true |

## compare

Triples are value, lower bound, upper bound unless named otherwise. Bounds stay in
the supplied order. Tolerances use binary64 arithmetic and are not made positive.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.compare.deep_equal` | `(T, T)` | The values are structurally equal | `([1],[1])` → true |
| `std.compare.deep_not_equal` | `(T, T)` | The values differ | `([1,2],[2,1])` → true |
| `std.compare.changed` | `(T, T)` | The supplied old and new values differ | `(1,2)` → true |
| `std.compare.unchanged` | `(T, T)` | The supplied old and new values are equal | `(2,2)` → true |
| `std.compare.between` | `(T, T, T)` | Lower ≤ value ≤ upper | `(2,2,3)` → true |
| `std.compare.between_exclusive` | `(T, T, T)` | Lower < value < upper | `(2,2,3)` → false |
| `std.compare.outside` | `(T, T, T)` | The value is below the lower or above the upper bound | `(2,3,1)` → true |
| `std.compare.one_of` | `(T, list(T))` | The list contains the value | `(1,[1,2])` → true |
| `std.compare.none_of` | `(T, list(T))` | The list excludes the value | `(1,[])` → true |
| `std.compare.approx_equal` | `(float, float, float)` | For x, y, ε: abs(x − y) ≤ ε | `(1.5,1.0,0.5)` → true |
| `std.compare.within_percent` | `(float, float, float)` | For x, y, p: abs(x/y − 1) ≤ p/100. For y = 0 require x = 0 and p ≥ 0 | `(0.1,0.0,100.0)` → false |

## presence

`absent` in examples denotes a missing optional result. Empty means a zero-length
string, byte sequence, list or map. Neither null nor zero is empty.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.presence.absent` | `(optional(T))` | The operand is absent | `(absent)` → true |
| `std.presence.is_null` | `(optional(T))` | The operand is present and null | `(absent)` → false |
| `std.presence.is_not_null` | `(optional(T))` | The operand is present and non-null | `(absent)` → false |
| `std.presence.is_nullish` | `(optional(T))` | The operand is absent or null | `(null)` → true |
| `std.presence.is_empty` | `(T)` | The value is empty | `("")` → true |
| `std.presence.is_not_empty` | `(T)` | The value is not empty | `(null)` → true |
| `std.presence.has_value` | `(optional(T))` | The operand is present, non-null and not empty | `(false)` → true |

## types

`htlk.type` observes representation, except for the two parameter-type checks below.
Representation kinds are null, Boolean, integer, float, string, bytes, list and map.
`R` is a record-typed value. JSON representability is tested without parsing strings.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.types.is_boolean` | `(T)` | The value is Boolean | `("true")` → false |
| `std.types.is_integer` | `(T)` | The value is an integer | `(1.0)` → false |
| `std.types.is_float` | `(T)` | The value is a float | `(1.0)` → true |
| `std.types.is_number` | `(T)` | The value is an integer or float | `(1)` → true |
| `std.types.is_string` | `(T)` | The value is text | `("")` → true |
| `std.types.is_bytes` | `(T)` | The value is a byte sequence | `(0xFF)` → true |
| `std.types.is_list` | `(T)` | The value is an array | `([])` → true |
| `std.types.is_map` | `(T)` | The representation is a map | `(R)` → true |
| `std.types.is_object` | `(T)` | The representation is a map | `({})` → true |
| `std.types.is_record` | `(T)` | The instantiated parameter type is a record | `(R)` → true |
| `std.types.is_regex` | `(T)` | The instantiated parameter type is the built-in regex type | `(/x/)` → true |
| `std.types.is_collection` | `(T)` | The representation is a list or map | `(0xFF)` → false |
| `std.types.is_scalar` | `(T)` | The representation is neither list, map nor bytes | `(null)` → true |
| `std.types.is_json` | `(T)` | The value can form an HTLK JSON document without unsupported values or unsafe numbers | `(0xFF)` → false |
| `std.types.same_type` | `(T, U)` | The representation kinds agree, regardless of contents | `([1],["a"])` → true |
| `std.types.is_homogeneous` | `(list(T))` | All elements have the same representation kind | `([])` → true |

## math

Sign tests require integers or floats and compare against integer zero or positive
floating zero in the corresponding order. Other representations fail.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.math.is_zero` | `(T)` | The comparison yields equality | `(0)` → true |
| `std.math.is_negative` | `(T)` | The value sorts below zero | `(-2)` → true |
| `std.math.is_positive` | `(T)` | The value sorts above zero | `(0)` → false |
| `std.math.is_non_negative` | `(T)` | The value sorts at or above zero | `(0)` → true |
| `std.math.is_non_positive` | `(T)` | The value sorts at or below zero | `(0)` → true |
| `std.math.is_even` | `(integer)` | The integer is divisible by two | `(-2)` → true |
| `std.math.is_odd` | `(integer)` | The integer is not divisible by two | `(-3)` → true |
| `std.math.is_divisible_by` | `(integer, integer)` | The first integer is a multiple of the second. Zero divisor fails and −1 divides every integer | `(0,3)` → true |
| `std.math.is_whole` | `(float)` | The float has zero fractional part | `(-3.0)` → true |

## stats

Sequence tests compare adjacent pairs in order, stopping at the first violation.
Empty and singleton lists have no pairs. Tolerance requires numeric samples converted
to binary64.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.stats.is_constant` | `(list(T))` | All adjacent values are structurally equal | `([])` → true |
| `std.stats.is_increasing` | `(list(T))` | Each value is strictly less than its successor | `([1,1])` → false |
| `std.stats.is_decreasing` | `(list(T))` | Each value is strictly greater than its successor | `([3,2])` → true |
| `std.stats.is_within_tolerance` | `(list(T), float)` | The list is empty or maximum minus minimum ≤ tolerance | `([1,3],2.0)` → true |

## list

Membership tests search the first list and do not consume matches. Sorting checks
require one orderable representation throughout a nonempty list. Callback predicates
visit elements in order and stop once the answer is determined (including the second
hit for `exactly_one`). `even` stands for `&std.math.is_even`.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.list.is_empty` | `(list(T))` | The list has no entries | `([])` → true |
| `std.list.is_not_empty` | `(list(T))` | The list has an entry | `([null])` → true |
| `std.list.contains` | `(list(T), T)` | The value occurs in the list | `([1,2],2)` → true |
| `std.list.contains_all` | `(list(T), list(T))` | Every requested value occurs | `([1],[1,1])` → true |
| `std.list.contains_any` | `(list(T), list(T))` | Some requested value occurs | `([1],[])` → false |
| `std.list.contains_none` | `(list(T), list(T))` | No requested value occurs | `([1],[2])` → true |
| `std.list.is_unique` | `(list(T))` | No entry repeats | `([])` → true |
| `std.list.has_duplicates` | `(list(T))` | An entry repeats | `([1,2,1])` → true |
| `std.list.is_sorted` | `(list(T))` | The order is nondecreasing | `([1,1,2])` → true |
| `std.list.is_sorted_desc` | `(list(T))` | The order is nonincreasing | `([2,1,1])` → true |
| `std.list.all` | `(list(T), fn(T) -> boolean)` | The callback accepts every entry | `([],even)` → true |
| `std.list.any` | `(list(T), fn(T) -> boolean)` | The callback accepts at least one entry | `([1,2],even)` → true |
| `std.list.none` | `(list(T), fn(T) -> boolean)` | The callback accepts no entry | `([1,3],even)` → true |
| `std.list.exactly_one` | `(list(T), fn(T) -> boolean)` | The callback accepts exactly one entry | `([2,2],even)` → false |

## set

Treat lists as sets of structurally distinct elements. Order and multiplicity
do not affect these tests.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.set.contains` | `(list(T), T)` | The first set contains the value | `([1,1],1)` → true |
| `std.set.equals` | `(list(T), list(T))` | Both sets have the same members | `([1,2,2],[2,1])` → true |
| `std.set.intersects` | `(list(T), list(T))` | The sets share a member | `([1,2],[2])` → true |
| `std.set.is_disjoint` | `(list(T), list(T))` | The sets share no member | `([],[])` → true |
| `std.set.is_subset` | `(list(T), list(T))` | Every left member belongs to the right | `([],[1])` → true |
| `std.set.is_superset` | `(list(T), list(T))` | Every right member belongs to the left | `([1],[1])` → true |
| `std.set.is_proper_subset` | `(list(T), list(T))` | The left is a subset and the sets differ | `([1],[1,1])` → false |
| `std.set.is_proper_superset` | `(list(T), list(T))` | The left is a superset and the sets differ | `([1,2],[1])` → true |

## map

Keys match exactly. A requested key list denotes a set. A present key counts
regardless of its value.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.map.is_empty` | `(map(T))` | There are no keys | `({})` → true |
| `std.map.equals` | `(map(T), map(T))` | Both maps have the same keys and structurally equal corresponding values | `({"a":1},{"a":1})` → true |
| `std.map.has_key` | `(map(T), string)` | The named key exists | `({"a":null},"a")` → true |
| `std.map.has_keys` | `(map(T), list(string))` | Every requested key exists | `({"a":1},["a","a"])` → true |
| `std.map.has_any_key` | `(map(T), list(string))` | Some requested key exists | `({},[])` → false |
| `std.map.has_only_keys` | `(map(T), list(string))` | All actual keys belong to the requested set | `({},["a"])` → true |
| `std.map.has_exact_keys` | `(map(T), list(string))` | The actual and requested key sets coincide | `({},["a"])` → false |
| `std.map.has_value` | `(map(T), T)` | Some entry has the supplied value | `({"a":1},1)` → true |

## text

Search the first string for the supplied literal or list of literals. The empty
string matches at every boundary. Case-insensitive tests apply full default Unicode
case folding to both operands without normalization. Character properties are Unicode
properties unless marked ASCII.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.text.contains` | `(string, string)` | The needle occurs as a substring | `("cat","at")` → true |
| `std.text.text_contains` | `(string, string)` | The needle occurs as a substring | `("cat","")` → true |
| `std.text.contains_ignore_case` | `(string, string)` | The folded needle occurs in the folded text | `("Straße","SS")` → true |
| `std.text.equals_ignore_case` | `(string, string)` | The folded strings are equal | `("Straße","STRASSE")` → true |
| `std.text.contains_all` | `(string, list(string))` | Every needle occurs | `("cat",["c","at"])` → true |
| `std.text.contains_any` | `(string, list(string))` | Some needle occurs | `("cat",[])` → false |
| `std.text.contains_none` | `(string, list(string))` | No needle occurs | `("cat",["dog"])` → true |
| `std.text.starts_with` | `(string, string)` | The needle is a prefix | `("cat","ca")` → true |
| `std.text.ends_with` | `(string, string)` | The needle is a suffix | `("cat","at")` → true |
| `std.text.starts_with_any` | `(string, list(string))` | Some needle is a prefix | `("cat",["b","c"])` → true |
| `std.text.ends_with_any` | `(string, list(string))` | Some needle is a suffix | `("cat",["c"])` → false |
| `std.text.is_empty` | `(string)` | The text has zero length | `(" ")` → false |
| `std.text.is_blank` | `(string)` | Every character is whitespace | `("")` → true |
| `std.text.is_not_blank` | `(string)` | Some character is not whitespace | `(" x ")` → true |
| `std.text.has_whitespace` | `(string)` | A whitespace character occurs | `("a b")` → true |
| `std.text.has_control_characters` | `(string)` | A control character occurs | `("\n")` → true |
| `std.text.is_ascii` | `(string)` | All characters are ASCII | `("")` → true |
| `std.text.is_alphabetic` | `(string)` | The text is nonempty and entirely alphabetic | `("É")` → true |
| `std.text.is_alphanumeric` | `(string)` | The text is nonempty and entirely alphabetic or numeric | `("x2")` → true |
| `std.text.is_digits` | `(string)` | The text is nonempty and entirely ASCII digits | `("１２")` → false |
| `std.text.is_lowercase` | `(string)` | There is a lowercase character and no uppercase character | `("a1")` → true |
| `std.text.is_uppercase` | `(string)` | There is an uppercase character and no lowercase character | `("123")` → false |

## regex

Use the pinned expression regex engine and the supplied flags. Full matching
anchors the entire pattern, including alternatives, at both input boundaries.
Pattern lists are tested in order until decisive. Compilation failures propagate.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.regex.matches` | `(string, regex)` | The pattern matches the entire string | `("ab",/a/)` → false |
| `std.regex.search` | `(string, regex)` | The pattern matches anywhere | `("ab",/a/)` → true |
| `std.regex.matches_once` | `(string, regex)` | A non-overlapping search finds exactly one match | `("aaa",/aa/)` → true |
| `std.regex.matches_all` | `(string, list(regex))` | Every pattern matches the entire string | `("ab",[/a./,/ab/])` → true |
| `std.regex.matches_any` | `(string, list(regex))` | Some pattern matches the entire string | `("ab",[/a/,/b/])` → false |
| `std.regex.matches_none` | `(string, list(regex))` | No pattern matches the entire string | `("ab",[])` → true |

## template

Scan decoded text once. Doubled braces escape literal braces. Each remaining
`{name}` must contain an HTLK identifier. Invalid slots or unmatched braces fail.
Repeated names count once.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.template.has_placeholder` | `(string, string)` | The named slot occurs | `("{{x}}","x")` → false |
| `std.template.has_unresolved_placeholders` | `(string)` | At least one slot occurs | `("{x}")` → true |
| `std.template.arguments_match` | `(string, T)` | The second operand’s keys exactly equal the slot names. Non-map representations fail | `("{x}{x}",{"x":1})` → true |

## json

Type tests inspect the root value. Pointers use RFC 6901: the empty pointer
selects the root. A missing target returns false, including when testing a missing
key. Invalid pointer syntax and other traversal errors fail.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.json.is_valid` | `(string)` | The text parses as HTLK JSON without duplicate keys or unsafe numbers | `("{\"a\":1,\"a\":2}")` → false |
| `std.json.is_array` | `(json)` | The root is an array | `([])` → true |
| `std.json.is_object` | `(json)` | The root is an object | `({})` → true |
| `std.json.is_boolean` | `(json)` | The root is Boolean | `(false)` → true |
| `std.json.is_integer` | `(json)` | The root has integer representation | `(1)` → true |
| `std.json.is_number` | `(json)` | The root has integer or floating representation | `(1.5)` → true |
| `std.json.is_string` | `(json)` | The root is text | `("1")` → true |
| `std.json.is_null` | `(json)` | The root is null | `(null)` → true |
| `std.json.equals` | `(json, json)` | Both values are structurally equal | `([1,2],[2,1])` → false |
| `std.json.contains` | `(json, json)` | For two objects, each right key exists on the left and its value recursively passes this test. Otherwise require equality, including for arrays | `({"a":1,"b":2},{"a":1})` → true |
| `std.json.has_pointer` | `(json, string)` | The pointer resolves, even to null | `({"a":null},"/a")` → true |

## schema

Except for `matches_enum`, supply exact retrieval URIs of admitted schema roots.
An unknown URI reached during validation fails. List tests visit URIs in order
until decisive, counting duplicates. Field checks require object data and an
object schema and inspect only root keywords, without resolving references.
Here and below, `S` denotes an admitted URI for `{"type":"object","properties":{"a":{}},"required":["a"]}`.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.schema.is_valid` | `(json, string)` | The instance satisfies the schema | `({"a":1},S)` → true |
| `std.schema.matches_all` | `(json, list(string))` | Every listed schema accepts the instance | `(null,[])` → true |
| `std.schema.matches_any` | `(json, list(string))` | At least one listed schema accepts it | `({},[S])` → false |
| `std.schema.matches_one` | `(json, list(string))` | Exactly one listed schema accepts it | `({"a":1},[S,S])` → false |
| `std.schema.matches_enum` | `(json, list(json))` | The instance equals a listed JSON value | `(null,[1,null])` → true |
| `std.schema.has_required_fields` | `(json, string)` | Every name in `required` is present (default empty) | `({"a":null},S)` → true |
| `std.schema.has_extra_fields` | `(json, string)` | Some key is absent from `properties` (default empty), even if allowed | `({"b":2},S)` → true |

## time

Dates are calendar dates in year-month-day form. Instants use the pinned
RFC 3339 parser and must convert to UTC. Day tests accept a date or the UTC date
of an instant. Invalid input returns false for the five syntax tests below and
fails when a comparison or calendar operation needs it. `A` is
`"2024-03-01T00:00:00Z"`, `B` is `"2024-03-01T01:00:00+01:00"` and `C` is
`"2024-03-01T00:00:01Z"`. `is_fresh` takes the observation instant, reference
instant and maximum age in milliseconds, in that order. No test reads a clock.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.time.is_date` | `(string)` | The string parses as a date | `("2024-02-29")` → true |
| `std.time.is_time` | `(string)` | The string parses as 24-hour HH:MM:SS without offset or fraction | `("12:00")` → false |
| `std.time.is_datetime` | `(string)` | The string parses as an instant | `(A)` → true |
| `std.time.is_rfc3339` | `(string)` | The string parses as an instant | `(B)` → true |
| `std.time.is_iso8601` | `(string)` | The string parses as either a date or an instant | `("12:00:00")` → false |
| `std.time.is_before` | `(string, string)` | The first instant precedes the second | `(A,C)` → true |
| `std.time.is_after` | `(string, string)` | The first instant follows the second | `(B,A)` → false |
| `std.time.is_same_instant` | `(string, string)` | The instants coincide | `(A,B)` → true |
| `std.time.is_same_day` | `(string, string)` | The calendar days agree | `(A,"2024-03-01")` → true |
| `std.time.between` | `(string, string, string)` | The first instant lies between the second and third inclusive | `(B,A,C)` → true |
| `std.time.is_expired` | `(string, string)` | The deadline is at or before the supplied reference instant | `(A,B)` → true |
| `std.time.is_fresh` | `(string, string, integer)` | Reference minus observation is between zero and the supplied millisecond limit inclusive | `(A,C,1000)` → true |
| `std.time.is_weekday` | `(string)` | The day is Monday through Friday | `("2024-03-01")` → true |
| `std.time.is_weekend` | `(string)` | The day is Saturday or Sunday | `("2024-03-02")` → true |
| `std.time.is_leap_year` | `(integer)` | The year is divisible by four and either not divisible by 100 or divisible by 400 | `(1900)` → false |

## duration

Durations are signed millisecond counts. A day is exactly 24 hours.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.duration.is_valid` | `(string)` | A signed decimal integer followed by `ms`, `s`, `m`, `h` or `d` converts to signed 64-bit milliseconds without overflow | `("1h30m")` → false |
| `std.duration.is_longer` | `(integer, integer)` | The first duration exceeds the second | `(2,1)` → true |
| `std.duration.is_shorter` | `(integer, integer)` | The first duration is less than the second | `(-1,0)` → true |
| `std.duration.within` | `(integer, integer)` | The first duration does not exceed the second | `(5,5)` → true |

## format

These tests check syntax or membership in pinned data sets. Malformed text
returns false. They do not verify external existence. `H` denotes 64 lowercase
hex digits and `D` the same string prefixed with `sha256:`.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.format.is_base64` | `(string)` | Standard Base64 decoding succeeds with canonical padding | `("YQ==")` → true |
| `std.format.is_base64url` | `(string)` | URL-safe Base64 decoding succeeds without padding | `("YQ==")` → false |
| `std.format.is_boolean` | `(string)` | The text is exactly `true` or `false` | `("True")` → false |
| `std.format.is_country_code` | `(string)` | The pinned ISO country table accepts the alpha-2 code | `("US")` → true |
| `std.format.is_currency_code` | `(string)` | The pinned ISO currency table recognizes the code | `("EUR")` → true |
| `std.format.is_decimal` | `(string)` | Decimal floating-point parsing, including exponent notation, yields a finite binary64 value | `("1e2")` → true |
| `std.format.is_e164` | `(string)` | A plus sign precedes 1–15 ASCII digits starting with a nonzero digit | `("+012")` → false |
| `std.format.is_email` | `(string)` | The pinned `email_address` parser accepts the address | `("a@example.org")` → true |
| `std.format.is_hex` | `(string)` | One or more ASCII hex digits occur with no other characters | `("aF0")` → true |
| `std.format.is_htlk_digest` | `(string)` | The text is a canonical HTLK SHA-256 digest | `(D)` → true |
| `std.format.is_identifier` | `(string)` | The text is an HTLK value identifier | `("item_2")` → true |
| `std.format.is_integer` | `(string)` | Signed decimal parsing succeeds in the 64-bit integer range | `("1.0")` → false |
| `std.format.is_json_pointer` | `(string)` | The text is a syntactically valid JSON Pointer | `("/a~1b")` → true |
| `std.format.is_language_tag` | `(string)` | The pinned language tag parser accepts the BCP 47 syntax | `("en-US")` → true |
| `std.format.is_media_type` | `(string)` | The pinned MIME parser accepts the media type | `("text/plain")` → true |
| `std.format.is_semver` | `(string)` | The text is a complete semantic version | `("1.0.0-rc.1")` → true |
| `std.format.is_sha256` | `(string)` | There are exactly 64 ASCII hex digits, without a prefix | `(H)` → true |
| `std.format.is_slug` | `(string)` | One or more nonempty lowercase ASCII letter/digit groups are separated by single hyphens | `("a--b")` → false |
| `std.format.is_type_identifier` | `(string)` | An ASCII uppercase letter is followed by zero or more ASCII letters or digits | `("Item2")` → true |
| `std.format.is_ulid` | `(string)` | There are 26 case-insensitive Crockford Base32 digits (exclude I, L, O, U), starting with 0–7 | `("01ARZ3NDEKTSV4RRFFQ69G5FAV")` → true |
| `std.format.is_uuid` | `(string)` | The text has 8-4-4-4-12 hex digits separated by hyphens, regardless of version or variant | `("00000000-0000-0000-0000-000000000000")` → true |
| `std.format.is_uuid_v4` | `(string)` | UUID syntax holds, group three starts with 4 and group four with 8, 9, A or B ignoring case | `("00000000-0000-4000-8000-000000000000")` → true |
| `std.format.is_uuid_v7` | `(string)` | The same variant check holds with version digit 7 | `("00000000-0000-7000-8000-000000000000")` → true |

## version

Use SemVer 2.0.0 precedence, ignoring build metadata. The pinned `semver`
parser requires complete versions. Except in `is_valid`, invalid versions or
requirements fail when parsed.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.version.is_valid` | `(string)` | The version parses | `("1.0")` → false |
| `std.version.equals` | `(string, string)` | The versions have equal precedence | `("1.0.0+a","1.0.0+b")` → true |
| `std.version.greater_than` | `(string, string)` | The first version has higher precedence | `("1.0.0","1.0.0-rc")` → true |
| `std.version.less_than` | `(string, string)` | The first version has lower precedence | `("1.2.0","1.10.0")` → true |
| `std.version.at_least` | `(string, string)` | The first version meets or exceeds the minimum | `("1.0.0","1.0.0")` → true |
| `std.version.at_most` | `(string, string)` | The first version does not exceed the maximum | `("2.0.0","1.0.0")` → false |
| `std.version.between` | `(string, string, string)` | The first version lies between the second and third inclusive | `("1.2.0","1.0.0","1.2.0")` → true |
| `std.version.satisfies` | `(string, string)` | The version matches the second argument as a Cargo-style `VersionReq`, including its prerelease rules | `("1.4.0","^1.2")` → true |
| `std.version.is_prerelease` | `(string)` | The prerelease component is nonempty | `("2.0.0-alpha")` → true |
| `std.version.is_stable` | `(string)` | There is no prerelease component | `("0.1.0")` → true |

## uri

Use RFC 3986 URI references. The first three tests return false on invalid
syntax. Other tests require valid references, including relative ones.
Scheme and host comparisons ignore ASCII case. Reading a nonempty port outside
0–65535 fails. `U` is `"https://Example.org/a"` and `V` is `"https://example.org:443/b"`.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.uri.is_valid` | `(string)` | The input parses as a URI with a scheme | `("/a")` → false |
| `std.uri.is_absolute` | `(string)` | The input parses as a URI with a scheme | `("urn:x")` → true |
| `std.uri.is_relative` | `(string)` | The input parses as a reference without a scheme | `("//example.org")` → true |
| `std.uri.is_http` | `(string)` | The scheme is HTTP | `(U)` → false |
| `std.uri.is_https` | `(string)` | The scheme is HTTPS | `(U)` → true |
| `std.uri.has_scheme` | `(string, string)` | The scheme matches the supplied name | `(U,"HTTPS")` → true |
| `std.uri.has_host` | `(string, string)` | A nonempty host matches the supplied host | `(U,"example.org")` → true |
| `std.uri.has_port` | `(string, integer)` | An explicit nonempty port equals the supplied number | `(U,443)` → false |
| `std.uri.has_query` | `(string)` | A query component exists, even if empty | `("/a?")` → true |
| `std.uri.has_fragment` | `(string)` | A fragment exists, even if empty | `("/a#")` → true |
| `std.uri.has_credentials` | `(string)` | The authority contains user information | `("//u@example.org")` → true |
| `std.uri.same_origin` | `(string, string)` | Both have a scheme and nonempty host and agree on scheme, host and port, defaulting HTTP to 80 and HTTPS to 443 | `(U,V)` → true |

## net

Use IP literals without ports or zone IDs. CIDR adds a slash and a decimal
prefix length from zero to the address width. Host bits may be set. Address
classification and `in_cidr` fail on malformed operands. Syntax tests return
false. Hostnames allow one trailing dot. Without it the limit is 253 bytes,
with 1–63 ASCII letters, digits or hyphens per label and no edge hyphens.
No test resolves names.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.net.is_ip` | `(string)` | An IPv4 or IPv6 literal parses | `("::1")` → true |
| `std.net.is_ipv4` | `(string)` | An IPv4 literal parses | `("127.0.0.1")` → true |
| `std.net.is_ipv6` | `(string)` | An IPv6 literal parses | `("[::1]")` → false |
| `std.net.is_cidr` | `(string)` | The text parses as CIDR | `("10.0.0.1/33")` → false |
| `std.net.in_cidr` | `(string, string)` | The address and network have the same family and agree on all prefix bits | `("::1","::/0")` → true |
| `std.net.is_private` | `(string)` | The address is RFC 1918 IPv4 or IPv6 unique local | `("fc00::1")` → true |
| `std.net.is_link_local` | `(string)` | The address is in 169.254.0.0/16 or fe80::/10 | `("fe80::1")` → true |
| `std.net.is_loopback` | `(string)` | The address is in 127.0.0.0/8 or equals ::1 | `("127.0.0.2")` → true |
| `std.net.is_multicast` | `(string)` | The address is in 224.0.0.0/4 or ff00::/8 | `("ff02::1")` → true |
| `std.net.is_unspecified` | `(string)` | All address bits are zero | `("0.0.0.0")` → true |
| `std.net.is_port` | `(integer)` | The integer is in 1–65535 inclusive | `(0)` → false |
| `std.net.is_hostname` | `(string)` | The hostname rules hold | `("localhost")` → true |
| `std.net.is_domain` | `(string)` | The hostname has multiple labels and the original input does not parse as an IP | `("127.0.0.1")` → false |
| `std.net.is_subdomain` | `(string, string)` | Both are hostnames and the first ends in a dot plus the second after removing trailing dots and ignoring ASCII case | `("a.Example.org.","example.org")` → true |

## path

Paths are lexical, with `/` as the only separator. Normalization removes empty
and `.` components, cancels `..` against a previous ordinary component and discards
attempts to climb above `/`. Keep leading relative `..` and use `.` for an empty
relative result. No filesystem lookup occurs.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.path.is_absolute` | `(string)` | The path starts with `/` | `("/a")` → true |
| `std.path.is_relative` | `(string)` | The path does not start with `/` | `("")` → true |
| `std.path.has_parent_reference` | `(string)` | A raw component equals `..` | `("a/../b")` → true |
| `std.path.has_extension` | `(string, string)` | After trimming trailing slashes the basename has a nonempty stem before its last dot and the suffix equals the second argument. Exclude `..` | `(".env","env")` → false |
| `std.path.is_normalized` | `(string)` | Normalization leaves the spelling unchanged | `("a//b")` → false |
| `std.path.is_within` | `(string, string)` | After normalization the path equals the root or descends from it by whole components. Root `.` includes relative paths without leading `..` | `("/rooted","/root")` → false |
| `std.path.matches_glob` | `(string, string)` | The entire raw path matches the pattern: `?` matches one non-slash, `*` any run excluding slash, `**` any run including slashes, other characters literal | `("a/b","**")` → true |

## encoding

Inspect the complete byte sequence without replacement.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.encoding.is_utf8` | `(bytes)` | The bytes decode as UTF-8 | `(0xFF)` → false |

## bytes

Use exact octets. The empty sequence is a substring, prefix and suffix of
every sequence.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.bytes.is_empty` | `(bytes)` | The sequence contains zero bytes | `(0x00)` → false |
| `std.bytes.equals` | `(bytes, bytes)` | Length and every byte agree | `(0xAB,0xAB)` → true |
| `std.bytes.contains` | `(bytes, bytes)` | The second sequence occurs contiguously in the first | `(0xABCD,0xCD)` → true |
| `std.bytes.starts_with` | `(bytes, bytes)` | The second sequence is a prefix | `(0xABCD,0xAB)` → true |
| `std.bytes.ends_with` | `(bytes, bytes)` | The second sequence is a suffix | `(0xABCD,0xAB)` → false |

## digest

Canonical strings contain `sha256:` or `sha512:` followed by exactly 64 or
128 lowercase hex digits respectively. Matching compares the complete string.
`D256` and `D512` denote the corresponding canonical digests of the byte `0x00`.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.digest.is_valid` | `(string)` | The string has either canonical form | `(D512)` → true |
| `std.digest.matches_sha256` | `(bytes, string)` | The SHA-256 digest of the bytes equals the given string | `(0x00,D256)` → true |
| `std.digest.matches_sha512` | `(bytes, string)` | The SHA-512 digest of the bytes equals the given string | `(0x00,D256)` → false |

## execution

Only supplied terminal statuses count. These tests do not wait for nodes,
inspect scheduling or treat cancellation and skipping as failure.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.execution.succeeded` | `(enum(cancelled, failed, skipped, succeeded))` | The status is `succeeded` | `("succeeded")` → true |
| `std.execution.failed` | `(enum(cancelled, failed, skipped, succeeded))` | The status is `failed` | `("cancelled")` → false |
| `std.execution.skipped` | `(enum(cancelled, failed, skipped, succeeded))` | The status is `skipped` | `("skipped")` → true |
| `std.execution.cancelled` | `(enum(cancelled, failed, skipped, succeeded))` | The status is `cancelled` | `("cancelled")` → true |
| `std.execution.all_succeeded` | `(list(enum(cancelled, failed, skipped, succeeded)))` | Every status is `succeeded` | `([])` → true |
| `std.execution.all_failed` | `(list(enum(cancelled, failed, skipped, succeeded)))` | Every status is `failed` | `(["failed","skipped"])` → false |
| `std.execution.any_succeeded` | `(list(enum(cancelled, failed, skipped, succeeded)))` | Some status is `succeeded` | `([])` → false |
| `std.execution.any_failed` | `(list(enum(cancelled, failed, skipped, succeeded)))` | Some status is `failed` | `(["failed","cancelled"])` → true |
| `std.execution.none_failed` | `(list(enum(cancelled, failed, skipped, succeeded)))` | No status is `failed` | `(["skipped"])` → true |
| `std.execution.quorum` | `(list(enum(cancelled, failed, skipped, succeeded)), integer)` | The success count reaches the threshold. A negative threshold fails | `([],0)` → true |

## errors

`htlk.error` inspects graph-visible errors. Every test returns false for null.
Codes match exactly except for explicit prefix tests. Classifications can overlap
and confer no retry authority. `E(code)` denotes an error with the indicated
code and message `"request expired"`.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.errors.exists` | `(union(null, Error))` | The error is non-null | `(null)` → false |
| `std.errors.has_code` | `(union(null, Error), string)` | The code equals the supplied string | `(E("E_INPUT"),"E_INPUT")` → true |
| `std.errors.has_any_code` | `(union(null, Error), list(string))` | The code occurs in the list | `(E("E_INPUT"),[])` → false |
| `std.errors.has_prefix` | `(union(null, Error), string)` | The code starts with the supplied prefix | `(E("E_INPUT"),"E_")` → true |
| `std.errors.message_contains` | `(union(null, Error), string)` | The message contains the literal substring | `(E("E_TIMEOUT"),"exp")` → true |
| `std.errors.message_matches` | `(union(null, Error), regex)` | Regex search finds a match in the message | `(E("E_TIMEOUT"),/expired$/)` → true |
| `std.errors.is_timeout` | `(union(null, Error))` | Code is `MCP_TIMEOUT`, `E_TIMEOUT` or `E_WAIT_EXPIRED` | `(E("MCP_TIMEOUT"))` → true |
| `std.errors.is_validation_error` | `(union(null, Error))` | Code is `E_INPUT`, `E_OUTPUT_SCHEMA`, `MCP_APPLICATION_SCHEMA` or `MCP_INFERRED_SCHEMA` | `(E("E_INPUT"))` → true |
| `std.errors.is_contract_error` | `(union(null, Error))` | Code is `E_PRECONDITIONS`, `E_POSTCONDITIONS` or `MCP_DECLARED_CONTRACT` | `(E("E_POSTCONDITIONS"))` → true |
| `std.errors.is_expression_error` | `(union(null, Error))` | Code starts with `E_EXPRESSION` | `(E("E_EXPRESSION_LIMIT"))` → true |
| `std.errors.is_limit_error` | `(union(null, Error))` | Code is `E_LOOP_LIMIT`, `E_BUDGET` or `E_EXPRESSION_LIMIT` | `(E("E_EXPRESSION_LIMIT"))` → true |
| `std.errors.is_authorization_error` | `(union(null, Error))` | Code is `E_POLICY` or `E_APPROVAL_DENIED` | `(E("E_POLICY"))` → true |
| `std.errors.is_mcp_error` | `(union(null, Error))` | Code starts with `MCP_` | `(E("MCP_TIMEOUT"))` → true |

## content

`htlk.mcp-content` version 2 tests original `protocol_result.content` block
types separately from extraction and selection. See the [MCP result model](mcp-spec.md).
In both MCP tables, `M` denotes a successful result with one text block, no
`structuredContent`, one selected text candidate with data `{"a":1}`, and all
assessments `not_configured`.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.content.has_content` | `(McpToolResult)` | The block list is nonempty | `(M)` → true |
| `std.content.has_text` | `(McpToolResult)` | Some block has type `text`, even for empty text | `(M)` → true |
| `std.content.has_audio` | `(McpToolResult)` | Some block has type `audio` | `(M)` → false |
| `std.content.has_image` | `(McpToolResult)` | Some block has type `image` | `(M)` → false |
| `std.content.has_resource` | `(McpToolResult)` | Some block has type `resource` | `(M)` → false |
| `std.content.has_resource_link` | `(McpToolResult)` | Some block has type `resource_link` | `(M)` → false |
| `std.content.has_kind` | `(McpToolResult, string)` | Some block type equals the supplied string | `(M,"text")` → true |
| `std.content.has_structured_content` | `(McpToolResult)` | The original protocol result contains `structuredContent` | `(M)` → false |
| `std.content.has_candidates` | `(McpToolResult)` | The extraction candidate list is nonempty | `(M)` → true |
| `std.content.has_data` | `(McpToolResult)` | The envelope contains `data`, even if null | `(M)` → true |
| `std.content.text_contains` | `(string, string)` | The first string contains the second as a literal substring | `("report","port")` → true |

## validation

`htlk.mcp-validation` reads the recorded envelope. Source tests resolve the
selected ID against the candidates. No selection gives false and a dangling ID
fails. Among the selected candidate’s sources, `structured_content` takes
precedence over `text`. Recovered data cannot establish declared compliance.
Data tests return false without data, before pointer or schema lookup.

| Predicate | Parameters | True exactly when | Example arguments → result |
|---|---|---|---|
| `std.validation.is_tool_error` | `(McpToolResult)` | Protocol `isError` is true | `(M)` → false |
| `std.validation.has_declared_schema` | `(McpToolResult)` | Declared assessment status differs from `not_configured`, including `missing` | `(M)` → false |
| `std.validation.declared_schema_valid` | `(McpToolResult)` | Declared status is `valid` | `(M)` → false |
| `std.validation.declared_schema_invalid` | `(McpToolResult)` | Declared status is `invalid`, excluding `missing` | `(M)` → false |
| `std.validation.has_validation_errors` | `(McpToolResult)` | Any assessment status is `missing` or `invalid` | `(M)` → false |
| `std.validation.has_selected_candidate` | `(McpToolResult)` | Extraction contains `selected_candidate_id` | `(M)` → true |
| `std.validation.has_multiple_candidates` | `(McpToolResult)` | There is more than one candidate | `(M)` → false |
| `std.validation.has_unique_candidate` | `(McpToolResult)` | There is exactly one candidate, regardless of selection | `(M)` → true |
| `std.validation.is_ambiguous` | `(McpToolResult)` | Extraction status is `ambiguous`, regardless of count alone | `(M)` → false |
| `std.validation.is_structured_source` | `(McpToolResult)` | The selected origin is `structured_content` | `(M)` → false |
| `std.validation.is_text_source` | `(McpToolResult)` | The selected origin is `text` | `(M)` → true |
| `std.validation.is_recovered` | `(McpToolResult)` | The selected origin is `text` | `(M)` → true |
| `std.validation.has_required_data` | `(McpToolResult, list(string))` | Data exists and all JSON pointers resolve against it, stopping at the first missing target | `(M,["/a"])` → true |
| `std.validation.data_matches_schema` | `(McpToolResult, string)` | Data exists and satisfies the admitted schema at the supplied URI | `(M,S)` → true |
