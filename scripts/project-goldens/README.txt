Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the tag into an empty temporary directory. Copy project_goldens_test.go
into its internal/cli directory. Set PROJECT_GOLDEN_DIR to an empty output
directory, HOME to a temporary directory, GOPROXY=off and GOTOOLCHAIN=local.
Run go test ./internal/cli -run '^TestProjectListGoldens$' -count=1 from the
archived module. Copy the three generated files to
crates/greennode/tests/fixtures/project/.
