package cli

import (
	"bytes"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"danny.vn/vngcloud"
	"github.com/spf13/cobra"
)

func lockedGoldenRoot(t *testing.T, fixture *svcFixture) (*cobra.Command, *bytes.Buffer, *bytes.Buffer) {
	t.Helper()
	withCleanEnv(t)
	transport := saCLITransport(func(r *http.Request) (*http.Response, error) {
		body := ""
		switch r.URL.Path {
		case "/accounts-api/v1/auth/userinfo":
			body = `{"userId":"user-1","userType":"iam-user","accountId":1}`
		case "/vserver/iam-vserver-gateway/v1/projects":
			body = `{"projects":[{"projectId":"proj-1","userId":1}]}`
		}
		if body != "" {
			return &http.Response{StatusCode: 200, Header: make(http.Header), Body: io.NopCloser(strings.NewReader(body)), Request: r}, nil
		}
		copy := r.Clone(r.Context())
		for _, prefix := range []string{"/vserver/iam-vserver-gateway", "/vserver/iam-vlb-gateway"} {
			copy.URL.Path = strings.TrimPrefix(copy.URL.Path, prefix)
		}
		recorder := httptest.NewRecorder()
		fixture.mux.ServeHTTP(recorder, copy)
		response := recorder.Result()
		response.Request = r
		return response, nil
	})
	withTestOptions(t, vngcloud.WithStaticToken("test-token"), vngcloud.WithTransport(transport))
	stdout, stderr := &bytes.Buffer{}, &bytes.Buffer{}
	return newRootCmd(strings.NewReader(""), stdout, stderr), stdout, stderr
}
