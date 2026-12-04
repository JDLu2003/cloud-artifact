package sqlite

import (
	"database/sql"
	"errors"

	"vps-artifact/internal/store"
)

const partCols = `artifact_id, pid, role, name, invite, created_at`

func scanPart(r scanner) (*store.Participant, error) {
	var p store.Participant
	if err := r.Scan(&p.ArtifactID, &p.PID, &p.Role, &p.Name, &p.Invite, &p.CreatedAt); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, store.ErrNotFound
		}
		return nil, err
	}
	return &p, nil
}

func (s *Store) Participants(artifactID string) ([]store.Participant, error) {
	rows, err := s.DB.Query(`SELECT `+partCols+` FROM rt_participants WHERE artifact_id=? ORDER BY created_at, pid`, artifactID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []store.Participant{}
	for rows.Next() {
		p, err := scanPart(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *p)
	}
	return out, rows.Err()
}

func (s *Store) Participant(artifactID, pid string) (*store.Participant, error) {
	return scanPart(s.DB.QueryRow(`SELECT `+partCols+` FROM rt_participants WHERE artifact_id=? AND pid=?`, artifactID, pid))
}

func (s *Store) ParticipantByToken(artifactID, tokenHash string) (*store.Participant, error) {
	return scanPart(s.DB.QueryRow(`SELECT `+partCols+` FROM rt_participants WHERE artifact_id=? AND token_hash=?`, artifactID, tokenHash))
}

func (s *Store) IsParticipant(artifactID string, userID int64) bool {
	var n int
	s.DB.QueryRow(`SELECT 1 FROM rt_participants WHERE artifact_id=? AND pid=?`, artifactID, store.UserPID(userID)).Scan(&n)
	return n == 1
}

func (s *Store) PutParticipant(p store.Participant) error {
	_, err := s.Exec(`INSERT INTO rt_participants(artifact_id,pid,role,name,invite,created_at) VALUES(?,?,?,?,?,?)
		ON CONFLICT(artifact_id,pid) DO UPDATE SET role=excluded.role`, p.ArtifactID, p.PID, p.Role, p.Name, p.Invite, p.CreatedAt)
	return err
}

func (s *Store) RemoveParticipant(artifactID, pid string) error {
	res, err := s.Exec(`DELETE FROM rt_participants WHERE artifact_id=? AND pid=?`, artifactID, pid)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return store.ErrNotFound
	}
	return nil
}

const inviteCols = `artifact_id, id, role, name, uses, created_at`

func scanInvite(r scanner) (*store.Invite, error) {
	var x store.Invite
	if err := r.Scan(&x.ArtifactID, &x.ID, &x.Role, &x.Name, &x.Uses, &x.CreatedAt); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, store.ErrNotFound
		}
		return nil, err
	}
	return &x, nil
}

func (s *Store) Invites(artifactID string) ([]store.Invite, error) {
	rows, err := s.DB.Query(`SELECT `+inviteCols+` FROM rt_invites WHERE artifact_id=? ORDER BY created_at, id`, artifactID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []store.Invite{}
	for rows.Next() {
		x, err := scanInvite(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *x)
	}
	return out, rows.Err()
}

func (s *Store) InviteByID(artifactID, id string) (*store.Invite, error) {
	return scanInvite(s.DB.QueryRow(`SELECT `+inviteCols+` FROM rt_invites WHERE artifact_id=? AND id=?`, artifactID, id))
}

func (s *Store) CreateInvite(inv store.Invite, createdBy int64) error {
	var by any
	if createdBy != 0 {
		by = createdBy
	}
	_, err := s.Exec(`INSERT INTO rt_invites(artifact_id,id,role,name,uses,created_by,created_at) VALUES(?,?,?,?,0,?,?)`,
		inv.ArtifactID, inv.ID, inv.Role, inv.Name, by, inv.CreatedAt)
	return err
}

func (s *Store) RevokeInvite(artifactID, id string) error {
	res, err := s.Exec(`DELETE FROM rt_invites WHERE artifact_id=? AND id=?`, artifactID, id)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return store.ErrNotFound
	}
	return nil
}

func (s *Store) JoinByInvite(p store.Participant, tokenHash string) error {
	return s.Tx(nil, func(tx *Tx) error {
		var th any
		if tokenHash != "" {
			th = tokenHash
		}
		if _, err := tx.Exec(`INSERT INTO rt_participants(artifact_id,pid,role,name,token_hash,invite,created_at) VALUES(?,?,?,?,?,?,?)
			ON CONFLICT(artifact_id,pid) DO NOTHING`, p.ArtifactID, p.PID, p.Role, p.Name, th, p.Invite, p.CreatedAt); err != nil {
			return err
		}
		res, err := tx.Exec(`UPDATE rt_invites SET uses=uses+1 WHERE artifact_id=? AND id=? AND (name='' OR uses=0)`, p.ArtifactID, p.Invite)
		if err != nil {
			return err
		}
		if n, _ := res.RowsAffected(); n == 0 {
			return store.ErrInviteUsed
		}
		return nil
	})
}
