# 发布前检查的规则

发布前检查（`art check`、发布接口返回的 `warnings`）分成两部分：

- **检查引擎**（`internal/lint` 的 Go 代码）：把页面拆成可检查的文本单元，提供几种通用的规则类型，并负责计数、阈值、取例句和输出。
- **规则文件**（`internal/lint/rules/*.yaml`）：每条规则查什么、用哪些词和正则、阈值多少、什么级别、提示怎么写，都写在这里。

改规则只改 YAML，不改 Go 代码。部署方可以用自己的规则目录覆盖默认规则，不用重新编译。

## 查看当前生效的规则

| 方式 | 说明 |
|---|---|
| `art rules` | 技能脚本，列出服务器上当前生效的全部规则 |
| `GET /api/v1/check/rules` | 同上，JSON 格式，需要 API Key |
| `artifactd rules` | 在服务器上运行，读取本机配置，适合确认覆盖目录是否生效 |
| `internal/lint/rules/` | 默认规则的源文件 |

## 文本单元

引擎先从页面中取出可见文字和标题，再按规则的 `scope` 切成单元。规则在单元上匹配，命中的单元数就是计数。

| scope | 单元 | 例句的样子 |
|---|---|---|
| `text` | 全部可见文字 | 命中处前后各约 8 个字 |
| `line` | 单句文案：4 到 60 字、含中文、最多一个句号的行 | 整行 |
| `label` | 短标签：不超过 40 字、含中文、没有逗号句号分号冒号的行 | 整行 |
| `head-label` | 页面前 12 行里的短标签 | 整行 |
| `heading` | 标题（HTML 的 h1–h6、Markdown 的 `#`） | 整个标题 |
| `clause` | 按逗号、句号等切开的分句 | 整个分句 |
| `sentence` | 按句号、问号、感叹号、换行切开的句子 | 整句 |

`lang: zh` 的规则只在中文为主的文字上运行（至少 20 个汉字），`lang: en` 的只在英文为主的文字上运行。

## 规则类型

| kind | 做什么 | 主要字段 |
|---|---|---|
| `phrases` | 词表和带名字的正则，报告每个词命中几次 | `words`、`patterns` |
| `pattern` | 单元命中任一正则即计数 | `patterns`、`exclude`、`split` + `each`、`max_runes` |
| `consistency` | 同一件事两种写法混用时提示 | `patterns`（不推荐的写法）、`counter`（推荐的写法） |
| `emphasis` | 加粗数量超过按字数算出的上限 | `per_chars`、`base` |
| `builtin` | 检测逻辑写在代码里的结构检查（缺文件、脚本被拦截、连接未声明等） | 只能改 `level`、`message`、`enabled` |

通用字段：

| 字段 | 说明 |
|---|---|
| `id` | 规则名，出现在检查结果的 `rule` 里 |
| `level` | `error`、`warn` 或 `info` |
| `enabled` | 写 `false` 关闭这条规则 |
| `message` | 提示文字，可用 `{count}`、`{total}`、`{per_mille}`、`{limit}`、`{present}`、`{detail}` 插入数值 |
| `min_count` | 命中数达到多少才提示，默认 1 |
| `min_per_mille` | 每千个汉字的命中数达到多少才提示 |
| `min_ratio` | 命中单元占全部单元的比例达到多少才提示 |
| `max_examples` | 最多给几条例句，默认 5 |
| `examples.hit` / `examples.pass` | 应该命中、不应该命中的例句，测试会逐条验证 |

## 部署方覆盖

设置 `ARTIFACT_LINT_RULES=/path/to/dir`，服务启动时先读默认规则，再按文件名顺序读这个目录下的 `*.yaml`：

- `id` 与默认规则相同：只替换写出来的字段，其余沿用默认值。
- `id` 是新的：作为新规则加入，必须写全 `kind`、`level`、`message` 和匹配内容。
- `add_words`、`remove_words`：在默认词表上增删，不必整份抄写。
- `builtin` 规则不能新增，也不能改 `kind`。

规则文件有错（字段缺失、正则写错、级别拼错）时服务拒绝启动，并报出文件名和规则名。

```yaml
rules:
  - id: zh-buzzword
    add_words: [生态位, 范式转移]
  - id: zh-jinxing
    enabled: false
  - id: heading-question
    level: info
```

多机部署时，每台机器都要挂同一个目录，否则各节点的检查结果会不一致。

## 和写作规范的关系

`skill/artifact/references/` 里的写作规范说明这些规则为什么存在、该怎么改写，不再抄写词表。要知道到底查哪些词，以 `art rules` 为准。
