// 查看页的少量交互：切换版本、恢复历史版本。
(function () {
  var sel = document.getElementById('ver-select');
  if (sel) {
    sel.addEventListener('change', function () {
      location.href = sel.dataset.base + '?v=' + encodeURIComponent(sel.value);
    });
  }

  var csrf = document.querySelector('meta[name="csrf"]');
  var status = document.getElementById('restore-status');
  document.querySelectorAll('[data-restore]').forEach(function (btn) {
    var armed = false;
    btn.addEventListener('click', function () {
      var v = btn.dataset.restore;
      if (!armed) {
        // 二次确认：第一次点击只改变按钮文字
        armed = true;
        btn.textContent = '确认恢复 v' + v;
        btn.classList.add('primary');
        setTimeout(function () {
          if (armed) { armed = false; btn.textContent = '恢复为新版本'; btn.classList.remove('primary'); }
        }, 4000);
        return;
      }
      armed = false;
      btn.disabled = true;
      btn.textContent = '正在恢复…';
      fetch('/api/admin/artifacts/' + encodeURIComponent(btn.dataset.id) + '/rollback', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf ? csrf.content : '' },
        body: JSON.stringify({ version: Number(v) })
      }).then(function (r) {
        return r.json().then(function (j) { return { ok: r.ok, j: j }; });
      }).then(function (res) {
        if (!res.ok) throw new Error((res.j.error && res.j.error.message) || '恢复失败');
        if (status) status.textContent = '已用 v' + v + ' 的内容生成新版本 v' + res.j.version + '。';
        setTimeout(function () { location.reload(); }, 700);
      }).catch(function (e) {
        btn.disabled = false;
        btn.textContent = '恢复为新版本';
        btn.classList.remove('primary');
        if (status) status.textContent = e.message;
      });
    });
  });
})();

// 运行数据中转：页面在沙箱里，经 MessagePort 把请求交给查看页；
// 查看页带上访问者的身份（登录会话或访客 cookie）调用接口，并把推送转回页面。
(function () {
  var frame = document.querySelector('iframe[data-art]');
  if (!frame) return;
  var id = frame.dataset.art, ver = Number(frame.dataset.ver), head = frame.dataset.head === '1';
  var csrf = frame.dataset.csrf || '', invite = frame.dataset.invite || '';
  var base = '/api/v1/artifacts/' + encodeURIComponent(id);
  var port = null, me = null, lastSeq = 0, es = null, retry = 0, timer = null, closed = false;
  var roleZh = { owner: '所有者', member: '成员', guest: '访客', reader: '读者' };

  function api(method, path, body) {
    var h = { 'Content-Type': 'application/json' };
    if (method !== 'GET') { h['X-CSRF-Token'] = csrf; h['X-Art-Version'] = String(ver); }
    else if (invite) h['X-Art-Invite'] = invite;
    return fetch(base + path, { method: method, headers: h, credentials: 'same-origin', body: body ? JSON.stringify(body) : undefined })
      .then(function (r) {
        return r.json().catch(function () { return {}; }).then(function (j) {
          if (!r.ok) { var e = new Error((j.error && j.error.message) || ('请求失败（' + r.status + '）')); e.code = (j.error && j.error.code) || String(r.status); throw e; }
          return j;
        });
      });
  }
  function push(m) { if (port) port.postMessage(m); }
  function setMe(m) { me = m; push({ push: 'me', me: m }); joinBar(); }

  // ---------- 页面的请求 ----------
  function handle(ev) {
    var m = ev.data || {}, p;
    switch (m.op) {
      case 'describe': p = api('GET', '/connections'); break;
      case 'get': p = api('GET', '/connections/' + encodeURIComponent(m.conn)); break;
      case 'do':
        p = head ? api('POST', '/connections/' + encodeURIComponent(m.conn) + '/' + encodeURIComponent(m.action), { args: m.args || {}, note: m.note || '' })
          : Promise.reject(Object.assign(new Error('这是历史版本，连接只能读取'), { code: 'read_only' }));
        break;
      case 'watch': stream(); p = Promise.resolve({}); break;
      default: p = Promise.reject(Object.assign(new Error('未知的请求：' + m.op), { code: 'bad_op' }));
    }
    p.then(function (d) { push({ id: m.id, ok: true, data: d }); },
      function (e) { push({ id: m.id, ok: false, error: { code: e.code || 'error', message: e.message } }); });
  }

  window.addEventListener('message', function (ev) {
    if (ev.source !== frame.contentWindow) return;
    var d = ev.data;
    if (!d || d.art !== 'hello' || !ev.ports || !ev.ports[0]) return;
    if (port) port.close();
    port = ev.ports[0];
    port.onmessage = handle;
    api('GET', '/connections').then(function (d) {
      me = d.me;
      if (!es) lastSeq = d.last_seq || 0;
      push({ push: 'ready', me: me, readonly: !head, version: ver, view: location.origin + '/a/' + encodeURIComponent(id) });
      joinBar();
      stream();
    }, function (e) {
      push({ push: 'ready', me: null, readonly: true, version: ver });
      push({ push: 'status', status: 'offline' });
      live(e.message);
    });
  });

  // ---------- 推送 ----------
  function stream() {
    if (es || closed) return;
    es = new EventSource(base + '/stream?since=' + lastSeq + (invite ? '&invite=' + encodeURIComponent(invite) : ''));
    es.addEventListener('hello', function (e) {
      var d = JSON.parse(e.data);
      retry = 0;
      if (d.seq > lastSeq) lastSeq = d.seq;
      push({ push: 'status', status: 'online' });
      if (JSON.stringify(d.me) !== JSON.stringify(me)) setMe(d.me);
      newer(d.version);
    });
    es.addEventListener('event', function (e) {
      var ev = JSON.parse(e.data);
      if (ev.seq > lastSeq) lastSeq = ev.seq;
      push({ push: 'event', event: ev });
    });
    es.addEventListener('me', function (e) { setMe(JSON.parse(e.data)); });
    es.addEventListener('resync', function (e) {
      var d = JSON.parse(e.data);
      lastSeq = d.seq;
      push({ push: 'resync' });
    });
    es.addEventListener('ping', function (e) { newer(JSON.parse(e.data).version); });
    es.addEventListener('closed', function (e) {
      closed = true;
      stop();
      push({ push: 'status', status: 'closed' });
      live(JSON.parse(e.data).reason);
    });
    es.onerror = function () {
      if (closed) return;
      stop();
      push({ push: 'status', status: 'offline' });
      // 指数退避重连，从最后收到的序号续上
      var wait = Math.min(30000, 1000 * Math.pow(2, retry++)) * (0.7 + Math.random() * 0.6);
      timer = setTimeout(stream, wait);
    };
  }
  function stop() { if (es) { es.close(); es = null; } clearTimeout(timer); }
  function restart() { stop(); closed = false; retry = 0; stream(); }
  document.addEventListener('visibilitychange', function () { if (!document.hidden && !es && !closed) restart(); });

  var liveBox = document.getElementById('art-live');
  function live(text, link) {
    if (!liveBox) return;
    liveBox.replaceChildren(document.createTextNode(text));
    if (link) liveBox.append(link);
    liveBox.hidden = !text;
  }
  function newer(v) {
    if (head && v && v > ver) {
      var a = document.createElement('a');
      a.href = '/a/' + encodeURIComponent(id);
      a.textContent = '打开新版本';
      live('已发布新版本 v' + v + '，数据不受影响。', a);
    }
  }

  // ---------- 凭邀请加入 ----------
  var joinBox = document.getElementById('art-join');
  function el(tag, attrs, kids) {
    var n = document.createElement(tag);
    for (var k in attrs || {}) {
      if (k === 'text') n.textContent = attrs[k];
      else if (k.slice(0, 2) === 'on') n.addEventListener(k.slice(2), attrs[k]);
      else n.setAttribute(k, attrs[k]);
    }
    (kids || []).forEach(function (c) { if (c) n.append(c); });
    return n;
  }
  function joinBar() {
    if (!joinBox) return;
    if (!invite || !me || me.joined) { joinBox.hidden = true; return; }
    var msg = el('span', { class: 'err', role: 'alert' });
    var name = el('input', { placeholder: '你的名字', 'aria-label': '你的名字', maxlength: '24', autocomplete: 'nickname' });
    var btn = el('button', { class: 'btn primary', type: 'submit', text: '加入' });
    var form = el('form', { style: 'display:contents', onsubmit: function (e) {
      e.preventDefault();
      btn.disabled = true;
      fetch(base + '/join', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ invite: invite, name: name.value.trim() }) })
        .then(function (r) { return r.json().then(function (j) { if (!r.ok) throw new Error((j.error && j.error.message) || '加入失败'); return j; }); })
        .then(function (j) {
          csrf = j.csrf || csrf;
          invite = '';
          try { history.replaceState(null, '', location.pathname); } catch (x) {}
          setMe(j.me);
          restart();
        }, function (e) { btn.disabled = false; msg.textContent = e.message; });
    } }, [me.name ? null : name, btn]);
    joinBox.replaceChildren(el('span', { text: me.name ? '你被邀请参与这个页面，将以账号 ' + me.name + ' 加入。' : '你被邀请参与这个页面。填上名字就能一起编辑：' }), form, msg);
    joinBox.hidden = false;
  }

  // ---------- 参与者（所有者） ----------
  var pBtn = document.getElementById('art-people'), dlg = document.getElementById('art-people-dlg');
  if (!pBtn || !dlg) return;
  var pMsg;
  function copy(text) {
    var done = function () { pMsg.textContent = '链接已复制'; };
    if (navigator.clipboard) navigator.clipboard.writeText(text).then(done, function () { pMsg.textContent = text; });
    else pMsg.textContent = text;
  }
  function act(p, ok) { pMsg.textContent = ''; p.then(function (j) { if (ok) ok(j); load(); }, function (e) { pMsg.textContent = e.message; }); }
  function load() {
    api('GET', '/participants').then(render, function (e) { pMsg.textContent = e.message; });
  }
  function render(d) {
    var body = dlg.querySelector('.people-body');
    var rows = [el('div', { class: 'people-row' }, [el('div', { class: 'grow', text: d.owner }), el('span', { class: 'sub', text: '所有者' })])];
    d.participants.forEach(function (p) {
      rows.push(el('div', { class: 'people-row' }, [
        el('div', { class: 'grow' }, [el('div', { text: p.name }), p.invite ? el('div', { class: 'sub', text: '经邀请链接加入' }) : null]),
        el('span', { class: 'sub', text: roleZh[p.role] || p.role }),
        el('button', { class: 'btn', type: 'button', text: '移除', 'aria-label': '移除 ' + p.name, onclick: function () { act(api('DELETE', '/participants/' + encodeURIComponent(p.id))); } })
      ]));
    });
    var invs = d.invites.map(function (i) {
      return el('div', { class: 'people-row' }, [
        el('div', { class: 'grow' }, [el('div', { text: i.name ? '给 ' + i.name + ' 的链接' : '通用访客链接' }), el('div', { class: 'sub', text: i.used_up ? '已使用' : (i.uses ? '已有 ' + i.uses + ' 人加入' : '还没有人用过') })]),
        el('button', { class: 'btn', type: 'button', text: '复制', onclick: function () { copy(i.url); } }),
        el('button', { class: 'btn', type: 'button', text: '作废', onclick: function () { act(api('DELETE', '/invites/' + encodeURIComponent(i.id))); } })
      ]);
    });
    var user = el('input', { placeholder: '账号用户名', 'aria-label': '账号用户名', required: '' });
    var role = el('select', { 'aria-label': '角色' }, [el('option', { value: 'member', text: '成员' }), el('option', { value: 'guest', text: '访客' })]);
    var gname = el('input', { placeholder: '访客名字（可选）', 'aria-label': '访客名字', maxlength: '24' });
    body.replaceChildren(
      el('h3', { text: '参与者' }), el('div', null, rows),
      el('form', { class: 'people-form', onsubmit: function (e) { e.preventDefault(); act(api('POST', '/participants', { user: user.value.trim(), role: role.value }), function () { user.value = ''; }); } },
        [user, role, el('button', { class: 'btn primary', type: 'submit', text: '添加账号' })]),
      el('h3', { text: '访客邀请链接' }),
      invs.length ? el('div', null, invs) : el('div', { class: 'sub', text: '没有链接。访客打开链接、填上名字即可加入，不需要账号。' }),
      el('form', { class: 'people-form', onsubmit: function (e) { e.preventDefault(); act(api('POST', '/participants', { guest: true, name: gname.value.trim() }), function (j) { gname.value = ''; copy(j.url); }); } },
        [gname, el('button', { class: 'btn', type: 'submit', text: '生成链接' })]),
      el('p', { class: 'sub', text: '写了名字的链接只能用一次，加入的人就是这个名字。' }),
      pMsg
    );
  }
  pBtn.addEventListener('click', function () {
    pMsg = el('div', { class: 'people-msg', role: 'status' });
    dlg.replaceChildren(
      el('div', { class: 'people-head' }, [el('h2', { id: 'art-people-h', text: '参与者' }), el('button', { class: 'btn', type: 'button', text: '关闭', onclick: function () { dlg.close(); } })]),
      el('div', { class: 'people-body' }, [el('div', { class: 'sub', text: '正在读取…' })]));
    dlg.showModal();
    load();
  });
})();
