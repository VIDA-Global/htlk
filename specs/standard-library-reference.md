# Standard library reference

This specification defines the standard functions in the
[signature catalog](../docs/function-signatures.md). The
[language reference](htlk-ir-syntax-reference.md) defines expression syntax.
The [function library specification](function-library-spec.md) defines category
selection, versioning, identity and evaluation.

## Index

- Conditions and numbers: [logic](#logic), [compare](#compare), [presence](#presence), [types](#types), [math](#math), [stats](#stats), [convert](#convert)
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
permits absence and `fn(T) -> U` denotes a static callback. The final arrow
gives the result type. The class describes intent, not type compatibility:
predicates test conditions, accessors select data, transformations construct
values, conversions change representation and aggregations reduce inputs.
Examples show argument tuples and expected results, not complete source programs.
They use JSON-like values, `0x` followed by hex pairs for bytes, slash-delimited
regexes and locally defined symbols. Empty lists assume the required element type.

## Conformance

- A conforming implementation must produce the specified result or failure.
  For predicates, return true exactly under the listed condition
  and false otherwise for successfully evaluated inputs. Failure is distinct from
  false. Format checks return false for malformed text. An operation requiring
  a parsed value fails on malformed input unless specified otherwise.
- Calls must type check before evaluation. Required operands must be present.
  An optional result can be absent, whereas null is a present value. Unavailable
  inputs, errors in evaluated callbacks and exhausted expression budgets propagate
  as failures, including `E_EXPRESSION_LIMIT` for expression limits.
- Evaluate ordinary arguments before dispatch. Stopping a scan does not make
  argument expressions lazy. Skipped operands of trusted calls must still
  type check but must not be read. Functions are deterministic and leave inputs intact.
- Unless specified otherwise, equality is structural: compare representations,
  list positions and map entries by exact key. Text is case-sensitive without
  normalization. Generic ordering requires two integers, two floats in total
  order or two strings in UTF-8 byte order. Unsupported comparisons fail.
- Over an empty collection, every and none are true, some and exactly one are
  false. A count over an empty collection is zero.
- Indices, widths, repetition counts and slice bounds are zero-based or
  nonnegative as applicable. Negative values fail. Slices must satisfy
  `0 ≤ start ≤ end ≤ length` and exclude the end.
- Integer arithmetic is checked in the signed 64-bit range. Overflow, zero
  divisors and nonfinite floating results fail unless otherwise specified.

## logic

For a list, count true entries, including repetitions. A negative count threshold fails.
Only the trusted `implies` skips evaluation of its second argument when the first is false.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.logic.all` | `(list(boolean)) -> boolean` | predicate | Every entry is true | `([])` → true |
| `std.logic.any` | `(list(boolean)) -> boolean` | predicate | At least one entry is true | `([])` → false |
| `std.logic.none` | `(list(boolean)) -> boolean` | predicate | No entry is true | `([])` → true |
| `std.logic.exactly_one` | `(list(boolean)) -> boolean` | predicate | The count is one | `([true,false])` → true |
| `std.logic.exactly` | `(list(boolean), integer) -> boolean` | predicate | The count equals the threshold | `([],0)` → true |
| `std.logic.at_least` | `(list(boolean), integer) -> boolean` | predicate | The count meets or exceeds the threshold | `([true],1)` → true |
| `std.logic.at_most` | `(list(boolean), integer) -> boolean` | predicate | The count does not exceed the threshold | `([false],0)` → true |
| `std.logic.majority` | `(list(boolean)) -> boolean` | predicate | More than half the entries are true | `([true,false])` → false |
| `std.logic.equivalent` | `(boolean, boolean) -> boolean` | predicate | The operands agree | `(false,false)` → true |
| `std.logic.xor` | `(boolean, boolean) -> boolean` | predicate | The operands differ | `(true,false)` → true |
| `std.logic.nand` | `(boolean, boolean) -> boolean` | predicate | At least one operand is false | `(true,true)` → false |
| `std.logic.nor` | `(boolean, boolean) -> boolean` | predicate | Both operands are false | `(false,false)` → true |
| `std.logic.implies` | `(boolean, boolean) -> boolean` | predicate | The premise is false or the consequent is true | `(false,false)` → true |
| `std.logic.count_true` | `(list(boolean)) -> integer` | aggregation | Number of true entries | `([true,false,true])` → `2` |
| `std.logic.count_false` | `(list(boolean)) -> integer` | aggregation | Number of false entries | `([])` → `0` |

## compare

Triples are value, lower bound, upper bound unless named otherwise. Bounds stay in
the supplied order. Tolerances use binary64 arithmetic and are not made positive.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.compare.deep_equal` | `(T, T) -> boolean` | predicate | The values are structurally equal | `([1],[1])` → true |
| `std.compare.deep_not_equal` | `(T, T) -> boolean` | predicate | The values differ | `([1,2],[2,1])` → true |
| `std.compare.changed` | `(T, T) -> boolean` | predicate | The supplied old and new values differ | `(1,2)` → true |
| `std.compare.unchanged` | `(T, T) -> boolean` | predicate | The supplied old and new values are equal | `(2,2)` → true |
| `std.compare.between` | `(T, T, T) -> boolean` | predicate | Lower ≤ value ≤ upper | `(2,2,3)` → true |
| `std.compare.between_exclusive` | `(T, T, T) -> boolean` | predicate | Lower < value < upper | `(2,2,3)` → false |
| `std.compare.outside` | `(T, T, T) -> boolean` | predicate | The value is below the lower or above the upper bound | `(2,3,1)` → true |
| `std.compare.one_of` | `(T, list(T)) -> boolean` | predicate | The list contains the value | `(1,[1,2])` → true |
| `std.compare.none_of` | `(T, list(T)) -> boolean` | predicate | The list excludes the value | `(1,[])` → true |
| `std.compare.approx_equal` | `(float, float, float) -> boolean` | predicate | For x, y, ε: abs(x − y) ≤ ε | `(1.5,1.0,0.5)` → true |
| `std.compare.within_percent` | `(float, float, float) -> boolean` | predicate | For x, y, p: abs(x/y − 1) ≤ p/100. For y = 0 require x = 0 and p ≥ 0 | `(0.1,0.0,100.0)` → false |
| `std.compare.compare` | `(T, T) -> integer` | transformation | −1, 0 or 1 for less, equal or greater respectively | `("a","b")` → `-1` |
| `std.compare.minimum` | `(T, T) -> T` | transformation | Lesser operand under generic ordering, first on ties | `(4,2)` → `2` |
| `std.compare.maximum` | `(T, T) -> T` | transformation | Greater operand under generic ordering, first on ties | `(4,2)` → `4` |

## presence

`absent` in examples denotes a missing optional result. Empty means a zero-length
string, byte sequence, list or map. Neither null nor zero is empty.

For trusted fallback functions the second expression is evaluated only when needed.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.presence.absent` | `(optional(T)) -> boolean` | predicate | The operand is absent | `(absent)` → true |
| `std.presence.is_null` | `(optional(T)) -> boolean` | predicate | The operand is present and null | `(absent)` → false |
| `std.presence.is_not_null` | `(optional(T)) -> boolean` | predicate | The operand is present and non-null | `(absent)` → false |
| `std.presence.is_nullish` | `(optional(T)) -> boolean` | predicate | The operand is absent or null | `(null)` → true |
| `std.presence.is_empty` | `(T) -> boolean` | predicate | The value is empty | `("")` → true |
| `std.presence.is_not_empty` | `(T) -> boolean` | predicate | The value is not empty | `(null)` → true |
| `std.presence.has_value` | `(optional(T)) -> boolean` | predicate | The operand is present, non-null and not empty | `(false)` → true |
| `std.presence.default_if_absent` | `(optional(T), T) -> T` | transformation | Use the fallback only for absence | `(null,1)` → `null` |
| `std.presence.default_if_null` | `(T, T) -> T` | transformation | Use the fallback only for present null | `(null,1)` → `1` |
| `std.presence.default_if_empty` | `(T, T) -> T` | transformation | Use the fallback only for an empty value | `("","x")` → `"x"` |
| `std.presence.coalesce` | `(optional(T), T) -> T` | transformation | Use the fallback for absence or null | `(absent,1)` → `1` |
| `std.presence.require_present` | `(optional(T)) -> T` | transformation | Return the operand, failing on absence | `(null)` → `null` |
| `std.presence.require_non_null` | `(optional(T)) -> T` | transformation | Return the operand, failing on absence or null | `(false)` → `false` |

## types

`htlk.type` observes representation, except for the two parameter-type checks below.
Representation kinds are null, Boolean, integer, float, string, bytes, list and map.
`R` is a record-typed value. JSON representability is tested without parsing strings.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.types.is_boolean` | `(T) -> boolean` | predicate | The value is Boolean | `("true")` → false |
| `std.types.is_integer` | `(T) -> boolean` | predicate | The value is an integer | `(1.0)` → false |
| `std.types.is_float` | `(T) -> boolean` | predicate | The value is a float | `(1.0)` → true |
| `std.types.is_number` | `(T) -> boolean` | predicate | The value is an integer or float | `(1)` → true |
| `std.types.is_string` | `(T) -> boolean` | predicate | The value is text | `("")` → true |
| `std.types.is_bytes` | `(T) -> boolean` | predicate | The value is a byte sequence | `(0xFF)` → true |
| `std.types.is_list` | `(T) -> boolean` | predicate | The value is an array | `([])` → true |
| `std.types.is_map` | `(T) -> boolean` | predicate | The representation is a map | `(R)` → true |
| `std.types.is_object` | `(T) -> boolean` | predicate | The representation is a map | `({})` → true |
| `std.types.is_record` | `(T) -> boolean` | predicate | The instantiated parameter type is a record | `(R)` → true |
| `std.types.is_regex` | `(T) -> boolean` | predicate | The instantiated parameter type is the built-in regex type | `(/x/)` → true |
| `std.types.is_collection` | `(T) -> boolean` | predicate | The representation is a list or map | `(0xFF)` → false |
| `std.types.is_scalar` | `(T) -> boolean` | predicate | The representation is neither list, map nor bytes | `(null)` → true |
| `std.types.is_json` | `(T) -> boolean` | predicate | The value can form an HTLK JSON document without unsupported values or unsafe numbers | `(0xFF)` → false |
| `std.types.same_type` | `(T, U) -> boolean` | predicate | The representation kinds agree, regardless of contents | `([1],["a"])` → true |
| `std.types.is_homogeneous` | `(list(T)) -> boolean` | predicate | All elements have the same representation kind | `([])` → true |
| `std.types.type_of` | `(T) -> string` | accessor | Lowercase representation name: `null`, `boolean`, `integer`, `float`, `string`, `bytes`, `list` or `map` | `(R)` → `"map"` |

## math

Sign tests require integers or floats and compare against integer zero or positive
floating zero in the corresponding order. Other representations fail.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.math.is_zero` | `(T) -> boolean` | predicate | The comparison yields equality | `(0)` → true |
| `std.math.is_negative` | `(T) -> boolean` | predicate | The value sorts below zero | `(-2)` → true |
| `std.math.is_positive` | `(T) -> boolean` | predicate | The value sorts above zero | `(0)` → false |
| `std.math.is_non_negative` | `(T) -> boolean` | predicate | The value sorts at or above zero | `(0)` → true |
| `std.math.is_non_positive` | `(T) -> boolean` | predicate | The value sorts at or below zero | `(0)` → true |
| `std.math.is_even` | `(integer) -> boolean` | predicate | The integer is divisible by two | `(-2)` → true |
| `std.math.is_odd` | `(integer) -> boolean` | predicate | The integer is not divisible by two | `(-3)` → true |
| `std.math.is_divisible_by` | `(integer, integer) -> boolean` | predicate | The first integer is a multiple of the second. Zero divisor fails and −1 divides every integer | `(0,3)` → true |
| `std.math.is_whole` | `(float) -> boolean` | predicate | The float has zero fractional part | `(-3.0)` → true |
| `std.math.add_integer` | `(integer, integer) -> integer` | transformation | Sum | `(1,2)` → `3` |
| `std.math.add_float` | `(float, float) -> float` | transformation | Sum | `(1.5,2.0)` → `3.5` |
| `std.math.subtract_integer` | `(integer, integer) -> integer` | transformation | First minus second | `(1,2)` → `-1` |
| `std.math.subtract_float` | `(float, float) -> float` | transformation | First minus second | `(1.5,2.0)` → `-0.5` |
| `std.math.multiply_integer` | `(integer, integer) -> integer` | transformation | Product | `(-3,2)` → `-6` |
| `std.math.multiply_float` | `(float, float) -> float` | transformation | Product | `(1.5,2.0)` → `3.0` |
| `std.math.divide` | `(float, float) -> float` | transformation | First divided by second | `(3.0,2.0)` → `1.5` |
| `std.math.integer_divide` | `(integer, integer) -> integer` | transformation | Quotient truncated toward zero | `(-5,2)` → `-2` |
| `std.math.modulo` | `(integer, integer) -> integer` | transformation | Euclidean remainder. The minimum integer modulo −1 fails | `(-5,2)` → `1` |
| `std.math.increment` | `(integer) -> integer` | transformation | Add one | `(0)` → `1` |
| `std.math.decrement` | `(integer) -> integer` | transformation | Subtract one | `(0)` → `-1` |
| `std.math.negate_integer` | `(integer) -> integer` | transformation | Change sign, failing for the minimum integer | `(3)` → `-3` |
| `std.math.negate_float` | `(float) -> float` | transformation | Change sign | `(3.5)` → `-3.5` |
| `std.math.abs_integer` | `(integer) -> integer` | transformation | Magnitude, failing for the minimum integer | `(-3)` → `3` |
| `std.math.abs_float` | `(float) -> float` | transformation | Magnitude | `(-3.5)` → `3.5` |
| `std.math.sign` | `(T) -> integer` | transformation | −1, 0 or 1 for negative, zero or positive under the sign test | `(-4)` → `-1` |
| `std.math.power` | `(integer, integer) -> integer` | transformation | Integer base raised to an exponent in 0–4294967295. Exponent zero gives one | `(2,3)` → `8` |
| `std.math.sqrt` | `(float) -> float` | transformation | Nonnegative square root. Negative arguments fail | `(9.0)` → `3.0` |
| `std.math.ceil` | `(float) -> integer` | transformation | Least integer at least the input | `(-1.5)` → `-1` |
| `std.math.floor` | `(float) -> integer` | transformation | Greatest integer at most the input | `(-1.5)` → `-2` |
| `std.math.truncate` | `(float) -> integer` | transformation | Integer part toward zero | `(-1.9)` → `-1` |
| `std.math.round` | `(float) -> integer` | transformation | Nearest integer, ties away from zero | `(-1.5)` → `-2` |
| `std.math.round_to` | `(float, integer) -> float` | transformation | Scale by ten to the given power (0–15), round ties away from zero and unscale. Keep the input if scaling would overflow | `(1.25,1)` → `1.3` |
| `std.math.clamp_integer` | `(integer, integer, integer) -> integer` | transformation | Limit value to inclusive lower and upper bounds. Reversed bounds fail | `(5,1,4)` → `4` |
| `std.math.clamp_float` | `(float, float, float) -> float` | transformation | Limit value to inclusive lower and upper bounds. Reversed bounds fail | `(0.5,1.0,4.0)` → `1.0` |
| `std.math.distance_integer` | `(integer, integer) -> integer` | transformation | Absolute difference, which must fit a signed integer | `(-2,3)` → `5` |
| `std.math.distance_float` | `(float, float) -> float` | transformation | Absolute difference | `(1.5,3.0)` → `1.5` |
| `std.math.percentage` | `(float, float) -> float` | transformation | First divided by second, times 100 | `(1.0,4.0)` → `25.0` |
| `std.math.percentage_change` | `(float, float) -> float` | transformation | New minus old, divided by the magnitude of old, times 100. Old comes first | `(4.0,3.0)` → `-25.0` |

## stats

Sequence tests compare adjacent pairs in order, stopping at the first violation.
Empty and singleton lists have no pairs. Tolerance requires numeric samples converted
to binary64.

Numeric reductions use binary64 samples except for integer folds. Accumulate
in input order. Optional aggregates on empty samples yield absence, subject to
the weight checks below. `min` and `max` compare the original representations.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.stats.is_constant` | `(list(T)) -> boolean` | predicate | All adjacent values are structurally equal | `([])` → true |
| `std.stats.is_increasing` | `(list(T)) -> boolean` | predicate | Each value is strictly less than its successor | `([1,1])` → false |
| `std.stats.is_decreasing` | `(list(T)) -> boolean` | predicate | Each value is strictly greater than its successor | `([3,2])` → true |
| `std.stats.is_within_tolerance` | `(list(T), float) -> boolean` | predicate | The list is empty or maximum minus minimum ≤ tolerance | `([1,3],2.0)` → true |
| `std.stats.sum_integer` | `(list(integer)) -> integer` | aggregation | Checked sum, starting at zero | `([])` → `0` |
| `std.stats.sum_float` | `(list(float)) -> float` | aggregation | Floating sum, zero for no samples | `([1.5,2.0])` → `3.5` |
| `std.stats.product_integer` | `(list(integer)) -> integer` | aggregation | Checked product, starting at one | `([])` → `1` |
| `std.stats.product_float` | `(list(float)) -> float` | aggregation | Floating product, one for no samples | `([1.5,2.0])` → `3.0` |
| `std.stats.min` | `(list(T)) -> optional(T)` | aggregation | Least element by generic ordering | `([2,1])` → `1` |
| `std.stats.max` | `(list(T)) -> optional(T)` | aggregation | Greatest element by generic ordering | `([])` → `absent` |
| `std.stats.frequency` | `(list(T), T) -> integer` | aggregation | Number of elements equal to the supplied value | `([1,2,1],1)` → `2` |
| `std.stats.modes` | `(list(T)) -> list(T)` | aggregation | All distinct values tied for highest frequency, in first encounter order | `([2,1,1,2])` → `[2,1]` |
| `std.stats.mean` | `(list(T)) -> optional(float)` | aggregation | Sum divided by sample count | `([1,2])` → `1.5` |
| `std.stats.weighted_mean` | `(list(T), list(float)) -> optional(float)` | aggregation | Sum of sample-weight products divided by total weight. Lengths must match and weights must be nonnegative with finite total. Zero total gives absence | `([1,3],[1.0,3.0])` → `2.5` |
| `std.stats.median` | `(list(T)) -> optional(float)` | aggregation | The 50th percentile | `([4,1,3,2])` → `2.5` |
| `std.stats.percentile` | `(list(T), float) -> optional(float)` | aggregation | For nonempty input require p in 0–100. Interpolate linearly at zero-based position (p/100) × (count − 1) in sorted samples | `([0,10],25.0)` → `2.5` |
| `std.stats.range` | `(list(T)) -> optional(float)` | aggregation | Maximum minus minimum | `([1,4])` → `3.0` |
| `std.stats.variance` | `(list(T)) -> optional(float)` | aggregation | Population mean of squared deviations from the arithmetic mean | `([1,3])` → `1.0` |
| `std.stats.stddev` | `(list(T)) -> optional(float)` | aggregation | Square root of population variance | `([1,3])` → `1.0` |
| `std.stats.ratio` | `(float, float) -> float` | aggregation | First operand divided by second | `(1.0,4.0)` → `0.25` |

## convert

Parsers consume the whole input without trimming. Radices must be 2 through 36.
Required conversions fail on invalid representations. Optional parsers absorb
only representation errors, never unavailable inputs or resource failures.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.convert.to_boolean` | `(string) -> boolean` | conversion | Parse exactly `true` or `false`, case-sensitive | `("false")` → `false` |
| `std.convert.try_boolean` | `(string) -> optional(boolean)` | conversion | As `to_boolean`, absent on invalid spelling | `("True")` → `absent` |
| `std.convert.to_integer` | `(string) -> integer` | conversion | Parse signed decimal text as a 64-bit integer | `("-42")` → `-42` |
| `std.convert.try_integer` | `(string) -> optional(integer)` | conversion | As `to_integer`, absent on invalid text or overflow | `("1.5")` → `absent` |
| `std.convert.to_float` | `(string) -> float` | conversion | Parse decimal text with optional exponent as finite binary64 | `("2e1")` → `20.0` |
| `std.convert.try_float` | `(string) -> optional(float)` | conversion | As `to_float`, absent for invalid or nonfinite results | `("NaN")` → `absent` |
| `std.convert.parse_integer` | `(string, integer) -> integer` | conversion | Parse an optionally signed integer in the given radix, ignoring ASCII letter case | `("-FF",16)` → `-255` |
| `std.convert.format_integer` | `(integer, integer) -> string` | conversion | Format in the given radix with lowercase digits, no prefix and a minus for negative values | `(-255,16)` → `"-ff"` |
| `std.convert.format_float` | `(float, integer) -> string` | conversion | Fixed decimal with the specified number of fractional digits (0–324), rounding nearest with ties to even | `(1.5,2)` → `"1.50"` |
| `std.convert.to_string` | `(T) -> string` | conversion | Return text unchanged, decimal integers, ECMAScript float spelling, or lowercase Boolean or null spelling. Other representations fail | `(true)` → `"true"` |
| `std.convert.to_bytes` | `(string) -> bytes` | conversion | UTF-8 bytes of the text | `("é")` → `0xC3A9` |
| `std.convert.from_bytes` | `(bytes) -> string` | conversion | Strict UTF-8 decoding | `(0xC3A9)` → `"é"` |
| `std.convert.to_json` | `(T) -> json` | conversion | Preserve the supplied JSON-compatible value. Unsupported values and unsafe numbers fail. Strings stay strings | `("42")` → `"42"` |

## list

Membership tests search the first list and do not consume matches. Sorting checks
require one orderable representation throughout a nonempty list. Callback predicates
visit elements in order and stop once the answer is determined (including the second
hit for `exactly_one`). `even` stands for `&std.math.is_even`.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.list.is_empty` | `(list(T)) -> boolean` | predicate | The list has no entries | `([])` → true |
| `std.list.is_not_empty` | `(list(T)) -> boolean` | predicate | The list has an entry | `([null])` → true |
| `std.list.contains` | `(list(T), T) -> boolean` | predicate | The value occurs in the list | `([1,2],2)` → true |
| `std.list.contains_all` | `(list(T), list(T)) -> boolean` | predicate | Every requested value occurs | `([1],[1,1])` → true |
| `std.list.contains_any` | `(list(T), list(T)) -> boolean` | predicate | Some requested value occurs | `([1],[])` → false |
| `std.list.contains_none` | `(list(T), list(T)) -> boolean` | predicate | No requested value occurs | `([1],[2])` → true |
| `std.list.is_unique` | `(list(T)) -> boolean` | predicate | No entry repeats | `([])` → true |
| `std.list.has_duplicates` | `(list(T)) -> boolean` | predicate | An entry repeats | `([1,2,1])` → true |
| `std.list.is_sorted` | `(list(T)) -> boolean` | predicate | The order is nondecreasing | `([1,1,2])` → true |
| `std.list.is_sorted_desc` | `(list(T)) -> boolean` | predicate | The order is nonincreasing | `([2,1,1])` → true |
| `std.list.all` | `(list(T), fn(T) -> boolean) -> boolean` | predicate | The callback accepts every entry | `([],even)` → true |
| `std.list.any` | `(list(T), fn(T) -> boolean) -> boolean` | predicate | The callback accepts at least one entry | `([1,2],even)` → true |
| `std.list.none` | `(list(T), fn(T) -> boolean) -> boolean` | predicate | The callback accepts no entry | `([1,3],even)` → true |
| `std.list.exactly_one` | `(list(T), fn(T) -> boolean) -> boolean` | predicate | The callback accepts exactly one entry | `([2,2],even)` → false |
| `std.list.first` | `(list(T)) -> optional(T)` | accessor | First entry, absent if empty | `([3,2])` → `3` |
| `std.list.last` | `(list(T)) -> optional(T)` | accessor | Last entry, absent if empty | `([])` → `absent` |
| `std.list.get` | `(list(T), integer) -> optional(T)` | accessor | Entry at the supplied index, absent past the end | `([3],1)` → `absent` |
| `std.list.index_of` | `(list(T), T) -> optional(integer)` | accessor | First index of the value, absent if missing | `([2,1,2],2)` → `0` |
| `std.list.last_index_of` | `(list(T), T) -> optional(integer)` | accessor | Last index of the value, absent if missing | `([2,1,2],2)` → `2` |
| `std.list.count` | `(list(T), T) -> integer` | aggregation | Number of occurrences of the value | `([2,1,2],2)` → `2` |
| `std.list.append` | `(list(T), T) -> list(T)` | transformation | Add the value after all entries | `([1],2)` → `[1,2]` |
| `std.list.prepend` | `(list(T), T) -> list(T)` | transformation | Add the value before all entries | `([1],2)` → `[2,1]` |
| `std.list.concat` | `(list(T), list(T)) -> list(T)` | transformation | All left entries followed by all right entries | `([1,2],[2])` → `[1,2,2]` |
| `std.list.reverse` | `(list(T)) -> list(T)` | transformation | Entries in reverse order | `([1,2])` → `[2,1]` |
| `std.list.slice` | `(list(T), integer, integer) -> list(T)` | transformation | Entries from start up to but excluding end | `([1,2,3],1,3)` → `[2,3]` |
| `std.list.take` | `(list(T), integer) -> list(T)` | transformation | First n entries, or the entire list if shorter | `([1],2)` → `[1]` |
| `std.list.drop` | `(list(T), integer) -> list(T)` | transformation | Skip the first n entries or all entries if shorter | `([1],2)` → `[]` |
| `std.list.distinct` | `(list(T)) -> list(T)` | transformation | First occurrence of each value, in encounter order | `([2,1,2])` → `[2,1]` |
| `std.list.duplicates` | `(list(T)) -> list(T)` | transformation | Each repeated value once, in order of its second occurrence | `([1,2,2,1,2])` → `[2,1]` |
| `std.list.sort` | `(list(T)) -> list(T)` | transformation | Stable nondecreasing sort by generic ordering | `([2,1])` → `[1,2]` |
| `std.list.sort_desc` | `(list(T)) -> list(T)` | transformation | Stable nonincreasing sort by generic ordering | `([1,2])` → `[2,1]` |
| `std.list.filter` | `(list(T), fn(T) -> boolean) -> list(T)` | transformation | Keep entries accepted by the callback | `([1,2,4],even)` → `[2,4]` |
| `std.list.reject` | `(list(T), fn(T) -> boolean) -> list(T)` | transformation | Keep entries rejected by the callback | `([1,2,4],even)` → `[1]` |
| `std.list.count_where` | `(list(T), fn(T) -> boolean) -> integer` | aggregation | Number of accepted entries | `([1,2,4],even)` → `2` |
| `std.list.find` | `(list(T), fn(T) -> boolean) -> optional(T)` | accessor | First accepted entry, stopping on success. Absent if none | `([1,2,4],even)` → `2` |
| `std.list.find_index` | `(list(T), fn(T) -> boolean) -> optional(integer)` | accessor | First accepted index, stopping on success. Absent if none | `([1,3],even)` → `absent` |
| `std.list.partition` | `(list(T), fn(T) -> boolean) -> record { other = list(T), matching = list(T) }` | transformation | Split accepted and rejected entries into `matching` and `other`, keeping order | `([1,2],even)` → `{"matching":[2],"other":[1]}` |
| `std.list.map` | `(list(T), fn(T) -> U) -> list(U)` | transformation | One callback result per entry in order | `([1,2],&std.math.increment)` → `[2,3]` |
| `std.list.chunk` | `(list(T), integer) -> list(list(T))` | transformation | Consecutive groups of the specified positive size, retaining a shorter final group | `([1,2,3],2)` → `[[1,2],[3]]` |
| `std.list.flatten` | `(list(list(T))) -> list(T)` | transformation | Concatenate sublists in order, removing one level | `([[1],[],[2]])` → `[1,2]` |
| `std.list.zip` | `(list(T), list(U)) -> list(record { first = T, second = U })` | transformation | Pair corresponding entries as `first` and `second` until either list ends | `([1,2],["a"])` → `[{"first":1,"second":"a"}]` |
| `std.list.range` | `(integer, integer, integer) -> list(integer)` | transformation | Start inclusive, end exclusive, nonzero signed step. Stop before reaching or passing the end in that direction or overflowing | `(5,0,-2)` → `[5,3,1]` |

## set

Treat lists as sets of structurally distinct elements. Order and multiplicity
do not affect these tests.

List results retain first encounter order, scanning the left operand before the right.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.set.contains` | `(list(T), T) -> boolean` | predicate | The first set contains the value | `([1,1],1)` → true |
| `std.set.equals` | `(list(T), list(T)) -> boolean` | predicate | Both sets have the same members | `([1,2,2],[2,1])` → true |
| `std.set.intersects` | `(list(T), list(T)) -> boolean` | predicate | The sets share a member | `([1,2],[2])` → true |
| `std.set.is_disjoint` | `(list(T), list(T)) -> boolean` | predicate | The sets share no member | `([],[])` → true |
| `std.set.is_subset` | `(list(T), list(T)) -> boolean` | predicate | Every left member belongs to the right | `([],[1])` → true |
| `std.set.is_superset` | `(list(T), list(T)) -> boolean` | predicate | Every right member belongs to the left | `([1],[1])` → true |
| `std.set.is_proper_subset` | `(list(T), list(T)) -> boolean` | predicate | The left is a subset and the sets differ | `([1],[1,1])` → false |
| `std.set.is_proper_superset` | `(list(T), list(T)) -> boolean` | predicate | The left is a superset and the sets differ | `([1,2],[1])` → true |
| `std.set.cardinality` | `(list(T)) -> integer` | aggregation | Number of distinct members | `([1,1])` → `1` |
| `std.set.union` | `(list(T), list(T)) -> list(T)` | transformation | Members of either set | `([3,3,1],[1,2])` → `[3,1,2]` |
| `std.set.intersection` | `(list(T), list(T)) -> list(T)` | transformation | Members of both sets | `([2,1],[1,2])` → `[2,1]` |
| `std.set.difference` | `(list(T), list(T)) -> list(T)` | transformation | Left members absent on the right | `([1,2],[2,3])` → `[1]` |
| `std.set.symmetric_difference` | `(list(T), list(T)) -> list(T)` | transformation | Members of exactly one set | `([1,2],[2,3])` → `[1,3]` |
| `std.set.jaccard_similarity` | `(list(T), list(T)) -> float` | aggregation | Intersection size divided by union size, or 1 for two empty sets | `([],[])` → `1.0` |

## map

Keys match exactly. A requested key list denotes a set. A present key counts
regardless of its value.

Lists derived from map entries use ascending UTF-8 key order.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.map.is_empty` | `(map(T)) -> boolean` | predicate | There are no keys | `({})` → true |
| `std.map.equals` | `(map(T), map(T)) -> boolean` | predicate | Both maps have the same keys and structurally equal corresponding values | `({"a":1},{"a":1})` → true |
| `std.map.has_key` | `(map(T), string) -> boolean` | predicate | The named key exists | `({"a":null},"a")` → true |
| `std.map.has_keys` | `(map(T), list(string)) -> boolean` | predicate | Every requested key exists | `({"a":1},["a","a"])` → true |
| `std.map.has_any_key` | `(map(T), list(string)) -> boolean` | predicate | Some requested key exists | `({},[])` → false |
| `std.map.has_only_keys` | `(map(T), list(string)) -> boolean` | predicate | All actual keys belong to the requested set | `({},["a"])` → true |
| `std.map.has_exact_keys` | `(map(T), list(string)) -> boolean` | predicate | The actual and requested key sets coincide | `({},["a"])` → false |
| `std.map.has_value` | `(map(T), T) -> boolean` | predicate | Some entry has the supplied value | `({"a":1},1)` → true |
| `std.map.get` | `(map(T), string) -> optional(T)` | accessor | Value at the key, absent for a missing key | `({"a":1},"b")` → `absent` |
| `std.map.get_or_default` | `(map(T), string, T) -> T` | transformation | Use the third operand only on a key miss. A trusted call skips its evaluation on a hit | `({"a":1},"a",2)` → `1` |
| `std.map.put` | `(map(T), string, T) -> map(T)` | transformation | Insert or replace the named entry with the third operand | `({},"x",1)` → `{"x":1}` |
| `std.map.remove` | `(map(T), string) -> map(T)` | transformation | Drop the key if present | `({"a":1},"b")` → `{"a":1}` |
| `std.map.merge` | `(map(T), map(T)) -> map(T)` | transformation | Combine entries, taking the right value for shared keys | `({"a":1},{"a":2})` → `{"a":2}` |
| `std.map.pick` | `(map(T), list(string)) -> map(T)` | transformation | Keep only requested keys present in the map | `({"a":1},["b"])` → `{}` |
| `std.map.omit` | `(map(T), list(string)) -> map(T)` | transformation | Remove requested keys present in the map | `({"a":1},["a"])` → `{}` |
| `std.map.keys` | `(map(T)) -> list(string)` | accessor | List of keys | `({"b":1,"a":2})` → `["a","b"]` |
| `std.map.values` | `(map(T)) -> list(T)` | accessor | Values in key order | `({"b":1,"a":2})` → `[2,1]` |
| `std.map.entries` | `(map(T)) -> list(record { key = string, value = T })` | accessor | Key-value records in key order | `({"a":2})` → `[{"key":"a","value":2}]` |
| `std.map.added_keys` | `(map(T), map(T)) -> list(string)` | transformation | Keys found only on the right | `({},{"a":1})` → `["a"]` |
| `std.map.removed_keys` | `(map(T), map(T)) -> list(string)` | transformation | Keys found only on the left | `({"a":1},{})` → `["a"]` |
| `std.map.changed_keys` | `(map(T), map(T)) -> list(string)` | transformation | Shared keys whose values differ | `({"a":1},{"a":2,"b":1})` → `["a"]` |

## text

Search the first string for the supplied literal or list of literals. The empty
string matches at every boundary. Case-insensitive tests apply full default Unicode
case folding to both operands without normalization. Character properties are Unicode
properties unless marked ASCII.

Positions and widths count Unicode scalars, not grapheme clusters. A padding
fill of any length other than one scalar fails, even when no padding is needed.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.text.contains` | `(string, string) -> boolean` | predicate | The needle occurs as a substring | `("cat","at")` → true |
| `std.text.text_contains` | `(string, string) -> boolean` | predicate | The needle occurs as a substring | `("cat","")` → true |
| `std.text.contains_ignore_case` | `(string, string) -> boolean` | predicate | The folded needle occurs in the folded text | `("Straße","SS")` → true |
| `std.text.equals_ignore_case` | `(string, string) -> boolean` | predicate | The folded strings are equal | `("Straße","STRASSE")` → true |
| `std.text.contains_all` | `(string, list(string)) -> boolean` | predicate | Every needle occurs | `("cat",["c","at"])` → true |
| `std.text.contains_any` | `(string, list(string)) -> boolean` | predicate | Some needle occurs | `("cat",[])` → false |
| `std.text.contains_none` | `(string, list(string)) -> boolean` | predicate | No needle occurs | `("cat",["dog"])` → true |
| `std.text.starts_with` | `(string, string) -> boolean` | predicate | The needle is a prefix | `("cat","ca")` → true |
| `std.text.ends_with` | `(string, string) -> boolean` | predicate | The needle is a suffix | `("cat","at")` → true |
| `std.text.starts_with_any` | `(string, list(string)) -> boolean` | predicate | Some needle is a prefix | `("cat",["b","c"])` → true |
| `std.text.ends_with_any` | `(string, list(string)) -> boolean` | predicate | Some needle is a suffix | `("cat",["c"])` → false |
| `std.text.is_empty` | `(string) -> boolean` | predicate | The text has zero length | `(" ")` → false |
| `std.text.is_blank` | `(string) -> boolean` | predicate | Every character is whitespace | `("")` → true |
| `std.text.is_not_blank` | `(string) -> boolean` | predicate | Some character is not whitespace | `(" x ")` → true |
| `std.text.has_whitespace` | `(string) -> boolean` | predicate | A whitespace character occurs | `("a b")` → true |
| `std.text.has_control_characters` | `(string) -> boolean` | predicate | A control character occurs | `("\n")` → true |
| `std.text.is_ascii` | `(string) -> boolean` | predicate | All characters are ASCII | `("")` → true |
| `std.text.is_alphabetic` | `(string) -> boolean` | predicate | The text is nonempty and entirely alphabetic | `("É")` → true |
| `std.text.is_alphanumeric` | `(string) -> boolean` | predicate | The text is nonempty and entirely alphabetic or numeric | `("x2")` → true |
| `std.text.is_digits` | `(string) -> boolean` | predicate | The text is nonempty and entirely ASCII digits | `("１２")` → false |
| `std.text.is_lowercase` | `(string) -> boolean` | predicate | There is a lowercase character and no uppercase character | `("a1")` → true |
| `std.text.is_uppercase` | `(string) -> boolean` | predicate | There is an uppercase character and no lowercase character | `("123")` → false |
| `std.text.lowercase` | `(string) -> string` | transformation | Apply Unicode lowercase mappings to each scalar | `("Ä")` → `"ä"` |
| `std.text.uppercase` | `(string) -> string` | transformation | Apply Unicode uppercase mappings to each scalar | `("ß")` → `"SS"` |
| `std.text.case_fold` | `(string) -> string` | transformation | Full default Unicode case folding | `("Straße")` → `"strasse"` |
| `std.text.trim` | `(string) -> string` | transformation | Remove whitespace at both ends | `(" a ")` → `"a"` |
| `std.text.trim_start` | `(string) -> string` | transformation | Remove leading whitespace | `(" a ")` → `"a "` |
| `std.text.trim_end` | `(string) -> string` | transformation | Remove trailing whitespace | `(" a ")` → `" a"` |
| `std.text.normalize_whitespace` | `(string) -> string` | transformation | Join whitespace-separated words with single ASCII spaces | `(" a\n b ")` → `"a b"` |
| `std.text.normalize_unicode` | `(string, string) -> string` | transformation | Normalize in the named form. Only `NFC`, `NFD`, `NFKC` and `NFKD` are valid | `("e\u0301","NFC")` → `"é"` |
| `std.text.concat` | `(string, string) -> string` | transformation | Append the second string to the first | `("a","b")` → `"ab"` |
| `std.text.split` | `(string, string) -> list(string)` | transformation | Split on literal delimiters, keeping empty fields | `("a..b",".")` → `["a","","b"]` |
| `std.text.lines` | `(string) -> list(string)` | transformation | Split at LF or CRLF, omitting the final empty field after a terminator. Empty input gives no lines | `("a\r\nb\n")` → `["a","b"]` |
| `std.text.words` | `(string) -> list(string)` | transformation | Nonempty runs of non-whitespace | `(" a  b ")` → `["a","b"]` |
| `std.text.join_text` | `(list(string), string) -> string` | transformation | Insert the separator between adjacent entries. Empty list gives empty text | `(["a","b"],",")` → `"a,b"` |
| `std.text.substring` | `(string, integer, integer) -> string` | transformation | Slice by scalar offsets, excluding the end | `("a🥭z",1,2)` → `"🥭"` |
| `std.text.before` | `(string, string) -> optional(string)` | accessor | Prefix preceding the first delimiter, absent if missing | `("a:b:c",":")` → `"a"` |
| `std.text.after` | `(string, string) -> optional(string)` | accessor | Suffix following the first delimiter, absent if missing | `("a:b:c",":")` → `"b:c"` |
| `std.text.between` | `(string, string, string) -> optional(string)` | accessor | Text between the first opening delimiter and the first closing delimiter after it, absent if either is missing | `("(a)","(",")")` → `"a"` |
| `std.text.index_of` | `(string, string) -> optional(integer)` | accessor | First scalar offset of the needle, absent if missing | `("éx","x")` → `1` |
| `std.text.last_index_of` | `(string, string) -> optional(integer)` | accessor | Last scalar offset of the needle, absent if missing | `("aaa","aa")` → `1` |
| `std.text.count` | `(string, string) -> integer` | aggregation | Number of non-overlapping occurrences | `("aaa","aa")` → `1` |
| `std.text.replace` | `(string, string, string) -> string` | transformation | Replace each non-overlapping occurrence of the second string with the third | `("aaa","aa","x")` → `"xa"` |
| `std.text.replace_first` | `(string, string, string) -> string` | transformation | Replace the first occurrence only | `("aaa","a","x")` → `"xaa"` |
| `std.text.strip_prefix` | `(string, string) -> optional(string)` | accessor | Remove one matching prefix, absent on mismatch | `("abc","x")` → `absent` |
| `std.text.strip_suffix` | `(string, string) -> optional(string)` | accessor | Remove one matching suffix, absent on mismatch | `("abc","bc")` → `"a"` |
| `std.text.repeat` | `(string, integer) -> string` | transformation | Concatenate the given number of copies | `("ab",2)` → `"abab"` |
| `std.text.reverse` | `(string) -> string` | transformation | Reverse scalar order | `("aβ")` → `"βa"` |
| `std.text.truncate` | `(string, integer) -> string` | transformation | Keep at most the first n scalars | `("abc",2)` → `"ab"` |
| `std.text.pad_start` | `(string, integer, string) -> string` | transformation | Prepend copies of the single-scalar fill to reach the minimum width | `("a",3,"0")` → `"00a"` |
| `std.text.pad_end` | `(string, integer, string) -> string` | transformation | Append copies of the single-scalar fill to reach the minimum width | `("a",3,".")` → `"a.."` |
| `std.text.byte_length` | `(string) -> integer` | aggregation | UTF-8 byte count | `("é")` → `2` |
| `std.text.word_count` | `(string) -> integer` | aggregation | Length of `words` | `(" a b ")` → `2` |
| `std.text.line_count` | `(string) -> integer` | aggregation | Length of `lines` | `("a\n")` → `1` |

## regex

Use the pinned expression regex engine and the supplied flags. Full matching
anchors the entire pattern, including alternatives, at both input boundaries.
Pattern lists are tested in order until decisive. Compilation failures propagate.

Searches visit non-overlapping matches in order. Capture zero denotes the full
match. Unknown names and out-of-range groups fail. Unique capture fails on
multiple matches and yields absence on no match or a nonparticipating group.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.regex.matches` | `(string, regex) -> boolean` | predicate | The pattern matches the entire string | `("ab",/a/)` → false |
| `std.regex.search` | `(string, regex) -> boolean` | predicate | The pattern matches anywhere | `("ab",/a/)` → true |
| `std.regex.matches_once` | `(string, regex) -> boolean` | predicate | A non-overlapping search finds exactly one match | `("aaa",/aa/)` → true |
| `std.regex.matches_all` | `(string, list(regex)) -> boolean` | predicate | Every pattern matches the entire string | `("ab",[/a./,/ab/])` → true |
| `std.regex.matches_any` | `(string, list(regex)) -> boolean` | predicate | Some pattern matches the entire string | `("ab",[/a/,/b/])` → false |
| `std.regex.matches_none` | `(string, list(regex)) -> boolean` | predicate | No pattern matches the entire string | `("ab",[])` → true |
| `std.regex.find` | `(string, regex) -> optional(string)` | accessor | First matching substring, absent if none | `("abc",/b/)` → `"b"` |
| `std.regex.find_all` | `(string, regex) -> list(string)` | transformation | All matching substrings in order | `("aba",/a/)` → `["a","a"]` |
| `std.regex.count` | `(string, regex) -> integer` | aggregation | Number of matches | `("aaa",/aa/)` → `1` |
| `std.regex.regex_capture` | `(string, regex, integer) -> optional(string)` | accessor | Numbered group of the unique match | `("abc",/a(b)c/,1)` → `"b"` |
| `std.regex.capture_named` | `(string, regex, string) -> optional(string)` | accessor | Named group of the unique match | `("ab",/(?P<x>a)b/,"x")` → `"a"` |
| `std.regex.capture_all` | `(string, regex, integer) -> list(string)` | transformation | Numbered group from each match, omitting nonparticipating groups | `("ab a",/a(b)?/,1)` → `["b"]` |
| `std.regex.split` | `(string, regex) -> list(string)` | transformation | Text segments between matches, including empty segments | `("a,,b",/,/)` → `["a","","b"]` |
| `std.regex.replace` | `(string, regex, string) -> string` | transformation | Replace every match with the literal third string, without expanding captures | `("aa",/(a)/,"$1")` → `"$1$1"` |
| `std.regex.replace_first` | `(string, regex, string) -> string` | transformation | Replace just the first match with the literal third string | `("aa",/a/,"b")` → `"ba"` |
| `std.regex.escape` | `(string) -> string` | transformation | Escape regex metacharacters so the result matches the input literally | `("a.b")` → `"a\\.b"` |

## template

Scan decoded text once. Doubled braces escape literal braces. Each remaining
`{name}` must contain an HTLK identifier. Invalid slots or unmatched braces fail.
Repeated names count once. `escape_braces` bypasses slot parsing.

Argument checks require map representations and compare only keys.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.template.has_placeholder` | `(string, string) -> boolean` | predicate | The named slot occurs | `("{{x}}","x")` → false |
| `std.template.has_unresolved_placeholders` | `(string) -> boolean` | predicate | At least one slot occurs | `("{x}")` → true |
| `std.template.arguments_match` | `(string, T) -> boolean` | predicate | The second operand’s keys exactly equal the slot names. Non-map representations fail | `("{x}{x}",{"x":1})` → true |
| `std.template.placeholders` | `(string) -> list(string)` | accessor | Distinct slot names in ascending order | `("{b}{a}{b}")` → `["a","b"]` |
| `std.template.placeholder_count` | `(string) -> integer` | aggregation | Number of distinct slots | `("{a}{a}")` → `1` |
| `std.template.missing_arguments` | `(string, T) -> list(string)` | accessor | Slot names absent from the argument keys, sorted | `("{a}{b}",{"a":1})` → `["b"]` |
| `std.template.extra_arguments` | `(string, T) -> list(string)` | accessor | Argument keys absent from the slots, sorted | `("{a}",{"a":1,"b":2})` → `["b"]` |
| `std.template.escape_braces` | `(string) -> string` | transformation | Double every brace without parsing slots | `("{x}")` → `"{{x}}"` |

## json

Type tests inspect the root value. Pointers use RFC 6901: the empty pointer
selects the root. `has_pointer` returns false for a missing target. Invalid pointer syntax and other traversal errors fail.

`keys`, `values` and `merge` require objects. Edits require existing parents.
Array indices are unsigned decimal with no redundant leading zero. JSON Patch
accepts `add`, `remove`, `replace`, `test`, `move` and `copy` with RFC 6902
paths and operands. Array insertion permits the end index or `-` for append.
Removing the root, replacing a missing target, moving into a descendant and
failed structural equality tests are errors.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.json.is_valid` | `(string) -> boolean` | predicate | The text parses as HTLK JSON without duplicate keys or unsafe numbers | `("{\"a\":1,\"a\":2}")` → false |
| `std.json.is_array` | `(json) -> boolean` | predicate | The root is an array | `([])` → true |
| `std.json.is_object` | `(json) -> boolean` | predicate | The root is an object | `({})` → true |
| `std.json.is_boolean` | `(json) -> boolean` | predicate | The root is Boolean | `(false)` → true |
| `std.json.is_integer` | `(json) -> boolean` | predicate | The root has integer representation | `(1)` → true |
| `std.json.is_number` | `(json) -> boolean` | predicate | The root has integer or floating representation | `(1.5)` → true |
| `std.json.is_string` | `(json) -> boolean` | predicate | The root is text | `("1")` → true |
| `std.json.is_null` | `(json) -> boolean` | predicate | The root is null | `(null)` → true |
| `std.json.equals` | `(json, json) -> boolean` | predicate | Both values are structurally equal | `([1,2],[2,1])` → false |
| `std.json.contains` | `(json, json) -> boolean` | predicate | For two objects, each right key exists on the left and its value recursively passes this test. Otherwise require equality, including for arrays | `({"a":1,"b":2},{"a":1})` → true |
| `std.json.has_pointer` | `(json, string) -> boolean` | predicate | The pointer resolves, even to null | `({"a":null},"/a")` → true |
| `std.json.parse_json` | `(string) -> json` | conversion | Parse strict HTLK JSON. Syntax errors, duplicate keys and unsafe numbers fail | `("[1]")` → `[1]` |
| `std.json.try_parse` | `(string) -> optional(json)` | conversion | As `parse_json`, but those three errors yield absence | `("[")` → `absent` |
| `std.json.stringify` | `(json) -> string` | conversion | Serialize as canonical HTLK JSON text | `([1,2])` → `"[1,2]"` |
| `std.json.canonicalize` | `(json) -> string` | transformation | Same canonical text as `stringify` | `({"b":1,"a":2})` → `"{\"a\":2,\"b\":1}"` |
| `std.json.checked` | `(json) -> T` | conversion | Return the value unchanged if it satisfies the expected result type T, otherwise fail | `(42)` → `42 (T = integer)` |
| `std.json.type_of` | `(json) -> string` | accessor | Root representation: `object`, `array`, `integer`, `number` for float, `string`, `boolean` or `null` | `(1.5)` → `"number"` |
| `std.json.json_at` | `(json, string) -> optional(json)` | accessor | Value selected by the pointer, absent on missing target | `({"a":null},"/a")` → `null` |
| `std.json.keys` | `(json) -> list(string)` | accessor | Object keys in ascending UTF-8 order | `({"b":1,"a":2})` → `["a","b"]` |
| `std.json.values` | `(json) -> list(json)` | accessor | Object values in ascending UTF-8 key order | `({"b":1,"a":2})` → `[2,1]` |
| `std.json.size` | `(json) -> integer` | aggregation | Number of immediate array elements or object entries. Other roots fail | `([[1,2]])` → `1` |
| `std.json.depth` | `(json) -> integer` | aggregation | Maximum nested container count. Scalars have depth zero and empty containers one | `([[]])` → `2` |
| `std.json.merge` | `(json, json) -> json` | transformation | Shallow object merge, right wins for shared keys | `({"a":1},{"a":null})` → `{"a":null}` |
| `std.json.merge_patch` | `(json, json) -> json` | transformation | Non-object patch replaces the value. Object patches start from the object or `{}`, delete null-valued keys and recursively merge the rest | `({"a":1},{"a":null})` → `{}` |
| `std.json.set` | `(json, string, json) -> json` | transformation | Replace the root, insert or overwrite an object member, or replace an existing array element | `({},"/a",1)` → `{"a":1}` |
| `std.json.remove` | `(json, string) -> json` | transformation | Delete an existing non-root target, closing any array gap | `([1,2],"/0")` → `[2]` |
| `std.json.diff` | `(json, json) -> json` | transformation | Empty patch for equal inputs, otherwise one root replacement with the right value | `(1,2)` → `[{"op":"replace","path":"","value":2}]` |
| `std.json.apply_patch` | `(json, json) -> json` | transformation | Apply the supplied JSON Patch operations in order. A failed operation fails the call | `([1],[{"op":"add","path":"/-","value":2}])` → `[1,2]` |

## schema

Except for `matches_enum`, supply exact retrieval URIs of admitted schema roots.
An unknown URI reached during validation fails. List tests visit URIs in order
until decisive, counting duplicates. Field checks require object data and an
object schema and inspect only root keywords, without resolving references.
Here and below, `S` denotes an admitted URI for `{"type":"object","properties":{"a":{}},"required":["a"]}`.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.schema.is_valid` | `(json, string) -> boolean` | predicate | The instance satisfies the schema | `({"a":1},S)` → true |
| `std.schema.matches_all` | `(json, list(string)) -> boolean` | predicate | Every listed schema accepts the instance | `(null,[])` → true |
| `std.schema.matches_any` | `(json, list(string)) -> boolean` | predicate | At least one listed schema accepts it | `({},[S])` → false |
| `std.schema.matches_one` | `(json, list(string)) -> boolean` | predicate | Exactly one listed schema accepts it | `({"a":1},[S,S])` → false |
| `std.schema.matches_enum` | `(json, list(json)) -> boolean` | predicate | The instance equals a listed JSON value | `(null,[1,null])` → true |
| `std.schema.has_required_fields` | `(json, string) -> boolean` | predicate | Every name in `required` is present (default empty) | `({"a":null},S)` → true |
| `std.schema.has_extra_fields` | `(json, string) -> boolean` | predicate | Some key is absent from `properties` (default empty), even if allowed | `({"b":2},S)` → true |
| `std.schema.validate` | `(json, string) -> json` | transformation | Object with `valid` true exactly when the `errors` list is empty, and that list | `({"a":1},S)` → `{"valid":true,"errors":[]}` |
| `std.schema.errors` | `(json, string) -> list(json)` | transformation | List of validation diagnostics, each an object with `instance` and `schema` pointer strings | `({"a":1},S)` → `[]` |
| `std.schema.error_count` | `(json, string) -> integer` | aggregation | Length of `errors` | `({},S)` → `1` |
| `std.schema.invalid_paths` | `(json, string) -> list(string)` | transformation | Instance pointers from `errors` in the same order | `({},S)` → `[""]` |
| `std.schema.missing_fields` | `(json, string) -> list(string)` | transformation | Missing direct required names in schema order | `({},S)` → `["a"]` |

## time

Dates are calendar dates in year-month-day form. Instants use the pinned
RFC 3339 parser and must convert to UTC. Day tests accept a date or the UTC date
of an instant. Invalid input returns false for the five syntax tests below and
fails when a comparison or calendar operation needs it. `A` is
`"2024-03-01T00:00:00Z"`, `B` is `"2024-03-01T01:00:00+01:00"` and `C` is
`"2024-03-01T00:00:01Z"`. `is_fresh` takes the observation instant, reference
instant and maximum age in milliseconds, in that order. No test reads a clock.

Timestamp results use RFC 3339 in UTC. Unrepresentable timestamps fail.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.time.is_date` | `(string) -> boolean` | predicate | The string parses as a date | `("2024-02-29")` → true |
| `std.time.is_time` | `(string) -> boolean` | predicate | The string parses as 24-hour HH:MM:SS without offset or fraction | `("12:00")` → false |
| `std.time.is_datetime` | `(string) -> boolean` | predicate | The string parses as an instant | `(A)` → true |
| `std.time.is_rfc3339` | `(string) -> boolean` | predicate | The string parses as an instant | `(B)` → true |
| `std.time.is_iso8601` | `(string) -> boolean` | predicate | The string parses as either a date or an instant | `("12:00:00")` → false |
| `std.time.is_before` | `(string, string) -> boolean` | predicate | The first instant precedes the second | `(A,C)` → true |
| `std.time.is_after` | `(string, string) -> boolean` | predicate | The first instant follows the second | `(B,A)` → false |
| `std.time.is_same_instant` | `(string, string) -> boolean` | predicate | The instants coincide | `(A,B)` → true |
| `std.time.is_same_day` | `(string, string) -> boolean` | predicate | The calendar days agree | `(A,"2024-03-01")` → true |
| `std.time.between` | `(string, string, string) -> boolean` | predicate | The first instant lies between the second and third inclusive | `(B,A,C)` → true |
| `std.time.is_expired` | `(string, string) -> boolean` | predicate | The deadline is at or before the supplied reference instant | `(A,B)` → true |
| `std.time.is_fresh` | `(string, string, integer) -> boolean` | predicate | Reference minus observation is between zero and the supplied millisecond limit inclusive | `(A,C,1000)` → true |
| `std.time.is_weekday` | `(string) -> boolean` | predicate | The day is Monday through Friday | `("2024-03-01")` → true |
| `std.time.is_weekend` | `(string) -> boolean` | predicate | The day is Saturday or Sunday | `("2024-03-02")` → true |
| `std.time.is_leap_year` | `(integer) -> boolean` | predicate | The year is divisible by four and either not divisible by 100 or divisible by 400 | `(1900)` → false |
| `std.time.year` | `(string) -> integer` | accessor | Calendar year of the date or UTC day | `(A)` → `2024` |
| `std.time.month` | `(string) -> integer` | accessor | Calendar month from 1 to 12 | `(A)` → `3` |
| `std.time.day` | `(string) -> integer` | accessor | Day of month starting at 1 | `(A)` → `1` |
| `std.time.day_of_week` | `(string) -> integer` | accessor | Monday = 1 through Sunday = 7 | `(A)` → `5` |
| `std.time.hour` | `(string) -> integer` | accessor | UTC hour of an instant, 0–23 | `(B)` → `0` |
| `std.time.minute` | `(string) -> integer` | accessor | UTC minute of an instant | `(A)` → `0` |
| `std.time.second` | `(string) -> integer` | accessor | UTC second of an instant, excluding the fraction | `(C)` → `1` |
| `std.time.to_unix_ms` | `(string) -> integer` | conversion | Milliseconds since the Unix epoch, rounded down | `("1969-12-31T23:59:59.9995Z")` → `-1` |
| `std.time.from_unix_ms` | `(integer) -> string` | conversion | UTC instant at the signed millisecond offset from the Unix epoch | `(0)` → `"1970-01-01T00:00:00Z"` |
| `std.time.to_utc` | `(string) -> string` | transformation | Same instant expressed in UTC | `(B)` → `A` |
| `std.time.add_ms` | `(string, integer) -> string` | transformation | Add signed milliseconds to the instant | `(A,1000)` → `C` |
| `std.time.subtract_ms` | `(string, integer) -> string` | transformation | Subtract signed milliseconds from the instant | `(C,1000)` → `A` |
| `std.time.difference_ms` | `(string, string) -> integer` | transformation | First instant minus second, in whole milliseconds truncated toward zero | `(A,C)` → `-1000` |

## duration

Durations are signed millisecond counts. A day is exactly 24 hours.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.duration.is_valid` | `(string) -> boolean` | predicate | A signed decimal integer followed by `ms`, `s`, `m`, `h` or `d` converts to signed 64-bit milliseconds without overflow | `("1h30m")` → false |
| `std.duration.is_longer` | `(integer, integer) -> boolean` | predicate | The first duration exceeds the second | `(2,1)` → true |
| `std.duration.is_shorter` | `(integer, integer) -> boolean` | predicate | The first duration is less than the second | `(-1,0)` → true |
| `std.duration.within` | `(integer, integer) -> boolean` | predicate | The first duration does not exceed the second | `(5,5)` → true |
| `std.duration.parse_ms` | `(string) -> integer` | conversion | Parse the `is_valid` syntax into milliseconds, failing on invalid input | `("-2s")` → `-2000` |
| `std.duration.format_ms` | `(integer) -> string` | conversion | Decimal milliseconds followed by `ms`, without rescaling | `(1000)` → `"1000ms"` |
| `std.duration.seconds` | `(integer) -> integer` | transformation | Multiply by 1000 | `(2)` → `2000` |
| `std.duration.minutes` | `(integer) -> integer` | transformation | Multiply by 60000 | `(1)` → `60000` |
| `std.duration.hours` | `(integer) -> integer` | transformation | Multiply by 3600000 | `(1)` → `3600000` |
| `std.duration.days` | `(integer) -> integer` | transformation | Multiply by 86400000 | `(1)` → `86400000` |
| `std.duration.remaining` | `(integer, integer) -> integer` | transformation | Subtract elapsed from total with overflow checking, then clamp at zero | `(5,7)` → `0` |

## format

These tests check syntax or membership in pinned data sets. Malformed text
returns false. They do not verify external existence. `H` denotes 64 lowercase
hex digits and `D` the same string prefixed with `sha256:`.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.format.is_base64` | `(string) -> boolean` | predicate | Standard Base64 decoding succeeds with canonical padding | `("YQ==")` → true |
| `std.format.is_base64url` | `(string) -> boolean` | predicate | URL-safe Base64 decoding succeeds without padding | `("YQ==")` → false |
| `std.format.is_boolean` | `(string) -> boolean` | predicate | The text is exactly `true` or `false` | `("True")` → false |
| `std.format.is_country_code` | `(string) -> boolean` | predicate | The pinned ISO country table accepts the alpha-2 code | `("US")` → true |
| `std.format.is_currency_code` | `(string) -> boolean` | predicate | The pinned ISO currency table recognizes the code | `("EUR")` → true |
| `std.format.is_decimal` | `(string) -> boolean` | predicate | Decimal floating-point parsing, including exponent notation, yields a finite binary64 value | `("1e2")` → true |
| `std.format.is_e164` | `(string) -> boolean` | predicate | A plus sign precedes 1–15 ASCII digits starting with a nonzero digit | `("+012")` → false |
| `std.format.is_email` | `(string) -> boolean` | predicate | The pinned `email_address` parser accepts the address | `("a@example.org")` → true |
| `std.format.is_hex` | `(string) -> boolean` | predicate | One or more ASCII hex digits occur with no other characters | `("aF0")` → true |
| `std.format.is_htlk_digest` | `(string) -> boolean` | predicate | The text is a canonical HTLK SHA-256 digest | `(D)` → true |
| `std.format.is_identifier` | `(string) -> boolean` | predicate | The text is an HTLK value identifier | `("item_2")` → true |
| `std.format.is_integer` | `(string) -> boolean` | predicate | Signed decimal parsing succeeds in the 64-bit integer range | `("1.0")` → false |
| `std.format.is_json_pointer` | `(string) -> boolean` | predicate | The text is a syntactically valid JSON Pointer | `("/a~1b")` → true |
| `std.format.is_language_tag` | `(string) -> boolean` | predicate | The pinned language tag parser accepts the BCP 47 syntax | `("en-US")` → true |
| `std.format.is_media_type` | `(string) -> boolean` | predicate | The pinned MIME parser accepts the media type | `("text/plain")` → true |
| `std.format.is_semver` | `(string) -> boolean` | predicate | The text is a complete semantic version | `("1.0.0-rc.1")` → true |
| `std.format.is_sha256` | `(string) -> boolean` | predicate | There are exactly 64 ASCII hex digits, without a prefix | `(H)` → true |
| `std.format.is_slug` | `(string) -> boolean` | predicate | One or more nonempty lowercase ASCII letter/digit groups are separated by single hyphens | `("a--b")` → false |
| `std.format.is_type_identifier` | `(string) -> boolean` | predicate | An ASCII uppercase letter is followed by zero or more ASCII letters or digits | `("Item2")` → true |
| `std.format.is_ulid` | `(string) -> boolean` | predicate | There are 26 case-insensitive Crockford Base32 digits (exclude I, L, O, U), starting with 0–7 | `("01ARZ3NDEKTSV4RRFFQ69G5FAV")` → true |
| `std.format.is_uuid` | `(string) -> boolean` | predicate | The text has 8-4-4-4-12 hex digits separated by hyphens, regardless of version or variant | `("00000000-0000-0000-0000-000000000000")` → true |
| `std.format.is_uuid_v4` | `(string) -> boolean` | predicate | UUID syntax holds, group three starts with 4 and group four with 8, 9, A or B ignoring case | `("00000000-0000-4000-8000-000000000000")` → true |
| `std.format.is_uuid_v7` | `(string) -> boolean` | predicate | The same variant check holds with version digit 7 | `("00000000-0000-7000-8000-000000000000")` → true |

## version

Use SemVer 2.0.0 precedence, ignoring build metadata. The pinned `semver`
parser requires complete versions. Except in `is_valid`, invalid versions or
requirements fail when parsed.

Numeric component access fails if the component does not fit a signed integer.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.version.is_valid` | `(string) -> boolean` | predicate | The version parses | `("1.0")` → false |
| `std.version.equals` | `(string, string) -> boolean` | predicate | The versions have equal precedence | `("1.0.0+a","1.0.0+b")` → true |
| `std.version.greater_than` | `(string, string) -> boolean` | predicate | The first version has higher precedence | `("1.0.0","1.0.0-rc")` → true |
| `std.version.less_than` | `(string, string) -> boolean` | predicate | The first version has lower precedence | `("1.2.0","1.10.0")` → true |
| `std.version.at_least` | `(string, string) -> boolean` | predicate | The first version meets or exceeds the minimum | `("1.0.0","1.0.0")` → true |
| `std.version.at_most` | `(string, string) -> boolean` | predicate | The first version does not exceed the maximum | `("2.0.0","1.0.0")` → false |
| `std.version.between` | `(string, string, string) -> boolean` | predicate | The first version lies between the second and third inclusive | `("1.2.0","1.0.0","1.2.0")` → true |
| `std.version.satisfies` | `(string, string) -> boolean` | predicate | The version matches the second argument as a Cargo-style `VersionReq`, including its prerelease rules | `("1.4.0","^1.2")` → true |
| `std.version.is_prerelease` | `(string) -> boolean` | predicate | The prerelease component is nonempty | `("2.0.0-alpha")` → true |
| `std.version.is_stable` | `(string) -> boolean` | predicate | There is no prerelease component | `("0.1.0")` → true |
| `std.version.compare` | `(string, string) -> integer` | accessor | −1, 0 or 1 for lower, equal or higher precedence | `("1.0.0+a","1.0.0+b")` → `0` |
| `std.version.major` | `(string) -> integer` | accessor | Major version component | `("2.3.4")` → `2` |
| `std.version.minor` | `(string) -> integer` | accessor | Minor version component | `("2.3.4")` → `3` |
| `std.version.patch` | `(string) -> integer` | accessor | Patch version component | `("2.3.4")` → `4` |
| `std.version.prerelease` | `(string) -> optional(string)` | accessor | Prerelease text without the leading hyphen, absent if missing | `("1.0.0-rc.1")` → `"rc.1"` |
| `std.version.build` | `(string) -> optional(string)` | accessor | Build metadata without the leading plus sign, absent if missing | `("1.0.0+abc")` → `"abc"` |

## uri

Use RFC 3986 URI references. The first three tests return false on invalid
syntax. Other tests require valid references, including relative ones.
Scheme and host comparisons ignore ASCII case. Reading a nonempty port outside
0–65535 fails. `U` is `"https://Example.org/a"` and `V` is `"https://example.org:443/b"`.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.uri.is_valid` | `(string) -> boolean` | predicate | The input parses as a URI with a scheme | `("/a")` → false |
| `std.uri.is_absolute` | `(string) -> boolean` | predicate | The input parses as a URI with a scheme | `("urn:x")` → true |
| `std.uri.is_relative` | `(string) -> boolean` | predicate | The input parses as a reference without a scheme | `("//example.org")` → true |
| `std.uri.is_http` | `(string) -> boolean` | predicate | The scheme is HTTP | `(U)` → false |
| `std.uri.is_https` | `(string) -> boolean` | predicate | The scheme is HTTPS | `(U)` → true |
| `std.uri.has_scheme` | `(string, string) -> boolean` | predicate | The scheme matches the supplied name | `(U,"HTTPS")` → true |
| `std.uri.has_host` | `(string, string) -> boolean` | predicate | A nonempty host matches the supplied host | `(U,"example.org")` → true |
| `std.uri.has_port` | `(string, integer) -> boolean` | predicate | An explicit nonempty port equals the supplied number | `(U,443)` → false |
| `std.uri.has_query` | `(string) -> boolean` | predicate | A query component exists, even if empty | `("/a?")` → true |
| `std.uri.has_fragment` | `(string) -> boolean` | predicate | A fragment exists, even if empty | `("/a#")` → true |
| `std.uri.has_credentials` | `(string) -> boolean` | predicate | The authority contains user information | `("//u@example.org")` → true |
| `std.uri.same_origin` | `(string, string) -> boolean` | predicate | Both have a scheme and nonempty host and agree on scheme, host and port, defaulting HTTP to 80 and HTTPS to 443 | `(U,V)` → true |
| `std.uri.scheme` | `(string) -> string` | accessor | Lowercase scheme, failing if absent | `(U)` → `"https"` |
| `std.uri.host` | `(string) -> optional(string)` | accessor | Nonempty host with original spelling, absent otherwise | `(U)` → `"Example.org"` |
| `std.uri.port` | `(string) -> optional(integer)` | accessor | Numeric explicit port, absent for omitted or empty port | `(V)` → `443` |
| `std.uri.path` | `(string) -> string` | accessor | Raw path without query or fragment | `(U)` → `"/a"` |
| `std.uri.query` | `(string) -> optional(string)` | accessor | Raw text after `?` before any fragment, absent if omitted | `("/a?")` → `""` |
| `std.uri.fragment` | `(string) -> optional(string)` | accessor | Raw fragment without `#`, absent if omitted | `("/a#b")` → `"b"` |
| `std.uri.query_param` | `(string, string) -> optional(string)` | accessor | Scan `&`-separated query fields, splitting at the first `=`. Return the first matching decoded key’s decoded value, empty for a bare key, absent on miss | `("/?a=x%20y&a=z","a")` → `"x y"` |
| `std.uri.normalize` | `(string) -> string` | transformation | Normalize a URI with a scheme using the pinned RFC 3986 normalizer | `("HTTP://EXAMPLE.ORG/a/../b")` → `"http://example.org/b"` |
| `std.uri.resolve` | `(string, string) -> string` | transformation | Resolve the second reference against the first URI, ignoring the base fragment | `("https://example.org/a/b","c")` → `"https://example.org/a/c"` |
| `std.uri.percent_encode` | `(string) -> string` | transformation | Escape UTF-8 bytes with uppercase percent pairs except ASCII letters, digits and `-._~` | `("a b")` → `"a%20b"` |
| `std.uri.percent_decode` | `(string) -> string` | transformation | Decode percent pairs as UTF-8. Preserve `+` and fail on malformed escapes or invalid UTF-8 | `("a+b%20c")` → `"a+b c"` |

## net

Use IP literals without ports or zone IDs. CIDR adds a slash and a decimal
prefix length from zero to the address width. Host bits may be set. Address
classification and `in_cidr` fail on malformed operands. Syntax tests return
false. Hostnames allow one trailing dot. Without it the limit is 253 bytes,
with 1–63 ASCII letters, digits or hyphens per label and no edge hyphens.
No test resolves names.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.net.is_ip` | `(string) -> boolean` | predicate | An IPv4 or IPv6 literal parses | `("::1")` → true |
| `std.net.is_ipv4` | `(string) -> boolean` | predicate | An IPv4 literal parses | `("127.0.0.1")` → true |
| `std.net.is_ipv6` | `(string) -> boolean` | predicate | An IPv6 literal parses | `("[::1]")` → false |
| `std.net.is_cidr` | `(string) -> boolean` | predicate | The text parses as CIDR | `("10.0.0.1/33")` → false |
| `std.net.in_cidr` | `(string, string) -> boolean` | predicate | The address and network have the same family and agree on all prefix bits | `("::1","::/0")` → true |
| `std.net.is_private` | `(string) -> boolean` | predicate | The address is RFC 1918 IPv4 or IPv6 unique local | `("fc00::1")` → true |
| `std.net.is_link_local` | `(string) -> boolean` | predicate | The address is in 169.254.0.0/16 or fe80::/10 | `("fe80::1")` → true |
| `std.net.is_loopback` | `(string) -> boolean` | predicate | The address is in 127.0.0.0/8 or equals ::1 | `("127.0.0.2")` → true |
| `std.net.is_multicast` | `(string) -> boolean` | predicate | The address is in 224.0.0.0/4 or ff00::/8 | `("ff02::1")` → true |
| `std.net.is_unspecified` | `(string) -> boolean` | predicate | All address bits are zero | `("0.0.0.0")` → true |
| `std.net.is_port` | `(integer) -> boolean` | predicate | The integer is in 1–65535 inclusive | `(0)` → false |
| `std.net.is_hostname` | `(string) -> boolean` | predicate | The hostname rules hold | `("localhost")` → true |
| `std.net.is_domain` | `(string) -> boolean` | predicate | The hostname has multiple labels and the original input does not parse as an IP | `("127.0.0.1")` → false |
| `std.net.is_subdomain` | `(string, string) -> boolean` | predicate | Both are hostnames and the first ends in a dot plus the second after removing trailing dots and ignoring ASCII case | `("a.Example.org.","example.org")` → true |
| `std.net.normalize_ip` | `(string) -> string` | transformation | Parse an IP literal and render its standard compact spelling. Invalid addresses fail | `("0:0:0:0:0:0:0:1")` → `"::1"` |

## path

Paths are lexical, with `/` as the only separator. Normalization removes empty
and `.` components, cancels `..` against a previous ordinary component and discards
attempts to climb above `/`. Keep leading relative `..` and use `.` for an empty
relative result. No filesystem lookup occurs.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.path.is_absolute` | `(string) -> boolean` | predicate | The path starts with `/` | `("/a")` → true |
| `std.path.is_relative` | `(string) -> boolean` | predicate | The path does not start with `/` | `("")` → true |
| `std.path.has_parent_reference` | `(string) -> boolean` | predicate | A raw component equals `..` | `("a/../b")` → true |
| `std.path.has_extension` | `(string, string) -> boolean` | predicate | After trimming trailing slashes the basename has a nonempty stem before its last dot and the suffix equals the second argument. Exclude `..` | `(".env","env")` → false |
| `std.path.is_normalized` | `(string) -> boolean` | predicate | Normalization leaves the spelling unchanged | `("a//b")` → false |
| `std.path.is_within` | `(string, string) -> boolean` | predicate | After normalization the path equals the root or descends from it by whole components. Root `.` includes relative paths without leading `..` | `("/rooted","/root")` → false |
| `std.path.matches_glob` | `(string, string) -> boolean` | predicate | The entire raw path matches the pattern: `?` matches one non-slash, `*` any run excluding slash, `**` any run including slashes, other characters literal | `("a/b","**")` → true |
| `std.path.basename` | `(string) -> string` | accessor | Final component after trimming trailing slashes, empty for root | `("/a/b/")` → `"b"` |
| `std.path.dirname` | `(string) -> string` | accessor | Prefix before the final component after trimming trailing slashes. Use `/` for root or `.` for a bare relative name | `("/a/b/")` → `"/a"` |
| `std.path.extension` | `(string) -> optional(string)` | accessor | Last suffix without the dot under `has_extension` rules, absent if missing | `("a.tar.gz")` → `"gz"` |
| `std.path.stem` | `(string) -> string` | accessor | Basename without its last extension and separator, or entire basename if none | `(".env")` → `".env"` |
| `std.path.components` | `(string) -> list(string)` | accessor | Nonempty components without normalization | `("/a//../b")` → `["a","..","b"]` |
| `std.path.normalize` | `(string) -> string` | transformation | Normalized lexical spelling | `("a/./b/..")` → `"a"` |
| `std.path.join` | `(string, string) -> string` | transformation | Join with `/` then normalize. Absolute second paths replace the first and an empty first path adds no separator | `("/a","../b")` → `"/b"` |

## encoding

Inspect the complete byte sequence without replacement.

Malformed encoded input fails. No decoder substitutes replacement characters.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.encoding.is_utf8` | `(bytes) -> boolean` | predicate | The bytes decode as UTF-8 | `(0xFF)` → false |
| `std.encoding.base64_encode` | `(bytes) -> string` | conversion | Standard Base64 with required padding | `(0x61)` → `"YQ=="` |
| `std.encoding.base64_decode` | `(string) -> bytes` | conversion | Decode canonical padded standard Base64 | `("YQ==")` → `0x61` |
| `std.encoding.base64url_encode` | `(bytes) -> string` | conversion | URL-safe Base64 without padding | `(0xFF)` → `"_w"` |
| `std.encoding.base64url_decode` | `(string) -> bytes` | conversion | Decode unpadded URL-safe Base64 | `("_w")` → `0xFF` |
| `std.encoding.hex_encode` | `(bytes) -> string` | conversion | Two lowercase hex digits per byte | `(0x0AFF)` → `"0aff"` |
| `std.encoding.hex_decode` | `(string) -> bytes` | conversion | Decode pairs of ASCII hex digits in either case. Odd length fails | `("0aFF")` → `0x0AFF` |
| `std.encoding.utf8_encode` | `(string) -> bytes` | conversion | UTF-8 bytes of the text | `("é")` → `0xC3A9` |
| `std.encoding.utf8_decode` | `(bytes) -> string` | conversion | Decode the complete UTF-8 sequence | `(0xC3A9)` → `"é"` |
| `std.encoding.url_encode` | `(string) -> string` | conversion | Same UTF-8 percent encoding as `std.uri.percent_encode` | `("a+b")` → `"a%2Bb"` |
| `std.encoding.url_decode` | `(string) -> string` | conversion | Same strict decoding as `std.uri.percent_decode`, preserving literal plus signs | `("a+b")` → `"a+b"` |
| `std.encoding.json_escape` | `(string) -> string` | conversion | Canonical JSON string spelling without enclosing quotes | `("a\nb")` → `"a\\nb"` |
| `std.encoding.json_unescape` | `(string) -> string` | conversion | Decode the input as the interior of a JSON string | `("a\\nb")` → `"a\nb"` |

## bytes

Use exact octets. The empty sequence is a substring, prefix and suffix of
every sequence.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.bytes.is_empty` | `(bytes) -> boolean` | predicate | The sequence contains zero bytes | `(0x00)` → false |
| `std.bytes.equals` | `(bytes, bytes) -> boolean` | predicate | Length and every byte agree | `(0xAB,0xAB)` → true |
| `std.bytes.contains` | `(bytes, bytes) -> boolean` | predicate | The second sequence occurs contiguously in the first | `(0xABCD,0xCD)` → true |
| `std.bytes.starts_with` | `(bytes, bytes) -> boolean` | predicate | The second sequence is a prefix | `(0xABCD,0xAB)` → true |
| `std.bytes.ends_with` | `(bytes, bytes) -> boolean` | predicate | The second sequence is a suffix | `(0xABCD,0xAB)` → false |
| `std.bytes.get` | `(bytes, integer) -> optional(integer)` | accessor | Unsigned octet at the byte index, absent past the end | `(0xFF,0)` → `255` |
| `std.bytes.slice` | `(bytes, integer, integer) -> bytes` | transformation | Byte slice from start up to but excluding end | `(0xABCD,1,2)` → `0xCD` |
| `std.bytes.concat` | `(bytes, bytes) -> bytes` | transformation | Append the second sequence to the first | `(0xAB,0xCD)` → `0xABCD` |
| `std.bytes.index_of` | `(bytes, bytes) -> optional(integer)` | accessor | First matching byte offset, zero for an empty needle, absent on miss | `(0xABCD,0xCD)` → `1` |
| `std.bytes.to_list` | `(bytes) -> list(integer)` | conversion | List the octets as unsigned integers | `(0x00FF)` → `[0,255]` |
| `std.bytes.from_list` | `(list(integer)) -> bytes` | conversion | Pack integers in order. Any value outside 0–255 fails | `([0,255])` → `0x00FF` |

## digest

Canonical strings contain `sha256:` or `sha512:` followed by exactly 64 or
128 lowercase hex digits respectively. Matching compares the complete string.
`D256` and `D512` denote the corresponding canonical digests of the byte `0x00`.

`H256` is the 64-digit hex suffix of `D256`.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.digest.is_valid` | `(string) -> boolean` | predicate | The string has either canonical form | `(D512)` → true |
| `std.digest.matches_sha256` | `(bytes, string) -> boolean` | predicate | The SHA-256 digest of the bytes equals the given string | `(0x00,D256)` → true |
| `std.digest.matches_sha512` | `(bytes, string) -> boolean` | predicate | The SHA-512 digest of the bytes equals the given string | `(0x00,D256)` → false |
| `std.digest.algorithm` | `(string) -> string` | accessor | Algorithm name before the colon. Malformed digests fail | `(D256)` → `"sha256"` |
| `std.digest.hex` | `(string) -> string` | accessor | Hex digits following the colon. Malformed digests fail | `(D256)` → `H256` |
| `std.digest.sha256` | `(bytes) -> string` | transformation | Canonical SHA-256 digest of the bytes | `(0x00)` → `D256` |
| `std.digest.sha512` | `(bytes) -> string` | transformation | Canonical SHA-512 digest of the bytes | `(0x00)` → `D512` |
| `std.digest.sha256_text` | `(string) -> string` | transformation | Canonical SHA-256 digest of the UTF-8 text | `("\u0000")` → `D256` |
| `std.digest.sha256_json` | `(json) -> string` | transformation | Canonical SHA-256 digest of canonical JSON bytes | `(null)` → `std.digest.sha256_text("null")` |

## execution

Only supplied terminal statuses count. These tests do not wait for nodes,
inspect scheduling or treat cancellation and skipping as failure.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.execution.succeeded` | `(enum(cancelled, failed, skipped, succeeded)) -> boolean` | predicate | The status is `succeeded` | `("succeeded")` → true |
| `std.execution.failed` | `(enum(cancelled, failed, skipped, succeeded)) -> boolean` | predicate | The status is `failed` | `("cancelled")` → false |
| `std.execution.skipped` | `(enum(cancelled, failed, skipped, succeeded)) -> boolean` | predicate | The status is `skipped` | `("skipped")` → true |
| `std.execution.cancelled` | `(enum(cancelled, failed, skipped, succeeded)) -> boolean` | predicate | The status is `cancelled` | `("cancelled")` → true |
| `std.execution.all_succeeded` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate | Every status is `succeeded` | `([])` → true |
| `std.execution.all_failed` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate | Every status is `failed` | `(["failed","skipped"])` → false |
| `std.execution.any_succeeded` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate | Some status is `succeeded` | `([])` → false |
| `std.execution.any_failed` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate | Some status is `failed` | `(["failed","cancelled"])` → true |
| `std.execution.none_failed` | `(list(enum(cancelled, failed, skipped, succeeded))) -> boolean` | predicate | No status is `failed` | `(["skipped"])` → true |
| `std.execution.quorum` | `(list(enum(cancelled, failed, skipped, succeeded)), integer) -> boolean` | predicate | The success count reaches the threshold. A negative threshold fails | `([],0)` → true |
| `std.execution.success_count` | `(list(enum(cancelled, failed, skipped, succeeded))) -> integer` | aggregation | Number of `succeeded` statuses | `(["succeeded","skipped"])` → `1` |
| `std.execution.failure_count` | `(list(enum(cancelled, failed, skipped, succeeded))) -> integer` | aggregation | Number of `failed` statuses | `(["cancelled","skipped"])` → `0` |
| `std.execution.success_ratio` | `(list(enum(cancelled, failed, skipped, succeeded))) -> optional(float)` | aggregation | Success count divided by the total status count, absent for an empty list | `(["succeeded","skipped"])` → `0.5` |

## errors

`htlk.error` inspects graph-visible errors. Every predicate returns false for null.
Codes match exactly except for explicit prefix tests. Classifications can overlap
and confer no retry authority. `E(code)` denotes an error with the indicated
code and message `"request expired"`.

`category` returns `none` for null. Otherwise use the timeout, validation and
contract code sets below, then `expression` for exactly `E_EXPRESSION` or
`E_EXPRESSION_ABSENT`, then the limit and authorization sets, then `mcp` for
remaining `MCP_` codes, else `other`. Thus `E_EXPRESSION_LIMIT` is `limit`.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.errors.exists` | `(union(null, Error)) -> boolean` | predicate | The error is non-null | `(null)` → false |
| `std.errors.has_code` | `(union(null, Error), string) -> boolean` | predicate | The code equals the supplied string | `(E("E_INPUT"),"E_INPUT")` → true |
| `std.errors.has_any_code` | `(union(null, Error), list(string)) -> boolean` | predicate | The code occurs in the list | `(E("E_INPUT"),[])` → false |
| `std.errors.has_prefix` | `(union(null, Error), string) -> boolean` | predicate | The code starts with the supplied prefix | `(E("E_INPUT"),"E_")` → true |
| `std.errors.message_contains` | `(union(null, Error), string) -> boolean` | predicate | The message contains the literal substring | `(E("E_TIMEOUT"),"exp")` → true |
| `std.errors.message_matches` | `(union(null, Error), regex) -> boolean` | predicate | Regex search finds a match in the message | `(E("E_TIMEOUT"),/expired$/)` → true |
| `std.errors.is_timeout` | `(union(null, Error)) -> boolean` | predicate | Code is `MCP_TIMEOUT`, `E_TIMEOUT` or `E_WAIT_EXPIRED` | `(E("MCP_TIMEOUT"))` → true |
| `std.errors.is_validation_error` | `(union(null, Error)) -> boolean` | predicate | Code is `E_INPUT`, `E_OUTPUT_SCHEMA`, `MCP_APPLICATION_SCHEMA` or `MCP_INFERRED_SCHEMA` | `(E("E_INPUT"))` → true |
| `std.errors.is_contract_error` | `(union(null, Error)) -> boolean` | predicate | Code is `E_PRECONDITIONS`, `E_POSTCONDITIONS` or `MCP_DECLARED_CONTRACT` | `(E("E_POSTCONDITIONS"))` → true |
| `std.errors.is_expression_error` | `(union(null, Error)) -> boolean` | predicate | Code starts with `E_EXPRESSION` | `(E("E_EXPRESSION_LIMIT"))` → true |
| `std.errors.is_limit_error` | `(union(null, Error)) -> boolean` | predicate | Code is `E_LOOP_LIMIT`, `E_BUDGET` or `E_EXPRESSION_LIMIT` | `(E("E_EXPRESSION_LIMIT"))` → true |
| `std.errors.is_authorization_error` | `(union(null, Error)) -> boolean` | predicate | Code is `E_POLICY` or `E_APPROVAL_DENIED` | `(E("E_POLICY"))` → true |
| `std.errors.is_mcp_error` | `(union(null, Error)) -> boolean` | predicate | Code starts with `MCP_` | `(E("MCP_TIMEOUT"))` → true |
| `std.errors.category` | `(union(null, Error)) -> string` | accessor | Single category assigned by the priority rules above | `(E("MCP_TIMEOUT"))` → `"timeout"` |

## content

`htlk.mcp-content` version 2 tests original `protocol_result.content` block
types separately from extraction and selection. See the [MCP result model](mcp-spec.md).
In both MCP tables, `M` denotes a successful result with one text block, no
`structuredContent`, one selected text candidate with data `{"a":1}`, and all
assessments `not_configured`.

`X` denotes the text of that block, `K` the candidate record, `I` its ID
and `Vₘ` the validation object. Pointer lookups skip resolution if the source
field is absent. Otherwise the [JSON pointer rules](#json) apply.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.content.has_content` | `(McpToolResult) -> boolean` | predicate | The block list is nonempty | `(M)` → true |
| `std.content.has_text` | `(McpToolResult) -> boolean` | predicate | Some block has type `text`, even for empty text | `(M)` → true |
| `std.content.has_audio` | `(McpToolResult) -> boolean` | predicate | Some block has type `audio` | `(M)` → false |
| `std.content.has_image` | `(McpToolResult) -> boolean` | predicate | Some block has type `image` | `(M)` → false |
| `std.content.has_resource` | `(McpToolResult) -> boolean` | predicate | Some block has type `resource` | `(M)` → false |
| `std.content.has_resource_link` | `(McpToolResult) -> boolean` | predicate | Some block has type `resource_link` | `(M)` → false |
| `std.content.has_kind` | `(McpToolResult, string) -> boolean` | predicate | Some block type equals the supplied string | `(M,"text")` → true |
| `std.content.has_structured_content` | `(McpToolResult) -> boolean` | predicate | The original protocol result contains `structuredContent` | `(M)` → false |
| `std.content.has_candidates` | `(McpToolResult) -> boolean` | predicate | The extraction candidate list is nonempty | `(M)` → true |
| `std.content.has_data` | `(McpToolResult) -> boolean` | predicate | The envelope contains `data`, even if null | `(M)` → true |
| `std.content.text_contains` | `(string, string) -> boolean` | predicate | The first string contains the second as a literal substring | `("report","port")` → true |
| `std.content.content_count` | `(McpToolResult) -> integer` | aggregation | Number of original content blocks | `(M)` → `1` |
| `std.content.content_kinds` | `(McpToolResult) -> list(string)` | accessor | Block type strings in order, retaining repetitions | `(M)` → `["text"]` |
| `std.content.text_count` | `(McpToolResult) -> integer` | aggregation | Number of text blocks | `(M)` → `1` |
| `std.content.text_blocks` | `(McpToolResult) -> list(string)` | accessor | Text strings of text blocks in order | `(M)` → `[X]` |
| `std.content.first_text` | `(McpToolResult) -> optional(string)` | accessor | First text string, absent if none | `(M)` → `X` |
| `std.content.last_text` | `(McpToolResult) -> optional(string)` | accessor | Last text string, absent if none | `(M)` → `X` |
| `std.content.text_at` | `(McpToolResult, integer) -> optional(string)` | accessor | String at the index among text blocks only, absent past the end | `(M,1)` → `absent` |
| `std.content.joined_text` | `(McpToolResult, string) -> string` | transformation | Join text block strings with the separator, empty if none | `(M,",")` → `X` |
| `std.content.join_text` | `(list(string), string) -> string` | transformation | Join supplied strings with the separator between entries | `(["a","b"],"-")` → `"a-b"` |
| `std.content.resource_uris` | `(McpToolResult) -> list(string)` | accessor | Present `uri` values in block order, reading inside embedded resources | `(M)` → `[]` |
| `std.content.media_types` | `(McpToolResult) -> list(string)` | accessor | Present `mimeType` values in block order, reading inside embedded resources | `(M)` → `[]` |
| `std.content.structured_content` | `(McpToolResult) -> optional(json)` | accessor | Original `structuredContent` if present | `(M)` → `absent` |
| `std.content.structured_at` | `(McpToolResult, string) -> optional(json)` | accessor | JSON Pointer into original structured content, absent for missing content or target | `(M,"/a")` → `absent` |
| `std.content.data` | `(McpToolResult) -> optional(json)` | accessor | Selected envelope data if present | `(M)` → `{"a":1}` |
| `std.content.data_at` | `(McpToolResult, string) -> optional(json)` | accessor | JSON Pointer into data, absent for missing data or target | `(M,"/a")` → `1` |
| `std.content.candidate_count` | `(McpToolResult) -> integer` | aggregation | Number of extraction candidates | `(M)` → `1` |
| `std.content.candidates` | `(McpToolResult) -> list(json)` | accessor | Complete candidate records in extraction order | `(M)` → `[K]` |
| `std.content.select_candidate` | `(McpToolResult, string) -> optional(json)` | accessor | Candidate value for the supplied exact ID, absent on miss. Does not change selection | `(M,I)` → `{"a":1}` |
| `std.content.validation` | `(McpToolResult) -> json` | accessor | Recorded validation object | `(M)` → `Vₘ` |
| `std.content.parse_json` | `(string) -> json` | conversion | Parse strict HTLK JSON as in `std.json.parse_json` | `("[1]")` → `[1]` |
| `std.content.json_at` | `(json, string) -> optional(json)` | accessor | Same pointer and absence rules as `std.json.json_at` | `([1],"/0")` → `1` |
| `std.content.checked` | `(json) -> T` | conversion | Validate against the expected result type without coercion as in `std.json.checked` | `(1)` → `1 (T = integer)` |
| `std.content.regex_capture` | `(string, regex, integer) -> optional(string)` | accessor | Unique numbered capture as in `std.regex.regex_capture` | `("abc",/a(b)c/,1)` → `"b"` |

## validation

`htlk.mcp-validation` reads the recorded envelope. Source tests resolve the
selected ID against the candidates. No selection gives false and a dangling ID
fails. Among the selected candidate’s sources, `structured_content` takes
precedence over `text`. Recovered data cannot establish declared compliance.
Data tests return false without data, before pointer or schema lookup.

| Function | Signature | Class | Result or truth condition | Example arguments → result |
|---|---|---|---|---|
| `std.validation.is_tool_error` | `(McpToolResult) -> boolean` | predicate | Protocol `isError` is true | `(M)` → false |
| `std.validation.has_declared_schema` | `(McpToolResult) -> boolean` | predicate | Declared assessment status differs from `not_configured`, including `missing` | `(M)` → false |
| `std.validation.declared_schema_valid` | `(McpToolResult) -> boolean` | predicate | Declared status is `valid` | `(M)` → false |
| `std.validation.declared_schema_invalid` | `(McpToolResult) -> boolean` | predicate | Declared status is `invalid`, excluding `missing` | `(M)` → false |
| `std.validation.has_validation_errors` | `(McpToolResult) -> boolean` | predicate | Any assessment status is `missing` or `invalid` | `(M)` → false |
| `std.validation.has_selected_candidate` | `(McpToolResult) -> boolean` | predicate | Extraction contains `selected_candidate_id` | `(M)` → true |
| `std.validation.has_multiple_candidates` | `(McpToolResult) -> boolean` | predicate | There is more than one candidate | `(M)` → false |
| `std.validation.has_unique_candidate` | `(McpToolResult) -> boolean` | predicate | There is exactly one candidate, regardless of selection | `(M)` → true |
| `std.validation.is_ambiguous` | `(McpToolResult) -> boolean` | predicate | Extraction status is `ambiguous`, regardless of count alone | `(M)` → false |
| `std.validation.is_structured_source` | `(McpToolResult) -> boolean` | predicate | The selected origin is `structured_content` | `(M)` → false |
| `std.validation.is_text_source` | `(McpToolResult) -> boolean` | predicate | The selected origin is `text` | `(M)` → true |
| `std.validation.is_recovered` | `(McpToolResult) -> boolean` | predicate | The selected origin is `text` | `(M)` → true |
| `std.validation.has_required_data` | `(McpToolResult, list(string)) -> boolean` | predicate | Data exists and all JSON pointers resolve against it, stopping at the first missing target | `(M,["/a"])` → true |
| `std.validation.data_matches_schema` | `(McpToolResult, string) -> boolean` | predicate | Data exists and satisfies the admitted schema at the supplied URI | `(M,S)` → true |
| `std.validation.selected_candidate_id` | `(McpToolResult) -> optional(string)` | accessor | Recorded selected ID if present | `(M)` → `I` |
| `std.validation.selection_source` | `(McpToolResult) -> optional(string)` | accessor | Selected origin after applying the precedence above, absent if neither origin applies | `(M)` → `"text"` |
| `std.validation.validation_errors` | `(McpToolResult) -> list(json)` | accessor | Assessment objects with `missing` or `invalid` status in envelope map traversal order | `(M)` → `[]` |
| `std.validation.validation_error_count` | `(McpToolResult) -> integer` | aggregation | Length of `validation_errors` | `(M)` → `0` |
