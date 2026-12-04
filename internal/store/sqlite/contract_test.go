package sqlite

import (
	"path/filepath"
	"testing"

	"vps-artifact/internal/store"
	"vps-artifact/internal/store/storetest"
)

func TestContract(t *testing.T) {
	storetest.Control(t, func(t *testing.T) store.Store { return openTest(t) })
	storetest.Data(t, func(t *testing.T) store.Data { return openTestData(t) })
}

func openTestData(t *testing.T) *Data {
	t.Helper()
	d, err := OpenData(filepath.Join(t.TempDir(), "runtime.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { d.Close() })
	return d
}
