Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

In an empty directory containing the baseline source, copy
all *_test.go files from this directory into internal/cli.
Set STORAGE_GOLDEN_DIR to the
absolute output directory, HOME to a temporary home, GOPROXY=off and
GOTOOLCHAIN=local, then run:

    go test ./internal/cli -run '^TestStorage((Management|ReadError|GeneratedError|Catalog|Write|ProjectID|Bucket|AutoRenew|AutoRenewError|AutoRenewTimeout|Object|ObjectError)Goldens|AutoRenewNilTableGolden)$' -count=1

The tests run the Go CLI against loopback fixtures or in an empty home for
the offline project check. Copy the generated stdout and stderr goldens
into crates/greennode/tests/fixtures/storage/.

Object goldens run the Go CLI against fixture clients or local guard
refusals. The download destination is normalized to @destination@.

Use the pinned archive
to regenerate put-bucket-policy-spelling.stderr.golden:

    go test ./internal/cli -run '^TestStorageBucketGoldens$/^policy-member-spelling$' -count=1
