Baseline: vngcloud v1.8.0, commit 85458dfb6b373116be410ec8be845257ad545f96.

In an empty directory containing the baseline source, copy
storage_goldens_test.go and storage_generated_errors_test.go into internal/cli.
Set STORAGE_GOLDEN_DIR to the
absolute output directory, HOME to a temporary home, GOPROXY=off and
GOTOOLCHAIN=local, then run:

    go test ./internal/cli -run '^TestStorage(Management|ReadError|GeneratedError)Goldens$' -count=1

The test runs the Go CLI against loopback fixtures. Copy the generated
stdout and stderr goldens into crates/greennode/tests/fixtures/storage/.
