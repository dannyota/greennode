package main

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"unicode"
)

func TestCaseDataMatchesGeneratedOutput(t *testing.T) {
	_, source, _, ok := runtime.Caller(0)
	if !ok {
		t.Fatal("cannot locate the generator test")
	}
	root := filepath.Join(filepath.Dir(source), "..", "..", "crates", "greennode-sdk")
	checkedFold, err := os.ReadFile(filepath.Join(root, "tests", "fixtures", "go_text", "equal_fold.json"))
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(checkedFold, equalFoldCorpus()) {
		t.Error("equal_fold.json differs")
	}
	for _, table := range []struct {
		name, columns string
		rows          []string
	}{
		{"lower_simple.txt", "# unicode.ToLower changes to non-ASCII input runes, rune lowercase", simpleLowercase()},
		{"upper_simple.txt", "# unicode.ToUpper changes to non-ASCII input runes, rune uppercase", simpleUppercase()},
	} {
		checked, err := os.ReadFile(filepath.Join(root, "src", "go_text", table.name))
		if err != nil {
			t.Fatal(err)
		}
		generated := tableHeader() + "\n" + table.columns + "\n" + strings.Join(table.rows, "\n") + "\n"
		if string(checked) != generated {
			t.Errorf("%s differs", table.name)
		}
	}
	for _, corpus := range []struct {
		name  string
		pairs []pair
	}{
		{"upper.json", caseCorpus(strings.ToUpper)},
		{"lower.json", caseCorpus(strings.ToLower)},
		{"fold.json", caseCorpus(func(s string) string {
			var out strings.Builder
			for _, r := range s {
				out.WriteRune(unicode.SimpleFold(r))
			}
			return out.String()
		})},
	} {
		checked, err := os.ReadFile(filepath.Join(root, "tests", "fixtures", "go_text", corpus.name))
		if err != nil {
			t.Fatal(err)
		}
		lines := make([]string, len(corpus.pairs))
		for i, p := range corpus.pairs {
			data, err := json.Marshal(p)
			if err != nil {
				t.Fatal(err)
			}
			lines[i] = string(data)
		}
		generated := "[\n" + strings.Join(lines, ",\n") + "\n]\n"
		if string(checked) != generated {
			t.Errorf("%s differs", corpus.name)
		}
	}
}

func TestSimpleFoldTableMatchesGeneratedOutput(t *testing.T) {
	_, source, _, ok := runtime.Caller(0)
	if !ok {
		t.Fatal("cannot locate the generator test")
	}
	fixture := filepath.Join(filepath.Dir(source), "..", "..", "crates", "greennode-sdk", "src", "go_text", "simple_fold.txt")
	checkedIn, err := os.ReadFile(fixture)
	if err != nil {
		t.Fatal(err)
	}
	generated := filepath.Join(t.TempDir(), "simple_fold.txt")
	write(generated, tableHeader()+"\n"+simpleFoldColumns, simpleFold())
	output, err := os.ReadFile(generated)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(output, checkedIn) {
		t.Fatal("the checked-in table differs from Go's generated simple-fold data")
	}
}
