package store

import "context"

type Artifact struct {
	ID             string `json:"id"`
	OwnerID        int64  `json:"owner_id"`
	OwnerName      string `json:"owner_name"`
	Title          string `json:"title"`
	Description    string `json:"description"`
	Kind           string `json:"kind"`
	Entry          string `json:"entry"`
	Visibility     string `json:"visibility"`
	CurrentVersion int    `json:"current_version"`
	Views          int64  `json:"views"`
	SizeBytes      int64  `json:"size_bytes"`
	CreatedAt      int64  `json:"created_at"`
	UpdatedAt      int64  `json:"updated_at"`
	DeletedAt      *int64 `json:"deleted_at,omitempty"`
}

type Version struct {
	ArtifactID   string `json:"-"`
	Number       int    `json:"number"`
	Message      string `json:"message"`
	Source       string `json:"source"`
	Entry        string `json:"entry"`
	AuthorUserID *int64 `json:"author_user_id,omitempty"`
	AuthorName   string `json:"author_name,omitempty"`
	AuthorKeyID  *int64 `json:"author_key_id,omitempty"`
	TotalSize    int64  `json:"total_size"`
	FileCount    int    `json:"file_count"`
	Warnings     int    `json:"warnings"`
	CreatedAt    int64  `json:"created_at"`
}

type VersionFile struct {
	Path   string `json:"path"`
	SHA256 string `json:"sha256"`
	Size   int64  `json:"size"`
	Mime   string `json:"mime"`
}

type ListQuery struct {
	OwnerID    int64  // 0 = 不限
	Query      string // 全文检索
	Visibility string
	Kind       string
	Deleted    bool // true 只列回收站
	Sort       string
	Limit      int
	Offset     int
}

type ListResult struct {
	Items []Artifact `json:"items"`
	Total int64      `json:"total"`
}

type Counts struct {
	Users          int64 `json:"users"`
	ActiveKeys     int64 `json:"active_keys"`
	Artifacts      int64 `json:"artifacts"`
	Trashed        int64 `json:"trashed"`
	Versions       int64 `json:"versions"`
	Blobs          int64 `json:"blobs"`
	BlobBytes      int64 `json:"blob_bytes"`
	TotalViews     int64 `json:"total_views"`
	PublishesToday int64 `json:"publishes_today"`
}

type RecentVersion struct {
	ArtifactID string `json:"artifact_id"`
	Title      string `json:"title"`
	Number     int    `json:"number"`
	Source     string `json:"source"`
	Message    string `json:"message"`
	Author     string `json:"author"`
	Warnings   int    `json:"warnings"`
	CreatedAt  int64  `json:"created_at"`
}

// NewVersion 是一次发布要提交的元数据。
type NewVersion struct {
	// Artifact 是发布后的头信息：标题、说明、类型、入口、可见性、总大小、更新时间；
	// 新建时还要有 ID、所有者和创建时间。
	Artifact Artifact
	Create   bool // 新建 artifact
	Prev     int  // 发布前的当前版本号，新建时为 0
	Version  Version
	Files    []VersionFile
	// SearchText 是供全文检索的正文。
	SearchText string
	// KeepVersions 是保留的版本数（不含当前版本之外的更早版本），0 表示不限。
	KeepVersions int64
}

// ArtifactStore 管理 artifact、版本和文件引用。
type ArtifactStore interface {
	ArtifactByID(id string) (*Artifact, error)
	ArtifactExists(id string) bool
	CountArtifacts(ownerID int64) int64
	// ListArtifacts 按 q 过滤：Query 在标题、说明和正文里检索；Deleted 为 true 时只列回收站。
	// Sort 为 created、views、size、title 之一，默认按更新时间从新到旧；Limit 不在 1–200 之间时取 50。
	ListArtifacts(q ListQuery) (*ListResult, error)
	// ArtifactIDsByOwner 返回用户名下的全部 artifact（含回收站）。
	ArtifactIDsByOwner(ownerID int64) []string
	// AllArtifactIDs 返回全部 artifact（含回收站）。
	AllArtifactIDs() ([]string, error)
	// ExpiredTrash 返回在回收站里超过 days 天的 artifact。
	ExpiredTrash(days int64) []string

	// CommitVersion 原子地提交一次发布：新建 artifact（Create），或把当前版本从 Prev 推进到 Version.Number，
	// 同时写入版本文件、更新全文检索、清理超出保留数的旧版本。当前版本已经不是 Prev 时返回 ErrConflict。
	CommitVersion(ctx context.Context, c NewVersion) error
	// UpdateMeta 修改非 nil 的字段。
	UpdateMeta(id string, title, desc, visibility *string, ownerID *int64) error
	SoftDelete(id string) error
	Undelete(id string) error
	// Purge 彻底删除 artifact、版本、参与者和邀请（文件内容留给 GC）。
	Purge(id string) error
	// IncViews 累计浏览量，实现可以合并后延迟写入。
	IncViews(id string)

	// Versions 按版本号从新到旧返回。
	Versions(artifactID string) ([]Version, error)
	VersionByNumber(artifactID string, n int) (*Version, error)
	VersionFiles(artifactID string, n int) ([]VersionFile, error)
	VersionFile(artifactID string, n int, path string) (*VersionFile, error)

	// LiveFileKeys 返回仍被某个版本引用的文件对象键（见 blob.Key）。
	LiveFileKeys() (map[string]bool, error)
	// UnreferencedBlobs 返回没有任何版本引用的内容（只有 SHA256 和 Size）。
	UnreferencedBlobs() ([]VersionFile, error)
	DeleteBlobRow(sha string) error
	// UserStorage 返回用户名下全部版本引用的内容去重后的总大小。
	UserStorage(userID int64) (int64, error)
	// UserBlobSet 返回用户名下全部版本引用的内容（SHA256 集合）。
	UserBlobSet(userID int64) (map[string]bool, error)

	Counts() Counts
	RecentVersions(ownerID int64, limit int) []RecentVersion
	// PublishesPerDay 返回最近 days 天每天的版本数（按 UTC+8 自然日），ownerID 为 0 时统计全部。
	PublishesPerDay(days int, ownerID int64) []int64
	// DBSize 返回存储占用的字节数，无法统计时为 0。
	DBSize() int64
}
