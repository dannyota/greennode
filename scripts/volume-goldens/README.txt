Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the tag into an empty temporary directory. Copy volume_goldens_test.go
into its internal/cli directory. Set VOLUME_GOLDEN_DIR to an empty output
directory, HOME to a temporary directory, GOPROXY=off and GOTOOLCHAIN=local.
Run go test ./internal/cli -run '^TestVolumeGoldens$' -count=1 from the
archived module. Copy the stdout goldens and the discovery stderr goldens to
crates/greennode/tests/fixtures/volume/. The tests use loopback gateways and
inject a clock for the price discovery completion timestamp.

Set VOLUME_FIXTURE_DIR to the absolute path to
crates/greennode-sdk/tests/fixtures/volume to use the sanitized wire fixtures.
Run with VOLUME_GOLDEN_WRITES=1 for the five writes. The write goldens use
--no-wait and acknowledge through a loopback gateway.

Copy scripts/lock-goldens/lock_goldens_test.go into internal/cli alongside the
generator. Its transport serves canonical endpoint requests in memory.
