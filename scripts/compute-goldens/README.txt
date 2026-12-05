Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the pinned tag into an empty temporary directory and copy
compute_goldens_test.go into its internal/cli directory. Set COMPUTE_GOLDEN_DIR
to an empty output directory, COMPUTE_WIRE_DIR to the absolute path of
crates/greennode-sdk/tests/fixtures/compute and HOME to a temporary directory. With cached
Go dependencies, GOPROXY=off and GOTOOLCHAIN=local, run
`go test ./internal/cli -run '^TestCompute(Price|Server|Action|Group|SSH|Floating)?PortGoldens$' -count=1` from the archive.
Copy the generated stdout and discovery stderr files into crates/greennode/tests/fixtures/compute/.

For the four `delete-ssh-key-*.stderr.golden` files, use the pinned archive with the same
temporary HOME, cache settings, and loopback access. Run:

    GOPROXY=off GOTOOLCHAIN=local go test ./internal/cli -run '^TestComputeSSHDeleteErrorGoldens$' -count=1

With the same pinned archive and settings, generate
`create-ssh-key-duplicate-flag-only.stderr.golden` with:

    GOPROXY=off GOTOOLCHAIN=local go test ./internal/cli -run '^TestComputeSSHFlagOnlyErrorGolden$' -count=1

Copy scripts/lock-goldens/lock_goldens_test.go into internal/cli alongside the
generator. Its transport serves canonical endpoint requests in memory.
