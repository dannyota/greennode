package cli

import (
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/spf13/cobra"
	"github.com/spf13/pflag"
)

type commandHelp struct {
	Summary   string            `json:"summary"`
	Flags     map[string]string `json:"flags"`
	CLILong   string            `json:"cli_long"`
	WikiNotes *string           `json:"wiki_notes,omitempty"`
}

func TestHelpGoldens(t *testing.T) {
	inventory, err := os.ReadFile(os.Getenv("HELP_INVENTORY"))
	if err != nil {
		t.Fatal(err)
	}
	var paths []string
	if err := json.Unmarshal(inventory, &paths); err != nil {
		t.Fatal(err)
	}

	dir := t.TempDir()
	if err := runGenDocs(dir); err != nil {
		t.Fatal(err)
	}
	root := newRootCmd(strings.NewReader(""), io.Discard, io.Discard)
	root.InitDefaultHelpCmd()
	root.InitDefaultVersionFlag()
	help := make(map[string]commandHelp, len(paths))
	for _, path := range paths {
		tool, rest, _ := strings.Cut(path, " ")
		if tool != "greennode" {
			t.Fatalf("unexpected command path %q", path)
		}
		parts := strings.Fields(rest)
		if len(parts) > 0 && strings.HasPrefix(parts[0], "-") {
			parts = nil
		}
		cmd := root
		for _, part := range parts {
			var child *cobra.Command
			for _, candidate := range cmd.Commands() {
				if candidate.Name() == part {
					child = candidate
					break
				}
			}
			if child == nil {
				t.Fatalf("%s: missing Go command %s", path, part)
			}
			cmd = child
		}
		cmd.InitDefaultHelpFlag()
		flags := make(map[string]string)
		root.SetHelpFunc(func(c *cobra.Command, _ []string) {
			c.InheritedFlags()
			c.Flags().VisitAll(func(flag *pflag.Flag) {
				if !flag.Hidden {
					flags[flag.Name] = flag.Usage
				}
			})
		})
		if err := cmd.Help(); err != nil {
			t.Fatal(err)
		}
		var wikiNotes *string
		if len(parts) > 0 && parts[0] != "configure" && parts[0] != "help" && parts[0] != "version" {
			notes := generatedNotes(t, dir, parts)
			wikiNotes = &notes
		}
		help[path] = commandHelp{Summary: cmd.Short, Flags: flags, CLILong: cmd.Long, WikiNotes: wikiNotes}
	}

	file, err := os.Create(os.Getenv("HELP_GOLDEN"))
	if err != nil {
		t.Fatal(err)
	}
	encoder := json.NewEncoder(file)
	encoder.SetIndent("", "  ")
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(help); err != nil {
		t.Fatal(err)
	}
	if err := file.Close(); err != nil {
		t.Fatal(err)
	}
}

func generatedNotes(t *testing.T, dir string, parts []string) string {
	t.Helper()
	service := serviceTitle(parts[0])
	data, err := os.ReadFile(filepath.Join(dir, "CLI-"+service+".md"))
	if err != nil {
		t.Fatal(err)
	}
	if len(parts) == 1 {
		_, intro, found := strings.Cut(string(data), "# CLI: "+service+"\n\n")
		if !found {
			t.Fatalf("%s: missing generated service heading", service)
		}
		intro, _, _ = strings.Cut(intro, "\n## ")
		if strings.HasPrefix(intro, "## ") {
			return ""
		}
		return strings.TrimSpace(intro)
	}
	_, section, found := strings.Cut(string(data), "\n## "+parts[1]+"\n\n")
	if !found {
		t.Fatalf("%s: missing generated operation heading", strings.Join(parts, " "))
	}
	section, _, _ = strings.Cut(section, "\n## ")
	kind, body, found := strings.Cut(section, "\n\n")
	if !found || !strings.HasPrefix(kind, "Kind: ") {
		t.Fatalf("%s: missing generated operation kind", strings.Join(parts, " "))
	}
	for _, end := range []string{"| Flag | Type | Required |\n", "No fields.\n"} {
		if index := strings.LastIndex("\n\n"+body, "\n\n"+end); index >= 0 {
			return strings.TrimSpace(body[:index])
		}
	}
	t.Fatalf("%s: missing generated operation fields", strings.Join(parts, " "))
	return ""
}
