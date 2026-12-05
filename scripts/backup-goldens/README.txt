Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the tag into an empty temporary directory. Copy backup_goldens_test.go
to its internal/cli directory. Set BACKUP_GOLDEN_DIR to an existing output
directory and HOME to a temporary directory. Use an existing, populated
GOMODCACHE and set GOPROXY=off and GOTOOLCHAIN=local.
Run go test ./internal/cli -run '^TestBackupPortGoldens$' -count=1 from the
archived module. The test uses the baseline's loopback backupCLI helper and
sanitized Backup Center fixtures. Copy the nine stdout goldens to
crates/greennode/tests/fixtures/backup/.
