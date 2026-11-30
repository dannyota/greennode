package cli

import (
	"bytes"
	"context"
	"net/http"
	"os"
	"path/filepath"
	"testing"
)

func TestStorageProjectIDGoldens(t *testing.T) {
	t.Chdir(withCleanEnv(t))
	cases := [][]string{
		{"--read-only", "storage", "create-s3-key", "--secret-file", "missing-parent/key-material"},
		{"storage", "get-project-auto-renew"},
		{"--read-only", "storage", "put-project-auto-renew"},
		{"--read-only", "storage", "put-project-auto-renew", "--enabled=true"},
	}
	var golden []byte
	for _, args := range cases {
		var stdout, stderr bytes.Buffer
		if exit := Main(context.Background(), args, nil, &stdout, &stderr); exit != 2 || stdout.Len() != 0 || stderr.Len() == 0 {
			t.Fatalf("expected usage error on stderr for %v, got exit %d", args, exit)
		}
		if golden == nil {
			golden = stderr.Bytes()
		} else if !bytes.Equal(golden, stderr.Bytes()) {
			t.Fatalf("stderr for %v differs from the first case", args)
		}
	}
	path := filepath.Join(os.Getenv("STORAGE_GOLDEN_DIR"), "project-id-required.stderr.golden")
	if err := os.WriteFile(path, golden, 0600); err != nil {
		t.Fatal(err)
	}
}

func TestStorageWriteGoldens(t *testing.T) {
	for _, op := range []string{"attach-s3-key", "create-project", "create-s3-key", "delete-project", "delete-s3-key", "detach-s3-key", "ensure-service-account-principal"} {
		for _, format := range []string{"json", "table", "text"} {
			t.Run(op+"/"+format, func(t *testing.T) {
				dir := os.Getenv("STORAGE_GOLDEN_DIR")
				var routes map[string]func(http.ResponseWriter, *http.Request)
				args := []string{"--output", format, "--project-id", "proj-s1", "--yes", "storage", op}
				switch op {
				case "create-project", "delete-project":
					orders, deletes, prices := 0, 0, 0
					routes = storageProjectWriteRoutes(t, &orders, &deletes, &prices)
					if op == "create-project" {
						args = append([]string{"--output", format}, storageProjectCreateArgs()...)
					}
					if op == "delete-project" {
						routes["/internal/v1/projects"] = jsonHandler(http.StatusOK, `{"success":true,"datas":[`+cliNewStorageProject+`]}`)
						args = []string{"--output", format, "--yes", "--project-id", "new-1", "storage", op, "--no-wait"}
					}
				default:
					routes, _ = attachRoutes(t, defaultAttachSetup())
					switch op {
					case "create-s3-key":
						t.Chdir(t.TempDir())
						args = append(args, "--secret-file", "key-material", "--service-account-id", "sa-1")
					case "attach-s3-key":
						args = append(args, "--user-key-id", "key-1", "--service-account-id", "sa-1")
					case "delete-s3-key", "detach-s3-key":
						args = append(args, "--user-key-id", "key-1")
					case "ensure-service-account-principal":
						args = append(args, "--service-account-id", "sa-1")
					}
				}
				result := runStorage(t, routes, args...)
				if result.err != nil || result.stderr != "" {
					t.Fatalf("storage write failed: %v", result.err)
				}
				noLeak(t, result)
				name := filepath.Join(dir, op+"."+format+".golden")
				if err := os.WriteFile(name, []byte(result.stdout), 0600); err != nil {
					t.Fatal(err)
				}
			})
		}
	}
}
