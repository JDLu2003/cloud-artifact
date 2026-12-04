// 文档审阅：批注存在连接 notes，每条是 { para: "p3", text, resolved }。
(function () {
  var notes = art.connect('notes');
  var paras = Array.prototype.slice.call(document.querySelectorAll('[data-para]'));
  var byId = {};
  paras.forEach(function (p, i) { byId[p.dataset.para] = { el: p, n: i + 1 }; });
  var list = document.getElementById('notes'), form = document.getElementById('compose');
  var showAll = document.getElementById('show-all');
  var items = [], me = null, current = null, picked = {};

  function el(tag, cls, text) { var n = document.createElement(tag); if (cls) n.className = cls; if (text != null) n.textContent = text; return n; }
  function excerpt(pid) {
    var p = byId[pid];
    if (!p) return '已删除的段落';
    return '第 ' + p.n + ' 段 · ' + p.el.textContent.replace(/\s+/g, ' ').slice(0, 24) + '…';
  }

  // 段落旁的批注按钮
  paras.forEach(function (p) {
    var b = el('button', 'pin');
    b.type = 'button';
    b.onclick = function () { select(p.dataset.para, true); };
    p.append(b);
  });

  function select(pid, focus) {
    current = pid;
    paras.forEach(function (p) { p.classList.toggle('on', p.dataset.para === pid); });
    document.getElementById('target').textContent = pid ? '批注' + excerpt(pid) : '还没有选中段落';
    render();
    if (focus && !form.hidden) form.text.focus({ preventScroll: true });
    if (focus) {
      var first = list.querySelector('.note.on');
      if (first) first.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    }
  }

  function render() {
    var open = items.filter(function (n) { return !n.resolved; });
    document.getElementById('count').textContent = items.length ? open.length + ' 条未解决 / 共 ' + items.length : '';
    // 段落标记
    paras.forEach(function (p) {
      var c = open.filter(function (n) { return n.para === p.dataset.para; }).length;
      var pin = p.querySelector('.pin');
      pin.textContent = c ? '批注 ' + c : '批注';
      pin.classList.toggle('n', c > 0);
      pin.setAttribute('aria-label', '第 ' + byId[p.dataset.para].n + ' 段的批注' + (c ? '，' + c + ' 条未解决' : ''));
      p.classList.toggle('has', c > 0);
    });
    // 批注列表：按段落顺序
    var order = {};
    paras.forEach(function (p, i) { order[p.dataset.para] = i; });
    var shown = (showAll.checked ? items : open).slice().sort(function (a, b) { return (order[a.para] - order[b.para]) || a.id - b.id; });
    var canDeliver = art.can('inbox', 'deliver');
    list.replaceChildren.apply(list, shown.length ? shown.map(function (n) {
      var box = el('div', 'note' + (n.resolved ? ' done' : '') + (n.para === current ? ' on' : ''));
      var q = el('button', 'q', excerpt(n.para));
      q.type = 'button';
      q.onclick = function () { select(n.para, false); byId[n.para] && byId[n.para].el.scrollIntoView({ block: 'center', behavior: 'smooth' }); };
      var meta = el('div', 'meta');
      if (canDeliver && !n.resolved) {
        var cb = el('input', 'pick');
        cb.type = 'checkbox'; cb.checked = !!picked[n.id]; cb.setAttribute('aria-label', '选中这条批注');
        cb.onchange = function () { if (cb.checked) picked[n.id] = 1; else delete picked[n.id]; updateDeliver(); };
        meta.append(cb);
      }
      meta.append(el('span', '', n._by.name + ' · ' + art.time(n._at)));
      if (n.resolved) meta.append(el('span', 'tag', '已解决'));
      if (notes.can('update', n)) {
        var r = el('button', '', n.resolved ? '重新打开' : '解决');
        r.type = 'button';
        r.onclick = function () { r.disabled = true; notes.do('update', { id: n.id, resolved: !n.resolved }).catch(function (e) { alert(e.message); r.disabled = false; }); };
        meta.append(r);
      }
      if (notes.can('remove', n)) {
        var x = el('button', '', '删除');
        x.type = 'button';
        x.onclick = function () { notes.do('remove', { id: n.id }).catch(function (e) { alert(e.message); }); };
        meta.append(x);
      }
      box.append(q, el('div', 'body', n.text), meta);
      return box;
    }) : [el('p', 'muted', showAll.checked ? '还没有批注' : '没有未解决的批注')]);

    var canAdd = notes.can('add');
    form.hidden = !canAdd;
    document.getElementById('compose-hint').textContent = canAdd ? '' :
      art.readonly ? '历史版本只能查看批注' : me && me.joined ? '' : '加入后可以写批注';
    form.querySelector('button').disabled = !current;
    document.getElementById('deliver').hidden = !canDeliver || !open.length;
    updateDeliver();
  }

  function updateDeliver() {
    var n = Object.keys(picked).filter(function (id) { return items.some(function (x) { return x.id === +id && !x.resolved; }); }).length;
    var btn = document.getElementById('deliver-btn');
    btn.disabled = !n;
    btn.textContent = n ? '把选中的 ' + n + ' 条批注交给 agent' : '把选中的批注交给 agent';
  }

  form.addEventListener('submit', function (e) {
    e.preventDefault();
    if (!current) return;
    var btn = form.querySelector('button'), err = form.querySelector('.err');
    btn.disabled = true; err.textContent = '';
    notes.do('add', { para: current, text: form.text.value.trim(), resolved: false })
      .then(function () { form.text.value = ''; }, function (x) { err.textContent = x.message; })
      .then(function () { btn.disabled = false; });
  });

  document.getElementById('deliver-btn').addEventListener('click', function () {
    var chosen = items.filter(function (n) { return picked[n.id] && !n.resolved; });
    if (!chosen.length) return;
    var extra = document.getElementById('deliver-note').value.trim();
    var lines = chosen.map(function (n) { return '- ' + excerpt(n.para) + '\n  ' + n._by.name + '：' + n.text.replace(/\n/g, ' '); });
    var text = (extra ? extra + '\n\n' : '') + '按这些批注修改提案，改完重新发布，并把对应批注标为已解决：\n' + lines.join('\n');
    var btn = this, err = document.getElementById('deliver-err');
    btn.disabled = true; err.textContent = '';
    art.connect('inbox').do('deliver', { text: text, refs: chosen.map(function (n) { return { connection: 'notes', id: n.id }; }) })
      .then(function () { picked = {}; document.getElementById('deliver-note').value = ''; render(); }, function (x) { err.textContent = x.message; btn.disabled = false; });
  });

  showAll.addEventListener('change', render);
  notes.watch(function (state) { items = state.items; render(); });
  function onMe(m) {
    me = m;
    document.querySelectorAll('[data-owner]').forEach(function (n) { n.hidden = !(m && m.role === 'owner'); });
    render();
  }
  art.me().then(onMe);
  art.on('me', onMe);
  art.on('status', function (s) {
    if (s === 'standalone') list.replaceChildren(el('p', 'muted', '在 cloud-artifact 的查看页里打开后才能看到批注'));
  });
})();
