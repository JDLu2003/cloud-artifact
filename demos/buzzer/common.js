// 抢答的共享状态：round 连接里 key 为 "now" 的记录是当前题号和是否开放；buzz 里是每次抢答。
// 名次按记录编号排序，编号由服务器按写入顺序分配，与各人手机的时钟无关。
var quiz = (function () {
  var buzz = art.connect('buzz'), round = art.connect('round');
  var st = { n: 0, open: false, order: [], me: null, all: [] };
  var subs = [];
  function compute() {
    var now = (round.items || []).filter(function (r) { return r._key === 'now'; })[0] || {};
    st.n = now.n || 0;
    st.open = now.open !== false;
    var seen = {};
    st.all = buzz.items || [];
    st.order = st.all.filter(function (b) {
      if (b.round !== st.n || seen[b._by.id]) return false;
      seen[b._by.id] = 1;
      return true;
    });
    if (!st.open && typeof now.cap === 'number') st.order = st.order.slice(0, now.cap); // 停止之后到达的不算
    subs.forEach(function (f) { f(st); });
  }
  buzz.watch(compute);
  round.watch(compute);
  art.me().then(function (m) { st.me = m; compute(); });
  art.on('me', function (m) { st.me = m; compute(); });
  return {
    onChange: function (f) { subs.push(f); },
    state: function () { return st; },
    refresh: compute,
    // 与第一名相隔的时间（服务器记录的秒数，同一秒内显示“同一秒”）
    gap: function (order, i) {
      var s = document.createElement('span');
      s.className = 'muted';
      if (i === 0) return s;
      var d = order[i]._at - order[0]._at;
      s.textContent = d <= 0 ? '同一秒' : '+' + d + ' 秒';
      return s;
    },
    next: function () { return round.do('set', { key: 'now', n: st.n + 1, open: true }); },
    toggle: function () {
      return round.do('set', st.open ? { key: 'now', n: st.n, open: false, cap: st.order.length } : { key: 'now', n: st.n, open: true });
    },
    reset: function () {
      return buzz.do('clear', {}).then(function () { return round.do('set', { key: 'now', n: 0, open: false }); });
    }
  };
})();
