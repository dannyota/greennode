# Credential matcher

The [screening design](sdk-screening.md) says what is screened and how results
are used. This design owns how recorded credentials are admitted, stored and
matched.

Use one append-only index per logical operation. Index at most eight bytes of
each spelling and verify candidates against the original credential or wire
value. A guard and the SDK and CLI exits borrow the same index.

## Admission

Put admission in the shared HTTP send step, before polling the send or handing
anything to HTTP framing. Require a typed, admitted attempt for both product and
private authentication. The typed builders supply the raw credentials and exact
wire aliases for that attempt. The shared step records them in the same
operation scope that product guards and exits use. Product checks that need the
new credentials, including guard rechecks and outbound screening, run between
admission and dispatch. Preserve already recorded credentials and dispatch state
on cancellation, failure, retry or redirect.

Start the scope outside nested product calls, project discovery and token
acquisition. Standalone authentication uses the same mechanism and starts its
own scope. The private IAM page, password and TOTP requests and both token
exchange kinds each reserve and record their own batch before sending. An
in-flight or cached token handoff may carry an immutable manifest of the sign-in
values it is allowed to share. Import it through admission and retain no matcher
in the token cache. A waiter that cannot import the manifest sends no product
request. Keep existing sign-in filtering and incomplete-sign-in rules on every
error and partial.

Use checked arithmetic and exact byte equality throughout. Ignore empty values.
Each distinct raw value contributes once to the operation totals `R` bytes and
`r` values. Allow `R <= 262,144` and `r <= 256`. Include configured credential
values that must be screened, provider bearers, typed API keys, sent passwords,
client IDs and secrets, IAM form values and sent cookie values. Exact wire
aliases use `W <= 1,048,576` bytes and `w <= 1,024` values. A wire alias comes
from a typed serializer and contains no LF. Preserve its exact value, including
the `Bearer` and `Basic` prefixes with their space, the Basic payload, the
assembled Cookie header, credential header values and form-encoded secret
values. An alias identical to a raw value shares its bytes and retains both
roles. If it becomes raw later, charge raw admission before granting the role.
Raw limits cannot bound wire aliases, since changing cookie names or their order
can generate distinct headers without a new cookie value.

Local redaction data and issued secrets also pass through admission, with
`A <= 65,536` bytes and `a <= 256` values in their own allowance. This includes
submitted user data retained only for output redaction. Admit it before any send
that would need to redact its reflection. Values sent as credentials or
passwords must qualify as raw at the send. Register only issued values kept for
private delivery or needed to screen public output.

Admission checks the projected total index layout before publishing a batch. A
rejected batch leaves the prior ledger intact and stops the operation. Return a
fixed `InvalidInput` through private auth return types and product senders, with
no retry and no bytes dispatched for that attempt. A write with no earlier write
dispatch has `NotSent`. A read has `NotAWrite`. A refusal after an earlier
possible write dispatch preserves `MayHaveBeenSent` and the existing unconfirmed
outcome handling. Keep only admitted values for exit screening and a separate
failure state for unadmitted data. If recording a local redaction or issued
value fails after receipt, withhold the value and apply the existing
indeterminate outcome handling.

## Spellings

Keep the current spelling and acceptance rules. Only the storage and lookup
change. Each nonempty recorded value contributes its full literal and each
trimmed line at least eight bytes long that differs from the full value. A line
descriptor borrows the original value's byte range. Repeated lines can share an
entry if their eligibility is identical. The bound allows one entry per
occurrence. Exact raw checks use only complete recorded values and keep case
sensitivity. Ordinary checks ASCII-fold literals and hex, use the strict
identifier rules where required, and preserve error-only marker and non-ASCII
checks. Preserve numeric spelling as received, and check output numbers in all
currently used rendering forms.

| Current source                                                                                  | Rule and pinned cases                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ----------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `response/patterns.rs`                                                                          | A full literal or eligible line, plus lowercase hex of each, matched under ASCII folding. Short hex needs nonalphanumeric neighbours in ordinary text. Re-run `block_prefilter_preserves_matches_and_work_limits_across_boundaries`, `short_hex_credential_matches_between_token_boundaries`, `identifier_checks_match_short_hex_anywhere` and `multiline_credential_within_byte_limit_matches_its_lines`.                                                                                                                                                                                                                                                                                                                          |
| `response/patterns.rs`, `response/encoded.rs`                                                   | Whole Standard and URL-safe Base64, padded and unpadded, for complete one- through five-byte values. A whole encoding of at least eight bytes matches anywhere. For each part of length `m`, take stable Base64 characters from `ceil(8o/6)` up to `floor(8(o+m)/6)`, with three offsets `o = 0, 1, 2` and both alphabets. Keep fragments of at least seven bytes. Short whole encodings use the neighbours of the matching alphabet. Identifiers ignore these boundaries. Re-run `short_base64_boundaries_follow_the_matching_variant`, `padded_whole_value_base64_of_a_short_credential_matches_anywhere`, `embedded_base64_credentials_are_withheld_at_each_alignment` and `six_byte_code_is_withheld_at_each_base64_alignment`. |
| `response/matching.rs`, `evidence/peer.rs`                                                      | Scan original bytes, JSON keys, decoded strings and exact numeric tokens. Preserve control stripping, JSON escape and surrogate handling, percent decoding, and repeated whole-input Base64 decoding. Preserve the current transform order, limits, minimum lengths, decoded-literal flags and error-marker rule. Re-run `mixed_encoded_credential_is_withheld`, `sanitized_unicode_escape_credential_is_withheld`, `json_escape_fast_path_preserves_mixed_and_unpaired_escapes`, `base64_forms_and_pass_limit_are_withheld` and `numeric_code_keeps_original_token`.                                                                                                                                                               |
| `evidence.rs`, `sender/credentials.rs`, `credential/iam_user/`, `credential/service_account.rs` | Apply the same part and encoding rules to exact wire aliases. Re-run `write_route_and_body_cannot_reflect_the_full_credential_header`, `typed_key_header_is_attached_and_recorded` and `dropped_iam_sends_keep_attempt_credentials`. Add a positive for a stable fragment spanning a header prefix and credential text even when both aliases are recorded.                                                                                                                                                                                                                                                                                                                                                                         |
| `evidence/output.rs`, `output_number.rs`, `exit.rs`                                             | Check retained typed fields, numeric renderings and exact output, including syntax-crossing matches. Re-run `assembled_sdk_json_screens_a_credential_across_syntax_after_decoding`, `output_integer_screens_exact_and_rounded_spellings` and `kept_price_screens_its_two_decimal_spelling`.                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `billing/history/security.rs`                                                                   | Preserve the history redactor's Unicode fold and Go JSON-escaped exact spans for full values. Verify any replacement through the general matcher. Re-run `history_withholds_encoded_credentials_outside_literal_spans`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |

## Index and verification

Store a part as a root ID, byte offset and length. Index the last eight bytes of
each long spelling and the complete spelling when shorter. Use one table for the
lookup lanes. The folded lane covers literals and hex. Exact raw mode uses that
lane as a prefilter, then compares the original complete value without folding.
The Base64 lane maps `-` to `+` and `_` to `/` for the anchor only. One recipe
per fragment or padding variant can cover both alphabets. During verification
require every byte to agree with at least one consistent alphabet and test that
alphabet's original neighbours. A mixed alphabet cannot match merely because its
anchor canonicalizes. Keep literal, hex, exact raw, and Base64 acceptance
separate at verification even if their anchor bytes are equal. The raw-only lane
also returns checked match spans where an existing redactor needs them.

For billing history spans, add a Unicode lane in the same table. Index the last
two folded scalar values of a full credential and of its Go JSON-escaped form.
Index one scalar for shorter values. Verify by walking the source and input
backwards by scalar, emitting at most six escape bytes per source scalar. Use
byte positions from the original input to return exact spans. This replaces the
separate compiled billing history matcher. Keep the rule that a match shorter
than eight bytes withholds the whole field.

Advance packed eight-byte windows over each input form. A 256-entry bit mask per
byte lane gives the possible anchor widths by final byte. Run the Unicode lane
only for the history span pass. Keep up to one previous negative anchor per lane
and width within a form. Reuse it only if the complete bucket walk proved that
no eligible spelling had that normalized anchor. Compare the anchor
independently of the current match start and neighbours. A miss caused by those
conditions or by the full comparison leaves the anchor eligible for the next
position. Check an entry's recipe lane and anchor width before comparing the
normalized anchor bytes.

The table has 262,144 chain heads and packed eight-byte entries. Hash the packed
window with independent parameters for each lane and width. Draw uniform 128-bit
multiplier and addend from the existing `getrandom` dependency. Take the high 44
bits of the wrapping 128-bit product plus addend. Use 18 bits for the bucket and
26 for the fingerprint. Distinct 64-bit windows in one domain have pairwise
independent high bits. The nonzero difference has at most 63 low zero bits.
Multiplying by a uniform 128-bit integer leaves the high 64 bits of the
difference uniform conditional on the low half, and the independent addend makes
the first hash uniform. Separate parameters handle different lanes and widths.
This limits accidental candidate walks and requires no rolling hash dependency.
The work limit holds for any collision pattern or repeated real anchor, even
with a known seed.

A complete spelling has exactly the same anchor as its window in the input. Look
up every eligible width at every byte, including short suffixes and old block
boundaries. For a candidate, derive its start from the end position and recipe
length, check the bounds and role, then regenerate the bytes for exact
verification. Literal bytes, hex nibbles and aligned Base64 sextets each take
constant work per compared byte. A cheap check of the opposite end can reject a
miss before a long verification. The table never overwrites a chain entry on
collision. It can only find extra candidates or use up the budget.

## Memory and updates

Use fixed 4 KiB pages for stored bytes, part descriptors, entries, root records,
admission records and chain heads. Allocate a head page on first use. Store
credential and alias bytes once in zeroizing pages and derive spelling bytes as
needed. The index holds no expanded byte strings and uses no trie. Root records
have a 48-byte layout including a deduplication digest, source information and
both Base64 minima. Pack root records consecutively and split the access when a
record straddles two pages. The 8-byte part record fits a 21-bit offset, 21-bit
length and 11-bit root ID. The 8-byte chain entry fits a 16-bit part ID, 4-bit
recipe, 18-bit next pointer including a null sentinel, and a 26-bit fingerprint.
The root ID also determines whether a literal part is the full value. An
admission record uses at most 32 bytes and borrows the candidate bytes. Stage
each distinct new value or source change once.

Let `q(x)` round up to a 4 KiB page, `S = R + A + W` and `v = r + a + w`. Let
`P` count part descriptors and `E` count chain entries. A raw or local value
with `k` eligible trimmed lines takes at least `9k - 1` bytes including line
separators. A wire alias has at most one eligible trimmed line. An entry uses
one folded literal and one hex recipe per part, plus up to three Base64
alignment recipes or up to two short whole recipes. Billing history adds at most
two entries per root. These give the following bounds, including repeated lines
and duplicate recipes.

```text
P <= r + a + floor((R + A + r + a) / 9) + 2w
E <= 5P + 2v
B = q(S) + q(8P) + q(8E) + 4096 min(256, E)
    + q(48v) + q(32v) + 12288 + 4096
```

At the limits there are at most 1,087 page pointers (8,696 bytes on 64-bit macOS
and Linux). Reserve 12,288 bytes for directories and 4,096 bytes for index
state, salts and fixed build scratch. Check these layouts in tests. `B` measures
allocator-requested live bytes for the matcher, including admission scratch and
any reserved but unpublished pages. Response bodies, HTTP serialization and scan
buffers have independent bounds. Enforce `B <= 4,468,736` bytes (4.26 MiB) on
the prospective set using that same value in the reservation ledger. At the
limits `P <= 39,025`, `E <= 198,197` and all fields fit. The diverse multiline
Basic case has a 3,436,544-byte bound including both wire aliases. A synthetic
set of 256 one-KiB single-line bearers and their headers has a 1,667,072-byte
bound. With larger tokens the byte limit wins.

Count parts and entries and set bits for required head pages before writing.
Reserve pages then append directly into them in a synchronous critical section.
Publish the roots, head links and source changes together. A failed reservation
drops unpublished pages and leaves the predecessor usable. The predecessor's
bytes and links already occupy the same allocation, with zero separately
allocated snapshot bytes. Zeroize credential bytes, secret-derived metadata and
build scratch on drop.

A scan borrows one generation and a source selector. Compute the selector's
Base64 minima from root records once per scan scope. At a write attempt,
validate and hand the request to HTTP against the same generation. If an
interleaving update invalidated the validation, recheck using the current
generation or refuse before handoff. Release the borrow before waiting on
network I/O. Receipts keep bodies and operands for later rechecks. Guards,
transport-only scans and authorized password field exclusions choose eligibility
by root and role. An excluded user value that also has a transport role remains
eligible through that role.

For an added value of `L` bytes and `p` parts, size it in `O(L)`, then create
`O(p)` entries and at most that many head-page reservations. Use a digest from
existing `sha2` for deduplication, followed by exact equality. Append time is
`O(L + p)` plus at most `v` digest comparisons and exact comparisons on matching
digests. Exact deduplication work is also bounded by `S` per candidate value.
Preflight and append may each enumerate the new parts. Existing spellings, pages
and chains need no recompilation or rehash.

## Work and outcomes

Create one `ScanBudget` per logical input or decision, with `64 Ki + 48N` work
units, capped at `1 Gi` units. `N` is the byte length of the original input or
the sum of the sizes of distinct input pieces in that check. Compute it with
checked arithmetic. A default maximum eight-MiB body gets 402,718,720 units.
Subordinate passes consume the same counter. A fresh decision over retained
state computes a fresh allowance using the currently checked inputs and the
existing limits on retained proof count and bytes. An exhausted counter remains
exhausted. No constructor accepts an entry-point-specific multiplier or resets
on a field, view or transform.

Charge each stage before doing the work. One unit per byte plus one per span
pays for fixed window work (at most sixteen byte windows or two scalar windows
per position). Charge each bucket-chain record and each anchor comparison. The
latter compares at most eight bytes or two scalars. Charge full verification by
compared byte or scalar. Also charge for examining roots to build a view,
parsing, normalization, attempted transforms, including failed decoding probes,
emitted match spans, and output spelling and rendering. Each charged unit buys
bounded work. Use the same index for the exact checks in `SafeText` and billing
refusal redaction. Keep operation-specific limits on retained data and span
counts.

Remove uncharged linear searches through lists of visited transforms. A
depth-first traversal can release each decoded child after use. Base64 shrinks
successful inputs to at most three quarters of their length, and control, JSON
and percent changes retain their existing pass limits. At most six non-Base64
descendant buffers and a geometric sum of Base64 buffers live on one path.
Detect a forbidden third change before allocating its output. Use a nonrecursive
token walk or a metered bounded-depth parser whose charged visits cover every
repeated byte.

For example, on a clean plain or JSON body whose strings need no control, JSON
or percent transform after parsing, the four transform probes and window pass
consume at most five units per span byte. Repeated Base64 alone has total
scanned length at most four times its source length. An unescaped JSON body
scanned raw plus its disjoint keys, strings and numbers then uses at most `25N`
for those passes and leaves over `20N` for walking, rendering and candidate
work. A maximum-size plain JSON fixture with a full admitted set can have a
short envelope and a value consisting of repeated `!`, with no eligible true
anchor. Across the raw scan, key and decoded value, at most 40 positions then
need bucket walks, even with occupied chains. Sixteen walks per position, each
with at most `2E` charges, use at most 253,692,160 units. The body has no
successful transforms. This leaves more than `17N` units for its linear fixed
work, including parsing. Test this case and a varied clean maximum-size body.
Work tied to occupied chains, shared anchors, deeply encoded data or repeated
output variants can exhaust the allowance. Return `Indeterminate` before
skipping any required check. An actual verified match returns `Reflected`. Only
a fully checked input returns `Clean`, including the existing clean-not-found
witness variant. Decisions continue to require `Clean`. An exit can use an
already screened fixed fallback after exhaustion when its credential generation
is still current. Otherwise withhold the output.

| Entry point                            | One allowance covers                                                                                                                                                                                                                                                  |
| -------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Body screen                            | Raw body, loss normalization, JSON or discovery stream walk, decoded keys, strings and exact numbers, opaque text, and alternate absence/diagnostic checks of the same reply.                                                                                         |
| Guard read and recheck                 | Retained response and decoded operands, cached guards, status and price spellings, and all required filtered views. Keep the existing aggregate retention limits.                                                                                                     |
| `text_reflects`, `RawRead`, classifier | Standalone raw or text calls use the same formula. A caller checking fields from one payload, including raw VPC reads or peer error fields, passes the existing allowance instead of restarting it.                                                                   |
| Output and exit                        | Decoded and serialized SDK outputs, redaction and replacement checks, error text, normal and alternate `Debug`, issued-secret checks, and exact buffered CLI stdout and stderr. Include separately rendered sources in `N` and charge each subsequent screening pass. |
| Outbound request                       | Route and query operands and encoded URI, untrusted headers and raw and decoded body, including the selected password-field exception. Keep raw-only and strict-identifier predicates where required.                                                                 |

## Tests

- Differential-test the spelling and mode table against the existing matcher
  with ample budgets. Likewise preserve the normalizations and error, guard and
  output classifications. Assert `Indeterminate` using the new shared budget
  contract in the resource tests.
- Generate random UTF-8 credentials, multiline values, wire aliases and byte
  bodies. Insert every spelling at varied positions, including input ends and
  block boundaries. Compare with an exhaustive reference.
- Use the diverse multiline Basic generator and a synthetic mixed set that
  exercises every cap. Instrument allocator-requested live bytes during the
  final append and scans under all selectors. Assert measured matcher peak
  `<= B <= 4,468,736`, including reserved pages and failed batches. Assert that
  receiving or retaining a second view allocates no second index.
- Test a clean maximum-size JSON body and opaque body at the admission bounds
  through body, retained guard, raw/text, output and outbound paths. Seed the
  hash deterministically in tests. Force fingerprint collisions, exact shared
  suffixes, repetitive long near misses and nested transformations. Verify
  complete scans or bounded `Indeterminate`. Compare counters across all public
  wrappers and test exhaustion at the final byte and field.
- Test exact count and byte limits separately, exact-value role merges and
  one-past admission on the initial send and refresh. Use loopback product,
  service-account, and every private IAM send step. Assert request counts,
  dispatch, no retry on refusal, cancellation recording and cache handoff
  admission. Cover refusal after an earlier possible write dispatch.

## Approaches

- Use hashed anchors over virtual spellings. Take this approach. It keeps one
  shared index below 4.27 MiB, inserts only new entries and charges adversarial
  verification separately from ordinary scanning. The cost is packed metadata
  and exact verification on every candidate.
- Keep the trie with a lower raw byte cap. It gives predictable scan work and is
  already implemented. The diverse multiline Basic case reaches nearly ten
  million nodes at the required cap. Reducing the cap enough for a few MiB would
  refuse ordinary token histories.
- Use a path-compressed prefix tree with anchors at branching points. Its
  branching storage is linear in the number of spellings, with exact byte
  lookups. Preserving substring transitions inside compressed edges adds
  substantial failure-link and incremental update complexity. Restarting at
  every byte would require the same candidate work bound.

## Differences from vngcloud

The baseline's service-account and IAM request formats remain unchanged. The SDK
uses its existing wider spelling and output checks, with a bounded operation
ledger and a typed local refusal for admission failures. The raw byte limit,
wire-alias and local redaction allowances, and scan exhaustion rules apply
across product and private sends.
