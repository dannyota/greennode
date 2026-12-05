Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the tag into an empty temporary directory. Copy dns_goldens_test.go
to its internal/cli directory. Set DNS_GOLDEN_DIR to an existing output
directory and HOME to a temporary directory. Use an existing, populated
GOMODCACHE with GOPROXY=off and GOTOOLCHAIN=local.
Run go test ./internal/cli -run '^TestDNS(Write)?PortGoldens$' -count=1 from the
archived module. The loopback CLI reads the baseline fixtures and writes
stdout directly. Copy the generated goldens to crates/greennode/tests/fixtures/dns/.
