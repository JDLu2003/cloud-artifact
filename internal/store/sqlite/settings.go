package sqlite

import (
	"encoding/json"
	"vps-artifact/internal/store"
)

func (s *Store) Settings() store.Settings {
	s.settingsMu.RLock()
	if s.settingsCache != nil {
		v := *s.settingsCache
		s.settingsMu.RUnlock()
		return v
	}
	s.settingsMu.RUnlock()
	st := store.DefaultSettings()
	if raw, err := s.GetKV("settings"); err == nil {
		_ = json.Unmarshal([]byte(raw), &st)
	}
	s.settingsMu.Lock()
	s.settingsCache = &st
	s.settingsMu.Unlock()
	return st
}

// invalidateSettings 在状态机执行后清掉缓存（设置可能被其他机器修改）。
func (s *Store) invalidateSettings() {
	s.settingsMu.Lock()
	s.settingsCache = nil
	s.settingsMu.Unlock()
}

func (s *Store) SaveSettings(st store.Settings) error {
	if err := st.Validate(); err != nil {
		return err
	}
	b, _ := json.Marshal(st)
	if err := s.SetKV("settings", string(b)); err != nil {
		return err
	}
	s.settingsMu.Lock()
	s.settingsCache = &st
	s.settingsMu.Unlock()
	return nil
}
