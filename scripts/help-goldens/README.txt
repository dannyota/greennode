Baseline: vngcloud v1.8.0, commit 85458dfb6b373116be410ec8be845257ad545f96.
Go version: 1.27.4.

Archive the pinned commit into an empty temporary directory. Copy
help_goldens_test.go into its internal/cli directory. Set HELP_INVENTORY to the
absolute path of crates/greennode/tests/parity/shipped-commands.json and
HELP_GOLDEN to the absolute path of crates/greennode/tests/parity/help-v1.8.0.json.
Set HOME to an empty temporary directory, keep the existing GOMODCACHE and
GOCACHE, and set GOPROXY=off and GOTOOLCHAIN=local. From the archived module run
`go test ./internal/cli -run '^TestHelpGoldens$' -count=1`.

The generator records Cobra summaries, effective flag descriptions, and long
help separately from service and operation notes in rendered gen-docs pages.
Root flag aliases use the root help metadata. help-exceptions.json records the Rust differences;
updating the Go fixture does not update that file.
