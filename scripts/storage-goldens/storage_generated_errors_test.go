package cli

import (
	"bytes"
	"crypto/x509"
	"net"
	"os"
	"path/filepath"
	"syscall"
	"testing"

	"danny.vn/vngcloud"
)

func TestStorageGeneratedErrorGoldens(t *testing.T) {
	tests := []struct {
		name string
		err  error
	}{
		{"iam-sign-in", &vngcloud.LoginError{Reason: "signin rejection", Status: 200, CaptchaSuspected: true, Err: vngcloud.ErrAuth}},
		{"failed-dial", &vngcloud.APIError{Operation: "storage.ListRegions", Err: &net.OpError{Op: "dial", Err: syscall.ECONNREFUSED}}},
		{"tls", &vngcloud.APIError{Operation: "storage.ListRegions", Err: x509.UnknownAuthorityError{}}},
	}
	for _, row := range tests {
		var out bytes.Buffer
		printError(&out, row.err)
		if err := os.WriteFile(filepath.Join(os.Getenv("STORAGE_GOLDEN_DIR"), row.name+".stderr.golden"), out.Bytes(), 0600); err != nil {
			t.Fatal(err)
		}
	}
}
