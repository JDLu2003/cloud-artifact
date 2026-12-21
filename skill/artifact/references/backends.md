# 连接：共享数据、参与者和交给 agent 的事项

页面要让多人一起填写、实时看到彼此的改动，或者要把事项交给 agent 继续处理时读。只展示内容的页面用不到。

## 目录

1. 适用场景
2. 声明连接：`artifact.json`
3. 现成组件
4. 脚本接口
5. agent 怎么读写和处理交付
6. 参与者与权限
7. 限制与检查

## 1. 适用场景

| 需求 | 做法 |
|---|---|
| 清单、留言、报名、投票，多人共用一份数据 | `store` 连接 |
| Markdown 文档按段落评论 | `store` 连接，在前置元数据里写 `comments: <连接名>`，见 `documents.md` 第 1 节 |
| 每人只有一条（报名表、投票、偏好） | `store` 连接 + `set` 动作，`key` 写 `"me"` |
| 所有者在页面里写下要求，交给 agent 处理并写回结果 | `inbox` 连接 |
| 只对当前浏览器有效的偏好（上次选的标签页） | `localStorage`，见 `page-contract.md` 第 3 节 |

数据属于 artifact，跟版本无关：重新发布、回滚都不影响已有数据。打开历史版本时连接只能读取。

## 2. 声明连接：`artifact.json`

在入口文件旁边放 `artifact.json`，列出页面用到的连接：

```json
{
  "connections": {
    "tasks": "store",
    "signups": { "use": "store", "do": { "set": "guest", "remove": "author" } },
    "inbox": "inbox"
  }
}
```

- 连接名用小写字母、数字和下划线，以字母开头。`me` 是保留名，代表当前访问者，随时可读，不用声明。
- 值写后端名即可；要改权限时写成对象：
  - `use`：后端，`store` 或 `inbox`。
  - `read`：谁能读取，默认 `store` 是 `reader`，`inbox` 是 `owner`。
  - `do`：谁能执行动作。写一个角色表示所有动作都用它；写成对象则逐个动作指定，没写的动作用后端的默认值。
  - `limit`：最多保存多少条记录，默认 1000，最大 5000。
- 声明写错时发布会被拒绝，错误信息会指出位置和最接近的正确写法。

**后端和动作**（括号里是默认角色）：

| 后端 | 动作 | 参数 |
|---|---|---|
| `store` | `add`（member）新增一条 | 记录的字段，如 `{"title":"校对"}` |
| | `update`（member）修改部分字段 | `{"id":3,"done":true}` |
| | `set`（member）按 key 写入，已有则整条替换 | `{"key":"me","choice":"B"}` |
| | `remove`（member）删除一条 | `{"id":3}` |
| | `clear`（owner）删除全部 | `{}` |
| `inbox` | `deliver`（owner）交付一件事项 | `{"text":"…","refs":[{"connection":"notes","id":3}]}` |
| | `done`（owner）标为完成并写回结果 | `{"id":1,"reply":"已改，见 v5"}` |
| | `remove`（owner）删除一件事项 | `{"id":1}` |

每条记录除了自己的字段，还带 `id`、`_by`（`{id, name}`，创建者）、`_at`（创建时间，秒）、`_updated`、`_key`（用 `set` 写入时的 key）。字段名不能是 `id`，也不能以 `_` 开头。

## 3. 现成组件

先加载运行库，再直接写标签。组件用页面的字体和文字颜色，主色取 `--art-accent`（没有时用 `--accent`）。

```html
<script src="/_lib/art.js"></script>

<art-list connection="tasks" check="done" placeholder="新任务" deliver="inbox"></art-list>
```

| 组件 | 作用 | 常用属性 |
|---|---|---|
| `<art-list>` | 列表，可以新增、勾选、删除 | `field`（显示和新增的字段，默认 `title`）、`check`（勾选字段）、`placeholder`、`empty`、`deliver`（填 inbox 连接名后，可以挑选条目交付给 agent）、`readonly`、`hide-by` |
| `<art-table>` | 表格 | `columns="name:姓名,count:人数,_by.name:提交人,_at:时间"`、`export`（显示导出 CSV） |
| `<art-form>` | 表单，提交为一条记录 | `mine`（每人一条，再次提交即修改；不写则每次新增）。里面放带 `name` 的输入框 |
| `<art-value>` | 一个数字或值 | 默认显示条数；`sum="count"` 求和；`where="status=yes"` 过滤；`path="items.0.title"` |
| `<art-inbox>` | 所有者交付事项、查看 agent 的回复 | 读不到时自动隐藏 |
| `<art-me>` | 当前身份和连接状态 | |
| `<art-panel>` | 按动作自动生成操作表单，调试用 | |

`<art-list>` 里可以放 `<template>` 定制每一行，`{{字段}}`、`{{_by.name}}`、`{{_at|time}}` 会替换为转义后的值：

```html
<art-list connection="wall" field="text">
  <template><b>{{_by.name}}</b>：{{text}} <small>{{_at|time}}</small></template>
</art-list>
```

组件自己处理加载中、没有权限、未加入、离线和历史版本的状态，按钮只对有权限的人出现。

## 4. 脚本接口

组件不够用时（甘特图、看板、游戏），用同一套接口自己画：

```js
const tasks = art.connect('tasks');

// 每次数据变化都会调用；第一次 event 为 null。state.items 按 id 排序
const stop = tasks.watch((state, event) => render(state.items));

const res = await tasks.do('add', { title: '校对' });   // res.item 是新记录
await tasks.do('update', { id: 3, done: true });

tasks.can('remove', item);   // 当前访问者能否对这条记录执行动作，用来决定是否显示按钮
const me = await art.me();   // { id, name, role, joined, read, can }
art.on('status', (s) => {}); // connecting | online | offline | standalone | closed
art.readonly;                // 历史版本为 true
art.link('screen.html', { bare: true }); // 在查看页里打开包内另一个页面的地址，用于大屏、投影页
```

- 失败时 `do()` 抛出错误，`e.message` 是可以直接显示给用户的中文，`e.code` 是错误码。
- 先改本地界面再等结果的“乐观更新”不需要：`do()` 返回时 `watch` 已经收到新状态。
- 页面不在查看页里打开时（单独打开内容链接、本地文件），状态是 `standalone`，读写都会失败。页面的静态部分要照常可读。

## 5. agent 怎么读写和处理交付

```
art describe <ID>                          连接、动作、你的权限，以及可直接运行的命令
art get <ID> <连接>                        当前状态（JSON）
art do <ID> <连接>.<动作> 'JSON' --note 说明   执行动作，说明会写进事件
art watch [<ID>] [-f] [--unseen]           页面上的改动，每行一条；省略 ID 看名下全部 artifact
art inbox [--wait 55]                      你名下所有 artifact 里等待处理的交付
```

agent 的写入和页面上的操作一样实时出现在所有人的页面里，事件带 `via: "agent"`。

处理交付的循环：

1. `art inbox --wait 55` 取到事项：`text` 是所有者写的要求，`refs` 指向相关记录，`artifact` 是所在页面。
2. 用 `art get` 读相关记录，完成工作：修改记录（`art do`），或修改页面后重新发布。
3. `art do <ID> inbox.done '{"id":<事项编号>,"reply":"做了什么"}'`。回复会显示在页面的 `<art-inbox>` 里。

**监听改动**。`art watch` 每行的字段用制表符分开：时间、artifact、`连接.动作`、操作者、参数（过长时截断）、说明、标题。

```
2026-12-21 14:03	hCCKz8Cnrm	comments.add	小王	{"text":"第二段有错别字"}	《周报》
```

| 想看什么 | 命令 |
|---|---|
| 现存的全部改动 | `art watch` |
| 上次之后的改动，看完就退出 | `art watch --unseen --as 周报` |
| 后台持续等待，接着上次的位置 | `art watch -f --unseen --as 周报` |
| 只看某个 artifact 的某类改动 | `art watch -f <ID> \| grep --line-buffered 'comments\.'` |
| 完整内容，交给程序处理 | `art watch --json` |

- 筛选交给 `grep`。放在管道中间时要加 `--line-buffered`，否则改动会积在缓冲区里迟迟不出来。
- 读到哪里记在本机的 `~/.config/artifact/cursors.json`，按 `--as` 的名字分开。输出过就算看过，被 `grep` 滤掉的也算；要重看时用 `--since 0`。
- 第一次用 `-f --unseen` 监听全部 artifact 时，从启动那一刻开始，不输出以前的改动。
- 默认不输出 agent 写入的改动，避免被自己的操作触发；要看时加 `--include-agent`。
- 断线和服务重启时自动重连，提示写在标准错误里。
- 每个 artifact 只保留最近的若干条事件（默认 5000），太久没读会有缺口。以 `art get` 读到的状态为准。

用户只是让你“看看页面上大家填了什么”时，用 `art get` 读一次即可，不用等事件。

## 6. 参与者与权限

角色从低到高：

| 角色 | 是谁 | 默认能做 |
|---|---|---|
| `reader` | 能打开页面的任何人 | 读取 `store` |
| `guest` | 凭邀请链接加入、填了名字的访客 | 同上；`do` 指定 `guest` 的动作 |
| `member` | 所有者添加的账号 | `store` 的增删改 |
| `owner` | 所有者和管理员 | 全部，包括 `inbox` |
| `author` | 只用于 `update`、`set`、`remove`：记录的创建者本人 | |

- 可见性决定谁能打开：私有的只有所有者、参与者和持邀请链接的人能打开；持链接可看和公开的任何人都能以 `reader` 打开。
- 想让拿到链接的人都能填写（报名、投票），把相应动作设为 `guest`，再发访客邀请链接：`art share <ID> --guest`。只给某个人用一次：`--guest --name 小王`。
- 加账号：`art share <ID> --member <用户名> [--role guest]`。`art share <ID>` 列出参与者和邀请，`--remove`、`--revoke` 移除和作废。
- 所有者在查看页工具栏的“参与者”里也能做同样的事。

## 7. 限制与检查

- 单条记录 16 KB，单个 artifact 的数据共 8 MB；页面上每人每分钟最多 240 次写入（agent 按 API Key 的限额）；事件保留最近 5000 条。
- 数据跟随 artifact：移入回收站后不可写，彻底删除时一起删除。
- `art check` 会报：`bad-declaration`（声明写错）、`missing-declaration`（用了连接但没有 `artifact.json`）、`unknown-connection`（引用了没声明的连接）、`art-missing-lib`（用了组件但没加载 `/_lib/art.js`）。
