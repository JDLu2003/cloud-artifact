package runtime

import (
	"context"
	"log/slog"
	"sync"
	"sync/atomic"
	"time"

	"vps-artifact/internal/store"
)

// Hub 把新事件推送给本机的订阅者。
//
// 每台机器执行完一个复制批次后调用 Changed，Hub 按全局编号读出新事件分发出去，
// 所以订阅者连在哪台机器上都能收到写节点上发生的变化。
type Hub struct {
	st   *store.Store
	kick chan struct{}

	mu   sync.Mutex
	last int64
	subs map[*Sub]struct{}
}

// Sub 是一个订阅。Artifact 为空时接收全部事件。
type Sub struct {
	Artifact string
	C        chan store.Event
	lagged   atomic.Bool
}

// Lagged 报告订阅是否因为来不及接收而丢过事件（读取后清除）。丢过时客户端应重新读取状态。
func (s *Sub) Lagged() bool { return s.lagged.Swap(false) }

func NewHub(st *store.Store) *Hub {
	return &Hub{st: st, kick: make(chan struct{}, 1), subs: map[*Sub]struct{}{}}
}

// Changed 在批次执行后调用（可并发、不阻塞）。
func (h *Hub) Changed() {
	select {
	case h.kick <- struct{}{}:
	default:
	}
}

// Start 运行分发循环，直到 ctx 结束。
func (h *Hub) Start(ctx context.Context) {
	h.mu.Lock()
	h.last = h.st.MaxEventGID()
	h.mu.Unlock()
	go func() {
		t := time.NewTicker(5 * time.Second)
		defer t.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-h.kick:
			case <-t.C:
			}
			h.pump()
		}
	}()
}

func (h *Hub) pump() {
	for {
		h.mu.Lock()
		last := h.last
		h.mu.Unlock()
		if max := h.st.MaxEventGID(); max < last {
			// 换成了快照里的数据库：从新的位置继续
			h.mu.Lock()
			h.last = max
			h.mu.Unlock()
			return
		}
		evs, err := h.st.EventsAfterGID(last, 500)
		if err != nil {
			slog.Warn("读取事件失败", "err", err)
			return
		}
		if len(evs) == 0 {
			return
		}
		h.mu.Lock()
		for _, e := range evs {
			for s := range h.subs {
				if s.Artifact != "" && s.Artifact != e.ArtifactID {
					continue
				}
				select {
				case s.C <- e:
				default:
					s.lagged.Store(true)
				}
			}
		}
		h.last = evs[len(evs)-1].GID
		h.mu.Unlock()
		if len(evs) < 500 {
			return
		}
	}
}

// Subscribe 订阅一个 artifact 的事件；artifactID 为空时订阅全部。
func (h *Hub) Subscribe(artifactID string) *Sub {
	s := &Sub{Artifact: artifactID, C: make(chan store.Event, 256)}
	h.mu.Lock()
	h.subs[s] = struct{}{}
	h.mu.Unlock()
	return s
}

func (h *Hub) Unsubscribe(s *Sub) {
	h.mu.Lock()
	delete(h.subs, s)
	h.mu.Unlock()
}

// Count 返回当前订阅数。
func (h *Hub) Count() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return len(h.subs)
}
