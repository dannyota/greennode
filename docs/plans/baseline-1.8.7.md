# Baseline 1.8.7 plan

Moves the parity baseline from vngcloud `v1.8.0` to `v1.8.7`. The [architecture](../design/architecture.md#differences-from-the-baseline) keeps its stricter admission limits, exact-source rules and metadata-only debug output; this plan adopts Go's user-visible changes around them. Delete a task when it lands and this file when all of it has.

Go references are relative to `.reference/vngcloud/`. Every v1.7.0 to v1.8.2 catalogue and NAT addition the [foundation plan](foundation.md) listed is already on `master`.

## Order

Strict JSON input, exact delete absence, storage renewal by region UUID, value-free diagnostics, the shared exhaustion classification (v1.8.6: `InvalidResponse` before a possible mutation, `NotSettled` after, `QuotaStatusIncomplete` for quota status), the compute, pricing, load balancer, volume and storage quote changes, the network changes, the monitor changes and delete confirmation evidence have landed. Task 5 lands last.

## Tasks

5. **Pin v1.8.7.** Refresh the help fixture for v1.8.5's 26 guard-note corrections, IAM precedence, NAT HCM evidence, pricing `estimate` and volume notes, and drop exceptions the refreshed baseline no longer needs. Point `instructions/compatibility.md`, `AGENTS.md`, `make reference`, the golden generators and the help fixture at `v1.8.7`, regenerate every golden, and record any remaining difference in the architecture.
