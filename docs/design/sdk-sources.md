# SDK request sources

A product request often takes its path, query, headers or body from an earlier
response. This design owns how such a request names the responses it depends on
and how those responses are kept and rechecked against the credentials of each
attempt. [Credential screening](sdk-screening.md) owns how a body is screened;
the [matcher](sdk-matcher.md) owns the index and its work allowance.

## Approaches

- Recheck every earlier response before each attempt. Unrelated reads would
  block later requests and keep their bodies alive.
- Infer sources from equal values in production. Equal values can have
  independent origins, and a calculated value can have no literal match.
- Declare sources at each dependent request. Take this approach: the sender
  checks exactly the receipts a request uses, services name sources for
  calculated operands and decisions, and a test-build check finds an omission.

## Rules

A read that supplies a later request's path, query, headers or body, or decides
whether a request or write outcome is allowed, is a guard read. This includes
calculated operands, such as a paging offset or a quote quantity, and every read
after write dispatch. A guard read requires a clean, direct receipt. It refuses
reflection, indeterminate screening and lone case variants of known fields. A
guard redirect ends the operation at the first redirect response; it sends
neither a redirect hop nor a retry.

Selections, calculations and authorization decisions carry their source proofs
into the requests they allow. A proof binds the clean receipt to its exact
request and keeps the decoded operands with their roles. A classified error can
carry a proof of absence or a fallback trigger when the direct response screens
clean. After admitting the attempt's credentials, the sender rechecks every
declared source on every read or write attempt. A failed check prevents handoff
and preserves any earlier write dispatch. A typed local decision releases only
under the same admission generation as its final source check.

Receipts live only while a request or decision needs them, within the bounds
below. A recheck covers the credential and role memberships newly eligible since
the receipt's last clean check, using the full selector's traversal rules, and
covers all eligible memberships when those rules change. Fan-out shares one
receipt per producing page. Paging carries the proofs of continuation and
cumulative state. Polling retires superseded receipts no later decision uses.

Session project discovery stays an implicit session source with its by-value
admission check ([screening](sdk-screening.md#decisions)). Service-local project
and region reads use declared sources.

## Binding and lifetime

Receipt handles are private and immutable. Each accepted decode binds to its own
receipt identity. A selection carries the union of the value's sources and the
sources of the decisions that select or authorize it; `Guarded<T>` values map
and combine without losing receipts. Authorized inputs are wrapped before the
next request is built: for example, the database engine spelling pairs with the
zone eligibility proof, and the pair's sources go to the flavor lookup. Sources
propagate through intermediate results when an earlier selection or
authorization still controls the final send. The sender deduplicates the list by
receipt identity. Acknowledged IDs keep their separate proofs and revocation.
The outbound operand scan and specialized checks still apply.

A response screened as a guard releases its body after decode when no later
request, local decision or cache uses it. A pending proof is dropped on failed
decode or selection unless the classified response is itself a declared source.
Operands and screening policy are final before clean membership is recorded. If
the body and operand checks span generations, both are checked again at the
current one before use. A cache publishes its values with their proofs and no
matcher or scope state, and a cached proof is charged once per decision scope.

### Classified responses

Every clean, complete, direct 404 is captured before its body is dropped, as is
a 5xx where a guarded operation declares an error-driven fallback. A private
receipt binds status, operation, method and the exact requested target, and
keeps the body in its screening mode. `CleanAbsence` carries that receipt for a
404, and a separate classified-status proof carries an eligible 5xx for a
fallback. Each reuses the error body's status-specific screening. A body
failure, missing receipt, unclean screen or indirect reply supplies no source,
and absence or a fallback is never inferred from a diagnostic status.
Classification and wrappers keep the handle across remapping. The consumer
checks the expected target (operation, method, route and the request's own path
IDs; the project segment comes from the session) and binds the proof to the
decision's result. A public error keeps only the body-free `confirms_absence`
witness, which may choose error wording but never authorizes a send or a write
outcome. A delete route for which Go v1.8.7 observes a missing-resource reply
shape (`wire/product/absence/shapes.rs`: the vServer message and ID, the VKS
empty body without `Content-Type`, the vDB and load-balancer replies) also
requires that shape. Any other clean 404 is `InvalidResponse` with nothing sent
at the preflight and `NotSettled` after the mutation; an unproven volume DELETE
404 is `InvalidResponse`.

An absence receipt is carried: it is rechecked before every later attempt of the
operation, reads included, until a later receipt supersedes it. So a 404 that
lets a scan continue stays a source of the remaining reads and the write
decision, and a 404 that allows another settlement poll stays a source of that
poll until a later proof supersedes it. A clean 5xx that justifies an inventory
fallback is a source of each inventory request it authorizes and of the final
absence decision. If a fallback trigger has no proof or its recheck fails, the
operation stops before the next send, keeps the original safely classified
error, and leaves possible dispatch unconfirmed where a write may have landed.

### Membership and release

A response has one receipt identity and one byte charge, shared by every
consumer. For each screening policy it is checked under, at most three, the
receipt keeps the `(index root, eligible role)` pairs that screened clean under
that policy and the current traversal rules: one role mask per root, at most
1,537 bytes per policy and 4,611 per receipt, so at 1,512 live receipts at most
6,971,832 bytes plus fixed metadata. A consumer asking for a policy the receipt
has not been checked under gets that policy's own check, never another policy's
result. A receipt keeps one traversal record per policy. This state is released
with the receipt's last live reference in the scope; a new operation starts with
an empty checked set, and a change to the body or operands needs a new proof.

Traversal rules come from the full current eligible selector, including empty-
selector behavior and both ordinary and identifier Base64 decoding minima, and
are independent of the subset used to match candidate roots. While they are
unchanged, a recheck matches only current eligible memberships absent from the
checked set: a root a sibling made eligible without advancing the generation, a
role promotion or a newly eligible wire alias. When they change, each source the
decision uses gets a full screen against the current eligible memberships, and
its checked set and traversal record are replaced only after that screen
succeeds; a longer credential can enable a decoded view in which a shorter one's
hex spelling matches. That costs at most one full recheck per affected receipt
and policy in a decision. Equivalent selector setup is shared within a decision,
so a walk does not rebuild it for each receipt. Selector setup, membership
construction, comparison, minima selection and each scan are metered under the
decision's `ScanBudget`, and a budget refusal stops the dependent send. Checked
membership is published only after a complete clean current-generation check.

The admission generation authorizes use separately from the checked membership.
An attempt validates against the generation it hands off under and refuses on an
intervening change. A local typed decision checks its sources after the last
read, prepares the outcome, and publishes only while its check generation is
current under the same admission lock. Index borrows end before I/O or caller
code.

### Paging and caches

Fan-out ties each item to its producing page and carries any other pages that
establish selection or completeness. A continuation decision includes the prior
pages that contribute counts, duplicate detection, frozen metadata or a failed
search. The first request starts with its original sources, and each later
request keeps those sources and adds the applicable page proofs. A page used
only as output releases its body; a standalone billing history page keeps its
output projection, and billing history guards keep their Unicode credential
matching. A poll uses its stable target or acknowledgement plus the source of
any response-driven continuation.

Discovery's by-value lookup is deduplicated with an explicit handle for the same
receipt. A selected metadata reply is bound for the headers it supplies, even
with a caller-configured project. Endpoint zone caches publish each UUID with
its proof, a terminal guard refusal propagates through endpoint region lookup,
and a clean region inventory that selects a fallback is a source of the request
it selects. Paced price catalogues keep Go's single-value decode, whole-stream
screening, pacing, status policy and bounds, with decoded operands and
identifier roles bound to their exact receipt; storage request headers use the
region proof and quote bodies use the selected catalogue proofs. Monitor's
scrub, wire-response accounting and subordinate dispatch classification still
apply, and a refused admission check leaves dispatch observers untouched.

### Decision identity

A decision read verifies identity with or without a target lock, as Go's
[decision identity contract][go-decision] does. One crate-private helper runs
the probes for both; `TargetLock` adds its bearer pin and frozen request
allowlist, and no ordinary read gains a probe. An unlocked decision needs
default endpoints only for its resource product, probes and sign-in, checked
before a paid write it confirms.

The helper admits one bearer, then sends Go's caller probe, the project probe
where the route declares one, and the resource read with those exact bytes and
no provider lookup between them. The resource request must match the declared
route with an empty query; any redirect is `InvalidResponse`, and probes refuse
cookies and never recurse or refresh themselves. Probes and resource share one
eligible 401 recovery under the route's retry rules: the pass and its cached
identity are discarded, the bearer refreshed and the probes rerun. Where Go
resolves a project from the project probe, as the VPC and route-table deletes
do, it comes from that reply by strict membership, even if configured, and every
later request of the delete uses it instead of session discovery.

An operation keeps its first verified caller and one cache of successful
identities for locked and unlocked decisions, keyed by bearer digest, decision
route and requested project; a failure is never cached. Identity state keeps
digests under a random zeroizing key, never a bearer. A different caller revokes
the operation: nothing more is sent or released, `InvalidResponse` before a
mutation and `NotSettled` after, without response-derived output. An unlocked
read may reverify a replacement bearer for the same caller and project; a lock
keeps its pin, and VKS keeps its same-credential rule.

Each probe carries the decision's prerequisite sources, the project probe adds
the caller receipt, and the resource adds both. Success and absence keep that
union with the resource receipt; an identity reply alone proves no absence.
Database create confirmation polls through the helper, and a probe failure
interrupts it with `NotSettled`. A server delete checks each retained volume
through an unlocked decision after its locked wait: only a proven absence
removes the ID; an ordinary failure or a complete, clean probe refusal keeps it.

[go-decision]:
  https://github.com/dannyota/vngcloud/blob/v1.8.7/docs/design/decision-reads-api.md

### Target lock

Deletes of a compute server, volume, VPC, route table, VKS cluster, vDB
instance, vLB load balancer, listener or pool, and GLB load balancer, listener
or pool, and the monitor email, SMS and synthetic quota deletes, with or without
a wait, run under one crate-private `TargetLock` (in
`wire/product/target_lock.rs`), matching Go's v1.8.7 `TargetLock`. Below, the
mutation is the DELETE, or the POST Go uses for a vDB instance. With an endpoint
override such a delete refuses before any sign-in or send. The only exception is
a debug test build whose every override is a registered loopback fixture,
checked through one session query: release builds refuse even if Cargo enables
`test-support`. An explicit sign-in URL override always refuses, and a built-in
service-account or IAM user provider is admitted only when its sign-in is itself
a registered loopback fixture, so a real bearer never reaches a loopback
product. Custom and built-in providers are admitted this way only in crate unit
tests; the external `test-support` feature admits static providers alone, so no
outside caller can pair a locked delete or paid write override with a custom or
built-in provider.

The operation first runs the identity probes Go sends, in Go's order, then reads
the target; both refuse redirects and cookies. A missing target is `NotFound`
only on the route's observed missing reply; any other 404 is `InvalidResponse`
and nothing more is sent. The lock binds from that clean preflight and the
identity receipts of the same operation: one region, product, verified caller,
bearer and exact target, plus the project when the target is project-scoped, and
it fails closed if any receipt is missing or they disagree. A target is
project-scoped exactly when Go's decision target carries a project; the monitor
quota targets carry none, so a session project resolved while such a delete is
pending does not touch its lock. The caller comes from the identity probe Go
sends. The project comes from a probe exactly on the routes where Go's v1.8.7
decision routes send one (`projectProbes` in
`internal/core/decision_routes*.go`); elsewhere it is the session-resolved
project, configured or discovered under discovery's own admission. Through the
operation's [decision identity](#decision-identity) cache, the probes repeat
before the first send on each decision route not yet seen, the mutation's and
each confirmation's decision route included; a read Go pre-authorizes under an
already probed route, such as the synthetic quota delete's detail read, adds no
probe. After activation the probes carry the lock's sources and are checked
against it. No probe Go does not send is added. Guard reads whose IDs come from
earlier replies, such as a vLB child's readiness and a GLB listener's pools,
stay unlocked decision reads before binding, with their route's
[identity](#decision-identity) verified, as Go binds after them, and the GLB
pool wait routes they discover are declared before activation. Binding freezes
the mutation and each declared wait read: method, exact URL, path IDs, absence
and refusal rule, and source slots. A wait read may also carry the poll receipts
the frozen wait descriptor declares, as Go's wait descriptors do. Reads Go keeps
outside its lock stay outside ours: a compute server delete lists the server's
volumes before binding and checks each volume's absence after the locked wait as
a separate [decision](#decision-identity), as `compute/delete_server.go` does,
and the synthetic quota detail read Go sends before its decision route stays an
ordinary guarded read that activation takes as a preflight source. Any other
read the operation sends after activation goes out under the lock even where Go
leaves it unpinned, such as the synthetic quota delete's second detail read: it
adds no request, compares the bearer pin like every locked send, and its receipt
is consumed only inside that delete; this is a
[difference](#differences-from-vngcloud) from Go.

A vLB listener or pool delete refused as busy retries under a rebound lock, as
Go's `BindTarget` makes a fresh lock: the rebind takes only the retry's fresh
preflight and guard receipts plus the cached identity probes, keeps the key,
bearer pin, caller digest, project and frozen URLs, rejects any receipt of the
earlier attempt, and does not restore the 401 refresh an earlier pass used.

The lock lives for one operation, except that an unresolved monitor email, SMS
or synthetic quota delete keeps it in `monitor::Client`'s quota ledger, so a
later quota call reconciles under the original delete's caller and bearer pin,
with its detail reads locked. The ledger keeps the lock and the bound sources as
cached proofs, as above, and no matcher or scope state.

The lock keeps no bearer. Its 32-byte random key is made for the operation
before the first identity probe and kept in zeroizing memory. That first send
pins the HMAC-SHA256 of the raw bearer bytes. Before activation, a 401 allows
Go's single refresh, which discards the pin and every receipt of the aborted
pass and restarts the probes and preflight under the new bearer, keeping only a
keyed digest of the caller when one was verified before the 401, so a different
caller after the refresh revokes the lock, as Go keeps its bound principal; a
second 401 is `Unauthorized` with no further refresh, and no other retry
replaces the pin. The lock activates once the preflight and identity receipts
bind. Every send after the pin is set compares the digest of the chosen
credential in constant time before any header is built, and a revoked lock
refuses before a credential is chosen. `TargetLock` has a redacted `Debug`.

A caller, bearer or target mismatch revokes the lock for the operation and
nothing more is sent. Before the mutation may have reached the provider the
outcome is `InvalidResponse`, as Go's `decision identity revoked`; after it,
`NotSettled` with nothing reported deleted. A mutation whose only send got 401
stays `Unauthorized`. The preflight, probes, mutation and wait reads refuse
redirects and send no cookies; a redirected mutation ends at once with no retry
or poll and nothing reported deleted. Deletion is reported only on the route's
observed absence reply under the locked URL, and the locked project for a
project-scoped target; a monitor quota delete reports it as its quota output.
Any other 404 or a redirect is `NotSettled`. The lock reuses the absence
receipt's exact target binding and the per-attempt source recheck, adds no
receipt slots and leaves the exhaustion classification unchanged.

## Bounds

Live receipt bodies and decoded operands share one 64 MiB cap per operation.
Distinct live receipt counts and bytes use checked arithmetic. Each operation
has 512 ordinary receipt slots and one pool of 1,000 page slots shared by all
its walks. A receipt keeps one accounting class for its life, sharing a
producing page adds no slot, and a slot is released at the receipt's last use.
The first receipt beyond either pool or the byte cap fails with a typed guard
failure before any dependent send. A receipt or work limit never proves absence
or completeness. Full-body screening covers every source page, including fields
outside the paging operands. Billing keeps its 100-page and 32 MiB walk limits
and compute its 50-page limits; a channel lookup can use all 1,000 page slots.

## Test-build check

In SDK unit and test-support builds, the sender checks a test-only ledger before
handoff, within the outer response-screening scope that
`RequestContext::with_response_screening` sets for an in-process CLI command;
nested SDK calls share it. Every accepted decoded response gets a producer
identity, and the values its decoder kept are registered at the shared typed,
raw and catalogue decode boundaries as part of consuming the response, never the
raw reply, so a field the decoder drops cannot block a later request. A typed
decode serializes its decoded output. Public output models keep their existing
`Serialize`; private wire types derive it only in builds that have the check.
Serialization skips receipt and evidence handles but includes the values inside
`Guarded<T>` and `AcknowledgedId`, and skips every secret-bearing field, whether
a `Secret`, a token or a plain string that holds a secret before it is wrapped.
The ledger maps both wire names and Go output names to operand and identifier
roles and static labels, and ignores redaction markers. A raw or catalogue
decode registers its final decoded projection. An accepted decode that keeps no
operands records an empty accepted entry, distinct from a discarded response, so
a later request can declare it. A refused or discarded response records an
explicit disposition. A decoder that consumes a response without recording its
disposition fails the test before the next send or at scope exit. Every declared
decoded source must have a producer entry in the current scope; a classified
error source, such as a 5xx fallback trigger, needs none. The scope is
task-local, so a command that starts another task propagates it explicitly.
Cached values sit behind a private accessor that registers the cached producer
and its cached decoded value, never the raw receipt body, in the current scope
before returning the value with its proof, even when a request declares no
sources. Production builds compile all of this out. The check covers both test
suites.

Values the caller supplies are origin inputs. They are the non-secret leaf
scalars the caller actually set, registered by the phase that already parses or
reads them, before the first request: CLI arguments and flags, non-secret
`--cli-input-json` and data files after their guards allow reading them, and the
region and project ID that `Config` selected offline. A public SDK call made
while the outer scope is unsealed registers its non-secret input scalars and its
client's offline-selected region and project ID, so SDK tests need no extra
fixture code. Public inputs do not record which fields the caller set, so an SDK
input field equal to its type's default value counts as unset. Credentials,
secret-bearing files or stdin such as passwords and private keys, environment
and profile entries that `Config` did not select, flag names, unset defaults,
and session or discovered state are never origin inputs; public data read from
stdin, such as a certificate, is one. Fields of free-form inputs, such as quote
JSON, IAM conditions and monitor filters, carry no secret classification, so
they are not origin inputs and tests keep them distinct from response values.
Text and JSON inputs are normalized as `go_json` decodes them, and outbound JSON
query values and request bodies are normalized the same way before comparison. A
decimal integer and its decimal string form match each other in both directions.
Origin inputs are sealed when the outer scope sends its first request, so a
later or nested call cannot add any; a CLI value copied from one call's output
into the next therefore stays unexplained.

An outgoing operand equal to an origin input is explained even when an earlier
response held the same value: bytes the caller supplied before any request
cannot carry anything from that response. Origin inputs explain only their own
values, so a request that uses an earlier response still declares it. The check
cannot see a decision-only source, such as an eligibility, readiness or poll
read on a caller-supplied target whose operands are all origin inputs; the
per-parent late-credential tests prove those declarations. Dependency and
two-call tests keep response-derived values distinct from every origin input.

The ledger records declared operand fields at any length, identifier-role values
in nested fields, array members and nonstandard ID names, and other strings of
at least eight bytes with a non-digit, excluding protocol literals by role. It
compares complete decoded operands in path segments, query values including
JSON-valued parameters, application headers and JSON body scalars, matching
identifier decimal strings to their numeric form, and ignores authentication
headers. Ordinary numbers, booleans and arithmetic are left to the declaration
and to review unless named as operand fields. The ledger keeps bounded
fingerprints of exact typed values with static field labels, and its failures
report only those labels. An unexplained match fails the test before send, and
ledger overflow fails rather than dropping candidates.

A fixture may exempt one independently supplied value at one identified request
occurrence and operand slot, naming the fixture, operation, occurrence, slot and
value; it varies the peer value to prove the outgoing operand stays equal to the
independent input. Dependency tests use distinct values so a declaration for the
wrong producer fails, and test each authorizing parent alone. A dependency that
crosses public calls uses a composite SDK operation, an opaque proof-bearing
input or an existing session source; public signatures stay unchanged.

## Differences from vngcloud

The [architecture](architecture.md#differences-from-the-baseline) lists them:
guard redirects end the operation where Go follows eligible same-origin
redirects; a lone case variant, or a source reply that reflects a credential
admitted later, refuses where Go continues; and source walks keep their receipts
under the aggregate bounds above, which Go does not have. A read kept inside a
delete's activated [target lock](#target-lock) compares the bearer pin even
where Go leaves that read unpinned, so a credential change before it refuses the
read.
