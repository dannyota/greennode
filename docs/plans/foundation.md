# Foundation plan

Remaining work from an empty SDK and a one-command tool to the first crates.io release and parallel service work. The [architecture](../design/architecture.md) owns the contract and [workflow](../../instructions/workflow.md) owns how a task runs. Delete a task when it lands and this file when all of it has.

## Shared files

The primary is the integration owner of the workspace `Cargo.toml`, `Cargo.lock`, each crate's `Cargo.toml`, `crates/greennode-sdk/src/lib.rs`, `crates/greennode/src/cli.rs` and `src/services/mod.rs`, the `Makefile`, the workflows, and the AGENTS.md code map. A brief may hand a worker named lines or one named shared file for that task only; the brief says exactly which. The primary regenerates the lockfile when merging. A new shared type, or a change to one, lands before the tasks that depend on it.

## Order

Tasks 15 and 16 run now. Task 10 waits for the owner. Task 14, services, has landed: every baseline command ships.

## Tasks

- [ ] **10. Live read check.** The billing template, its reads and the frame have landed. The owner approves one read-only live billing run; until then live behavior stays unverified.
- [ ] **15. Request sources.** Every request built from an earlier response declares that response as its source; the [request sources plan](request-sources.md) owns the tasks.
- [ ] **16. Baseline 1.8.7.** Adopt vngcloud's changes from `v1.8.0` to `v1.8.7`; the [baseline plan](baseline-1.8.7.md) owns the tasks.
