package cli

import (
	"encoding/json"
	"net/http"
	"os"
	"path/filepath"
	"testing"
)

func TestStorageCatalogGoldens(t *testing.T) {
	fixture := func(name string) http.HandlerFunc {
		t.Helper()
		body, err := os.ReadFile(filepath.Join("../../testdata/storage", name+".json"))
		if err != nil {
			t.Fatal(err)
		}
		return jsonHandler(http.StatusOK, string(body))
	}
	gold := fixture("project_quote_gold")
	archive := fixture("project_quote_instant_archive")
	config := map[string]http.HandlerFunc{
		"vos_billing_normal_min_quota":    fixture("project_configuration_vos_billing_normal_min_quota"),
		"vos_billing_normal_max_quota":    fixture("project_configuration_vos_billing_normal_max_quota"),
		"max_project_per_user_per_region": fixture("project_configuration_max_project_per_user_per_region"),
		"enable_iam_checkout":             fixture("project_configuration_enable_iam_checkout"),
	}
	routes := map[string]func(http.ResponseWriter, *http.Request){
		"/internal/v1/regions":                fixture("list_regions"),
		"/internal/v1/billing/project_types":  fixture("project_types"),
		"/internal/v1/billing/purchase_types": fixture("project_purchase_types"),
		"/billing-api/v1/configurations": func(w http.ResponseWriter, r *http.Request) {
			key := r.URL.Query().Get("keys")
			serve, ok := config[key]
			if !ok {
				t.Error("unexpected configuration key")
				return
			}
			serve(w, r)
		},
		"/billing-api/v2/price": func(w http.ResponseWriter, r *http.Request) {
			var input struct {
				ResourceInfo struct {
					ProjectType int `json:"projectType"`
				} `json:"resourceInfo"`
			}
			if json.NewDecoder(r.Body).Decode(&input) != nil {
				t.Error("invalid quote request")
				return
			}
			switch input.ResourceInfo.ProjectType {
			case 1:
				gold(w, r)
			case 7:
				archive(w, r)
			default:
				t.Error("unrecognized project type")
			}
		},
	}
	for _, op := range []string{"list-project-types", "quote-create-project", "list-storage-prices"} {
		for _, format := range []string{"json", "table", "text"} {
			t.Run(op+"/"+format, func(t *testing.T) {
				server := newSvcFixture(routes)
				root, stdout, stderr := newSvcRoot(t, server)
				args := []string{"--region", "hcm-3", "--output", format, "storage", op}
				if op == "quote-create-project" || op == "list-storage-prices" {
					args = append(args, "--type", "Gold", "--quota-gb", "30")
				}
				root.SetArgs(args)
				if err := root.ExecuteContext(discoveryTestContext()); err != nil {
					t.Fatalf("storage pricing failed: %v", err)
				}
				name := filepath.Join(os.Getenv("STORAGE_GOLDEN_DIR"), op+"."+format)
				if err := os.WriteFile(name+".golden", stdout.Bytes(), 0600); err != nil {
					t.Fatal(err)
				}
				if stderr.Len() != 0 {
					if err := os.WriteFile(name+".stderr.golden", stderr.Bytes(), 0600); err != nil {
						t.Fatal(err)
					}
				}
			})
		}
	}
}
