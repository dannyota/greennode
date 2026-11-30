package cli

import (
	"bytes"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestStorageAutoRenewGoldens(t *testing.T) {
	for _, tc := range []struct {
		name, op string
		flags    []string
	}{
		{"get-project-auto-renew", "get-project-auto-renew", []string{"--period-months", "3"}},
		{"put-project-auto-renew", "put-project-auto-renew", []string{"--enabled=true", "--max-price", "30000"}},
	} {
		for _, format := range []string{"json", "table", "text"} {
			t.Run(tc.name+"/"+format, func(t *testing.T) {
				prices, puts := 0, 0
				routes := storageProjectPricingRoutes(t, "region-hcm", 30, &prices)
				project := strings.TrimSuffix(cliNewStorageProject, "}") + `,"projectTypeName":"Gold","purchaseTypeName":"Pay monthly"}`
				routes["/internal/v1/billing/purchase_types"] = jsonHandler(http.StatusOK, `{"success":true,"datas":[{"id":4,"name":"Normal","title":"Pay monthly","status":1}]}`)
				routes["/internal/v1/projects"] = func(w http.ResponseWriter, r *http.Request) {
					row := project
					if puts > 0 {
						row = strings.Replace(row, `"enableAutoRenew":false,"autoRenewPeriod":0`, `"enableAutoRenew":true,"autoRenewPeriod":1`, 1)
					}
					jsonHandler(http.StatusOK, `{"success":true,"datas":[`+row+`]}`)(w, r)
				}
				routes["/gateway/api/v1/resources"] = func(w http.ResponseWriter, r *http.Request) {
					state := `"renewType":"MANUAL","renewPeriod":null`
					if puts > 0 {
						state = `"renewType":"AUTO-RENEW","renewPeriod":1`
					}
					jsonHandler(http.StatusOK, `{"code":200,"data":{"data":[{"artifactId":"new-1","artifactType":"object-storage","product":"vstorage","billingType":"PREPAID","channel":0,"endBillingTime":1890000000123,`+state+`}]}}`)(w, r)
				}
				routes["/gateway/api/v1/home/user-info"] = jsonHandler(http.StatusOK, `{"code":200,"data":{"accountId":12580}}`)
				routes["/gateway/api/v1/resources/autoRenew"] = func(w http.ResponseWriter, r *http.Request) {
					puts++
					jsonHandler(http.StatusOK, `{"code":200,"data":{"successAll":true,"errorAutoRenewResources":[]}}`)(w, r)
				}
				args := []string{"--output", format, "--project-id", "new-1", "storage", tc.op}
				result := runAutoRenew(t, routes, append(args, tc.flags...)...)
				if result.err != nil || result.stderr != "" || prices != 1 || (puts == 1) != (tc.op == "put-project-auto-renew") {
					t.Fatalf("auto-renew command failed, prices %d, writes %d: %v", prices, puts, result.err)
				}
				noLeak(t, result)
				name := filepath.Join(os.Getenv("STORAGE_GOLDEN_DIR"), tc.name+"."+format+".golden")
				if err := os.WriteFile(name, []byte(result.stdout), 0600); err != nil {
					t.Fatal(err)
				}
			})
		}
	}
}

func TestStorageAutoRenewErrorGoldens(t *testing.T) {
	for _, tc := range []struct {
		name, op string
		flags    []string
		exit     int
	}{
		{"enabled-missing", "put-project-auto-renew", nil, 2},
		{"read-only", "put-project-auto-renew", []string{"--read-only", "--enabled=false"}, 2},
		{"project-absent", "get-project-auto-renew", nil, 4},
		{"over-cap", "put-project-auto-renew", []string{"--enabled=true", "--max-price", "29999"}, 1},
		{"rejected", "put-project-auto-renew", []string{"--enabled=true", "--max-price", "30000"}, 1},
	} {
		t.Run(tc.name, func(t *testing.T) {
			prices := 0
			routes := storageProjectPricingRoutes(t, "region-hcm", 30, &prices)
			project := strings.TrimSuffix(cliNewStorageProject, "}") + `,"projectTypeName":"Gold","purchaseTypeName":"Pay monthly"}`
			if tc.name == "project-absent" {
				project = ""
			}
			routes["/internal/v1/projects"] = jsonHandler(http.StatusOK, `{"success":true,"datas":[`+project+`]}`)
			routes["/internal/v1/billing/purchase_types"] = jsonHandler(http.StatusOK, `{"success":true,"datas":[{"id":4,"name":"Normal","title":"Pay monthly","status":1}]}`)
			routes["/gateway/api/v1/resources"] = jsonHandler(http.StatusOK, `{"code":200,"data":{"data":[{"artifactId":"new-1","artifactType":"object-storage","product":"vstorage","billingType":"PREPAID","channel":0,"endBillingTime":1890000000123,"renewType":"MANUAL","renewPeriod":null}]}}`)
			routes["/gateway/api/v1/home/user-info"] = jsonHandler(http.StatusOK, `{"code":200,"data":{"accountId":12580}}`)
			routes["/gateway/api/v1/resources/autoRenew"] = jsonHandler(http.StatusOK, `{"code":200,"data":{"successAll":false,"errorAutoRenewResources":[]}}`)
			args := []string{"--project-id", "new-1", "storage", tc.op}
			result := runAutoRenew(t, routes, append(args, tc.flags...)...)
			if exitCode(result.err) != tc.exit || result.stdout != "" {
				t.Fatalf("auto-renew failure exit %d, expected %d", exitCode(result.err), tc.exit)
			}
			var stderr bytes.Buffer
			printError(&stderr, result.err)
			result.stderr = stderr.String()
			noLeak(t, result)
			path := filepath.Join(os.Getenv("STORAGE_GOLDEN_DIR"), "project-auto-renew-"+tc.name+".stderr.golden")
			if err := os.WriteFile(path, []byte(result.stderr), 0600); err != nil {
				t.Fatal(err)
			}
		})
	}
}
