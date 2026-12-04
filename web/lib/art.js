/* cloud-artifact 运行库：让页面通过连接读写数据、多人实时同步、把事项交付给 agent。
 *
 *   <script src="/_lib/art.js"></script>
 *   const tasks = art.connect("tasks");
 *   tasks.watch(state => render(state.items));
 *   await tasks.do("add", { title: "校对文案" });
 *
 * 页面运行在沙箱里，不能直接访问服务器：这里通过 MessagePort 请求外层的查看页，
 * 由查看页带上访问者身份调用接口，并把推送转回页面。组件（art-list 等）都建立在同一套接口上。
 */
(function () {
  'use strict';
  if (window.art && window.art.version) return;

  // ---------- 与查看页通信 ----------
  var listeners = {};
  function on(type, fn) { (listeners[type] = listeners[type] || []).push(fn); return function () { off(type, fn); }; }
  function off(type, fn) { listeners[type] = (listeners[type] || []).filter(function (f) { return f !== fn; }); }
  function emit(type, x) { (listeners[type] || []).slice().forEach(function (f) { try { f(x); } catch (e) { console.error(e); } }); }

  var port = null, nextId = 0, pending = {};
  var status = 'connecting', me = null, readonly = false, version = 0, viewUrl = '';
  var readyResolve, ready = new Promise(function (r) { readyResolve = r; });
  var conns = {};

  function fail(code, message) { var e = new Error(message); e.code = code; return e; }
  var STANDALONE = '这个页面要在 cloud-artifact 的查看页里打开，才能读写数据';

  function setStatus(s) { if (s !== status) { status = s; emit('status', s); } }

  function request(op, payload) {
    return ready.then(function () {
      if (!port) throw fail('standalone', STANDALONE);
      return new Promise(function (resolve, reject) {
        var id = ++nextId;
        pending[id] = { resolve: resolve, reject: reject };
        var msg = { id: id, op: op };
        for (var k in payload) msg[k] = payload[k];
        port.postMessage(msg);
      });
    });
  }

  function onMessage(ev) {
    var m = ev.data || {};
    if (m.id) {
      var p = pending[m.id];
      if (!p) return;
      delete pending[m.id];
      if (m.ok) p.resolve(m.data);
      else p.reject(fail((m.error && m.error.code) || 'error', (m.error && m.error.message) || '请求失败'));
      return;
    }
    switch (m.push) {
      case 'ready':
        me = m.me; readonly = !!m.readonly; version = m.version || 0; viewUrl = m.view || '';
        setStatus('online'); readyResolve(); emit('me', me);
        break;
      case 'me':
        me = m.me; emit('me', me);
        Object.keys(conns).forEach(function (n) { conns[n]._reload(); });
        break;
      case 'event':
        emit('event', m.event);
        var c = conns[m.event.connection];
        if (c) c._event(m.event);
        break;
      case 'resync':
        Object.keys(conns).forEach(function (n) { conns[n]._reload(); });
        break;
      case 'status':
        setStatus(m.status);
        break;
    }
  }

  function standalone() {
    port = null; setStatus('standalone'); readyResolve(); emit('me', null);
  }

  (function handshake() {
    if (window.parent === window) { standalone(); return; }
    var ch = new MessageChannel();
    port = ch.port1;
    port.onmessage = onMessage;
    try { window.parent.postMessage({ art: 'hello', v: 1 }, '*', [ch.port2]); } catch (e) { standalone(); return; }
    setTimeout(function () { if (status === 'connecting') standalone(); }, 4000);
  })();

  var streaming = null;
  function ensureStream() {
    if (!streaming) streaming = request('watch', {}).catch(function (e) { streaming = null; throw e; });
    return streaming;
  }

  // ---------- 连接 ----------
  function Connection(name) {
    this.name = name;
    this.state = null;      // 最近一次的状态；记录类后端是 { items, seq }
    this._subs = [];
    this._loading = null;
    this._buffer = [];
    this._iseq = {};         // 记录编号 → 最后应用的事件序号
    this._snap = 0;          // 状态快照包含到的序号
    this._cleared = 0;       // 最近一次清空的序号
  }
  Connection.prototype = {
    get items() { return (this.state && this.state.items) || []; },
    get: function () { return request('get', { conn: this.name }); },
    describe: function () {
      var n = this.name;
      return request('describe', {}).then(function (d) {
        return (d.connections || []).filter(function (c) { return c.name === n; })[0] || null;
      });
    },
    do: function (action, args, opts) {
      var self = this;
      if (readonly) return Promise.reject(fail('read_only', '这是历史版本，连接只能读取'));
      return request('do', { conn: this.name, action: action, args: args || {}, note: (opts && opts.note) || '' }).then(function (r) {
        if (self._apply(r.seq, r.result)) self._notify(null);
        return r.result;
      });
    },
    can: function (action, item) { return can(this.name, action, item); },
    watch: function (fn) {
      var self = this;
      this._subs.push(fn);
      if (this.name === 'me') {
        ready.then(function () { if (self._subs.indexOf(fn) >= 0) fn(me); });
        var un = on('me', fn);
        return function () { un(); self._subs = self._subs.filter(function (f) { return f !== fn; }); };
      }
      ensureStream().catch(function () {});
      if (this.state) Promise.resolve().then(function () { if (self._subs.indexOf(fn) >= 0) fn(self.state, null); });
      else this._reload();
      return function () { self._subs = self._subs.filter(function (f) { return f !== fn; }); };
    },
    _reload: function () {
      var self = this;
      if (this.name === 'me' || !this._subs.length) return Promise.resolve();
      if (this._loading) return this._loading;
      this._loading = this.get().then(function (st) {
        self._loading = null;
        self.state = st; self._iseq = {}; self._snap = st.seq || 0; self._cleared = 0;
        var buf = self._buffer; self._buffer = [];
        buf.forEach(function (e) { if (e.seq > self._snap) self._apply(e.seq, e.result); });
        self._notify(null);
      }, function (e) {
        self._loading = null; self._buffer = [];
        self._error(e);
      });
      return this._loading;
    },
    // 推送的事件和自己动作的结果可能乱序到达：快照序号之前的事件已包含在状态里；
    // 之后的按记录比较序号，旧的不覆盖新的。
    _event: function (e) {
      if (this._loading) { this._buffer.push(e); return; }
      if (!this.state || e.seq <= this._snap) return;
      if (this._apply(e.seq, e.result)) this._notify(e);
      else if (!(e.result && (e.result.item || e.result.removed || 'cleared' in e.result))) this._reload();
    },
    _apply: function (seq, res) {
      var st = this.state;
      if (!st || !st.items || !res || seq <= this._snap) return false;
      var items = st.items, s = this._iseq, i;
      if (res.item || res.removed) {
        var id = res.item ? res.item.id : res.id;
        if ((s[id] || 0) >= seq || seq < this._cleared) return false;
        s[id] = seq;
        if (res.removed) st.items = items.filter(function (x) { return x.id !== id; });
        else {
          for (i = 0; i < items.length && items[i].id !== id; i++);
          if (i < items.length) items[i] = res.item;
          else { items.push(res.item); items.sort(function (a, b) { return a.id - b.id; }); }
        }
      } else if ('cleared' in res) {
        if (seq < this._cleared) return false;
        this._cleared = seq;
        st.items = items.filter(function (x) { return (s[x.id] || 0) > seq; });
      } else return false;
      if (seq > (st.seq || 0)) st.seq = seq;
      return true;
    },
    _notify: function (e) {
      var st = this.state;
      this._subs.slice().forEach(function (f) { try { f(st, e); } catch (x) { console.error(x); } });
    },
    _error: function (e) {
      this._subs.slice().forEach(function (f) { if (f.onerror) f.onerror(e); });
      emit('error', { connection: this.name, error: e });
    }
  };

  function connect(name) { return conns[name] || (conns[name] = new Connection(name)); }

  function can(conn, action, item) {
    if (!me || readonly || !me.joined) return false;
    var acts = (me.can && me.can[conn]) || [];
    if (acts.indexOf(action) < 0) return false;
    var rule = me.rules && me.rules[conn] && me.rules[conn][action];
    if (rule === 'author' && item && me.role !== 'owner') return !!(item._by && item._by.id === me.id);
    return true;
  }

  // ---------- 组件公用 ----------
  var CSS = [
    ':where(art-list,art-table,art-form,art-value,art-panel,art-inbox,art-me){display:block}',
    ':where(art-value,art-me){display:inline}',
    ':where(art-list,art-table,art-form,art-value,art-panel,art-inbox,art-me)[hidden],:where(art-list,art-table,art-form,art-value,art-panel,art-inbox,art-me) [hidden]{display:none!important}',
    '.art-line{border-bottom:1px solid var(--art-line,color-mix(in srgb,currentColor 14%,transparent))}',
    '.art-row{display:flex;gap:.5em;align-items:center;padding:.4em 0}',
    '.art-grow{flex:1;min-width:0;overflow-wrap:anywhere}',
    '.art-meta,.art-note{font-size:.8em;color:var(--art-muted,color-mix(in srgb,currentColor 60%,transparent))}',
    '.art-note{padding:.4em 0}',
    '.art-err{color:var(--art-bad,#c0392b);font-size:.85em}',
    '.art-bar{display:flex;flex-wrap:wrap;gap:.5em;align-items:center;margin-top:.6em}',
    '.art-bar>input,.art-bar>textarea{flex:1;min-width:8em}',
    '.art-in{font:inherit;color:inherit;background:var(--art-field,transparent);border:1px solid var(--art-line,color-mix(in srgb,currentColor 25%,transparent));border-radius:6px;padding:.3em .55em;box-sizing:border-box;max-width:100%}',
    '.art-btn{font:inherit;color:inherit;background:transparent;border:1px solid var(--art-line,color-mix(in srgb,currentColor 25%,transparent));border-radius:6px;padding:.25em .8em;cursor:pointer;white-space:nowrap}',
    '.art-btn:disabled{opacity:.5;cursor:default}',
    '.art-primary{background:var(--art-accent,var(--accent,#0b6a75));border-color:transparent;color:var(--art-on-accent,#fff)}',
    '.art-x{border:0;background:none;color:inherit;opacity:.55;cursor:pointer;font:inherit;padding:0 .3em}',
    '.art-x:hover{opacity:1}',
    '.art-done .art-grow{text-decoration:line-through;opacity:.6}',
    '.art-table{border-collapse:collapse;width:100%}',
    '.art-table th,.art-table td{text-align:left;padding:.35em .6em .35em 0;vertical-align:top;border-bottom:1px solid var(--art-line,color-mix(in srgb,currentColor 14%,transparent))}',
    '.art-table th{font-weight:600;font-size:.85em;opacity:.75}',
    '.art-scroll{overflow-x:auto;max-width:100%}',
    '.art-dot{display:inline-block;width:.55em;height:.55em;border-radius:50%;background:#1a9b5a;margin-right:.35em;vertical-align:.08em}',
    '.art-dot.off{background:#c98a1a}',
    '.art-pre{white-space:pre-wrap;overflow-wrap:anywhere;font:12px/1.5 ui-monospace,Menlo,Consolas,monospace;margin:.3em 0;max-height:16em;overflow:auto}',
    '.art-form-msg{font-size:.85em;margin-top:.4em}'
  ].join('\n');
  var styled = false;
  function style() {
    if (styled) return;
    styled = true;
    var s = document.createElement('style');
    s.setAttribute('data-art', '');
    s.textContent = CSS;
    (document.head || document.documentElement).insertBefore(s, (document.head || document.documentElement).firstChild);
  }

  function h(tag, attrs) {
    var n = document.createElement(tag);
    if (attrs) for (var k in attrs) {
      var v = attrs[k];
      if (v == null || v === false) continue;
      if (k === 'text') n.textContent = v;
      else if (k === 'cls') n.className = v;
      else if (k.slice(0, 2) === 'on') n.addEventListener(k.slice(2), v);
      else if (k in n && typeof v !== 'string') n[k] = v;
      else n.setAttribute(k, v === true ? '' : v);
    }
    for (var i = 2; i < arguments.length; i++) {
      var c = arguments[i];
      if (c == null || c === false) continue;
      if (Array.isArray(c)) c.forEach(function (x) { if (x != null) n.append(x); });
      else n.append(c);
    }
    return n;
  }

  function pick(obj, path) {
    return String(path).split('.').reduce(function (o, k) { return o == null ? undefined : o[k]; }, obj);
  }

  function fmtTime(ts) {
    if (!ts) return '';
    var d = new Date(ts * 1000), now = Date.now(), diff = (now - d) / 1000;
    if (diff < 60) return '刚刚';
    if (diff < 3600) return Math.floor(diff / 60) + ' 分钟前';
    if (diff < 86400 && new Date(now).getDate() === d.getDate()) return Math.floor(diff / 3600) + ' 小时前';
    var p = function (x) { return (x < 10 ? '0' : '') + x; };
    return (d.getMonth() + 1) + '-' + p(d.getDate()) + ' ' + p(d.getHours()) + ':' + p(d.getMinutes());
  }

  function show(v, key) {
    if (v == null) return '';
    if ((key === '_at' || key === '_updated') && typeof v === 'number') return fmtTime(v);
    if (typeof v === 'boolean') return v ? '是' : '否';
    if (typeof v === 'object') return v.name != null ? String(v.name) : JSON.stringify(v);
    return String(v);
  }

  // {{字段}}、{{_by.name}}、{{_at|time}}，值会转义
  function fill(tpl, item) {
    return tpl.replace(/\{\{\s*([\w.$-]+)\s*(?:\|\s*(\w+)\s*)?\}\}/g, function (_, path, f) {
      var v = pick(item, path);
      var s = f === 'time' ? fmtTime(v) : show(v, path);
      return s.replace(/[&<>"']/g, function (c) { return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]; });
    });
  }

  var roleZh = { owner: '所有者', member: '成员', guest: '访客', reader: '读者' };

  // 组件基类：等文档解析完再初始化（这时子元素才齐全），断开时退订。
  function define(tag, proto) {
    if (customElements.get(tag)) return;
    var C = function () { return Reflect.construct(HTMLElement, [], C); };
    C.prototype = Object.create(HTMLElement.prototype);
    C.prototype.constructor = C;
    C.prototype.connectedCallback = function () {
      var self = this;
      if (this._on) return;
      this._on = true;
      style();
      var start = function () { self._offs = []; self._setup(); };
      if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start, { once: true });
      else start();
    };
    C.prototype.disconnectedCallback = function () {
      (this._offs || []).forEach(function (f) { f(); });
      this._on = false;
    };
    C.prototype.conn = function () {
      var n = this.getAttribute('connection');
      if (!n) { this.textContent = '<' + tag + '> 缺少 connection 属性'; return null; }
      return connect(n);
    };
    // 订阅连接与身份变化，任一变化都重画
    C.prototype.bind = function (c, draw) {
      var self = this;
      var fn = function () { draw(); };
      fn.onerror = function (e) { self._err = e; draw(); };
      this._offs.push(c.watch(fn), on('me', function () { draw(); }), on('status', function () { draw(); }));
      draw();
    };
    // 状态提示：未连接、只读、出错。返回 true 表示数据还不能显示。
    C.prototype.notice = function (c, box) {
      var msg = null;
      if (status === 'standalone') msg = STANDALONE;
      else if (this._err && !c.state) msg = this._err.message;
      else if (!c.state) msg = '正在连接…';
      if (msg) { box.replaceChildren(h('div', { cls: 'art-note', text: msg })); return true; }
      return false;
    };
    for (var k in proto) C.prototype[k] = proto[k];
    customElements.define(tag, C);
  }

  function act(btn, p, errBox) {
    if (btn) btn.disabled = true;
    if (errBox) errBox.textContent = '';
    return p.then(function (r) { if (btn) btn.disabled = false; return r; }, function (e) {
      if (btn) btn.disabled = false;
      if (errBox) errBox.textContent = e.message;
      else console.error(e);
      throw e;
    });
  }

  function joinHint(c, action) {
    if (!me || readonly) return readonly ? '历史版本只能读取' : '';
    if (!me.joined) return '加入后才能参与。请所有者把邀请链接发给你';
    if ((me.can && me.can[c.name] || []).indexOf(action) < 0) return '你是' + (roleZh[me.role] || me.role) + '，只能查看';
    return '';
  }

  // ---------- <art-list> ----------
  // <art-list connection="tasks" field="title" check="done" placeholder="新任务" deliver="inbox" empty="还没有任务">
  //   可选 <template>{{title}} · {{_by.name}}</template>
  define('art-list', {
    _setup: function () {
      var self = this, c = this.conn();
      if (!c) return;
      var tpl = this.querySelector('template');
      this._tpl = tpl ? tpl.innerHTML : null;
      this.replaceChildren();
      var list = h('div'), err = h('div', { cls: 'art-err', role: 'alert' });
      var field = this.getAttribute('field') || 'title', check = this.getAttribute('check');
      var deliver = this.getAttribute('deliver'), picked = {};
      var input = h('input', { cls: 'art-in', placeholder: this.getAttribute('placeholder') || '添加一条', 'aria-label': this.getAttribute('placeholder') || '添加一条' });
      var addBtn = h('button', { cls: 'art-btn art-primary', type: 'submit', text: this.getAttribute('add-label') || '添加' });
      var form = h('form', { cls: 'art-bar', onsubmit: function (e) {
        e.preventDefault();
        var v = input.value.trim();
        if (!v) return;
        var data = {}; data[field] = v;
        if (check) data[check] = false;
        act(addBtn, c.do('add', data), err).then(function () { input.value = ''; input.focus(); }, function () {});
      } }, input, addBtn);
      var picking = false;
      var note = h('input', { cls: 'art-in', placeholder: '给 agent 的说明（可选）', 'aria-label': '给 agent 的说明' });
      var dBtn = h('button', { cls: 'art-btn art-primary', type: 'button', text: '交付选中的条目', onclick: function () {
        var ids = Object.keys(picked).map(Number);
        if (!ids.length) return;
        var lines = c.items.filter(function (x) { return picked[x.id]; }).map(function (x) { return '- ' + show(x[field], field); });
        var text = (note.value.trim() ? note.value.trim() + '\n' : '请处理这些内容：\n') + lines.join('\n');
        act(dBtn, connect(deliver).do('deliver', { text: text, refs: ids.map(function (id) { return { connection: c.name, id: id }; }) }), err)
          .then(function () { picked = {}; note.value = ''; picking = false; draw(); }, function () {});
      } });
      var pickBtn = h('button', { cls: 'art-btn', type: 'button', onclick: function () { picking = !picking; picked = {}; draw(); } });
      var dBar = h('div', { cls: 'art-bar' }, pickBtn, note, dBtn);
      var hint = h('div', { cls: 'art-note' });
      this.append(list, form, dBar, hint, err);
      function draw() {
        if (self.notice(c, list)) { form.hidden = dBar.hidden = true; hint.textContent = ''; return; }
        var items = c.items, canDeliver = deliver && can(deliver, 'deliver');
        list.replaceChildren.apply(list, items.length ? items.map(function (it) {
          var body = h('div', { cls: 'art-grow' });
          if (self._tpl) body.innerHTML = fill(self._tpl, it);
          else body.append(show(it[field], field), ' ', h('span', { cls: 'art-meta', text: self.hasAttribute('hide-by') ? '' : (it._by && it._by.name) || '' }));
          var row = h('div', { cls: 'art-row art-line' + (check && it[check] ? ' art-done' : '') });
          if (picking) row.append(h('input', { type: 'checkbox', checked: !!picked[it.id], 'aria-label': '选中以交付给 agent', onchange: function (e) { if (e.target.checked) picked[it.id] = 1; else delete picked[it.id]; dBtn.disabled = !Object.keys(picked).length; } }));
          else if (check) {
            var cb = h('input', { type: 'checkbox', checked: !!it[check], disabled: !can(c.name, 'update', it), 'aria-label': '完成' });
            cb.onchange = function () { var d = { id: it.id }; d[check] = cb.checked; act(null, c.do('update', d), err).catch(function () { cb.checked = !cb.checked; }); };
            row.append(cb);
          }
          row.append(body);
          if (can(c.name, 'remove', it)) row.append(h('button', { cls: 'art-x', type: 'button', 'aria-label': '删除', text: '×', onclick: function () { act(null, c.do('remove', { id: it.id }), err).catch(function () {}); } }));
          return row;
        }) : [h('div', { cls: 'art-note', text: self.getAttribute('empty') || '还没有记录' })]);
        form.hidden = !can(c.name, 'add') || self.hasAttribute('readonly');
        if (!canDeliver || !items.length) picking = false;
        dBar.hidden = !canDeliver || !items.length;
        pickBtn.textContent = picking ? '取消' : '交付给 agent…';
        note.hidden = dBtn.hidden = !picking;
        if (picking) form.hidden = true;
        dBtn.disabled = !Object.keys(picked).length;
        hint.textContent = form.hidden && !self.hasAttribute('readonly') ? joinHint(c, 'add') : '';
      }
      this.bind(c, draw);
    }
  });

  // ---------- <art-table> ----------
  // <art-table connection="signups" columns="name:姓名,count:人数,_by.name:提交人,_at:时间" export>
  define('art-table', {
    _setup: function () {
      var self = this, c = this.conn();
      if (!c) return;
      this.replaceChildren();
      var wrap = h('div', { cls: 'art-scroll' }), err = h('div', { cls: 'art-err', role: 'alert' }), tools = h('div', { cls: 'art-bar' });
      this.append(wrap, tools, err);
      function cols() {
        var spec = self.getAttribute('columns');
        if (spec) return spec.split(',').map(function (s) { var p = s.split(':'); return { key: p[0].trim(), label: (p[1] || p[0]).trim() }; });
        var keys = [];
        c.items.forEach(function (it) { Object.keys(it).forEach(function (k) { if (k[0] !== '_' && k !== 'id' && keys.indexOf(k) < 0) keys.push(k); }); });
        return keys.map(function (k) { return { key: k, label: k }; }).concat([{ key: '_by.name', label: '提交人' }]);
      }
      function csv() {
        var cs = cols(), esc = function (v) { v = show(v); return /[",\n]/.test(v) ? '"' + v.replace(/"/g, '""') + '"' : v; };
        var lines = [cs.map(function (x) { return esc(x.label); }).join(',')].concat(c.items.map(function (it) { return cs.map(function (x) { return esc(show(pick(it, x.key), x.key)); }).join(','); }));
        var a = h('a', { href: URL.createObjectURL(new Blob(['﻿' + lines.join('\n')], { type: 'text/csv' })), download: (self.getAttribute('export') || c.name) + '.csv' });
        document.body.append(a); a.click(); a.remove();
      }
      function draw() {
        tools.replaceChildren();
        if (self.notice(c, wrap)) return;
        var cs = cols(), items = c.items;
        if (!items.length) { wrap.replaceChildren(h('div', { cls: 'art-note', text: self.getAttribute('empty') || '还没有记录' })); return; }
        var anyRemove = items.some(function (it) { return can(c.name, 'remove', it); });
        wrap.replaceChildren(h('table', { cls: 'art-table' },
          h('thead', null, h('tr', null, cs.map(function (x) { return h('th', { scope: 'col', text: x.label }); }), anyRemove ? h('th', { 'aria-label': '操作' }) : null)),
          h('tbody', null, items.map(function (it) {
            return h('tr', null, cs.map(function (x) { return h('td', { text: show(pick(it, x.key), x.key.split('.').pop()) }); }),
              anyRemove ? h('td', null, can(c.name, 'remove', it) ? h('button', { cls: 'art-x', type: 'button', 'aria-label': '删除', text: '×', onclick: function () { act(null, c.do('remove', { id: it.id }), err).catch(function () {}); } }) : null) : null);
          }))));
        if (self.hasAttribute('export')) tools.append(h('button', { cls: 'art-btn', type: 'button', text: '导出 CSV', onclick: csv }), h('span', { cls: 'art-meta', text: '共 ' + items.length + ' 条' }));
      }
      this.bind(c, draw);
    }
  });

  // ---------- <art-form> ----------
  // <art-form connection="signups" mine> 里放带 name 的输入框和一个提交按钮。
  // mine：每人一条，再次提交会修改自己的那条；否则每次提交新增一条。
  define('art-form', {
    _setup: function () {
      var self = this, c = this.conn();
      if (!c) return;
      var form = this.querySelector('form');
      if (!form) { form = h('form'); while (this.firstChild) form.append(this.firstChild); this.append(form); }
      if (!form.querySelector('[type=submit],button:not([type])')) form.append(h('button', { cls: 'art-btn art-primary', type: 'submit', text: '提交' }));
      var mine = this.hasAttribute('mine'), msg = h('div', { cls: 'art-form-msg', role: 'status' }), err = h('div', { cls: 'art-err', role: 'alert' });
      var withdraw = h('button', { cls: 'art-btn', type: 'button', text: '撤回', hidden: true, style: 'margin-left:.5em' });
      var submit = form.querySelector('[type=submit],button:not([type])');
      submit.insertAdjacentElement('afterend', withdraw);
      this.append(msg, err);
      var filled = null;
      function own() { return me && c.items.filter(function (it) { return it._key === me.id; })[0]; }
      function collect() {
        var data = {};
        Array.prototype.forEach.call(form.elements, function (el) {
          if (!el.name || el.disabled) return;
          var v;
          if (el.type === 'checkbox') {
            if (form.querySelectorAll('[name="' + el.name + '"][type=checkbox]').length > 1) { data[el.name] = data[el.name] || []; if (el.checked) data[el.name].push(el.value); return; }
            v = el.checked;
          } else if (el.type === 'radio') { if (!el.checked) return; v = el.value; }
          else if (el.type === 'number' || el.type === 'range') v = el.value === '' ? null : Number(el.value);
          else if (el.tagName === 'SELECT' && el.multiple) v = Array.prototype.filter.call(el.options, function (o) { return o.selected; }).map(function (o) { return o.value; });
          else v = el.value;
          data[el.name] = v;
        });
        return data;
      }
      function prefill(it) {
        Array.prototype.forEach.call(form.elements, function (el) {
          if (!el.name || !(el.name in it)) return;
          var v = it[el.name];
          if (el.type === 'checkbox') el.checked = Array.isArray(v) ? v.indexOf(el.value) >= 0 : !!v;
          else if (el.type === 'radio') el.checked = String(v) === el.value;
          else el.value = v == null ? '' : v;
        });
      }
      form.addEventListener('submit', function (e) {
        e.preventDefault();
        var data = collect(), p;
        if (mine) { data.key = 'me'; p = c.do('set', data); }
        else p = c.do('add', data);
        act(submit, p, err).then(function () {
          if (!mine) { form.reset(); msg.textContent = '已提交'; setTimeout(function () { msg.textContent = ''; }, 2000); }
          self.dispatchEvent(new CustomEvent('art-submit', { detail: data, bubbles: true }));
        }, function () {});
      });
      withdraw.onclick = function () { var it = own(); if (it) act(withdraw, c.do('remove', { id: it.id }), err).then(function () { form.reset(); filled = null; }, function () {}); };
      function draw() {
        var ok = can(c.name, mine ? 'set' : 'add');
        Array.prototype.forEach.call(form.elements, function (el) { el.disabled = !ok; });
        withdraw.hidden = true;
        if (status === 'standalone') { msg.textContent = STANDALONE; return; }
        if (!ok) { msg.textContent = me ? joinHint(c, mine ? 'set' : 'add') : '正在连接…'; return; }
        msg.textContent = '';
        if (mine && c.state) {
          var it = own();
          if (it && filled !== it._updated) { prefill(it); filled = it._updated; }
          if (it) { msg.textContent = '已提交，可以修改后再次提交'; withdraw.hidden = !can(c.name, 'remove', it); submit.textContent = self.getAttribute('update-label') || '保存修改'; }
          else submit.textContent = self.getAttribute('submit-label') || submit.textContent;
        }
      }
      this.bind(c, draw);
    }
  });

  // ---------- <art-value> ----------
  // <art-value connection="signups" count></art-value>
  // <art-value connection="signups" sum="count" where="status=yes"></art-value>
  // <art-value connection="poll" path="items.0.title"></art-value>
  define('art-value', {
    _setup: function () {
      var self = this, c = this.conn();
      if (!c) return;
      function draw() {
        if (!c.state) { self.textContent = status === 'standalone' ? '—' : '…'; return; }
        var items = c.items, where = self.getAttribute('where');
        if (where) {
          var m = where.split('='), k = m[0].trim(), v = (m[1] || '').trim();
          items = items.filter(function (it) { return String(pick(it, k)) === v; });
        }
        var out;
        if (self.hasAttribute('sum')) out = items.reduce(function (s, it) { return s + (Number(pick(it, self.getAttribute('sum'))) || 0); }, 0);
        else if (self.hasAttribute('path')) out = show(pick(c.state, self.getAttribute('path')));
        else out = items.length;
        self.textContent = out;
      }
      this.bind(c, draw);
    }
  });

  // ---------- <art-inbox> ----------
  // 所有者写下要求交付给 agent，并看到处理结果。
  define('art-inbox', {
    _setup: function () {
      var self = this, c = this.conn();
      if (!c) return;
      this.replaceChildren();
      var list = h('div'), err = h('div', { cls: 'art-err', role: 'alert' });
      var text = h('textarea', { cls: 'art-in', rows: 2, placeholder: this.getAttribute('placeholder') || '要 agent 做什么', 'aria-label': '要 agent 做什么' });
      var btn = h('button', { cls: 'art-btn art-primary', type: 'submit', text: '交付给 agent' });
      var form = h('form', { cls: 'art-bar', onsubmit: function (e) {
        e.preventDefault();
        if (!text.value.trim()) return;
        act(btn, c.do('deliver', { text: text.value.trim() }), err).then(function () { text.value = ''; }, function () {});
      } }, text, btn);
      this.append(form, list, err);
      function draw() {
        form.hidden = !can(c.name, 'deliver');
        var forbidden = me && (me.read || []).indexOf(c.name) < 0;
        self.hidden = !!forbidden && !self.hasAttribute('always');
        if (forbidden) return;
        if (self.notice(c, list)) return;
        var items = c.items.slice().reverse();
        list.replaceChildren.apply(list, items.length ? items.map(function (it) {
          var done = it.status === 'done';
          return h('div', { cls: 'art-row art-line' },
            h('div', { cls: 'art-grow' },
              h('div', { text: it.text, style: 'white-space:pre-wrap' }),
              done && it.reply ? h('div', { cls: 'art-meta', text: 'agent：' + it.reply }) : null,
              h('div', { cls: 'art-meta', text: (done ? '已完成' : '等待 agent 处理') + ' · ' + fmtTime(it._at) })),
            can(c.name, 'remove', it) ? h('button', { cls: 'art-x', type: 'button', 'aria-label': '删除', text: '×', onclick: function () { act(null, c.do('remove', { id: it.id }), err).catch(function () {}); } }) : null);
        }) : [h('div', { cls: 'art-note', text: '还没有交付的事项' })]);
      }
      this.bind(c, draw);
    }
  });

  // ---------- <art-me> ----------
  define('art-me', {
    _setup: function () {
      var self = this;
      function draw() {
        if (status === 'standalone') { self.textContent = '未连接'; return; }
        if (!me) { self.textContent = '正在连接…'; return; }
        var who = me.joined ? (me.name + ' · ' + (roleZh[me.role] || me.role)) : (me.name ? me.name + ' · ' : '') + '读者，未加入';
        self.replaceChildren(h('span', { cls: 'art-dot' + (status === 'online' ? '' : ' off'), 'aria-hidden': 'true' }), who + (readonly ? ' · 历史版本' : ''));
      }
      this._offs.push(on('me', draw), on('status', draw));
      draw();
    }
  });

  // ---------- <art-panel> ----------
  // 按自描述生成操作面板：每个能用的动作一张表单，下面是当前状态。
  define('art-panel', {
    _setup: function () {
      var self = this, c = this.conn();
      if (!c) return;
      this.replaceChildren();
      var forms = h('div'), pre = h('pre', { cls: 'art-pre' }), err = h('div', { cls: 'art-err', role: 'alert' });
      this.append(forms, err, h('details', null, h('summary', { text: '当前状态' }), pre));
      var info = null;
      function draw() {
        if (status === 'standalone') { forms.replaceChildren(h('div', { cls: 'art-note', text: STANDALONE })); return; }
        pre.textContent = c.state ? JSON.stringify(c.state, null, 2) : '…';
        if (!info) return;
        forms.replaceChildren.apply(forms, info.actions.filter(function (a) { return can(c.name, a.name); }).map(function (a) {
          var inputs = a.args.map(function (g) { return h('input', { cls: 'art-in', name: g.name, placeholder: g.name + (g.required ? '' : '（可选）'), title: g.doc, 'aria-label': g.name }); });
          var extra = a.any_fields ? h('input', { cls: 'art-in', name: '_json', placeholder: '其他字段 JSON，如 {"title":"…"}', 'aria-label': '其他字段' }) : null;
          var btn = h('button', { cls: 'art-btn', type: 'submit', text: a.name, title: a.doc });
          return h('form', { cls: 'art-bar', onsubmit: function (e) {
            e.preventDefault();
            var args = {};
            try { if (extra && extra.value.trim()) args = JSON.parse(extra.value); } catch (x) { err.textContent = '其他字段不是合法的 JSON'; return; }
            inputs.forEach(function (i) { if (i.value !== '') args[i.name] = /^-?\d+(\.\d+)?$/.test(i.value) ? Number(i.value) : i.value; });
            act(btn, c.do(a.name, args), err).then(function () { e.target.reset(); }, function () {});
          } }, inputs, extra, btn, h('span', { cls: 'art-meta', text: a.doc }));
        }));
      }
      c.describe().then(function (d) { info = d; draw(); }, function (e) { err.textContent = e.message; });
      this.bind(c, draw);
    }
  });

  window.art = {
    version: '1',
    connect: connect,
    can: can,
    ready: ready,
    me: function () { return ready.then(function () { return me; }); },
    describe: function () { return request('describe', {}); },
    on: on,
    get status() { return status; },
    get readonly() { return readonly; },
    get pageVersion() { return version; },
    // link 返回在查看页里打开包内某个页面的地址，例如 art.link('screen.html', { bare: true })
    link: function (path, opts) {
      if (!viewUrl) return path;
      var q = [];
      if (path && path !== 'index.html') q.push('p=' + encodeURIComponent(path));
      if (opts && opts.bare) q.push('bare');
      return viewUrl + (q.length ? '?' + q.join('&') : '');
    },
    time: fmtTime
  };
})();
