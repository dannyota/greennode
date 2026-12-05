Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the tag to an empty temporary directory and copy tagging_goldens_test.go
to its internal/cli directory. Set TAGGING_GOLDEN_DIR to an empty directory,
HOME to a temporary directory, GOPROXY=off and GOTOOLCHAIN=local. Run
 go test ./internal/cli -run '^TestTagging(Read|Write|SystemTag)Goldens$' -count=1
from the archived module. Copy the generated files into
crates/greennode/tests/fixtures/tagging/.

Use the pinned archive
to regenerate the system-tag stderr goldens:

    go test ./internal/cli -run '^TestTaggingSystemTagGoldens$' -count=1
