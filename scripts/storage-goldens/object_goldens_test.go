package cli

import (
	"bytes"
	"context"
	"crypto/sha256"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"danny.vn/vngcloud"
	"danny.vn/vngcloud/storage"
	"github.com/spf13/cobra"
)

func TestStorageObjectGoldens(t *testing.T) {
	modified := time.Date(2026, 1, 2, 3, 4, 5, 0, time.UTC)
	payload := "sample object\n"
	digest := fmt.Sprintf("%x", sha256.Sum256([]byte(payload)))
	etag := `"tag"`
	for _, operation := range []string{"list-objects", "head-object", "get-object", "put-object", "copy-object", "delete-object"} {
		for _, format := range []string{"json", "table", "text"} {
			t.Run(operation+"/"+format, func(t *testing.T) {
				var out bytes.Buffer
				flags := &globalFlags{output: format}
				var command *cobra.Command
				var args []string
				var localPath string
				switch operation {
				case "list-objects", "head-object":
					stub := &objectOperationsStub{
						list: func(context.Context, *storage.ListObjectsInput) (*storage.ListObjectsOutput, error) {
							return &storage.ListObjectsOutput{Items: []storage.ObjectSummary{{Key: "archives/a+b", Size: 14, ETag: etag, LastModified: &modified, StorageClass: "STANDARD"}}, CommonPrefixes: []string{"archives/next/"}, MaxKeys: 10, IsTruncated: true, NextContinuationToken: "opaque+="}, nil
						},
						head: func(context.Context, *storage.HeadObjectInput) (*storage.HeadObjectOutput, error) {
							return &storage.HeadObjectOutput{ContentLength: 14, ETag: etag, ContentType: "application/octet-stream", LastModified: &modified, Metadata: map[string]string{"label": "archive"}, VersionID: "version-1", ServerSideEncryption: "AES256"}, nil
						},
					}
					command, args, _ = objectOperationsFixture(t, operation, stub, &out, flags, nil)
				case "get-object", "put-object":
					stub := &objectCommandStub{
						get: func(context.Context, *storage.GetObjectInput) (*storage.GetObjectOutput, error) {
							return &storage.GetObjectOutput{Body: io.NopCloser(strings.NewReader(payload)), ContentLength: 14, ETag: etag}, nil
						},
						put: func(_ context.Context, input *storage.PutObjectInput) (*storage.PutObjectOutput, error) {
							return &storage.PutObjectOutput{ContentLength: input.ContentLength, SHA256: digest, ETag: etag}, nil
						},
					}
					command, args, _ = objectCommandFixture(t, operation == "put-object", stub, &out, flags, nil)
					localPath = args[len(args)-1]
					if operation == "put-object" {
						if err := os.WriteFile(localPath, []byte(payload), 0600); err != nil {
							t.Fatal(err)
						}
					}
				case "copy-object":
					stub := &objectCopyStub{run: func(context.Context, *storage.CopyObjectInput) (*storage.CopyObjectOutput, error) {
						return &storage.CopyObjectOutput{ETag: etag, LastModified: &modified, VersionID: "version-1", SourceVersionID: "source-1", ServerSideEncryption: "AES256"}, nil
					}}
					command, args, _ = copyFixture(t, stub, &out, flags, nil)
				case "delete-object":
					stub := &objectDeleteStub{run: func(context.Context, *storage.DeleteObjectInput) (*storage.DeleteObjectOutput, error) {
						return &storage.DeleteObjectOutput{DeleteMarker: vngcloud.Ptr(true), VersionID: "version-1"}, nil
					}}
					command, args, _ = deleteFixture(t, stub, &out, flags, nil)
				}
				for i := 1; i < len(args)-1; i++ {
					switch args[i] {
					case "--key":
						args[i+1] = "archives/a+b"
					case "--source-key":
						args[i+1] = "source/a+b"
					}
				}
				if err := executeObjectCommand(command, args); err != nil {
					t.Fatal("object golden operation failed")
				}
				result := out.String()
				if operation == "get-object" {
					result = normalizeObjectDestination(result, localPath, format)
				}
				writeBucketGolden(t, operation+"."+format+".golden", result)
			})
		}
	}
}

func TestStorageObjectErrorGoldens(t *testing.T) {
	for _, name := range []string{"missing-credentials", "invalid-page", "head-not-found", "copy-unconfirmed", "delete-unconfirmed", "get-over-limit", "put-exists", "put-unconfirmed", "read-only", "copy-consent", "delete-consent", "completed-query"} {
		t.Run(name, func(t *testing.T) {
			var out bytes.Buffer
			flags := new(globalFlags)
			var command *cobra.Command
			var args []string
			expected := 1
			api := func(operation, code, message string, status int) error {
				return &vngcloud.APIError{Operation: operation, Code: code, Message: message, StatusCode: status}
			}
			switch name {
			case "missing-credentials", "invalid-page", "head-not-found", "completed-query":
				operation := "list-objects"
				if name == "head-not-found" {
					operation = "head-object"
					expected = 4
				}
				if name == "completed-query" {
					flags.query = "length(`null`)"
				}
				stub := &objectOperationsStub{
					list: func(context.Context, *storage.ListObjectsInput) (*storage.ListObjectsOutput, error) {
						if name == "invalid-page" {
							return nil, api("storage.ListObjects", "InvalidResponse", "invalid object response", 200)
						}
						return &storage.ListObjectsOutput{}, nil
					},
					head: func(context.Context, *storage.HeadObjectInput) (*storage.HeadObjectOutput, error) {
						return nil, api("storage.HeadObject", "S3Error", "object bucket or key not found", 404)
					},
				}
				command, args, _ = objectOperationsFixture(t, operation, stub, &out, flags, nil)
				if name == "missing-credentials" {
					args[4] = filepath.Join(t.TempDir(), "missing")
					expected = 3
				}
			case "copy-unconfirmed", "copy-consent":
				stub := &objectCopyStub{run: func(context.Context, *storage.CopyObjectInput) (*storage.CopyObjectOutput, error) {
					return nil, fmt.Errorf("%w: %w", storage.ErrObjectCopyUnconfirmed, api("storage.CopyObject", "InvalidResponse", "invalid object response", 200))
				}}
				command, args, _ = copyFixture(t, stub, &out, flags, nil)
				if name == "copy-consent" {
					args = args[:len(args)-1]
					expected = 2
				}
			case "delete-unconfirmed", "delete-consent":
				stub := &objectDeleteStub{run: func(context.Context, *storage.DeleteObjectInput) (*storage.DeleteObjectOutput, error) {
					return nil, fmt.Errorf("%w: %w", storage.ErrObjectDeleteUnconfirmed, api("storage.DeleteObject", "S3Error", "object request failed", 503))
				}}
				command, args, _ = deleteFixture(t, stub, &out, flags, nil)
				if name == "delete-consent" {
					args = args[:len(args)-1]
					expected = 2
				}
			default:
				stub := &objectCommandStub{
					get: func(context.Context, *storage.GetObjectInput) (*storage.GetObjectOutput, error) {
						return nil, api("storage.GetObject", "ObjectTooLarge", "object exceeds the download limit", 200)
					},
					put: func(context.Context, *storage.PutObjectInput) (*storage.PutObjectOutput, error) {
						if name == "put-unconfirmed" {
							return nil, fmt.Errorf("%w: %w", storage.ErrObjectWriteUnconfirmed, api("storage.PutObject", "RequestFailed", "object request failed", 200))
						}
						return nil, api("storage.PutObject", "ObjectExists", "object already exists", 412)
					},
				}
				if name == "read-only" {
					flags.readOnly = true
					expected = 2
				}
				command, args, _ = objectCommandFixture(t, name != "get-over-limit", stub, &out, flags, nil)
			}
			err := executeObjectCommand(command, args)
			if err == nil || exitCode(err) != expected || out.Len() != 0 {
				t.Fatal("unexpected object error result")
			}
			var stderr bytes.Buffer
			printError(&stderr, err)
			writeBucketGolden(t, "object-"+name+".stderr.golden", stderr.String())
		})
	}
}

func normalizeObjectDestination(output, path, format string) string {
	const marker = "@destination@"
	output = strings.ReplaceAll(output, path, marker)
	if format != "table" {
		return output
	}
	lines := strings.Split(output, "\n")
	for i, line := range lines {
		if strings.HasPrefix(line, "+") {
			cells := strings.Split(line, "+")
			cells[3] = strings.Repeat("-", len(marker)+2)
			lines[i] = strings.Join(cells, "+")
		} else if strings.HasPrefix(line, "|") {
			cells := strings.Split(line, "|")
			cells[3] = fmt.Sprintf(" %-*s ", len(marker), strings.TrimSpace(cells[3]))
			lines[i] = strings.Join(cells, "|")
		}
	}
	return strings.Join(lines, "\n")
}
