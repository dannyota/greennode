Read baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.
Write baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the tag into an empty temporary directory. Copy database_goldens_test.go
into its internal/cli directory. Set DATABASE_GOLDEN_DIR to an empty output
directory, HOME to a temporary directory, GOPROXY=off and GOTOOLCHAIN=local.
Run go test ./internal/cli -run '^TestDatabaseGoldens$' -count=1 from the
archived module. The test uses a loopback server and synthetic responses. Copy
the generated response fixtures and stdout goldens to
crates/greennode/tests/fixtures/database/.

For writes, archive v1.8.7 and copy database_write_goldens_test.go into
internal/cli. Run the same command with '^TestDatabaseWriteGoldens$'. The test
renders synthetic success and partial SDK outputs with the Go CLI renderer.
