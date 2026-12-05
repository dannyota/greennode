Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the baseline into a temporary directory and copy vks_goldens_test.go
into its internal/cli directory. Set VKS_GOLDEN_DIR to an empty output
directory, HOME to a temporary directory, GOPROXY=off and GOTOOLCHAIN=local.
Run go test ./internal/cli -run '^TestVKS(Create|Delete)?Goldens$' -count=1 from the archive.
The tests run the baseline CLI in process against loopback fixtures or a fake operation.
Copy the stdout goldens into crates/greennode/tests/fixtures/vks/.
