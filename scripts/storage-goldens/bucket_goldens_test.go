package cli

import (
	"bytes"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestStorageBucketGoldens(t *testing.T) {
	fixture := func(name string) http.HandlerFunc {
		t.Helper()
		body, err := os.ReadFile(filepath.Join("../../testdata/storage", name+".json"))
		if err != nil {
			t.Fatal(err)
		}
		return jsonHandler(http.StatusOK, string(body))
	}
	put := func(read, write string) http.HandlerFunc {
		handlers := map[string]http.HandlerFunc{
			http.MethodGet: fixture(read), http.MethodPut: fixture(write),
		}
		return func(w http.ResponseWriter, r *http.Request) {
			handlers[r.Method](w, r)
		}
	}
	details := "/internal/v1/ceph/projects/proj-s1/bucket-a/details"
	var rows = []struct {
		op      string
		path    string
		fixture string
		extra   []string
	}{
		{"list-buckets", "/internal/v1/ceph/projects/proj-s1", "list_buckets", nil},
		{"get-bucket", details, "get_bucket", nil},
		{"create-bucket", storageBucketPath, "create_bucket", []string{"--encryption"}},
		{"delete-bucket", storageBucketPath, "delete_bucket", []string{"--yes", "--no-wait"}},
		{"get-bucket-cors", storageCORSPath, "get_bucket_cors_exposed", nil},
		{"put-bucket-cors", storageCORSPath, "put_bucket_cors", []string{"--cli-input-json", corsOneRule}},
		{"delete-bucket-cors", storageCORSPath, "delete_bucket_cors", nil},
		{"get-bucket-policy", storageBucketPath + "/policy", "get_bucket_policy", nil},
		{"put-bucket-policy", storageBucketPath + "/policy", "put_bucket_policy", []string{"--policy", policyNamed}},
		{"delete-bucket-policy", storageBucketPath + "/policy", "delete_bucket_policy", nil},
		{"get-bucket-encryption", storageBucketPath + "/encryption", "get_bucket_encryption_true", nil},
		{"put-bucket-encryption", storageBucketPath + "/encryption", "put_bucket_encryption", []string{"--enabled=false"}},
		{"get-bucket-versioning", storageVersioningPath, "get_bucket_versioning_enabled", nil},
		{"put-bucket-versioning", storageVersioningPath, "put_bucket_versioning", []string{"--enabled=false"}},
	}
	for _, row := range rows {
		for _, format := range []string{"json", "table", "text"} {
			t.Run(row.op+"/"+format, func(t *testing.T) {
				routes := map[string]func(http.ResponseWriter, *http.Request){row.path: fixture(row.fixture)}
				switch row.op {
				case "create-bucket":
					routes[details] = fixture("get_bucket_created")
					routes[storageBucketPath+"/encryption"] = put("get_bucket_encryption_true", "put_bucket_encryption")
				case "delete-bucket":
					routes[details] = jsonHandler(http.StatusOK, `{"code":200,"success":true,"data":{"name":"bucket-a","count":0,"size":0}}`)
				case "put-bucket-encryption":
					routes[row.path] = put("get_bucket_encryption_false", "put_bucket_encryption")
				}
				args := []string{"--output", format, "--project-id", "proj-s1", "storage", row.op}
				if row.op != "list-buckets" {
					args = append(args, "--bucket", "bucket-a")
				}
				result := runStorage(t, routes, append(args, row.extra...)...)
				if result.err != nil || result.stderr != "" {
					t.Fatal("bucket operation failed")
				}
				writeBucketGolden(t, row.op+"."+format+".golden", result.stdout)
			})
		}
	}
	t.Run("cors-empty-headers", func(t *testing.T) {
		routes := map[string]func(http.ResponseWriter, *http.Request){
			storageCORSPath: jsonHandler(http.StatusOK, `{"code":200,"success":true,"data":{"rules":[{"allowedOrigins":["*"],"allowedMethods":["GET"],"exposedHeaders":null}]}}`),
		}
		for _, tc := range []struct {
			golden string
			query  []string
		}{
			{"get-bucket-cors-empty-headers.json.golden", nil},
			{"get-bucket-cors-empty-headers-query.json.golden", []string{"--query", "Rules[].{Allowed:length(AllowedHeaders),Exposed:length(ExposedHeaders)}"}},
		} {
			args := []string{"--output", "json", "--project-id", "proj-s1", "storage", "get-bucket-cors", "--bucket", "bucket-a"}
			result := runStorage(t, routes, append(args, tc.query...)...)
			if result.err != nil || result.stderr != "" {
				t.Fatal("get-bucket-cors failed")
			}
			writeBucketGolden(t, tc.golden, result.stdout)
		}
	})
	t.Run("create-encryption-forbidden", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			storageBucketPath:                 fixture("create_bucket"),
			storageBucketPath + "/encryption": jsonHandler(http.StatusForbidden, `{"message":"permission denied"}`),
		}, "--project-id", "proj-s1", "storage", "create-bucket", "--bucket", "bucket-a", "--encryption")
		writeBucketErrorGolden(t, "create-bucket-encryption-forbidden", result, 1)
	})
	t.Run("create-encryption-mismatch", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			storageBucketPath:                 fixture("create_bucket"),
			storageBucketPath + "/encryption": put("get_bucket_encryption_false", "put_bucket_encryption"),
		}, "--project-id", "proj-s1", "storage", "create-bucket", "--bucket", "bucket-a", "--encryption")
		writeBucketErrorGolden(t, "create-bucket-encryption-mismatch", result, 1)
	})
	t.Run("encryption-confirmation-failure", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			storageBucketPath + "/encryption": func(w http.ResponseWriter, r *http.Request) {
				if r.Method == http.MethodPut {
					fixture("put_bucket_encryption")(w, r)
				} else {
					jsonHandler(http.StatusInternalServerError, `{"message":"confirmation unavailable"}`)(w, r)
				}
			},
		}, "--project-id", "proj-s1", "storage", "put-bucket-encryption", "--bucket", "bucket-a", "--enabled=true")
		writeBucketErrorGolden(t, "put-bucket-encryption-confirmation-failure", result, 1)
	})
	t.Run("delete-guard-failure", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			details: jsonHandler(http.StatusForbidden, `{"message":"bucket read forbidden"}`),
		}, "--project-id", "proj-s1", "storage", "delete-bucket", "--bucket", "bucket-a", "--yes")
		writeBucketErrorGolden(t, "delete-bucket-guard-failure", result, 1)
	})
	t.Run("delete-guard-incomplete-pagination", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			details: jsonHandler(http.StatusOK, `{"code":200,"success":true,"isNext":true,"data":{"name":"bucket-a","count":0,"size":0}}`),
		}, "--project-id", "proj-s1", "storage", "delete-bucket", "--bucket", "bucket-a", "--yes")
		if result.fixture.requestCount() != 2 {
			t.Fatal("incomplete bucket read allowed another request")
		}
		writeBucketErrorGolden(t, "delete-bucket-guard-incomplete-pagination", result, 1)
	})
	t.Run("create-empty-response", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			storageBucketPath: jsonHandler(http.StatusOK, `{}`),
		}, "--project-id", "proj-s1", "storage", "create-bucket", "--bucket", "bucket-a")
		writeBucketErrorGolden(t, "create-bucket-empty-response", result, 1)
	})
	t.Run("create-server-error", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			storageBucketPath: jsonHandler(http.StatusBadGateway, `{"message":"create unavailable"}`),
		}, "--project-id", "proj-s1", "storage", "create-bucket", "--bucket", "bucket-a")
		writeBucketErrorGolden(t, "create-bucket-server-error", result, 1)
	})
	t.Run("create-readback-failure", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			storageBucketPath: fixture("create_bucket"),
			details:           jsonHandler(http.StatusForbidden, `{"message":"bucket read forbidden"}`),
		}, "--project-id", "proj-s1", "storage", "create-bucket", "--bucket", "bucket-a")
		writeBucketErrorGolden(t, "create-bucket-readback-failure", result, 1)
	})
	t.Run("delete-server-error", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			storageBucketPath: jsonHandler(http.StatusBadGateway, `{"message":"delete unavailable"}`),
			details:           jsonHandler(http.StatusOK, `{"code":200,"success":true,"data":{"name":"bucket-a","count":0,"size":0}}`),
		}, "--project-id", "proj-s1", "storage", "delete-bucket", "--bucket", "bucket-a", "--yes")
		writeBucketErrorGolden(t, "delete-bucket-server-error", result, 1)
	})
	t.Run("create-cross-host-redirect", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){
			storageBucketPath: func(w http.ResponseWriter, _ *http.Request) {
				w.Header().Set("Location", "https://localhost/redirected")
				w.WriteHeader(http.StatusTemporaryRedirect)
			},
		}, "--project-id", "proj-s1", "storage", "create-bucket", "--bucket", "bucket-a")
		if result.err == nil || !strings.Contains(classify(result.err).Message, "the bucket may exist, check with GetBucket") || classify(result.err).Status != 0 {
			t.Fatalf("unexpected redirect classification: %v", result.err)
		}
	})
	t.Run("policy-member-spelling", func(t *testing.T) {
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){},
			"--project-id", "proj-s1", "storage", "put-bucket-policy", "--bucket", "bucket-a", "--policy", `{"statement":[]}`)
		writeBucketErrorGolden(t, "put-bucket-policy-spelling", result, 2)
	})
	t.Run("missing-policy-precedes-read-only", func(t *testing.T) {
		path := filepath.Join(t.TempDir(), "missing.json")
		result := runStorage(t, map[string]func(http.ResponseWriter, *http.Request){},
			"--read-only", "--project-id", "proj-s1", "storage", "put-bucket-policy", "--bucket", "bucket-a", "--policy", "file://"+path)
		if result.err == nil || exitCode(result.err) != 2 || result.fixture.requestCount() != 0 || result.stdout != "" || classify(result.err).Code != "InvalidUsage" {
			t.Fatal("missing policy file did not win over the read-only guard")
		}
		if !strings.Contains(classify(result.err).Message, "--policy:") {
			t.Fatal("missing policy file did not report the policy flag")
		}
	})
}

func writeBucketGolden(t *testing.T, name, output string) {
	t.Helper()
	if err := os.WriteFile(filepath.Join(os.Getenv("STORAGE_GOLDEN_DIR"), name), []byte(output), 0600); err != nil {
		t.Fatal(err)
	}
}

func writeBucketErrorGolden(t *testing.T, name string, result storageRun, exit int) {
	t.Helper()
	if result.err == nil || exitCode(result.err) != exit || result.stdout != "" {
		t.Fatal("bucket operation returned an unexpected result")
	}
	var stderr bytes.Buffer
	printError(&stderr, result.err)
	writeBucketGolden(t, name+".stderr.golden", stderr.String())
}
