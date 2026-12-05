Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the tag into an empty temporary directory. Copy cdn_goldens_test.go
into internal/cli in the archive. Set CDN_GOLDEN_DIR to an empty output
directory, HOME to a temporary home, GOPROXY=off and GOTOOLCHAIN=local.
Run go test ./internal/cli -run '^TestCDN(Write)?Goldens$' -count=1 from the archive.
The test uses the Go CLI with loopback fixtures and normalizes the public
page's loopback origin. Writes use the recorded detail and write fixtures. Copy the generated stdout goldens to
crates/greennode/tests/fixtures/cdn/.
