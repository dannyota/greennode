Baseline: vngcloud v1.8.7, commit 2c3824a6bac41ed07999e14d4a0e3ede3207f922.

Archive the pinned tag into an empty temporary directory and copy
all Go test files into its internal/cli directory. Set LOADBALANCER_GOLDEN_DIR
to an empty output directory, LOADBALANCER_WIRE_DIR to the absolute path of
crates/greennode-sdk/tests/fixtures/loadbalancer and HOME to a temporary directory. With cached
Go dependencies, GOPROXY=off and GOTOOLCHAIN=local, run
`go test ./internal/cli -run '^TestLoadBalancerPort(Goldens|Errors|Deletes|CreateWrites|ChildDeletes|ChildDeletePartial|PoolWrites|ListenerWrites|PolicyWrites|MemberWrites)$' -count=1` from the archive.
Copy the generated stdout and stderr files into crates/greennode/tests/fixtures/loadbalancer/.

Copy scripts/lock-goldens/lock_goldens_test.go into internal/cli alongside the
generator. Its transport serves canonical endpoint requests in memory.
