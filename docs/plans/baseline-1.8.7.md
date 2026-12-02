# Baseline 1.8.7 plan

Moves the parity baseline from vngcloud `v1.8.0` to `v1.8.7`. The [architecture](../design/architecture.md#differences-from-the-baseline) keeps its stricter admission limits, exact-source rules and metadata-only debug output; this plan adopts Go's user-visible changes around them. Delete a task when it lands and this file when all of it has.

Go references are relative to `.reference/vngcloud/`. Every v1.7.0 to v1.8.2 catalogue and NAT addition the [foundation plan](foundation.md) listed is already on `master`.

## Order

Strict JSON input, exact delete absence, storage renewal by region UUID, value-free diagnostics and the shared exhaustion classification (v1.8.6: `InvalidResponse` before a possible mutation, `NotSettled` after, `QuotaStatusIncomplete` for quota status) have landed. Tasks 1 to 4 follow the request-sources task for their service. Task 5 lands last.

## Tasks

1. **Compute, pricing, load balancers, volume and storage quotes (v1.8.6).** Apply the shared exhaustion classification to each operation Go scoped in v1.8.6 and carry quote and catalogue operands through request-sources tasks 5, 6 and 10. Go `compute/*`, `pricing/{pricing,response_security}.go`, `loadbalancer/{create_load_balancer,resize_load_balancer,price_guard}.go`, `globalloadbalancer/child_*.go`, `volume/*`, `storage/project_quote.go`.
2. **Network (v1.8.6).** Inventory and region cache first (the cache keeps its source receipt and refuses an exhausted or reflecting row), then endpoints and NAT quotes, then ACL, route, security-group and subnet writes, through request-sources tasks 7 and 8.
3. **Monitor (v1.8.6).** Check-alarm and response-time fan-out, then check, channel and OTP privacy, then quota status and the order ledger: on exhaustion a possibly sent attempt stays blocked with its reconcile guidance and status keeps `QuotaStatusIncomplete`. Uses request-sources task 9.
4. **Delete confirmation evidence (v1.8.7).** Deletes of a server, volume, VPC, route table, VKS cluster, database, load balancer, listener or pool, and global load balancer, listener or pool report deleted only on the observed absence reply, without redirects, under the caller, project and bearer the preflight fixed; any other 404, a redirect or a credential change is `NotSettled`. A missing target at preflight is `NotFound` only when proven, otherwise `InvalidResponse` with nothing sent; an unproven volume DELETE 404 is `InvalidResponse`; a DELETE whose only send got 401 is `Unauthorized`. Email and SMS quota deletes confirm only on the exact `Not found <kind> quota` reply. Cleanup after a failed SSH key, S3 key or service-account create counts only a direct success or the evidenced already-deleted reply. With an endpoint override these deletes refuse before sending. Most of this rides on request-sources receipts already on `master`; close the gaps per service with the tasks above. Go `docs/plans/decision-reads.md`, `RELEASE_NOTES.md` v1.8.7.
5. **Pin v1.8.7.** Refresh the help fixture for v1.8.5's 26 guard-note corrections, IAM precedence, NAT HCM evidence, pricing `estimate` and volume notes, and drop exceptions the refreshed baseline no longer needs. Point `instructions/compatibility.md`, `AGENTS.md`, `make reference`, the golden generators and the help fixture at `v1.8.7`, regenerate every golden, and record any remaining difference in the architecture.
