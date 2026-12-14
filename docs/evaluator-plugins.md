# Evaluator 插件开发与使用

插件是一个本地 `.confuse-plugin` 文件，可以贡献一个或多个评估器。项目自行选择启用的版本和模型权限。插件沿用 Evaluators 的试跑、历史版本、规则、实验和回填流程。Harbor 验证器独立运行。

## 五分钟试用

从仓库根目录运行以下命令。打包目标必须是新文件。

```sh
cargo build --locked
out="$(mktemp -d)"
target/debug/confuse plugin pack examples/plugins/exact-match "$out/exact-match.confuse-plugin"
target/debug/confuse plugin pack examples/plugins/semantic-review "$out/semantic-review.confuse-plugin"
target/debug/confuse plugin validate "$out/exact-match.confuse-plugin"
target/debug/confuse plugin validate "$out/semantic-review.confuse-plugin"
open "$out"
```

1. 在项目的 **评估器 → 插件 → 从文件安装…** 中选择 Exact match 包，核对 ID、版本和 SHA-256，点击 **启用**。新安装的版本默认停用。安装后可以移走原文件，建议保留副本以恢复历史版本。
2. 选择 **New evaluator → 插件**，选择 Exact match。设定备用参考文本和是否忽略大小写。在右侧选择一条观测，点击 **Run test on this sample**。当输出是 `ok`、参考是 `OK` 时，打开忽略大小写可得到 `true`。试跑会留下执行追踪，不向样本写入业务分数。
3. 填写名称并保存。可以跳过执行，或设置匹配条件与采样比例，绑定实时规则或对历史样本回填。试跑、实时规则和回填按同一逻辑获取实验参考答案。若 SDK 指定了观测 ID，参考答案仅对绑定的观测生效。自动运行生成的分数可以在原观测查看。打开 **Rules → View traces** 可查看该规则的插件和内置评估器执行追踪，包括失败的执行。试跑和历史回填单独记录。模型请求发出前和评分写入时都会检查源追踪、观测内容、参考答案、规则和授权。等待期间样本发生变化时，可在核对费用后为新样本发起回填。如果结果被拒绝，执行观测会标记为 `ERROR` 并显示原因，已收到的模型用量和对应费用仍会保留，包括模型输出截断或为空的情况。
4. 试用 Semantic review 前，先在项目中配置模型连接，在插件管理中启用对应版本，为该评估器选择连接并明确授权。**每次试跑或自动运行，都可能把当前样本内容发给该模型并产生费用。** 请先用合成数据验证。切换连接、修改连接配置或重新授权会清空试跑结果和费用，即使模型同名也要重新试跑。激活规则时，系统只会用与已保存配置和当前授权匹配的成功试跑估算模型费用。系统按规范化后的评估器定义计算摘要。更改配置后没有匹配的试跑，或旧试跑缺少摘要时，费用显示为未知。重新试跑可更新估价。

## 包结构与声明

每个源码目录包含 `manifest.json` 和每个贡献项对应的 `<id>.js`。例如下列声明对应 `length.js`。编辑器可使用[类型声明](../examples/plugins/confuse.d.ts)。打包器按清单收集脚本，输出 UTF-8 JSON，顶层是 `manifest` 与按贡献项 ID 索引源码的 `scripts`。静态校验只检查结构、限制和摘要，脚本语法和结果需在试跑时验证。

```json
{
  "apiVersion": 1,
  "id": "myteam.answer-quality",
  "version": "1.0.0",
  "publisher": "My team",
  "name": "Answer quality",
  "contributes": {
    "evaluators": [{
      "id": "length",
      "name": "Minimum length",
      "mode": "offline",
      "fields": [
        { "key": "minimum", "label": "Minimum characters", "type": "number", "default": 20 },
        { "key": "trim", "label": "Trim whitespace", "type": "boolean", "default": true }
      ]
    }]
  }
}
```

- 插件 ID 最多 160 字节，至少两段，用点分隔。`confuse` 和 `builtin` 为保留前缀。ID 各段、评估器 ID 和配置键使用 ASCII 字母开头，后接字母、数字、下划线或连字符，每段最多 80 字节。版本为三个无前导零的非负整数。
- 支持 1 至 32 个评估器，ID 忽略大小写后必须唯一。每项最多 32 个字段。宿主渲染 `string`、`number`、`boolean`、`enum`，可指定 `required` 与类型一致的 `default`。枚举必须提供 1 至 100 个互异的字符串 `options`。字符串值最多 8 KiB。后端拒绝未知字段和错误类型。
- 清单可在包及评估器上添加 `description`。配置保存在评估器版本和执行上下文里，**请勿将密钥或其他秘密放入配置**。包内不能声明界面代码、安装钩子或额外权限。

## 运行契约

### 离线评分

将以下代码保存为 `length.js`。入口可同步返回，也可返回在本次执行中完成的 Promise。

```js
function evaluate({ observation, config }) {
  const answer = observation.output ?? "";
  const length = Array.from(config.trim ? answer.trim() : answer).length;
  return {
    scores: [
      { name: "Length", dataType: "NUMERIC", value: length },
      { name: "Long enough", dataType: "BOOLEAN", value: length >= config.minimum }
    ]
  };
}
```

`ctx.observation` 只提供 `input`、`output`、`metadata` 及数组 `toolCalls`。前三者沿用工作区的字符串或空值，结构化对象以 JSON 文本呈现。`ctx.experiment` 为 `null` 或包含 `itemExpectedOutput` 和 `itemMetadata` 的对象。`ctx.config` 包含已经验证且补齐默认值的配置。完整例子见 [Exact match](../examples/plugins/exact-match)。

结果形如 `{ scores: [...] }`，允许空数组，最多 100 项。每项有 `name` 和 `value`，推荐显式指定 `dataType`。支持数值 `NUMERIC`、布尔 `BOOLEAN` 和非空字符串 `CATEGORICAL`、`TEXT`。可以添加字符串 `comment`、本项目的 `configId` 和对象 `metadata`。任一项校验失败，整组分数都不写入。观测、来源、评估器版本、插件身份、运行追踪与规则标识由宿主决定。

### 模型辅助评分

将 `mode` 设为 `model`。脚本提供两个函数，见 [Semantic review](../examples/plugins/semantic-review/review.js)。

1. `prepare(ctx)` 返回非空提示文本。插件可把上下文中任何字段纳入提示，因此授权前应审查脚本。
2. 宿主使用获准连接的模型发出至多一次用户消息，限制 2048 个输出 token。插件无法指定 URL、凭据、工具或重试。有效连接、模型、作用域或凭据版本变化时，宿主会撤销授权。即使改回原值或用同一 ID 重建连接，也需重新授权。
3. `score(ctx, text)` 接收原始上下文和模型回答字符串，返回与离线评分相同的结果。两个阶段各自使用全新进程，不能通过全局变量传递状态。

| 限制项 | API 1 上限 |
| --- | --- |
| 单个包和单个脚本 | 2 MiB 和 256 KiB |
| 序列化样本上下文与提示文本 | 1 MiB 和 64 KiB |
| 每阶段脚本运行时 | 24 MiB 堆、256 KiB 栈、750 毫秒中断检查限时 |
| 每阶段子进程和整次调用 | 2 秒和 30 秒 |
| 模型请求 | 20 秒，关闭重定向与自动重试 |
| 模型回答文本与脚本序列化结果 | 各 128 KiB |

## 授权、升级与故障恢复

- 本机安装，同一 ID 可同时安装多个版本。相同 ID 与版本不能覆盖。每个项目单独启用，模型授权还绑定包摘要、贡献项和连接快照。停用会撤销该项目对此版本的授权。其他项目仍在启用时禁止卸载。
- 评估器保存 `{type, plugin: {id, version, digest, evaluatorId}, config}`，后端补充模型能力和已批准模型名称。发布时请提升版本。升级或降级需手动选择版本、复核兼容字段并保存。模型名称改变后必须重新授权并保存新版本。恢复历史定义不会恢复旧权限。
- 实时规则使用当前保存的定义，新回填使用入队时的评估器版本。停用、卸载、包损坏、权限撤销或连接变化会阻止相关执行。原配置和已落库分数保留。对损坏的包先停用、卸载，再安装摘要完全相同的备份。可以在历史面板查看保存时的配置。
- 网络请求发出后，即使撤销授权，供应方仍可能计费。撤销后宿主丢弃迟到的结果。自动模型任务在发送前写入运行占位，崩溃后记为 `INTERRUPTED`，请核对执行记录和费用后再发起新回填。试跑和执行的追踪来源为 `Evaluator`，插件环境为 `confuse-plugin-eval`，可能包含样本和配置。试跑的样本选择器默认排除这些执行记录。缺失计价数据时费用可能未知。
- 安装、列举、保存与启动均不运行插件代码。激活时宿主按原始包字节校验 SHA-256，并通过受限子进程传入当前上下文。脚本环境未绑定文件、网络、进程、模块导入、桌面桥或密钥接口。进程和运行时限额不能提供完整的操作系统沙箱保证。**摘要用于核对内容，发布者名称由清单声明，未验证数字签名。只安装可信来源的包。**

## 设计来源和扩展边界

| 参考 | Confuse 中的具体取舍 |
| --- | --- |
| DeepSeek Harness 的[扩展点、提供者和消费者](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/user/develop/practice/index.zh.md)与[生命周期](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/user/develop/framework/index.zh.md) | [注册表](../src/evaluation/registry.rs) 声明评估契约。内置执行器和插件宿主提供实现。试跑、规则和回填负责消费。插件计算结果，宿主管理授权、资源、追踪、取消与写入 |
| VS Code 的[扩展清单](https://code.visualstudio.com/api/references/extension-manifest)与[激活机制](https://code.visualstudio.com/api/get-started/extension-anatomy) | [清单](../src/plugins/manifest.rs) 声明贡献项。浏览时只读取静态信息，首次运行才加载对应脚本。配置界面由桌面端按字段生成 |
| VS Code 的[扩展宿主](https://code.visualstudio.com/api/advanced-topics/extension-host) | [宿主](../src/plugins/host.rs) 将脚本与应用隔开。只传递受限输入输出，模型请求留在宿主。当前只开放评估器扩展点，没有市场、后台常驻插件或任意 UI 扩展 |

开发回归可运行 `cargo test --locked --lib plugins::`、`cargo test --locked --test desktop plugin_` 和构建后的 `npm test --prefix desktop`。模型测试使用本机临时服务。
