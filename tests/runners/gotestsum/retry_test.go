package retry

import (
	"os"
	"testing"
)

func TestPasses(t *testing.T) {}

// gotestsum reruns a failed test in a new process, so the first attempt
// leaves a file behind.
func TestFailsOnceThenPasses(t *testing.T) {
	marker := os.Getenv("RETRY_MARKER")
	if _, err := os.Stat(marker); err != nil {
		if err := os.WriteFile(marker, nil, 0o644); err != nil {
			t.Fatal(err)
		}
		t.Fatal("first attempt fails")
	}
}

func TestAlwaysFails(t *testing.T) { t.Fatal("always fails") }
