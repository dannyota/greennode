package cli

import (
	"bytes"
	"context"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"testing"
	"time"

	"danny.vn/vngcloud"
	"danny.vn/vngcloud/internal/core"
)

func TestStorageManagementGoldens(t *testing.T) {
	fixture := func(name string) http.HandlerFunc {
		t.Helper()
		body, err := os.ReadFile(filepath.Join("../../testdata/storage", name+".json"))
		if err != nil {
			t.Fatal(err)
		}
		return jsonHandler(http.StatusOK, string(body))
	}
	routes := map[string]func(http.ResponseWriter, *http.Request){
		"/internal/v1/regions":       fixture("list_regions"),
		"/internal/v1/projects":      fixture("list_projects"),
		"/internal/v1/users/s3_keys": fixture("list_s3_keys"),
	}
	for _, op := range []string{"list-regions", "list-projects", "list-s3-keys"} {
		for _, format := range []string{"json", "table", "text"} {
			t.Run(op+"/"+format, func(t *testing.T) {
				server := newSvcFixture(routes)
				root, stdout, stderr := newSvcRoot(t, server)
				args := []string{"--region", "hcm-3", "--output", format, "storage", op}
				if op == "list-s3-keys" {
					args = append(args, "--project-id", "project-1")
				}
				root.SetArgs(args)
				if err := root.ExecuteContext(context.Background()); err != nil || stderr.Len() != 0 {
					t.Fatal("storage read failed")
				}
				name := filepath.Join(os.Getenv("STORAGE_GOLDEN_DIR"), op+"."+format+".golden")
				if err := os.WriteFile(name, stdout.Bytes(), 0600); err != nil {
					t.Fatal(err)
				}
			})
		}
	}
}

func TestStorageReadErrorGoldens(t *testing.T) {
	for _, row := range []struct {
		name, body string
		status     int
		exit       int
	}{
		{"refused", `{"success":false,"code":1.3e2}`, 200, 1},
		{"scalar-decode", `{"success":true,"datas":[{"status":"bad"}]}`, 200, 1},
		{"malformed", `{`, 200, 1},
		{"http-refused", `{"message":"storage request refused"}`, 400, 1},
		{"body-limit", "", 200, 1},
		{"truncated", `{`, 200, 1},
		{"sign-in", "", 200, 3},
	} {
		t.Run(row.name, func(t *testing.T) {
			withCleanEnv(t)
			options := newFakeServer(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.URL.Path != "/internal/v1/regions" || row.name == "sign-in" {
					t.Error("unexpected storage request")
					return
				}
				if row.name == "body-limit" {
					_, _ = w.Write(bytes.Repeat([]byte{' '}, (8<<20)+1))
					return
				}
				if row.name == "truncated" {
					w.Header().Set("Content-Length", "90")
				}
				jsonHandler(row.status, row.body)(w, r)
			}))
			if row.name == "sign-in" {
				auth := saCLITransport(func(*http.Request) (*http.Response, error) {
					return &http.Response{StatusCode: 401, Header: make(http.Header), Body: io.NopCloser(bytes.NewReader(nil))}, nil
				})
				options = append(options, vngcloud.WithServiceAccount(&vngcloud.ServiceAccountAuth{ClientID: "toy-client", ClientSecret: "toy-secret"}), core.WithServiceAccountTestTransport(auth, func() time.Time { return time.Unix(1700000000, 0) }))
			} else {
				options = append(options, vngcloud.WithStaticToken("test-token"))
			}
			withTestOptions(t, options...)
			var stdout, stderr bytes.Buffer
			code := Main(context.Background(), []string{"--region", "hcm-3", "storage", "list-regions"}, bytes.NewReader(nil), &stdout, &stderr)
			if code != row.exit || stdout.Len() != 0 {
				t.Fatalf("exit %d, expected %d", code, row.exit)
			}
			name := filepath.Join(os.Getenv("STORAGE_GOLDEN_DIR"), row.name+".stderr.golden")
			if err := os.WriteFile(name, stderr.Bytes(), 0600); err != nil {
				t.Fatal(err)
			}
		})
	}
}
