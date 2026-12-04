// 排期甘特图：数据来自连接 plan，每条记录是 { title, start: "YYYY-MM-DD", days }。
(function () {
  var START = Date.UTC(2027, 0, 4); // 周一
  var DAYS = 63;
  var DAY = 864e5;
  var plan = art.connect('plan');
  var gantt = document.getElementById('gantt');
  var hint = document.getElementById('hint');
  var items = [], me = null, ready = false, drag = null, titles = {}, flashId = null;

  var pad = function (n) { return (n < 10 ? '0' : '') + n; };
  function parse(s) { var m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(s || ''); return m ? Date.UTC(+m[1], m[2] - 1, +m[3]) : NaN; }
  function iso(t) { var d = new Date(t); return d.getUTCFullYear() + '-' + pad(d.getUTCMonth() + 1) + '-' + pad(d.getUTCDate()); }
  function md(t) { var d = new Date(t); return (d.getUTCMonth() + 1) + ' 月 ' + d.getUTCDate() + ' 日'; }
  function short(t) { var d = new Date(t); return (d.getUTCMonth() + 1) + '/' + d.getUTCDate(); }
  function off(it) { return Math.round((parse(it.start) - START) / DAY); }
  function dayW() { return window.innerWidth < 560 ? 12 : window.innerWidth < 900 ? 18 : 24; }
  function el(tag, cls, text) { var n = document.createElement(tag); if (cls) n.className = cls; if (text != null) n.textContent = text; return n; }

  var toastT;
  function toast(text) {
    var t = document.getElementById('toast');
    t.textContent = text; t.classList.add('show');
    clearTimeout(toastT); toastT = setTimeout(function () { t.classList.remove('show'); }, 2600);
  }

  function sorted() {
    return items.filter(function (it) { return !isNaN(parse(it.start)); })
      .sort(function (a, b) { return parse(a.start) - parse(b.start) || a.id - b.id; });
  }

  function render() {
    if (!ready) return;
    var w = dayW(), list = sorted();
    var g = el('div', 'g' + (w < 16 ? ' compact' : ''));
    g.style.setProperty('--tl-w', DAYS * w + 'px');
    g.style.setProperty('--day', w + 'px');
    g.append(el('div', 'g-corner'));
    var scale = el('div', 'g-scale');
    for (var d = 0; d < DAYS; d++) {
      var t = START + d * DAY;
      if (d % 7 === 0) {
        var wk = el('div', 'g-week', md(t) + ' 起');
        wk.style.left = d * w + 'px';
        scale.append(wk);
      }
      var day = el('div', 'g-day', new Date(t).getUTCDate());
      day.style.left = d * w + 'px'; day.style.width = w + 'px';
      scale.append(day);
    }
    g.append(scale);
    var now = new Date(), today = Math.floor((Date.UTC(now.getFullYear(), now.getMonth(), now.getDate()) - START) / DAY);

    list.forEach(function (it) {
      titles[it.id] = it.title;
      var o = off(it), n = Math.max(1, it.days | 0);
      var name = el('div', 'g-name');
      name.append(el('span', 't', it.title), el('span', 'd', short(START + o * DAY) + ' · ' + n + ' 天'));
      if (plan.can('remove', it)) {
        var x = el('button', '', '×');
        x.type = 'button'; x.setAttribute('aria-label', '删除 ' + it.title);
        x.onclick = function () {
          if (!confirm('删除「' + it.title + '」？')) return;
          plan.do('remove', { id: it.id }).catch(function (e) { toast(e.message); });
        };
        name.append(x);
      }
      var lane = el('div', 'g-lane');
      if (today >= 0 && today < DAYS) { var tl = el('div', 'g-today'); tl.style.left = (today * w + w / 2) + 'px'; lane.append(tl); }
      var bar = el('div', 'bar', it.title);
      bar.dataset.id = it.id;
      bar.style.left = o * w + 'px';
      bar.style.width = n * w - 2 + 'px';
      bar.title = it.title + '：' + md(START + o * DAY) + '开始，' + n + ' 天' + (it._by ? '（' + it._by.name + ' 创建）' : '');
      if (plan.can('update', it)) {
        bar.classList.add('can');
        bar.tabIndex = 0;
        bar.setAttribute('role', 'slider');
        bar.setAttribute('aria-label', it.title + '，' + md(START + o * DAY) + '开始，' + n + ' 天');
        bar.append(el('span', 'grip'));
        bar.addEventListener('pointerdown', function (e) { startDrag(e, it, bar); });
        bar.addEventListener('keydown', function (e) { key(e, it); });
      }
      if (flashId === it.id) { bar.classList.add('flash'); }
      lane.append(bar);
      g.append(name, lane);
    });
    flashId = null;
    if (!list.length) g.append(el('div', 'note', ''), el('div', 'note g-empty', '还没有任务'));
    var scroll = gantt.scrollLeft;
    gantt.replaceChildren(g);
    gantt.scrollLeft = scroll;

    var end = list.reduce(function (m, it) { return Math.max(m, parse(it.start) + (Math.max(1, it.days | 0) - 1) * DAY); }, 0);
    document.getElementById('span-text').textContent = list.length ? '共 ' + list.length + ' 项，最晚 ' + md(end) + '结束。' : '';
    var editable = plan.can('update');
    hint.textContent = editable ? '拖动条块改开始日期，拖右边缘改天数；选中条块后可用方向键，Shift 加方向键改天数' :
      (art.readonly ? '历史版本只能查看' : me && me.joined ? '你是访客，只能查看' : '加入后才能调整');
    var form = document.getElementById('add');
    form.hidden = !plan.can('add');
    if (!form.start.value) form.start.value = iso(START);
  }

  function save(it, start, days) {
    var bar = gantt.querySelector('.bar[data-id="' + it.id + '"]');
    if (bar) bar.classList.add('pending');
    var args = { id: it.id };
    if (iso(start) !== it.start) args.start = iso(start);
    if (days !== it.days) args.days = days;
    return plan.do('update', args).catch(function (e) { toast(e.message); render(); });
  }

  function startDrag(e, it, bar) {
    if (e.button !== 0) return;
    e.preventDefault();
    var resize = e.target.classList.contains('grip');
    drag = { it: it, bar: bar, x: e.clientX, o: off(it), n: Math.max(1, it.days | 0), d: 0, resize: resize };
    bar.setPointerCapture(e.pointerId);
    bar.classList.add('dragging');
    bar.focus({ preventScroll: true });
    bar.onpointermove = function (ev) {
      var w = dayW(), d = Math.round((ev.clientX - drag.x) / w);
      if (drag.resize) d = Math.max(1 - drag.n, d);
      d = drag.resize ? Math.min(d, DAYS - drag.o - drag.n) : Math.max(-drag.o, Math.min(d, DAYS - drag.o - drag.n));
      drag.d = d;
      if (drag.resize) bar.style.width = (drag.n + d) * w - 2 + 'px';
      else bar.style.left = (drag.o + d) * w + 'px';
      hint.textContent = drag.resize ? it.title + '：' + (drag.n + d) + ' 天' : it.title + '：' + md(START + (drag.o + d) * DAY) + '开始';
    };
    bar.onpointerup = bar.onpointercancel = function (ev) {
      bar.onpointermove = bar.onpointerup = bar.onpointercancel = null;
      bar.classList.remove('dragging');
      var dd = drag; drag = null;
      if (ev.type === 'pointerup' && dd.d !== 0) {
        save(it, START + (dd.o + (dd.resize ? 0 : dd.d)) * DAY, dd.n + (dd.resize ? dd.d : 0));
      } else render();
    };
  }

  function key(e, it) {
    var dir = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
    if (!dir) return;
    e.preventDefault();
    var o = off(it), n = Math.max(1, it.days | 0);
    if (e.shiftKey) { if (n + dir < 1 || o + n + dir > DAYS) return; save(it, START + o * DAY, n + dir); }
    else { if (o + dir < 0 || o + n + dir > DAYS) return; save(it, START + (o + dir) * DAY, n); }
    var id = it.id;
    setTimeout(function () { var b = gantt.querySelector('.bar[data-id="' + id + '"]'); if (b) b.focus({ preventScroll: true }); }, 300);
  }

  // 改动记录：所有人的改动（包括 agent）都会推送过来
  function describe(ev) {
    var a = ev.args || {}, item = ev.result && ev.result.item, t = (item && item.title) || titles[a.id] || '任务';
    if (ev.action === 'add') return '新增「' + t + '」';
    if (ev.action === 'remove') return '删除了「' + t + '」';
    if (ev.action === 'clear') return '清空了排期';
    if (ev.action === 'update') {
      var parts = [];
      if (a.start) parts.push('挪到 ' + md(parse(a.start)));
      if (a.days) parts.push('改为 ' + a.days + ' 天');
      if (a.title) parts.push('改名');
      return '把「' + t + '」' + (parts.join('，') || '修改了');
    }
    return ev.action;
  }
  var logBox = document.getElementById('log'), logged = 0;
  art.on('event', function (ev) {
    if (ev.connection !== 'plan') return;
    var li = el('li');
    var who = el('b', '', ev.by.name);
    li.append(who, ' ' + describe(ev));
    if (ev.via === 'agent') li.append(el('span', 'agent', 'agent'));
    if (ev.note) li.append('：' + ev.note);
    var tm = el('time', '', art.time(ev.at));
    li.append(tm);
    if (!logged++) logBox.replaceChildren();
    logBox.prepend(li);
    while (logBox.children.length > 12) logBox.lastChild.remove();
    if (me && ev.by.id !== me.id) {
      toast(ev.by.name + ' ' + describe(ev));
      if (ev.result && ev.result.item) flashId = ev.result.item.id;
    }
  });

  plan.watch(function (state) {
    items = state.items;
    ready = true;
    if (!drag) render();
  });
  art.me().then(function (m) { me = m; render(); });
  art.on('me', function (m) { me = m; render(); });
  art.on('status', function (s) {
    if (s === 'standalone') gantt.replaceChildren(el('div', 'note', '这个页面要在 cloud-artifact 的查看页里打开，才能读取排期'));
    if (s === 'offline') toast('连接中断，正在重连');
  });
  function gate(m) { document.querySelectorAll('[data-owner]').forEach(function (n) { n.hidden = !(m && m.role === 'owner'); }); }
  art.me().then(gate); art.on('me', gate);
  var rw = dayW();
  window.addEventListener('resize', function () { if (dayW() !== rw) { rw = dayW(); render(); } });

  document.getElementById('add').addEventListener('submit', function (e) {
    e.preventDefault();
    var f = e.target, err = f.querySelector('.err'), btn = f.querySelector('button');
    var start = parse(f.start.value);
    err.textContent = '';
    if (isNaN(start) || start < START || start >= START + DAYS * DAY) { err.textContent = '开始日期要在 ' + md(START) + '到 ' + md(START + (DAYS - 1) * DAY) + '之间'; return; }
    btn.disabled = true;
    plan.do('add', { title: f.title.value.trim(), start: iso(start), days: Math.max(1, +f.days.value || 1) })
      .then(function () { f.title.value = ''; }, function (x) { err.textContent = x.message; })
      .then(function () { btn.disabled = false; });
  });
})();
