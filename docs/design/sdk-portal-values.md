# Portal values

Accepted. Ships in 0.6.0.

Keep every JSON number's spelling in portal user info and tag quotas, from
response decoding through SDK JSON serialization and unqueried CLI JSON. Use the
[baseline portal contract][baseline] for the rest. Quota list rows use the
baseline's `float64` decoding and formatting.

## Approaches

| Approach                                                               | Trade-off                                                                                                                                              |
| ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| A public `RawValue` per number with a number-only CLI adapter (chosen) | Reuses the exact JSON serializer and keeps the dynamic map visible to redaction. A greennode marker scopes the adapter to portal numbers.              |
| Emit serde_json's private `Number` token from the SDK                  | Works with the current CLI renderer, but ties both serializers to a private protocol. A token rename can turn an SDK number into an ordinary object.   |
| Give portal a separate CLI projection with its own number serializer   | Removes the portal CLI's dependency on the `RawValue` token, but duplicates the tree traversal and projection policy. SDK JSON still needs `RawValue`. |

`serde_json::Number` and `serde_json::Value` rebuild number text when they parse
it. For example, serde_json 1.0.157 parses `1E02` as `1e+02` and `1e5` as
`1e+5`. `RawValue` preserves the exact validated fragment through its [public
API][raw-value]. The SDK uses that API with its existing `raw_value` feature.

## Public model

- `portal::UserInfo::fields` is `BTreeMap<String, PortalValue>`. `Quota` and
  `TagQuota` remain aliases of `UserInfo`. `UserInfo` retains `Clone`,
  `PartialEq`, `Default` (an empty map), `Serialize`, and its existing JSON
  object `Deserialize` implementation.
- `portal::PortalValue` has `Null`, `Bool(bool)`, `String(String)`,
  `Number(PortalNumber)`, `Array(Vec<PortalValue>)`, and
  `Object(BTreeMap<String, PortalValue>)` variants. It derives `Clone`,
  `PartialEq`, and `Default` (`Null`). Callers can use the variants directly or
  use `as_str() -> Option<&str>` and `as_number() -> Option<&PortalNumber>`.
- `portal::PortalNumber` privately owns a `Box<RawValue>` restricted to one JSON
  number without surrounding whitespace. It derives `Clone` and compares the
  exact spelling for `PartialEq`, so `1.50` and `1.5` differ. `as_str()` returns
  that spelling. `as_f64() -> Option<f64>` rounds as a binary64, keeps negative
  zero, and returns `None` if conversion overflows. Underflow can round to zero.
  Keep number construction inside the portal module. A number has no public
  constructor, conversion trait, `Deserialize`, or `Default`.
- Give all three types opaque `Debug` implementations that show the type name
  and `[REDACTED]`. `PortalValue` and `PortalNumber` support the JSON
  `Serialize` projection below. Field access and pattern matching expose account
  data to the caller deliberately.

## Reserved JSON key at intake

Apply the [architecture rule][differences] before parsing, sorting, or filtering
members. serde_json 1.0.157 rejects the reserved name when it is an object's
first key during `RawValue` capture. Treat it as malformed JSON in every key
position, including positions that become first only after sorting.

Extend the crate-private `go_json` scanner with a reserved-key check. Reuse its
object-key state and string escape scanner to compare each complete decoded key
with `$serde_json::private::RawValue`. Compare case-sensitively, including `\u`
escapes. Keep the scan iterative, linear in input bytes, and bounded by its
existing stack cap and the intake's byte or work budget. Compare against the
fixed ASCII key without allocating decoded key strings. Scan every JSON value
reached before the first syntax error. Skip an optional leading UTF-8 BOM after
initial whitespace for this scan. Once found, a reserved key makes the whole
input malformed for every consumer, even if a later byte fails syntax. Apply the
same scan to responses and CLI and SDK input documents. Each consumer then
applies its existing framing, normalization, syntax, and shape rules to the
original bytes if the scan found no reserved key. Expose the check to the CLI
through a hidden SDK module using the `go_case` export pattern.

| Intake                                                                          | Where to apply the check                                                                                                                                                                                                                                                   |
| ------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Product JSON responses, including errors and discarded acknowledgements         | Feed the reserved-key check into the existing malformed-body handling in the shared sender. See the product response rule below, including discovery, catalogue, and 404 bodies. Opaque `Auth::None` routes such as `cdn.ListIPRanges` keep their own codecs.              |
| Service-account and IAM token replies                                           | In their common `wire/strict_json.rs` validation, before the token decoders capture any raw fields. Keep each exchange's malformed-token diagnostic and auth failure identity.                                                                                             |
| Embedded JSON documents                                                         | Apply the existing malformed-inner-document fallback when decoding a string as JSON. CDN analytics counts and notification channel headers use their own codecs below. Bucket policy reads project the returned text through the existing string rules.                    |
| CLI `--cli-input-json`, inline and `file://`                                    | In `cli/input.rs` after `document_text` and before the first capture, operation-specific validation, field overrides, or origin recording. Ensure earlier pre-guards inspect only admitted JSON and keep the monitor channel guard's inline re-read behind this check.     |
| IAM `--document-file`                                                           | In `services/iam/policy_writes.rs` after the bounded read and `document_text`, before the first capture.                                                                                                                                                                   |
| Storage `--policy`, inline and `file://`, and SDK `policy_has_public_principal` | In the shared `storage/buckets/policy.rs` validator after normalization and before the first capture. Validate SDK put input there before collecting policy origins. The policy goes on the wire as a JSON string, so checking only the outer request would miss its keys. |
| JSON literals in `--query`                                                      | In the CLI query literal parser before building its value tree. Report a reserved key as invalid query syntax.                                                                                                                                                             |
| SDK caller inputs and encoded requests                                          | Check caller-controlled JSON at operation entry. The shared request-encoder check provides defense in depth. See the entry points below.                                                                                                                                   |

Apply intake refusal before sorting, redaction, or ignoring unknown fields. A
CLI document fails with `InvalidUsage`, exit 2, and zero requests. Opaque HTML,
XML, S3 object data, and provider string values such as CDN rule action values
keep their own codecs or string handling. In the test-build flow ledger, put
opportunistic JSON probes of ordinary URL query strings behind the same check.
Treat a refused probe as plain text. The local token cache accepts only scalar
strings or null in its raw token and timestamp slots. An object there makes an
invalid cache entry regardless of key position. Its unknown fields are validated
and discarded without raw capture or re-serialization. The portal number adapter
emits a scalar through a typed Serde callback.

### Monitor bodies and channel headers

Keep `CheckRequest.body` as opaque text on input and output. Privacy may inspect
its first valid JSON value, as in the [baseline monitor design][go-monitor].
Inspect credentials with the existing scanner's token walk or an equivalent
walker over byte spans. Use the same non-`RawValue` walk for the channel privacy
fallback. Preserve decoded strings, exact number spans, credential-key
inheritance, the last value of repeated keys, and existing depth and evidence
limits. Continue whole-text, authorization, and URL checks. Ignore a failed
syntax probe as before. A reserved key in this opaque body has no special
meaning for the privacy walk. Genuine credential or budget failures still use
its existing diagnostic and evidence rules.

Decode a channel `header` with the same JSON syntax and shape handling as
before. A reserved key takes the malformed inner JSON path. On channel list and
lookup, `Channel::deserialize` yields no decoded headers and retains the
original header string (`monitor/channels.rs:238`). The create acknowledgement
uses the same empty-header fallback in `decoded_headers`
(`monitor/channels.rs:277` and `monitor/channel_writes/ack.rs:48`). Keep the
existing privacy checks on retained text. When `Headers` is unset, an update
uses that raw string, as Go does. A supplied typed list encodes fixed `key` and
`value` members. A logical header name or value equal to the reserved text stays
a string.

Use a token walk for channel header syntax and duplicate detection. Keep an
exact decoded-key set per object and keep the existing typed field collision
checks wherever the route uses them. Run these checks independently of
`RawValue` capture. Preserve each codec's handling of malformed, duplicate, and
wrong-shape headers. A reserved key takes the same fallback as malformed syntax
even when the text also contains a duplicate.

### Product response handling

Judge the reserved key once in `sender::run_inner` after a bounded body read and
redirect handling, before `screen_reply` at `wire/product/sender.rs:541`. For
JSON routes, pass a nonempty malformed JSON body view to the existing body
consumers when the scanner finds the key. Use an incomplete object such as `{`,
padded with JSON whitespace to the original byte length. Keep the original bytes
for existing byte-level credential scans, including opaque acknowledgement
checks. Preserve the observed status, headers, byte accounting, and transport
dispatch state. Pass the malformed view to retry callbacks and
`Response::from_exchange` so later parsers cannot recover keys or provider
diagnostics from the original. `Response::malformed_json` and the sender's
`MalformedGuard` check see the same malformed body as the other consumers. Use
the route's existing error, absence, retry, settlement, and partial-output
handling.

Both typed and raw product operations enter `send_route`, which calls the common
sender at `wire/product/operation.rs:419`. `sender/exchange.rs:30` calls
`run_inner` and passes its reply to `Response::from_exchange` at line 48.
`Operation::screen_reply` selects discovery, 404, catalogue, opaque, or ordinary
screening at `wire/product/response.rs:578`. All JSON routes use the same key
scan regardless of how their consumers frame the body. The 404 screen can strip
a BOM and parse multiple values (`wire/product/evidence/peer.rs:32` and
`wire/product/evidence/peer.rs:100`). Its receipt check at
`wire/product/response.rs:604` uses the same malformed view again before
`clean_absence` at `wire/product/absence.rs:422`. Error bodies reach
`Response::classify_body` at `wire/product/sender/response_body.rs:454`, which
applies the route's HTTP and error-body classification.

### Other embedded response documents

CDN analytics counts use their existing `unexpected(200)` result when the inner
JSON map fails to decode (`cdn/analytics.rs:457` and `cdn/analytics.rs:467`).
`GetBucketPolicy` takes the outer JSON string and applies ordinary string
redaction (`storage/buckets/settings.rs:609`). It returns the text even if that
text would fail a JSON parse. The bucket policy input validator applies the
document rule when a caller submits that text.

### SDK operation entry checks

Validate the caller's JSON before origin capture, sign-in, project discovery,
credential or evidence walks, and every prerequisite read. Use the same
reserved-key rule for typed maps and arrays as for raw JSON. Walk their keys or
check a local serialization before any filtering or merging. Pass a fixed
`InvalidInput` and use `NotSent` for writes. Apply this at:

- `iam::Client::{create_policy, update_policy}` through `validate_statements`,
  including every nested `Statement.condition` key.
- `monitor::Client::{create_log_alarm, update_log_alarm}` through
  `validate_filter`, before origin capture or filter preparation.
- `monitor::Client::{create_check, update_check}` for the `headers` and `query`
  maps. The `body` string follows the opaque body rule above.
- `pricing::Client::get_quote` for all of `resource_info`, including fields that
  the quote encoder might discard.
- `storage::Client::put_bucket_policy` and `policy_has_public_principal` through
  `check_policy`, before parsing policy origins or constructing an outer body
  with the policy string.

Check every nonempty encoded product JSON body again in
`wire/product/operation.rs` before creating the sender request or recording the
request in flow. This protects the wire boundary and cannot substitute for the
operation entry checks.

## Decode and lookup

Keep the 8 MiB response cap, Go string normalization, rejection of duplicate
decoded keys, and existing shape checks on object and list envelopes. Validate
the whole portal wire document, including discarded fields, to at most 127
containers before any raw-wire flow traversal. Use the same withheld
`InvalidResponse` path for excessive depth and other invalid portal responses.

Give the portal walk its own limit of 125 containers per retained object or
quota row, counting its root map as one. Each child object or array consumes one
level. Scalars consume zero. Refuse the 126th container before walking it,
including an empty container. Use the same walker for standalone
`UserInfo::deserialize`. After the deserializer's initial raw capture, check the
full fragment for the reserved key before reading any members. A capture that
already refuses the fragment propagates its error.

A wire list envelope and array can add two levels, as can the SDK output record
and its `Items` array. The deepest scalar then has depth 127, within the flow
check's `depth < 128` rule and the exit and evidence screens' 128-container
limit. The CLI quota list adds the outer record, `Items` array, and `DynamicMap`
marker, reaching depth 128. Single-object outputs have fewer wrappers. The
portal number adapter uses the current depth for its scalar.

Keep the borrowed `RawValue` walk. Decode objects as maps of raw children,
arrays as sequences of raw children, and booleans, null, and strings as those
scalar types. A validated raw scalar starting with `-` or a digit is a number.
Own that raw number through `RawValue::to_owned`. The private Number spelling
remains an ordinary map key. Use this path for both object envelopes and quota
list rows. For list rows, walk the retained row before screening, convert every
number with `as_f64()`, and reject the entire response on overflow. Format the
result with `output_number::f64` in `Style::Json` and store the spelling with
`RawValue::from_string`. A tag quota uses the object envelope and preserves wire
spelling. `go_value::sprint` walks the new variants, takes object entries in map
order, and formats list-row numbers through `as_f64()` and `Style::Key` for the
existing Go case-folded name lookup.

## Projection and screening

Serialize maps in `BTreeMap` order and arrays in their original order. Use one
borrowed traversal for both SDK serialization and the evidence projection. For
`UserInfo` and standalone `PortalValue` objects, replace the whole value under a
sensitive key with `<redacted>` using the existing portal key matcher. Apply the
rule at every object depth, including inside arrays. Keep CLI `DynamicMap`
wrappers for the [CLI redaction policy][cli-redaction].

Keep pre-decode wire screening, then pass the unredacted retained fields to
`Evidence::serialized_output_reflects` using a private serialization adapter.
Screen after list-row normalization so the check sees the exact emitted number
text as well as the retained keys and values. Serialization failure or
indeterminate evidence keeps the existing refusal and withheld diagnostic.
Register `PortalValue` with the budgeted public-field scan as well. Traverse
keys and values with the same identifier handling as the old map and scan
numbers by their exact text, as the old `serde_json::Number` field scan did.
Keep the final CLI output screen and its existing checks on derived spellings.

Serialize `PortalNumber` as the `$greennode::portal-number` Serde newtype around
its `RawValue`. serde_json's JSON writer unwraps the newtype and writes the
number text directly, so the SDK screen and callers using `to_writer`,
`to_string`, or `to_vec` see the same bytes for the leaf. Exact text is a
contract for JSON serialization and `as_str()`. A subsequent parse into
`serde_json::Value`, including through `serde_json::to_value`, can normalize it.

The [CLI number adapter][cli-numbers] recognizes the greennode marker, then
accepts only the current `RawValue` one-field struct callback with its matching
field and string payload. Validate that the entire payload is one JSON number
with no surrounding whitespace. Require an initial `-` or digit and reuse the
existing full-input number validator. Discard the validator's parsed value and
emit the original text as a number node. Charge the existing render budget and
count the leaf as a scalar at its current depth. Reject any other callback shape
or token, including nested markers, before emitting output. General raw JSON
remains forbidden in dynamic maps.

The CLI's `RawValue` callback name is a serde_json implementation detail. If it
changes, SDK JSON serialization still uses the supported `RawValue` API and the
portal CLI adapter returns a render error until updated. The greennode marker
prevents fallback to an ordinary object for portal numbers. A rename of the
private `Number` token has no effect on this portal path. The existing CLI
conversion to `f64` for queries, table and text applies to these number nodes.
Exact out-of-range numbers can appear in plain JSON; a view requiring `f64`
rejects them as before.

## Differences from the baseline

- The Rust SDK exposes a typed value tree for Go's `map[string]any` and offers
  an optional finite `f64` conversion for Go's `json.Number.Float64`. In 0.6.0
  the field type changes from `serde_json::Value` to `PortalValue`, including
  through the quota aliases.
- Apply the [global reserved-key refusal][differences]. Portal also refuses wire
  documents deeper than 127 containers or retained objects and quota rows deeper
  than 125 containers, before SDK or CLI projection. The [shared screening
  policy][sdk-screening] still applies.

## Tests

- Use loopback replies with `1E02`, `1e5`, `-0`, `1.50`, `123.4567890123456789`,
  and `18446744073709551616`. Assert `as_str()` and exact SDK JSON bytes and
  `greennode portal get-user-info` stdout. Cover a nested array and sorted
  nested keys. Test `as_f64()` on `1E02`, `-0`, and `1e400`, including exact
  JSON output for `1e400` and refusal in an `f64` view.
- Keep the private Number spelling as a literal object key, including a
  singleton object. Test a sensitive key inside an array of maps in SDK JSON,
  CLI JSON, and a query. Check that `Debug` withholds data even when a caller
  formats the new values directly.
- Treat the reserved RawValue key as malformed in first and later positions,
  inside arrays and unused envelope fields, written literally and with `\u`
  escapes. Accept the same text as a value, a longer key, and a differently
  cased key.
- Compare reserved-key product JSON with an ordinary malformed body on the same
  route and HTTP status. Cover normal and guarded success, discovery, a later
  catalogue stream value, 400/401/403/404/429, a declared error body, and a
  discarded acknowledgement. Compare SDK class, code, status, and absence proof,
  CLI exit and output, and retry count. For sent writes and preflight reads,
  also compare dispatch state, partial output, and the full settlement request
  trace. Use the same follow-up replies in each comparison. Exercise an opaque
  CDN HTML reply containing the same JSON text through its usual parser.
- Compare two 404 replies with their first-position equivalents. In one, the
  reserved key follows an ordinary member in the second JSON value. In the
  other, it follows an ordinary member in a BOM-prefixed object. Assert the same
  route result and no clean absence proof for either key position.
- Check monitor check create, update, and guard or confirmation reads with a
  reserved-looking key in the opaque body at different positions and depths.
  Accept the body byte for byte and keep nested credential collection active.
  Compare reserved-key channel header text with malformed header text on list,
  lookup, create acknowledgement and update preflight. Compare decoded headers
  and the raw header sent by update. Test duplicate keys separately and verify
  typed header names equal to the reserved text still round-trip. Compare CDN
  counts with malformed inner JSON. Verify bucket policy reads still return the
  provider's string under the existing redaction rules.
- Exercise every CLI document and SDK operation entry above with a later
  reserved key. Include an ignored or overridden CLI field, a nested IAM
  condition and quote resource member, and a policy string. With sign-in and
  discovery configured to hit loopback, assert zero requests for each refusal,
  including zero auth, discovery, guard, and mutation requests. Run with the
  flow ledger active and assert `InvalidUsage` with exit 2 or SDK `InvalidInput`
  with `NotSent` for writes.
- Keep the quota overflow refusal for a nested `1e400`, normalized numeric
  reflection refusal, and Go quota lookup cases. Check plain JSON for the
  normalized row spelling and compare a tag quota with the corresponding exact
  wire spelling.
- Keep the exact-envelope, duplicate-key, oversized-body, and original numeric
  spelling evidence regressions. Exercise 125 containers through standalone
  `UserInfo` decoding and SDK JSON, and through loopback SDK JSON and CLI stdout
  for user info, tag quota, and an enveloped quota list. Put a number at the
  deepest leaf and run with flow enabled. Refuse 126 retained containers at the
  same entry points, including an empty last container. Refuse a wire tree with
  128 containers confined to a discarded field.
- Exercise the CLI adapter with an alternate RawValue callback name and with
  arrays, objects, quoted strings, booleans, null, and malformed or multiple
  number tokens. Each fails projection. Test that ordinary raw fragments in
  dynamic maps still fail and that valid portal numbers use the number path.

[baseline]:
  https://github.com/dannyota/vngcloud/blob/v1.8.7/docs/design/cli-reads.md
[cli-numbers]: cli-output.md#projection-and-bytes
[cli-redaction]: cli-output.md#redaction
[differences]: architecture.md#differences-from-the-baseline
[go-monitor]:
  https://github.com/dannyota/vngcloud/blob/v1.8.7/docs/design/monitor.md
[raw-value]:
  https://docs.rs/serde_json/1.0.157/serde_json/value/struct.RawValue.html
[sdk-screening]: sdk-screening.md
