Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the tag into an empty temporary directory and copy
both Go test files to internal/cli. Set HOME to a temporary
directory, GOPROXY=off, GOTOOLCHAIN=local, and CONTAINERREGISTRY_GOLDEN_DIR
to an empty output directory. Run go test ./internal/cli -run
'^TestContainerRegistry(Write)?Goldens$' -count=1. Copy the generated files to
crates/greennode/tests/fixtures/containerregistry/.
