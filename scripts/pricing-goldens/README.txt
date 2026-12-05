Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the pinned tag into an empty temporary directory and copy
pricing_goldens_test.go into its internal/cli directory. Set PRICING_GOLDEN_DIR
to an empty output directory and HOME to a temporary directory. With cached
Go dependencies, GOPROXY=off and GOTOOLCHAIN=local, run
`go test ./internal/cli -run '^TestPricingPortGoldens$' -count=1` from the archive.
Copy the generated stdout and stderr files into crates/greennode/tests/fixtures/pricing/.
