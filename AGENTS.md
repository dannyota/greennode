# greennode: guide for coding agents

Shared rules live here and in `instructions/`. [CLAUDE.md](CLAUDE.md) adds Claude Code details. Read the topic instructions for the work in hand.

## State

`greennode` is Danny's personal, unofficial Rust SDK and AWS-style command-line tool for GreenNode, formerly VNG Cloud. Its compatibility baseline is [vngcloud](https://github.com/dannyota/vngcloud), the Go SDK and CLI whose commands, flags and output it matches. It is licensed under Apache-2.0 and not affiliated with GreenNode or VNG. Two crates publish to crates.io: `greennode-sdk` and the tool `greennode`. The repository and CI logs are public.

The SDK has configuration, both sign-in kinds with the token cache, the request stack, project discovery and the shared quote code. The tool ships `version`, `configure`, and commands for backup, billing, cdn, compute, containerregistry, database, dns, globalloadbalancer, iam, loadbalancer, monitor, network, portal, pricing, project, storage, tagging, vks and volume, which covers every command of the baseline; `crates/greennode/tests/parity/shipped-commands.json` lists them.

## Map

|Question|Entry point|
|-|-|
|What should the product become?|[Architecture](docs/design/architecture.md)|
|How are settings, profiles, and the vngcloud fallback resolved?|[Configuration design](docs/design/config.md)|
|What is the SDK's public interface, and how may it send requests?|[SDK design](docs/design/sdk.md) and [request policies](docs/design/sdk-requests.md); [credential screening](docs/design/sdk-screening.md), [request sources](docs/design/sdk-sources.md) and [matcher](docs/design/sdk-matcher.md)|
|How are commands declared, guarded, run, and printed?|[CLI design](docs/design/cli.md) and [CLI output](docs/design/cli-output.md)|
|What must hold for credentials, requests, and writes?|[Security design](docs/design/security.md)|
|How does a version reach crates.io?|[Release design](docs/design/release.md); [Mac recovery](docs/design/release-first.md)|
|Why was a choice made?|[ADRs](docs/adr/README.md)|
|What work remains, in what order?|A plan under `docs/plans/`, when one is open|
|How should documents and comments be written?|[Engineering standard](docs/standards/engineering.md)|
|What did the Go CLI do?|The [baseline](instructions/compatibility.md#baseline), `vngcloud` at tag `v1.8.7`|
|What does the system do now?|Code and tests|

|Doing|Read first|
|-|-|
|Planning, briefing, implementing, reviewing|[Workflow](instructions/workflow.md)|
|Working as a briefed implementer or reviewer|[Roles](instructions/roles.md)|
|Adding a command or service compatible with vngcloud|[Compatibility](instructions/compatibility.md)|
|Writing Rust|[Rust](instructions/rust.md)|
|Writing or running tests|[Testing](instructions/testing.md)|
|Touching auth, credentials, writes, dependencies, or workflows|[Security](instructions/security.md)|
|Writing documents|[Documentation](instructions/documentation.md)|

Direct owner instructions and platform safety rules come first. An accepted ADR wins over design text, and a greennode design wins over the baseline and over a plan. The baseline decides any behavior no greennode design covers. Code and tests describe current behavior; a disagreement with the design is a defect to repair or a gap the plan tracks.

## Code map

|Path|Owns|
|-|-|
|`crates/greennode/src/main.rs`|Process entry: passes arguments and streams to `cli::run`|
|`crates/greennode/src/cli.rs`, `src/cli/root.rs`|Root command, global flags, help, and `version`|
|`crates/greennode/src/cli/op.rs`, `src/services/mod.rs`|Operation declarations and the service registry|
|`crates/greennode/tests/parity.rs`, `tests/parity/`|Parity with the baseline's command list, and the shipped-command inventory|
|`crates/greennode/tests/cli.rs`|Process tests of the built binary|
|`crates/greennode/src/cli/render.rs`, `src/cli/render/`|Go-compatible JSON writer, projection with dynamic-map redaction, table and text renderers|
|`crates/greennode/tests/render.rs`, `tests/fixtures/render/`|Golden inventory and float corpus from the baseline|
|`crates/greennode/src/cli/query/`, `licenses/`, `tests/fixtures/query/`|go-jmespath v0.4.0 semantics, derived from its source: lexer, parser, `compile`, evaluation and all built-in functions; its license and compliance suite|
|`crates/greennode-sdk/src/go_text/`, `licenses/`, `scripts/go-text-tables/`, `tests/fixtures/go_text/`|Go-compatible `html.UnescapeString`, `strconv.Quote` and `strings.ToUpper`, `ToLower` and `EqualFold`, derived from Go's source, plus the letter/digit and Go case tables behind the monitor credential-key check (crate-private; the case helpers and the shared credential-key normalization reach the CLI through the hidden `go_case` module): tables generated from Go's source with Go's BSD license, and a Go-rendered corpus|
|`crates/greennode-sdk/src/go_json.rs`|Go-compatible encoding/json top-level scanner, derived from Go's source, with its `RawMessage` extent rules, shared by guarded catalogue requests and budgeted project discovery, and the reserved JSON key check every JSON intake runs, under Go's BSD licence (crate-private; the check reaches the CLI through the hidden `json_intake` module)|
|`crates/greennode-sdk/src/lib.rs`|SDK crate root and re-exports|
|`crates/greennode-sdk/src/{context,clock,secret,token,error,source,event}.rs`, `src/model/`|Shared contracts: request context, clock, secrets, tokens, errors, configuration source, debug events, list models|
|`crates/greennode-sdk/src/config/`, `src/provider.rs`, `src/file_diagnostic.rs`|Configuration: INI readers, safe file opening with the alias check, mode and path selection, settings resolution, credential selection; public `Config::load`, `Config::resolve_profile`, `ResolvedProfile`, `CredentialsProvider`, `FileDiagnostic`|
|`crates/greennode-sdk/src/billing/`, `crates/greennode/src/services/billing.rs`, `src/services/billing/`|The billing service: SDK client, models and private envelope; CLI operations; the template every service copies|
|`crates/greennode-sdk/src/<service>/`, `crates/greennode/src/services/<service>.rs`, `src/services/<service>/`, `scripts/<service>-goldens/`|Each other service, on the billing template: SDK client and models, CLI operations, and the generator for its Go-rendered goldens|
|`crates/greennode-sdk/src/wire/s3/`, `src/storage/object/`|Signed S3: `ObjectConfig` and `ObjectClient`, SigV4 signing over the raw path and query, the pinned regional origin, bounded XML documents with DTD and entity refusal, S3 error codes and user metadata (`wire/s3/` is crate-private)|
|`crates/greennode-sdk/src/storage/buckets/`|Storage bucket reads and writes, including CORS, policy, encryption and versioning, over the bearer-authenticated management API|
|`crates/greennode-sdk/src/billing_resources/`|Shared billing resource inventory, account lookup and auto-renew transport for billing, storage and network (crate-private)|
|`crates/greennode-sdk/src/quote/`|Shared price catalog, quote request and quote input code reused by pricing, volume, compute, storage, network and monitor, and the Go-compatible quote serializer (`quote/go_marshal.rs`) used to screen quotes as Go marshals them (crate-private)|
|`crates/greennode-sdk/src/quote/catalog/corpus.rs`, `tests/fixtures/price_catalogue/`, `scripts/price-catalogue-goldens/`|Price-catalogue decoding parity: the corpus test and the generator that runs Go's own catalogue decoders over row variants|
|`crates/greennode/src/cli/secret_file.rs`, `src/cli/password.rs`, `src/cli/stdin.rs`|Shared secret-file delivery, post-guard password input and deadline-bounded stdin|
|`crates/greennode/src/cli/object_files.rs`, `src/cli/object_files/`, `src/services/storage/objects/`|Storage object commands: S3 credentials file, upload source snapshot, download destination publication, and transfer limits|
|`crates/greennode-sdk/src/cache/`|Token cache: safe path selection, the anchored Unix store, the lock, the entry format and the one-time-code marker (crate-private)|
|`crates/greennode-sdk/src/session/`|Built-in token sources: the service-account and IAM user sources with the cache, the one-time-code marker, single-flight refresh and rejection rules (crate-private)|
|`crates/greennode-sdk/src/discovery/`|Project discovery: the region's projects read, selection and the shared discovery gate (crate-private)|
|`crates/greennode-sdk/src/config/session/tests/queries.rs`, `tests/monitor.rs`|Session project access and auth and endpoint query tests, and the monitor quota scrub test that needs a sign-in endpoint hook|
|`crates/greennode-sdk/src/endpoint/`|Endpoint defaults, validation, and route assembly (crate-private)|
|`crates/greennode-sdk/src/wire/`|HTTPS-only connection builder, the bounded single-send step with gzip, product redirect, retry and 401 decisions, the product send loop, the operation client with strict schema decoding and Go's lossy string decoding (`wire/product/lossy.rs`), safe response classification, the shared absence proof and per-route missing shapes (`wire/product/absence.rs`, `absence/`), the credential matcher index (`wire/product/response/index/`), operation admission and the sign-in manifest (`wire/product/evidence/matcher.rs`, `manifest.rs`), declared clean failures with their request targets and classified receipts (`wire/product/options.rs`, `operation/target.rs`, `operation/terminal.rs`, `sender/response_body/classified.rs`, `absence/classified.rs`), the typed receipt accessors and their checked caller inventory (`error/receipts.rs`, `wire/product/absence/accessors.rs`, `wire/product/operation/tests/caller_inventory.txt`), declared request-source receipts with the operation receipt pool (`wire/product/guard/receipt.rs`, `exit/receipts.rs`, `evidence/receipts.rs`), request identifier roles (`wire/product/request_roles.rs`), strict token validation, the service-account exchange, the IAM user sign-in with PKCE, cookies and TOTP, and the loopback TLS test server (crate-private)|
|`crates/greennode-sdk/src/wire/product/decision.rs`, `decision/`|[Decision identity](docs/design/sdk-decision-identity.md) shared by locked and unlocked decision reads: the route descriptor, caller and project probes, the per-operation identity cache, exact-route request matching, the shared 401 recovery and the clean probe-refusal marker (crate-private)|
|`crates/greennode-sdk/src/wire/product/target_lock.rs`, `target_lock/`|The delete target lock: identity probes in Go's order, the caller, project and bearer pin, the optional probe-verified project scope, endpoint-override refusal, 401 restart and Busy rebind (crate-private)|
|`crates/greennode-sdk/src/wire/test_server.rs`|Loopback TLS test server with path-aware identity-probe replies recorded in the request trace (test builds and the `test-support` feature)|
|`crates/greennode-sdk/src/wire/product/exit/flow/`|Test-build flow check: the source ledger, decoded-output projections, origin inputs and the scan that every public operation registers its input (compiled out of release builds)|
|`crates/greennode/src/cli/input.rs`, `src/cli/input/`|Operation input merging from flags and `--cli-input-json`, file input merged off the async runtime, and origin-input capture for the flow check|
|`scripts/`|Gates that `make check` and CI run, with their tests in `scripts/test/`|

The [architecture](docs/design/architecture.md#layout) owns the intended layout. Add a row here in the change that adds the path.

## Commands

`make check` passes on the exact tree before every commit; an implementer's passing run on that tree counts, and a clean rebase relies on CI. `make deny` and `make crate-age` when `Cargo.lock` changes. `make reference` clones the baseline. `make help` lists all targets.

## Roles

|Role|Who|Duty|
|-|-|-|
|Primary|The session the owner talks to|Decides, edits every design, writes documentation and plans, briefs, verifies, owns Git and shared files|
|Designer|GPT Sol|Drafts one design from a brief; never implements|
|Implementer|GPT Terra|One bounded task in named paths, with tests; never commits|
|Reviewer|Gemini Carbon for designs and the primary's work, GPT Sol for code|Independent review of designs, ADRs, and code; never edits files or changes Git|

|Work|First choice|Fallback|Claude stand-in|
|-|-|-|-|
|Write a design|Sol (`sol`)|Gemini Neon|Opus|
|Review a design, ADR, or the primary's work|Gemini Carbon|Astra (`astra`)|Fable|
|Implement|Terra (`terra`)|Gemini Neon|Sonnet|
|Review code|Sol (`sol`)|Gemini Carbon|Opus|

Each name is a model family that resolves to its newest model, so plans, briefs, and notes name the family or role, never a versioned model ID. Carbon, Astra and Fable review only; they never write code. A reviewer always runs on a different model from the author, never fixes the work it reviewed, and a worker's self-review never counts. A designer never implements the design it drafted. The owner chooses the primary session's model. Worker rules live in [roles](instructions/roles.md).

## Rules for every task

1. Start with `git status --short`. Existing changes belong to someone else unless the brief says otherwise.
2. Put security before features and convenience. Never read, print, or commit credential values, including `.env`, `~/.greennode`, and `~/.vngcloud`.
3. Keep the compatibility contract: command names, flags, output keys, query keys, and exit codes match the [baseline](instructions/compatibility.md#baseline) except where the [architecture](docs/design/architecture.md#differences-from-the-baseline) says otherwise. Report a needed difference instead of deciding it.
4. Write no code comments except the exceptions in the [engineering standard](docs/standards/engineering.md#code-comments). Put decisions in the design that owns them.
5. Tests stay hermetic: loopback servers, toy credentials, temporary directories, and no call to the real GreenNode API.
6. Live calls to GreenNode need the owner's approval for that run. Workers never make them.
7. Report exact files and checks, including failures and skipped checks. Never claim verification that did not run.

## Git and GitHub

- Run `gh` as `dannyota`: prefix it with `GH_TOKEN=$(gh auth token -u dannyota)` and pass `--repo dannyota/greennode`. Never run `gh auth switch` or change git config.
- Push with `GH_TOKEN=$(gh auth token -u dannyota) git -c credential.helper= -c 'credential.helper=!gh auth git-credential' push`.
- Use one worktree per task under `.worktrees/`. Every change lands through a pull request against `master`. Only the primary edits the [shared files](instructions/workflow.md#shared-files), unless a brief hands a named one to a worker for that task.
- The primary commits, pushes, opens pull requests, and merges with a merge commit when the `ci` check is green on the exact head and an independent review passes. CodeQL is not awaited. Documentation-only changes and changes only to agent setup (`AGENTS.md`, `CLAUDE.md`, `instructions/`) need no independent review unless they set a design or ADR.
- Tags, releases, and crates.io publishing need the owner's approval each time.
- Commits are signed. Use Conventional Commits. Messages describe the change only and never mention agents, AI, or automated assistance. Stage named paths; never use `git add -A` or `git add .`. Never use `git stash`.

## Gotchas

- The shell `sed` is GNU, so `sed -i ''` fails. Edit files with the Edit tool or Python.
- The Bash tool runs zsh: `$var` does not word-split and a glob that matches nothing aborts the command. Write multi-step scripts to the scratchpad and run them with `bash`.
- The length gate fails when a capped file shrinks. Lower its cap in `scripts/lengths-baseline.txt`.
- Never print request bodies, tokens, or credential values in test assertion messages. CodeQL flags them as cleartext logging.
- `.reference/` is a git-ignored clone of another repository. Never edit it, and never copy from its `examples/` output or any `.env`.
- A new worktree has no `node_modules`. Run `npm ci --ignore-scripts` in it before `make check`.
- A worktree sits inside the main checkout, so Cargo there needs the worktree's own workspace `Cargo.toml`. Branch every worktree from a commit that has it.
- Once the fallback exists, the built tool can reach a real account through `~/.vngcloud`. Run it only with a cleared environment and a temporary home.
