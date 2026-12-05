# SDK credential screening

The SDK sends credentials, and a peer can reflect one back in a response. This
design owns how every response, retained value, decision, error and CLI byte is
checked for a reflected credential. [Request policies](sdk-requests.md) own the
senders and their bounds; [security](security.md) owns what must never be shown.

## Approaches

- Screen per service. Each review round found variants of the same gap, so this
  is not maintainable.
- Screen once at decode. Values can change after decoding: retained values meet
  later tokens, local errors are built later, and the CLI re-renders output.
- Detect centrally, require a declared outcome per operation, and recheck at
  every decision and exit. Take this approach: a service cannot skip screening
  by omission.

## Matching

Decoders may receive bounded response bytes and typed status internally. Accept
peer error codes and message fields only through the operation's safe
classifier. On credential-bearing or secret-bearing paths withhold fields that
are not known safe; use status fallback and fixed diagnostics. Even a field that
looks like an identifier can be a reflected credential. When any credential was
sent, keep only `code` and `message`, and withhold a message with non-ASCII
text, a credential field marker or a sent credential in any encoding; this is
stricter than Go, which case-folds Unicode. "Any encoding" means the literal,
percent and JSON-escape forms anywhere at any length, and Base64, Base64URL and
lowercase-compared hex forms by these rules: a whole encoding of eight or more
characters, a stable fragment of seven or more (the part of the encoding that
does not depend on neighbouring bytes, at each of the three alignments), and a
hex form of seven or more match anywhere; a shorter whole encoding matches only
when bounded, that is when neither neighbour is an ASCII letter or digit, nor
`+` or `/` for Base64, nor `-` or `_` for Base64URL. Identifier checks match
every form anywhere. Withhold any peer `code` or `message` containing `/`, `\`,
`@`, `www.` in any case, or a colon followed by anything but whitespace or the
end; this closed rule stands in for URL detection. Never expose raw headers,
response bodies, unbounded peer text, URLs, or decode errors via an error
source, capture, or debug event.

The sender records every credential it sends, including the exact header values
as sent, before the bytes leave, so a failure or a dropped future keeps them.
Per-attempt credentials stay available only within the logical request,
including across retries; the monitor quota ledger below and the sign-in
manifest are the only places admitted evidence carries across calls. The
[credential matcher](sdk-matcher.md) admits each credential before the send it
guards, keeps one bounded index per logical operation and charges every scan to
one work allowance per input.

## Screening a body

One shared screener checks a peer body: its bytes as received (spanning a key,
delimiter or raw escape), numbers as received, and each decoded string, with the
identifier check for everything under a key whose last word (split at `_`, `-`
or a lower-to-upper case change) is `id`, `ids`, `uuid` or `uuids` in any case,
compared with Go's simple folding (ASCII case, plus U+017F to `s` and U+212A to
`k`); typed models declare their identifier fields by wire name so a rename
keeps the role. Ordinary authenticated responses, the billing account lookup
included, must be one JSON value, and opaque responses get a byte scan. Price
catalogue and project discovery reads screen the whole body as a stream of
values, then require one JSON value as Go's `json.Unmarshal` does, so a trailing
value is `InvalidResponse`. Project discovery screens an error body as a stream
of JSON values before any retry; one that starts as structured JSON and breaks
is indeterminate, while plain text and HTML are text. The result is clean,
reflected or indeterminate, and only clean permits a decision; budget or depth
exhaustion is indeterminate. A 404 proves absence only when its body screens
clean and, on a delete route, matches the route's observed missing shape
([sources](sdk-sources.md#classified-responses)): before a write an unclean 404
refuses with nothing sent, after acceptance it leaves the outcome `NotSettled`.
A safe status stays visible as a diagnostic (`HttpStatus`) but is never itself
proof. A proof is bound to the request it answered. Plain-text and HTML 404
bodies that screen clean are clean.

Credentials are of three kinds. Transport credentials (bearers, client IDs and
secrets, Basic and Cookie headers, CSRF values, one-time codes) make a guard
read or a write acknowledgement that reflects them untrusted; an ordinary output
read declared `Redact` returns its screened projection instead. That projection
is released only when every kept field and the rendered output each screen clean
under the same budget, even if the whole body was indeterminate. Secrets an
operation submitted (a certificate passphrase) are redacted in its output, as Go
does. A newly issued secret is the only copy: from an otherwise unclean
acknowledgement only the declared secret field is taken, checked against the
transport credentials and delivered privately; every other field is withheld and
the outcome is unconfirmed. An ID from an acknowledgement stays bound to its
receipt for every later decision.

The sender screens every attempt before any response guard. Each operation
declares what a match does: refuse, redact (replace, then verify the
replacement), or deliver an issued secret privately after a final check against
the transport credentials.

## Decisions

A read that supplies a later request's path, query, headers or body, or decides
whether a request or write outcome is allowed, is a guard read: it refuses any
reflection and returns proofs, and the requests and decisions that depend on it
declare those proofs as their sources. [Request sources](sdk-sources.md) own the
rule, how proofs are kept and rechecked on every attempt, and their bounds.
Settlement loops share one guarded polling step that retires superseded
receipts. Every read after a write's dispatch is a guard read.

Project discovery is a guard read for every later request of its session. The
session keeps the discovery proof with the discovered project ID, whether read
or served from the cache, and the operation admission point rechecks it, under
the attempt's work allowance, before every attempt whose path, query, header
names or values, or body contain that ID, however the ID reached the request.
Admission looks for the ID in the percent-decoded path and query, including a
redirect target, in header names and values as sent, and in the body's bytes and
decoded JSON strings. A value taken from a later project metadata reply, such as
the portal user ID, carries that reply's proof the same way. Discovery keeps its
own Go-compatible decoding, accepted ID spellings and status diagnostics. A
project ID the caller supplied carries no discovery proof.

A value Go screens in its serialized form, such as the floating IP quote Go
marshals before its order, is retained as those Go-compatible bytes in Go's
field order and number spelling, and rechecked against the credentials of every
later attempt.

## Monitor writes

A monitor client and its clones keep one pending attempt per quota kind (email,
SMS and synthetic) under a shared gate, for the client's life or until it
settles. An entry keeps the exact intent and pre-write state, the observed
dispatch and status, the receipt-bound order reference, the payment state and
the admitted credential evidence, which later calls import and re-screen. A
possibly sent write stays pending after cancellation, an uncertain reply,
pending payment or `NoWait`; a refusal before dispatch or a definitive refusal
opens no entry, and only a guard read that proves the outcome clears one.
Settlement waits at most 30 seconds for an auto-renew setting, 60 for deletion
and 120 for orders, within the caller's context. A call that finds a pending
entry reconciles it first: a create under the pending attempt's own bound, and
renew, recover or ensure under the 120-second order bound. Go keeps the same
ledger (`monitor/quotas_write.go:129-173,324-350`,
`quotas_lifecycle.go:395-415`). A pending entry's reconcile guidance survives a
later exhaustion or screening refusal as the error's cause and reaches CLI
stderr screened, as Go's `quotaPending` does; once the retained credentials pass
the [matcher](sdk-matcher.md) bound, the guidance is withheld and the entry
stays blocked.

A channel create or update with a caller-supplied OTP sends its OTP validation
first. A failed validation or a missing code stops the channel change, which
reports `NotSent` even if validation reached the service; the validation receipt
is kept and rechecked until the channel change is sent. `send-channel-otp` is
itself the write (`monitor/otp.go:62-102`, `channels_write.go:169-200,348-376`).

The synthetic class read chooses the package route and quote terms of the
requests after it, so it is a guard read: its receipt and decoded rows are kept
and rechecked before each package read and the price request, for the public
catalogue too (`monitor/quotas_catalog.go:69,117-126`,
`quotas_synthetic_create.go:164,271`).

Before any request that can reflect them, the caller's channel address, header
and header values, OTP reference and code, and a check's URL, headers, query
values and body are admitted as local redaction values, with their decoded URL
parts, Bearer and Basic forms and the values of the first embedded JSON value.
Values recovered from a guard or confirmation response and a returned OTP code
are admitted as response-derived evidence before anything from that response is
validated, used or released; a value that cannot be admitted ends the operation
at once, with nothing sent before the write and the write possibly sent after it
(`monitor/privacy.go:36-121`, `privacy_check_fields.go:9-83`). These values are
withheld from errors, diagnostics and debug events; a check's typed output still
prints its configured URL, headers, query and body as the baseline does, per the
[security design](security.md), unless a value is a credential greennode sent.

## Exits

Output spellings apply only to kept values. A withheld status makes
`ApiError::status()` `None`; SDK code classifies from private evidence. Every
SDK result, partial and error, including its assembled text and `Debug`, is
rechecked at the SDK exit; public formatters render numbers the same under any
caller flags and screen both the compact and alternate `Debug` forms. The CLI
buffers each authenticated command's stdout and stderr and checks the exact
bytes before writing them. Rejected response evidence suppresses the buffered
output and any diagnostic built from it; a fresh CLI diagnostic is written only
after a clean screen.
