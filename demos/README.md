# 连接的示例

五个可以直接发布的 artifact，展示页面怎样通过连接共享数据、管理参与者、把事项交给 agent。写法说明见 [backends.md](../skill/artifact/references/backends.md)。

| 目录 | 内容 | 用到的写法 |
|---|---|---|
| `checklist/` | 团队发布检查清单，勾选进度实时同步，挑出条目交给 agent | `<art-list>` 的 `check`、`deliver`，`<art-inbox>`，用 `watch` 画进度条 |
| `signup/` | 读书会报名，访客凭邀请链接加入后填写，每人一条，可以修改和撤回 | `<art-form mine>`、`<art-table export>`、`<art-value sum where>`，`set` 和 `author` 规则 |
| `gantt/` | 排期甘特图，拖动条块调整日期和天数，显示谁改了什么 | `art.connect()` 自己画界面，`can()` 决定能否拖动，`art.on('event')` 记录改动 |
| `review/` | 文档审阅，按段落批注，所有者把选中的批注交给 agent，agent 改完写回 | 访客能批注、成员能标记解决，`inbox.deliver` 的 `refs` 指向批注 |
| `buzzer/` | 抢答器，手机页抢答，大屏页（`screen.html`）出题和显示名次 | 两个页面共用连接，名次按服务器分配的记录编号排序，`art.link()` 打开大屏 |

## 发布

先按技能的方式配置好服务地址和 API Key（`art setup`），然后：

```bash
python3 demos/publish.py            # 发布全部，空的连接里放入示例数据
python3 demos/publish.py gantt      # 只发布一个
```

再次运行会更新同一批 artifact，已有数据的连接不会重复写入示例。示例数据可以用 `art do <ID> <连接>.clear '{}'` 清空。

## 邀请别人

```bash
art share <ID> --guest              # 访客邀请链接，打开后填名字加入
art share <ID> --member <用户名>     # 把账号加为成员
```

## 让 agent 处理交付

在 `checklist`、`gantt`、`review` 页面里交付事项后：

```bash
art inbox --wait 55                 # 取到事项：要求、相关记录、所在页面
art get <ID> notes                  # 读相关记录，完成工作
art do <ID> inbox.done '{"id":1,"reply":"做了什么"}'
```
