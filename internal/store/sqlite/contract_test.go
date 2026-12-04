package sqlite

import (
	"testing"

	"vps-artifact/internal/store"
	"vps-artifact/internal/store/storetest"
)

func TestContract(t *testing.T) {
	storetest.Control(t, func(t *testing.T) store.Store { return openTest(t) })
	storetest.Data(t, func(t *testing.T) store.Data { return NewData(openTest(t)) })
}
