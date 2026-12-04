// 页面运行库 web/lib/art.js 的测试：模拟查看页，检查状态合并（推送和自己动作的结果可能乱序到达）。
// 运行：node --test test
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const SRC = fs.readFileSync(new URL('../web/lib/art.js', import.meta.url), 'utf8');

// load 在独立环境里执行 art.js，返回 art 对象和模拟的查看页。
function load() {
  const viewer = { port: null, calls: [], reply: null };
  const parent = {
    postMessage(msg, origin, ports) {
      assert.equal(msg.art, 'hello');
      viewer.port = ports[0];
      viewer.port.onmessage = (ev) => {
        viewer.calls.push(ev.data);
        if (viewer.reply) viewer.reply(ev.data);
      };
    },
  };
  const ctx = {
    console, setTimeout, clearTimeout, Promise, MessageChannel, JSON, Object, Array, Math, Date, Number, String, Error,
    customElements: { get: () => true, define() {} },
    document: { readyState: 'complete' },
    HTMLElement: function () {},
    Reflect,
  };
  ctx.window = ctx;
  ctx.parent = parent;
  ctx.window.parent = parent;
  vm.createContext(ctx);
  vm.runInContext(SRC, ctx);
  const push = (m) => viewer.port.postMessage(m);
  const answer = (id, data) => viewer.port.postMessage({ id, ok: true, data });
  const close = () => { if (viewer.port) viewer.port.close(); };
  return { art: ctx.art, viewer, push, answer, close };
}

const tick = (ms = 20) => new Promise((r) => setTimeout(r, ms));
const ids = (st) => st.items.map((x) => x.id).join(',');

test('推送与自己动作的结果乱序到达时不丢事件、不重复', async (tt) => {
  const { art, viewer, push, answer, close } = load();
  tt.after(close);
  const me = { id: 'u:1', name: '林', role: 'owner', joined: true, can: { t: ['add', 'update', 'remove', 'clear'] }, rules: { t: {} }, read: ['t'] };
  push({ push: 'ready', me, readonly: false, version: 3 });
  const t = art.connect('t');
  const seen = [];
  t.watch((st) => seen.push(ids(st)));
  await tick();
  const get = viewer.calls.find((c) => c.op === 'get');
  answer(get.id, { items: [{ id: 1, title: 'a' }], seq: 5 });
  await tick();
  assert.equal(seen.at(-1), '1');

  push({ push: 'event', event: { seq: 4, connection: 't', result: { item: { id: 9 } } } }); // 快照已包含
  await tick();
  assert.equal(ids(t.state), '1');

  // 自己新增（序号 8）的结果先到，别人更早的新增（序号 7）后到
  viewer.reply = (c) => { if (c.op === 'do') answer(c.id, { seq: 8, result: { item: { id: 3, title: 'mine' } } }); };
  await t.do('add', { title: 'mine' });
  assert.equal(ids(t.state), '1,3');
  push({ push: 'event', event: { seq: 7, connection: 't', result: { item: { id: 2, title: 'theirs' } } } });
  push({ push: 'event', event: { seq: 8, connection: 't', result: { item: { id: 3, title: 'mine' } } } });
  await tick();
  assert.equal(ids(t.state), '1,2,3');

  // 清空（序号 10）晚于自己序号 11 的新增到达：只清掉更早的记录
  viewer.reply = (c) => { if (c.op === 'do') answer(c.id, { seq: 11, result: { item: { id: 4 } } }); };
  await t.do('add', {});
  push({ push: 'event', event: { seq: 10, connection: 't', result: { cleared: 3 } } });
  await tick();
  assert.equal(ids(t.state), '4');
  push({ push: 'event', event: { seq: 9, connection: 't', result: { item: { id: 2, title: 'stale' } } } }); // 清空之前的
  await tick();
  assert.equal(ids(t.state), '4');

  // 删除之后，同一条更早的修改不会让它复活
  push({ push: 'event', event: { seq: 13, connection: 't', result: { removed: true, id: 4 } } });
  push({ push: 'event', event: { seq: 12, connection: 't', result: { item: { id: 4, title: 'late' } } } });
  await tick();
  assert.equal(ids(t.state), '');
});

test('权限：作者规则、历史版本只读', async (tt) => {
  const { art, push, close } = load();
  tt.after(close);
  push({ push: 'ready', me: { id: 'g:x', role: 'guest', joined: true, can: { wall: ['add', 'remove'] }, rules: { wall: { add: 'guest', remove: 'author' } } }, readonly: false });
  await tick();
  assert.equal(art.can('wall', 'add'), true);
  assert.equal(art.can('wall', 'remove', { _by: { id: 'g:x' } }), true);
  assert.equal(art.can('wall', 'remove', { _by: { id: 'g:y' } }), false);
  assert.equal(art.can('wall', 'clear'), false);
  const ro = load();
  tt.after(ro.close);
  ro.push({ push: 'ready', me: { id: 'u:1', role: 'owner', joined: true, can: { wall: ['add'] }, rules: {} }, readonly: true });
  await tick();
  assert.equal(ro.art.can('wall', 'add'), false);
  await assert.rejects(ro.art.connect('wall').do('add', {}), /历史版本/);
});
