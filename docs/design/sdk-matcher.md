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
exchange kinds reserve and record their own batches before sending.

A fresh built-in login can attach an immutable sign-in manifest to its token.
Include only admitted sign-in values and their roles. Transfer available
evidence on every in-process handoff, including a single-flight waiter and a
memory cache hit. Import it through admission before product dispatch. A disk
cache hit has no manifest and keeps the existing disk-hit evidence rules. Cache
no compiled matcher. Keep sign-in filtering and incomplete-sign-in rules on
errors and partials.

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

Before sending the private TOTP page request, admit the complete validated
redirect location and the exact serialized target if different. For each query
value, take the original value bytes before form decoding and admit its wire
spelling, decoded value and exact form-encoded spelling. The original location
and query spellings retain their current raw membership. The re-encoded value
and any distinct serialized target consume wire space. Require exact ledger
membership for the entire batch before dispatch, including when multiple
spellings share one stored root.

Local redaction data and issued secrets have their own allowance of
`A <= 131,072` source bytes and `a <= 256` values. Include submitted data before
any send that could reflect it. Credentials and passwords sent as credentials
must also qualify as raw. A compute quote or create additionally admits its one
padded Standard Base64 user-data value as a derived redaction-only alias.
Reserve `d <= 1` and `D <= 174,764` bytes for that alias, enough to encode the
full source allowance. A 65,536-byte file uses 65,536 source bytes and 87,384
alias bytes, totaling 152,920 bytes. The alias has no LF. Its role selects it
for output checks and grants no transport eligibility. Both the alias and its
source get all their usual match recipes.

Admission checks the projected total index layout before publishing a batch. A
pre-dispatch refusal, including failure to initialize the hash seed, returns
`InvalidResponse` through both sender families, or `NotSettled` after possible
write dispatch and `QuotaStatusIncomplete` for quota status; a definitive
earlier write or price outcome stands, a side-effect-free quote POST is not a
mutation, and a monitor OTP validation POST is one, since it can spend the code.
The refusal's public fields, `Display` and `Debug` are screened like any SDK
error. It sends no bytes on the refused attempt and never retries. An
undispatched write reports `NotSent`. A read reports `NotAWrite`. Preserve
`MayHaveBeenSent` after earlier possible write dispatch. A refusal is terminal
for the operation: under the admission lock it marks the scope exhausted, and
every later or queued attempt in that operation is refused the same way before
dispatch, even if its own batch would fit, as Go's observer rejects every
attempt once exhausted.

If admission rejects a response-derived value, roll back the index changes and
advance the approval generation under the admission lock. This includes values
needed for a later send, such as the TOTP target. Mark the operation's evidence
incomplete. Every selector returns `Indeterminate`, even on empty input, and
every earlier exit approval expires, including fixed fallback text. The rejected
bytes may occur in other fields, receipts or partials. Stop the operation and
suppress payload-derived fields, partials, private delivery and buffered CLI
output, including diagnostics. The SDK exposes only the fixed typed failure and
existing dispatch state. Check the generation and failure state at release under
the same synchronization as admission, and close admission at the final exit.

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
| `response/patterns.rs`                                                                          | A full literal or eligible line, plus lowercase hex of each, matched under ASCII folding. Short hex needs nonalphanumeric neighbours in ordinary text. Re-run `block_prefilter_preserves_matches_and_work_limits_across_boundaries`, `short_hex_credential_matches_between_token_boundaries`, `identifier_checks_match_short_hex_anywhere` and `index_agrees_on_aligned_base64_and_multiline_parts`.                                                                                                                                                                                                                                                                                                                                |
| `response/patterns.rs`, `response/encoded.rs`                                                   | Whole Standard and URL-safe Base64, padded and unpadded, for complete one- through five-byte values. A whole encoding of at least eight bytes matches anywhere. For each part of length `m`, take stable Base64 characters from `ceil(8o/6)` up to `floor(8(o+m)/6)`, with three offsets `o = 0, 1, 2` and both alphabets. Keep fragments of at least seven bytes. Short whole encodings use the neighbours of the matching alphabet. Identifiers ignore these boundaries. Re-run `short_base64_boundaries_follow_the_matching_variant`, `padded_whole_value_base64_of_a_short_credential_matches_anywhere`, `embedded_base64_credentials_are_withheld_at_each_alignment` and `six_byte_code_is_withheld_at_each_base64_alignment`. |
| `response/matching.rs`, `evidence/peer.rs`                                                      | Scan original bytes, JSON keys, decoded strings and exact numeric tokens. Preserve control stripping, JSON escape and surrogate handling, percent decoding, and repeated whole-input Base64 decoding. Preserve the current transform order, limits, minimum lengths, decoded-literal flags and error-marker rule. Re-run `mixed_encoded_credential_is_withheld`, `sanitized_unicode_escape_credential_is_withheld`, `json_escape_fast_path_preserves_mixed_and_unpaired_escapes`, `base64_forms_and_pass_limit_are_withheld` and `numeric_code_keeps_original_token`.                                                                                                                                                               |
| `evidence.rs`, `sender/credentials.rs`, `credential/iam_user/`, `credential/service_account.rs` | Apply the same part and encoding rules to exact wire aliases. Re-run `write_route_and_body_cannot_reflect_the_full_credential_header`, `typed_key_header_is_attached_and_recorded` and `dropped_iam_sends_keep_attempt_credentials`. Add a positive for a stable fragment spanning a header prefix and credential text even when both aliases are recorded.                                                                                                                                                                                                                                                                                                                                                                         |
| `evidence.rs`, `output_number.rs`, `exit.rs`                                                    | Check retained typed fields, numeric renderings and exact output, including syntax-crossing matches. Re-run `assembled_sdk_json_screens_a_credential_across_syntax_after_decoding`, `output_integer_screens_exact_and_rounded_spellings` and `kept_price_screens_its_two_decimal_spelling`.                                                                                                                                                                                                                                                                                                                                                                                                                                         |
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

[Request sources](sdk-sources.md#bounds) own the receipt slots and the 64 MiB
cap on retained receipts and operands; this section owns the index.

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

Let `q(x)` round up to a 4 KiB page, `S = R + A + W + D` and
`v = r + a + w + d`. Let `P` count part descriptors and `E` count chain entries.
A raw or local source value with `k` eligible trimmed lines takes at least
`9k - 1` bytes including separators. A wire alias has at most one eligible
trimmed line. The padded Base64 alias has none. An entry uses one folded literal
and one hex recipe per part, plus up to three Base64 alignment recipes or up to
two short whole recipes. Billing history adds up to two per root. These bounds
include repeated lines and duplicate recipes.

```text
P <= r + a + floor((R + A + r + a) / 9) + 2w + d
E <= 5P + 2v
B = q(S) + q(8P) + q(8E) + 4096 min(256, E)
    + q(48v) + q(32v) + 12288 + 4096
M = q(manifest bytes) + q(16 × manifest entries) + 4096
```

At the limits, `P <= 46,308` and `E <= 234,614`. All packed fields fit. There
are at most 1,233 page pointers (9,864 bytes on 64-bit macOS and Linux). Reserve
12,288 bytes for directories and 4,096 bytes for index state, salts and fixed
build scratch. `B` bounds allocator-requested live matcher bytes at 5,066,752
bytes (4.83 MiB), including scratch, unpublished reservations and the
predecessor in the shared allocation. The multiline Basic case needs a bound of
3,436,544 bytes. The bound for 256 one-KiB bearers and their headers is
1,667,072 bytes. Response bodies, HTTP serialization and scan buffers have
independent bounds.

A manifest uses one exactly sized zeroizing byte buffer and a table of 16-byte
role and offset records, with at most 4 KiB for headers and ownership state.
Limit it to the raw and wire allowances, giving `M <= 1,335,296` bytes. Share it
immutably and borrow its slices on import. An operation builds or retains at
most one manifest at a time. Drop the import handle before requesting or
building the next. The combined peak is `B + M <= 6,402,048` bytes (6.11 MiB).
Session cache entries follow their own lifetimes. They share evidence bytes with
holders of the same manifest and never retain a matcher.

One reservation owner per operation starts before the first admission scratch,
seed state or reservation allocation and finishes after publication or full
rollback. Waiters hold borrowed inputs and allocate no staging or reservation
pages while waiting. Size the prospective set and admit against the same `B`
formula used for reservations. Check count and length before staging each new
record. Size generated forms by streaming into fixed scratch, then write their
bytes directly into reserved storage. Count parts, entries and required head
pages before publishing roots, links and roles together. On failure, drop
unpublished pages and restore any staged changes before another admission can
start. The predecessor uses the same allocation and needs zero separate snapshot
bytes. Zeroize credential bytes, derived metadata and build scratch on drop.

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

Create one `ScanBudget` per logical input or decision. The allowance is
`min(64 Ki + 48N, 1 Gi)` work units. `N` counts each original byte piece and
each separately rendered representation once. An eight-MiB body gets 402,718,720
units. Pass this counter through all fields, views, transforms and rechecks
within that decision. A later decision over current retained state gets a new
allowance. Keep the existing count, depth, input and output size bounds.

For unknown-length rendering, start with the known input lengths and the fixed
allowance. Meter input traversal and formatter steps before performing them.
Require bounded chunks and charge formatter work, including work that emits no
bytes. Before writing a chunk, enforce its existing byte cap, credit its new
bytes once under the global ceiling, and debit the write before allocating or
copying. SDK serialization, compact and alternate `Debug`, and the CLI streams
use this writer contract. Reserve work for a bounded step before starting it
when the writer cannot meter the step directly. A renderer that cannot supply a
bound fails closed. Derived transforms, replacements and rescans spend from the
same allowance and earn no additional credit. An exhausted budget stops all
work, including later credits.

Charge one unit per byte and one per span for fixed window work, with up to
sixteen byte windows or two scalar windows per position. Charge every bucket
record and bounded anchor comparison, and every byte or scalar in full
verification. Charge role-view setup, parsing, normalization, failed transform
probes, spans and replacement rendering. Use the same index for `SafeText` and
billing refusal redaction. The parser may not rescan uncharged bytes. Walk
transforms depth first, release each decoded child after use, and charge every
visit. Base64 shrinks each successful child to at most three quarters of its
parent. Control, JSON and percent changes have at most six live descendants
between them. Detect a forbidden third change before allocating its output.

At full credential bounds all named paths must accept valid, reflection-free
inputs in the following work envelope. A redaction path may start with a known
reflection if the kept projection and replacement are clean. At each prefix with
`n` credited bytes, permit up to `15n + 32 Ki` units of base work (span visits,
traversal, rendering, probes and setup) and `8n + 16 Ki` units of bucket and
verification work through `N = 40 MiB`. For exact stream output through 64 MiB,
use `n/2 + 16 Ki` units of bucket and verification work with the same base
envelope. These sums fit the shared allowance at every prefix, including the 1
Gi ceiling. The envelope defines required success and gives no entry point
permission to impose a second cutoff.

A capped peer body with ordinary unescaped JSON fields needs at most `2N` bytes
of raw and decoded window passes. Four unsuccessful transform probes and one
window pass per span byte use at most `10N` units plus span charges. The base
envelope leaves five units per byte and the fixed work for normalizing and
walking. Use deterministic seeds with absent anchors in the bulk fields and
small occupied chains around the structure. Include both repeated punctuation
and varied unescaped text. Give the other rows the same bulk fixture where their
input caps permit, including independently rendered forms and guard operands.

| Entry point                            | Required clean success fixture                                                                                                                                                                                                                                                  |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Body screen                            | Clean eight-MiB single JSON value and opaque text. Also require Clean on a valid discovery stream and a clean absence proof. Share the allowance across raw and decoded forms, numbers and alternate checks of that reply.                                                      |
| Guard read and recheck                 | Accept a retained eight-MiB body with independent decoded operands and small status and price spellings. Require the selected filtered view to accept and permit the loopback write. Also exercise cached guards using the same allowance rule.                                 |
| `text_reflects`, `RawRead`, classifier | Require false from `text_reflects` on eight MiB of clean text, public success from a protected raw VPC read at its cap, and the expected safe diagnostic from a small clean envelope.                                                                                           |
| Redaction verification                 | Accept a large projection after replacing a small reflected field. Require the rendered replacement, remaining values and exact output to screen Clean. Use one allowance across all passes.                                                                                    |
| SDK exit                               | Return a clean large typed projection intact. Require Clean for typed fields, its SDK serialization and both compact and alternate Debug, with distinct renditions credited as they render. Also require an independently clean error detail and issued-secret exit to succeed. |
| CLI exit                               | Publish the exact clean buffered stdout and stderr and preserve the public exit code. Exercise large stdout with a nonempty stderr and the shared allowance, plus a clean byte-only case at the combined output cap.                                                            |
| Outbound request                       | Dispatch a clean eight-MiB request body and its operands, URI and headers. Include a password-field exception with an unrelated transport credential. Both views debit the same allowance.                                                                                      |

Actual verified matches return `Reflected`. A skipped pass, limit violation or
exhausted counter returns `Indeterminate`. Only a full check returns `Clean`,
including the clean absence witness. A fixed fallback may use an earlier Clean
approval only while its generation and complete-evidence state are current.
Hostile near matches, collision chains or nested transforms may exhaust the
allowance. Those cases have separate refusal tests.

## Tests

- Differential-test the spelling and mode table against the existing matcher
  with ample budgets. Likewise preserve the normalizations and error, guard and
  output classifications. Assert `Indeterminate` using the new shared budget
  contract in the resource tests.
- Generate random UTF-8 credentials, multiline values, wire aliases and byte
  bodies. Insert every spelling at varied positions, including input ends and
  block boundaries. Compare with an exhaustive reference.
- Add a direct billing history Unicode-span test. Use a full credential with a
  long enough ASCII tail plus `ſ`, a different-width folded spelling in the
  input, and multibyte neighbours. Assert the exact original byte span and
  redaction keeping its neighbours. Test the Go JSON-escaped full spelling
  separately from the percent-encoding regression.
- Instrument matcher and manifest live allocations on the multiline Basic case
  and a mixed set exercising all caps. Require actual matcher peak `<= B` and
  combined peak `<= B + M`. Hold one admission after page reservation, queue a
  second, and inject failure in the first. Assert only one active staging
  allocation, complete rollback and unchanged index contents. The blocked send
  observes refusal without dispatch. Exercise selectors and verify none compiles
  another index.
- Run each required fixture at the credential bounds. Require `Clean` at a
  screen and its listed success at a public entry point. Verify that all passes
  debit the shared counter. At each wrapper, inject metered work just below the
  common ceiling after input credit and leave enough for the last required pass.
  Require success there and refusal when one unit short. In separate tests,
  force collisions, shared anchors with long near misses and transform
  exhaustion. Require `Indeterminate` after each exhausts the meter.
- Test exact and one-past caps, deduplication and source promotion. Quote and
  create with a 65,536-byte user-data file and assert both redaction forms are
  screened. Test loopback product, service account and all private IAM send
  steps, including hash-seed failure, refresh, cancellation and concurrent
  reservation failure. Assert request counts, dispatch state and no retry.
  Verify TOTP exact membership for the complete target and original, decoded and
  re-encoded query spellings. Distinguish in-memory manifest reuse from a disk
  hit and test a waiter whose admission fails. Refuse a 257th credential while
  another attempt that reuses admitted credentials is queued, and assert that
  neither attempt reaches the server.
- After a possible write dispatch, return an issued value that exceeds the
  remaining admission allowance and repeat it in another field. Stage a partial,
  private delivery and CLI bytes before failure. Assert none is released, an
  earlier approved fallback is invalidated, and dispatch stays
  `MayHaveBeenSent`.

## Approaches

- Use hashed anchors over virtual spellings. Take this approach. It keeps one
  shared index below 4.84 MiB, inserts only new entries and charges adversarial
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

Go compute refuses the 257th distinct observed bearer or API key before product
dispatch. The SDK also counts configured and private-auth raw values, so its 256
slots can fill earlier. Cap raw credential bytes at 256 KiB. Bound wire aliases
independently because distinct wire forms can share a raw value. Bound local
redaction data independently because it also includes user data and peer-issued
values. A refusal after receipt invalidates earlier approvals and withholds
payload and output while preserving possible-write dispatch state. The
baseline's service-account and IAM request formats remain unchanged.
