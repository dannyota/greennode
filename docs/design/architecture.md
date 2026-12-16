# Architecture

[ADR 0001](../adr/0001-rust-sdk-and-cli-compatible-with-vngcloud.md) holds the
owner's decisions this design builds on.

greennode is a Rust SDK and CLI for GreenNode, compatible with vngcloud. It has
two parts: `greennode-sdk`, a library that calls the GreenNode API, and
`greennode`, a command-line tool in the style of the AWS CLI that inspects and
changes resources from a terminal or a script. Users install the tool with Cargo
or from a release archive, with no Go toolchain.

This document owns the contract with the baseline and how the parts fit. Each
part has its own design:

| Design                                       | Owns                                                                                  |
| -------------------------------------------- | ------------------------------------------------------------------------------------- |
| [Configuration](config.md)                   | Settings, profiles, precedence, the fallback to vngcloud, and file safety             |
| [SDK](sdk.md)                                | The public interface of `greennode-sdk`, results, errors, and outputs                 |
| [SDK request policies](sdk-requests.md)      | The three kinds of request, their limits, and the SDK's crates                        |
| [SDK credential screening](sdk-screening.md) | How responses, decisions, errors and CLI output are checked for reflected credentials |
| [Command line](cli.md)                       | Command declarations, guards, dispatch, errors, exit codes, and `configure`           |
| [CLI output](cli-output.md)                  | The JSON projection, table, and text                                                  |
| [CLI query](cli-query.md)                    | The `--query` engine, compatible with go-jmespath v0.4.0                              |
| [Security](security.md)                      | Trust boundaries, secure defaults, and threats                                        |
| [Release publishing](release.md)             | GitHub Releases and crates.io publishing                                              |

## Baseline

The baseline is [vngcloud](https://github.com/dannyota/vngcloud) at tag
`v1.8.7`, commit `2c3824a6bac41ed07999e14d4a0e3ede3207f922`. Its
`docs/design/cli.md` and `docs/design/sdk-and-cli.md` define the contract
greennode keeps, and its per-domain designs define each operation. Only the
owner moves the baseline to a newer tag. A move updates this section, the
baseline values in the `Makefile`, and the parity list, and the plan gains a
task to build what changed between the two tags.

The baseline has 373 operations in 19 services:

| Service              | Operations | Service             | Operations |
| -------------------- | ---------- | ------------------- | ---------- |
| `network`            | 71         | `dns`               | 10         |
| `monitor`            | 48         | `containerregistry` | 9          |
| `iam`                | 38         | `database`          | 9          |
| `storage`            | 35         | `portal`            | 5          |
| `loadbalancer`       | 33         | `vks`               | 5          |
| `compute`            | 31         | `tagging`           | 3          |
| `volume`             | 21         | `backup`            | 3          |
| `billing`            | 17         | `pricing`           | 2          |
| `cdn`                | 16         | `project`           | 1          |
| `globalloadbalancer` | 16         |                     |            |

The counts are the operation headings in the baseline's generated
`docs/wiki/CLI-<Service>.md` pages.

## The contract greennode keeps

For every shipped command, these match the baseline:

- The shape `greennode <service> <operation> [flags]`, the service and operation
  names, and each flag's name, type, and required state.
- The global flags `--profile`, `--region`, `--project-id`, `--output`,
  `--query`, `--yes`, `--read-only`, and `--debug`, and `--cli-input-json` on
  every operation that accepts it, including the input fields that only it can
  set.
- JSON on stdout by default. Keys are the baseline's Go field names, such as
  `Items[].Name`, not the raw API names. A list prints an object with its rows
  under `Items`; an operation whose baseline output has another shape keeps that
  shape.
- `--query` with JMESPath on that JSON, and `--output table` and `text`
  rendering the query result.
- Errors on stderr as one JSON line with `code`, `message`, and for an API error
  `status` and `operation`. Where the baseline prints an output together with an
  error, greennode prints both.
- Exit codes: 0 success, 1 API or network error or a cancelled command, 2 usage
  or configuration error, 3 missing or refused credentials, 4 not found, with
  the baseline's precedence among them.
- Local guards that send nothing: a write under read-only, a destructive command
  without `--yes`, and missing required input. A paid write compares a quote
  with `--max-price` before ordering; that check can sign in and read but sends
  no change.
- The config and credentials file format, the profile rules, and the precedence
  of flags, environment, and files.
- The request each operation sends and the safety rules around it.

## Differences from the baseline

| Topic                                                                 | Baseline                                                                                                                                                                                                                                                                                                                                                                                           | greennode                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| --------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Command name                                                          | `vngcloud`                                                                                                                                                                                                                                                                                                                                                                                         | `greennode`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Environment prefix                                                    | `VNGCLOUD_`                                                                                                                                                                                                                                                                                                                                                                                        | `GREENNODE_`, then `VNGCLOUD_`, as [configuration](config.md) defines                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Config and credentials                                                | `~/.vngcloud/`                                                                                                                                                                                                                                                                                                                                                                                     | `~/.greennode/`, or `~/.vngcloud/` read-only while greennode has no files of its own                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Editing vngcloud's files                                              | `configure` writes them                                                                                                                                                                                                                                                                                                                                                                            | Never; `configure` refuses and gives the copy commands                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Token cache                                                           | `~/.vngcloud/cache`                                                                                                                                                                                                                                                                                                                                                                                | `~/.greennode/cache` only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Platforms                                                             | macOS, Linux and Windows                                                                                                                                                                                                                                                                                                                                                                           | Full support on macOS and Linux. Windows builds and runs with tokens in memory only and no `configure` writes; it keeps the release smoke test and gets no other platform-specific work                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Version line                                                          | `vngcloud <version> go<go> <os>/<arch>`                                                                                                                                                                                                                                                                                                                                                            | `greennode <version> <os>/<arch>`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Help and usage text                                                   | cobra's wording                                                                                                                                                                                                                                                                                                                                                                                    | clap's wording; names, streams, and exit codes unchanged. Notes, summaries and flag help match Go's except the entries in `crates/greennode/tests/parity/help-exceptions.json`: Rust names for SDK types and methods, summaries where Go has none, and corrections where Go's help misdescribes Go's own behavior                                                                                                                                                                                                                                                                                              |
| Invalid NAT IDs in errors                                             | `CheckPathID` callers quote the rejected value                                                                                                                                                                                                                                                                                                                                                     | Names the field without the value, since a bearer the session obtained could be in it                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| A 404 whose body cannot be screened clean                             | Treated as absence from the status                                                                                                                                                                                                                                                                                                                                                                 | Never proof of absence: `NotSent` refusal before a write, `NotSettled` after acceptance ([screening](sdk-screening.md#screening-a-body))                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| SSH key and channel delete absence                                    | `v1.8.0`: a 400 whose message contains the not-found phrase and the requested ID anywhere, such as `key-10` for `key-1`, is `NotFound`                                                                                                                                                                                                                                                             | As `v1.8.3`: only the complete provider message with the ID byte for byte, from a screened receipt for the exact DELETE route; otherwise the 400 passes through unchanged                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Log-project quote quantity that overflows                             | Multiplies two `int` values and sends the wrapped quantity                                                                                                                                                                                                                                                                                                                                         | Refused before the price request with a fixed `InvalidInput`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Credentials, wire forms and redaction values in one operation         | `v1.8.0`: compute refuses the 257th distinct observed bearer or API key before dispatch; monitor quota and check-alarm reads send that request and then fail with their own limit error and the observed status; nothing else is bounded. `v1.8.6`: one observer admits 256 values and 1 MiB per operation and classifies exhaustion as `InvalidResponse`, `NotSettled` or `QuotaStatusIncomplete` | At most 256 credentials and 256 KiB of them, counting configured and sign-in values too, so the slots can fill earlier; 1,024 wire forms and 1 MiB, since those can grow without a new credential; 256 redaction values and 128 KiB plus one compute user-data Base64 form. Crossing a bound refuses the next send, and after a response it withholds every response-derived output ([matcher](sdk-matcher.md#admission)). Exhaustion is classified as in `v1.8.6`; a monitor quota attempt whose retained credentials reach the bound stays blocked with nothing sent, but its reconcile guidance is withheld |
| Reads that feed a later request                                       | Validates each reply as its own code does, but does not recheck an earlier reply against a credential admitted later, follows eligible same-origin GET redirects, and accepts a lone case-variant field                                                                                                                                                                                            | A guard read ends at its first redirect and refuses a lone case variant, and every dependent request rechecks its [source](sdk-sources.md) replies against the attempt's credentials before it is sent; a reflected, oversized or truncated 5xx cannot authorize an inventory fallback, and a paging walk refuses to continue past a reflected page even where Go would only redact the final output; a write already sent stays possibly sent                                                                                                                                                                 |
| Retained source pages                                                 | Keeps no earlier page receipts, so has no aggregate receipt-byte cap; its own walk limits apply, such as billing history's 100 pages and 32 MiB; monitor's channel lookup reports `NotFound` whenever it stops at its 1,000-page limit                                                                                                                                                             | Keeps the receipts of the pages a later request depends on: up to 1,000 page receipts and 512 other receipts per operation within a 64 MiB cap on retained bodies and operands, so a walk Go completes can stop with a typed guard failure when its retained pages exceed that cap; billing keeps its 100-page and 32 MiB limits; a channel lookup that would need a page after its 1,000-page limit fails with `InvalidResponse` instead of `NotFound`                                                                                                                                                        |
| Reads after a delete's target lock activates                          | `v1.8.7` pins only the decision routes, so a later read such as the synthetic quota delete's second detail read is sent under a changed credential                                                                                                                                                                                                                                                 | Every read kept inside the activated lock compares the bearer pin; a credential change refuses it, `InvalidResponse` before the mutation and `NotSettled` after ([request sources](sdk-sources.md#target-lock)). Separate decisions Go keeps outside the lock stay outside it and verify their [decision identity](sdk-sources.md#decision-identity)                                                                                                                                                                                                                                                           |
| Invalid UTF-8 or an unpaired surrogate escape inside a raw JSON field | Printed unchanged, so the JSON output can be invalid                                                                                                                                                                                                                                                                                                                                               | Normalized as Go does for decoded strings: U+FFFD for each                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Reserved key in a JSON object                                         | Decoded like any other object                                                                                                                                                                                                                                                                                                                                                                      | A decoded key equal to `$serde_json::private::RawValue` makes JSON malformed at any depth or position, including escaped spellings. Product replies, embedded documents and sign-in replies follow their existing malformed-JSON handling. CLI input documents fail with `InvalidUsage`, exit 2, before any request. Query literals fail as invalid query syntax. SDK caller inputs fail with `InvalidInput` at operation entry, before sign-in, discovery or preflight reads. See [JSON intake](sdk-portal-values.md#reserved-json-key-at-intake).                                                            |
| Library                                                               | Go module `danny.vn/vngcloud`                                                                                                                                                                                                                                                                                                                                                                      | Rust crate `greennode-sdk`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Install                                                               | `go install`                                                                                                                                                                                                                                                                                                                                                                                       | `cargo install greennode --locked` or a release archive                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Commands not yet built                                                | Not applicable                                                                                                                                                                                                                                                                                                                                                                                     | Absent from help until built                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Argument encoding                                                     | Any bytes; JSON then sends U+FFFD                                                                                                                                                                                                                                                                                                                                                                  | Arguments read as text, inline `--cli-input-json` included, must be UTF-8 or the command exits 2 before any request; `--password-file`, the docs directory and `configure set` values keep their bytes, and `file://` documents get Go's per-byte U+FFFD replacement                                                                                                                                                                                                                                                                                                                                           |
| Identifiers in local guard refusals                                   | `v1.8.4` prints some in network and load balancer guards, such as an existing route's target, a pool member's address and port, or a child ID                                                                                                                                                                                                                                                      | Network VPC, route, ACL, subnet, DHCP, security-group and virtual-IP guards and load balancer member, readiness, certificate and pool guards use fixed labels; other guards print what the baseline prints                                                                                                                                                                                                                                                                                                                                                                                                     |
| Repeated input fields                                                 | `v1.8.0`: a nested `--cli-input-json` object, or an IAM `--document-file` policy document at any level, that repeats an array or object field decodes into the earlier value, merging maps and reusing slice elements                                                                                                                                                                              | As `v1.8.3`: a repeated key at any depth, or two spellings of one typed field, is `InvalidUsage`, exit 2, before any request; map keys compare exactly and explicit flags still override JSON                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Monitor check and channel credentials that decode to invalid UTF-8    | Collected as bytes for its privacy screen and sent                                                                                                                                                                                                                                                                                                                                                 | Refused before the write is sent: a Basic authorization payload, URL userinfo or collected query value that decodes to invalid UTF-8, cannot be admitted exactly for screening: from the input or a guard read before the write, the write is `InvalidInput` and not sent; from a confirmation read after it, the operation stops with the write possibly sent; malformed syntax Go ignores stays opaque as in Go                                                                                                                                                                                              |
| Other intended differences                                            |                                                                                                                                                                                                                                                                                                                                                                                                    | Listed in the [configuration](config.md#differences-from-the-baseline), [SDK](sdk.md#differences-from-the-baseline), and [CLI](cli.md#differences-from-the-baseline) designs                                                                                                                                                                                                                                                                                                                                                                                                                                   |

Error and help text names `greennode` and `GREENNODE_` wherever the baseline
names `vngcloud` and `VNGCLOUD_`. Any other difference is a defect.
[ADR 0001](../adr/0001-rust-sdk-and-cli-compatible-with-vngcloud.md) records
why.

## Layout

| Path                                         | Owns                                                                                            |
| -------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| `crates/greennode-sdk/src/`                  | Shared core: configuration, session, token cache, discovery, senders, errors, and shared models |
| `crates/greennode-sdk/src/<service>/`        | One service: its client, inputs, outputs, and requests                                          |
| `crates/greennode-sdk/tests/`                | Core tests, one test file and fixture directory per service, and the loopback test server       |
| `crates/greennode/src/main.rs`               | The tool's only code that reads the process                                                     |
| `crates/greennode/src/cli/`                  | The frame: root, declarations, input, dispatch, output, query, errors, and `configure`          |
| `crates/greennode/src/services/<service>.rs` | One service's commands                                                                          |
| `crates/greennode/tests/`                    | Frame tests, one test file per service, output goldens, and the parity list                     |

The [SDK](sdk.md#layout-and-ownership) and [CLI](cli.md#layout-parity-and-tests)
designs list every path and its owner. The tool calls the API only through the
SDK's public interface. When a command needs something the SDK lacks, the SDK
gains it first.

A service is the unit of parallel work. Once a service is registered, adding an
operation changes only that service's files in both crates. Shared files have
one integration owner: the workspace manifests, the lockfile, each crate's
service registration, the `Makefile`, and the workflows.

## Request flow

1. `main` collects the arguments, an environment view, the home directory,
   streams, a terminal handle, and a running clock, and passes them to `cli`.
2. `cli` parses the command and merges `--cli-input-json` with flags. A usage
   error exits 2 before anything else runs.
3. Local guards run: read-only from the flag and environment, required input,
   the `--query` syntax, and `--yes`.
4. The SDK loads the configuration offline in one call: the profile, both
   selected files, and one credential source. A load error stops here. Then the
   profile's read-only setting is applied. Nothing has signed in or sent a
   request yet.
5. The command calls its CLI adapter, usually one SDK operation and sometimes
   several with stated cleanup, which signs in or reuses a cached token and
   sends the requests.
6. `cli` projects the output, applies `--query`, renders the format, and writes
   stdout.
7. A failure becomes the stderr document and one exit code. The SDK keeps any
   partial output that came with it, and the
   [CLI design](cli.md#errors-and-exit-codes) decides which are printed.

## Invariants

- **One source of process state.** In the tool, only `main.rs` reads the
  environment, the home directory, the clock, or the standard streams. In the
  SDK, only the default configuration source reads the environment and the home
  directory. Everything else receives them, so tests run every path without
  touching the machine.
- **One declaration per operation.** Each command declares its name, its kind,
  and its inputs once. Parsing, guards, help, generated documentation, and the
  parity test all read that declaration.
- **Local guards send nothing.** A command refused by read-only, a missing
  `--yes`, or missing input sends no request, including no sign-in.
- **Three kinds of request, never mixed.** Credential exchange, product
  requests, and signed S3 object requests have separate senders with separate
  rules. No caller hook sees a credential exchange, and S3 signing never sees
  management credentials.
- **A write's outcome is never guessed.** Once a change may have been sent, the
  result says so through every later error, and nothing resends it silently.
- **greennode's own credentials stay out of output.** No password, one-time-code
  secret, client secret, token, authorization code, cookie, API key, or
  `Authorization` header that greennode uses to sign in or to send a request
  reaches stdout, stderr, an error, a debug event, or a query. Resource data the
  API returns for a read or a write is printed as the baseline prints it, unless
  it contains a credential greennode sent in that request; the
  [CLI output design](cli-output.md) lists the fields and the baseline's own
  redaction rules.
- **Results on stdout, everything else on stderr.** A script can parse stdout
  without filtering.
- **Never prompt without a terminal.** A command that needs confirmation fails
  with a message naming the flag.

## Parity

`crates/greennode/tests/parity/commands.json` holds the baseline's command list:
every service, operation, kind, flag, and input field that only
`--cli-input-json` can set, generated from the baseline's `docs/wiki/CLI-*.md`
pages at the pinned commit. One test compares each command greennode registers
with its entry and fails on any difference. The same list shows what is left to
build.

The list proves names, kinds, and stated flags. It does not state defaults,
mutually exclusive flags, global flags, `configure`, or `version`; the
[CLI design](cli.md#layout-parity-and-tests) covers those with their own tests.
Behavior is checked by adopting the baseline's tests for each operation, as
[compatibility](../../instructions/compatibility.md) describes, and output bytes
by [goldens](cli-output.md#goldens) taken from the baseline. None of this proves
the GreenNode API still behaves as the baseline recorded; only an approved live
run does.

## Dependencies

Each crate is added by the work that needs it, after the checks in
[security](../../instructions/security.md#dependencies). The vetted choices and
their reasons are in the [SDK request policies](sdk-requests.md#dependencies),
the [CLI design](cli.md#debug-and-dependencies), and the
[CLI query design](cli-query.md). The SDK depends on nothing a caller of the API
does not need: no argument parser, no query language, and no terminal handling.

## Versions

Both crates carry one version and release together under one tag. The tool
depends on that exact SDK version.

Incremental `0.x.y` releases ship the operations that have landed. The command
line and SDK interfaces may change, and each release keeps previously shipped
commands. The owner releases `1.0.0` when every baseline operation has shipped
and the owner judges the product stable. From then on, a change to a command
name, flag, query key, or exit code, or a breaking change to a public SDK item,
needs a new major version.
