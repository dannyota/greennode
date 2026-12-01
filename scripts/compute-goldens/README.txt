Baseline: vngcloud v1.8.0, commit 85458dfb6b373116be410ec8be845257ad545f96.

Archive the pinned tag into an empty temporary directory and copy
compute_goldens_test.go into its internal/cli directory. Set COMPUTE_GOLDEN_DIR
to an empty output directory, COMPUTE_WIRE_DIR to the absolute path of
crates/greennode-sdk/tests/fixtures/compute and HOME to a temporary directory. With cached
Go dependencies, GOPROXY=off and GOTOOLCHAIN=local, run
`go test ./internal/cli -run '^TestCompute(Price|Server|Action|Group|SSH|Floating)?PortGoldens$' -count=1` from the archive.
Copy the generated stdout and discovery stderr files into crates/greennode/tests/fixtures/compute/.

For the four `delete-ssh-key-*.stderr.golden` files, use a separate archive
of vngcloud v1.8.3 (0c21540fbd2c2fa4a9a815230c8a76637d2ce463) with the same
temporary HOME, cache settings, and loopback access. Run:

    GOPROXY=off GOTOOLCHAIN=local go test ./internal/cli -run '^TestComputeSSHDeleteErrorGoldens$' -count=1

With the same v1.8.3 archive and settings, generate
`create-ssh-key-duplicate-flag-only.stderr.golden` with:

    GOPROXY=off GOTOOLCHAIN=local go test ./internal/cli -run '^TestComputeSSHFlagOnlyErrorGolden$' -count=1
