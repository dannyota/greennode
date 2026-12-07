# Decision identity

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
removes the ID. A complete, clean 400 to 599 reply to a probe or to the volume
read keeps it, as does a genuine failure before response headers on the volume
read. The kept ID carries that reply's source through the remaining scan and the
final result, and a provider code of `InvalidResponse` does not make a clean
reply a local refusal. A refusal, a body failure after headers or a missing
receipt stops the scan.

[go-decision]:
  https://github.com/dannyota/vngcloud/blob/v1.8.7/docs/design/decision-reads-api.md
