# connection：页面与 agent 的共享数据

页面要让人填写、多人实时看到彼此的改动，或要把用户的输入交给 agent 时，在这里查声明、组件、接口和权限。只展示内容的页面用不到。

connection 是页面里一个有名字的数据通道：用户和 agent 往里写 JSON，页面和 agent 都能读。服务的提示信息里也写作“连接”。每次写入做两件事：

- 更新 **record**：现在的结果，可以修改和删除。用 `art get` 读。
- 追加 **event**：发生过什么，每次写入一条，不会改变。用 `art watch` 读。

服务不解释数据的内容。点击、审批、报名这些含义，都由你用名字和字段约定。怎样约定、怎样等待回应，以及完整案例，见 `feedback.md`。

## 目录

1. 适用场景
2. 声明 connection：`artifact.json`
3. 现成组件
4. 脚本接口
5. agent 怎么读写
6. 参与者与权限
7. 限制与检查
8. `inbox`：已有页面的交付事项

## 1. 适用场景

| 需求 | 做法 |
|---|---|
| 审批、清单、留言、报名、投票、点击过程，交给 agent 的事项 | `store`，字段自己定 |
| Markdown 文档按段落评论 | `store`，在前置元数据里写 `comments: <connection 名>`，见 `documents.md` 第 1 节 |
| 每人只有一条（报名表、投票、偏好） | `store` + `set` 动作，`key` 写 `"me"` |
| 只对当前浏览器有效的偏好（上次选的标签页） | `localStorage`，见 `page-contract.md` 第 3 节 |

数据属于 artifact，跟版本无关：重新发布、回滚都不影响已有数据。打开历史版本时只能读取。

## 2. 声明 connection：`artifact.json`

在入口文件旁边放 `artifact.json`，列出页面用到的 connection：

```json
{
  "connections": {
    "tasks": "store",
    "signups": {
      "use": "store",
      "do": { "set": "guest", "remove": "author" },
      "about": "活动报名，每人一条。name 是姓名，count 是人数"
    }
  }
}
```

- 名字用小写字母、数字和下划线，以字母开头。`me` 是保留名，代表当前访问者，随时可读，不用声明。
- 值写 `"store"` 即可；要改权限或写说明时写成对象：
  - `use`：写 `store`。
  - `read`：谁能读取，默认 `reader`。
  - `do`：谁能执行动作。写一个角色表示所有动作都用它；写成对象则逐个动作指定，没写的动作用默认值。
  - `limit`：最多保存多少条记录，默认 1000，最大 5000。
  - `about`：这份数据的含义，最长 500 字。写清 `key`、各字段和取值代表什么。`art describe` 会原样显示，其他 agent 不用读页面源码就能看懂。
- 声明写错时发布会被拒绝，错误信息会指出位置和最接近的正确写法。

**动作**（括号里是默认角色）：

| 动作 | 作用 | 参数 |
|---|---|---|
| `add`（member） | 新增一条 | 记录的字段，如 `{"title":"校对"}` |
| `update`（member） | 修改部分字段 | `{"id":3,"done":true}` |
| `set`（member） | 按 key 写入，已有则整条替换 | `{"key":"me","choice":"B"}` |
| `remove`（member） | 删除一条 | `{"id":3}` |
| `clear`（owner） | 删除全部 | `{}` |

每条记录除了自己的字段，还带 `id`、`_by`（`{id, name}`，创建者）、`_at`（创建时间，秒）、`_updated`、`_key`（用 `set` 写入时的 key）。字段名不能是 `id`，也不能以 `_` 开头。

## 3. 现成组件

先加载运行库，再直接写标签。组件用页面的字体和文字颜色，主色取 `--art-accent`（没有时用 `--accent`）。

```html
<script src="/_lib/art.js"></script>

<art-list connection="tasks" check="done" placeholder="新任务"></art-list>
```

| 组件 | 作用 | 常用属性 |
|---|---|---|
| `<art-list>` | 列表，可以新增、勾选、删除 | `field`（显示和新增的字段，默认 `title`）、`check`（勾选字段）、`placeholder`、`empty`、`readonly`、`hide-by` |
| `<art-table>` | 表格 | `columns="name:姓名,count:人数,_by.name:提交人,_at:时间"`、`export`（显示导出 CSV） |
| `<art-form>` | 表单，提交为一条记录 | `mine`（每人一条，再次提交即修改；不写则每次新增）。里面放带 `name` 的输入框 |
| `<art-value>` | 一个数字或值 | 默认显示条数；`sum="count"` 求和；`where="status=yes"` 过滤；`path="items.0.title"` |
| `<art-me>` | 当前身份和网络状态 | |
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

## 5. agent 怎么读写

```
art describe <ID>                               有哪些 connection、制作者的说明、你的权限，以及可直接运行的命令
art get <ID> <connection>                       现在的结果（JSON）
art do <ID> <connection>.<动作> 'JSON' --note 说明   执行动作，说明会写进 event
art watch [<ID>] [-f] [--unseen]                发生过的改动，每行一条；省略 ID 看名下全部 artifact
```

agent 的写入和页面上的操作一样实时出现在所有人的页面里，event 带 `via: "agent"`。

**监听改动**。`art watch` 每行的字段用制表符分开：时间、artifact、`connection.动作`、操作者、参数（过长时截断）、说明、标题。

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
- 每个 artifact 只保留最近的若干条 event（默认 5000），太久没读会有缺口。以 `art get` 读到的状态为准。

用户只是让你“看看页面上大家填了什么”时，用 `art get` 读一次即可，不用监听。

## 6. 参与者与权限

角色从低到高：

| 角色 | 是谁 | 默认能做 |
|---|---|---|
| `reader` | 能打开页面的任何人 | 读取 `store` |
| `guest` | 凭邀请链接加入、填了名字的访客 | 同上；`do` 指定 `guest` 的动作 |
| `member` | 所有者添加的账号 | `store` 的增删改 |
| `owner` | 所有者和管理员 | 全部 |
| `author` | 只用于 `update`、`set`、`remove`：记录的创建者本人 | |

- 可见性决定谁能打开：私有的只有所有者、参与者和持邀请链接的人能打开；持链接可看和公开的任何人都能以 `reader` 打开。
- 想让拿到链接的人都能填写（报名、投票），把相应动作设为 `guest`，再发访客邀请链接：`art share <ID> --guest`。只给某个人用一次：`--guest --name 小王`。
- 加账号：`art share <ID> --member <用户名> [--role guest]`。`art share <ID>` 列出参与者和邀请，`--remove`、`--revoke` 移除和作废。
- 所有者在查看页工具栏的“参与者”里也能做同样的事。

## 7. 限制与检查

- 单条记录 16 KB，单个 artifact 的数据共 8 MB；页面上每人每分钟最多 240 次写入（agent 按 API Key 的限额）；event 保留最近 5000 条。
- 数据跟随 artifact：移入回收站后不可写，彻底删除时一起删除。
- `art check` 会报：`bad-declaration`（声明写错）、`missing-declaration`（用了 connection 但没有 `artifact.json`）、`unknown-connection`（引用了没声明的 connection）、`art-missing-lib`（用了组件但没加载 `/_lib/art.js`）。

## 8. `inbox`：已有页面的交付事项

`inbox` 是预先规定了字段的类型：所有者用 `deliver` 写下要求，agent 用 `done` 写回结果。已有页面照常使用；新页面用 `store` 约定，见 `feedback.md` 第 6 节的案例。

| 动作 | 参数 |
|---|---|
| `deliver`（owner）交付一件事项 | `{"text":"…","refs":[{"connection":"notes","id":3}]}` |
| `done`（owner）标为完成并写回结果 | `{"id":1,"reply":"已改，见 v5"}` |
| `remove`（owner）删除一件事项 | `{"id":1}` |

- `art inbox [--wait 55]` 列出名下所有 artifact 里等待处理的交付：`text` 是要求，`refs` 指向相关记录。
- 处理完后运行 `art do <ID> inbox.done '{"id":<事项编号>,"reply":"做了什么"}'`，回复显示在页面的 `<art-inbox>` 里。
- 组件：`<art-inbox>` 交付事项、查看回复；`<art-list … deliver="inbox">` 挑选条目交付。读取默认只限所有者。
