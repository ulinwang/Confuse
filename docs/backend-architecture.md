# Confuse 后端分层与 Langfuse 对照

**结论是按业务域重构后端，保留现有产品入口和数据契约。** 两边都已覆盖观测、提示词、数据集、实验、评估、评分、模型和分析等核心业务。Confuse 原有的主要问题在职责边界。增加一种评估器时，开发者需要同时理解桌面请求、兼容路由、后台轮询、执行记录和评分写入。把这些流程的共同规则收回评估域，才能让新插件只实现评估逻辑。

对照基线为 [Confuse 370585468](https://github.com/ulinwang/Confuse/tree/3705854683309f4406d3f108bd7e60aabf9cb9f5) 和 [Langfuse v4.88.0](https://github.com/langfuse/langfuse/tree/9eea2e60a1222936d78a28a0f0b2cafe690fc2a5)。范围限于后端分层、功能归属和调用方向。以 Confuse 已接入的开源工作区为边界，保留单用户本地项目、Agent 采集、Recap 和 Harbor 的产品语义。

## 上游的职责边界

- [入口路由](https://github.com/langfuse/langfuse/blob/v4.88.0/web/src/server/api/root.ts) 组合通用路由和各功能路由。数据集、实验、评估器、规则、评分与评分配置有独立入口。路由名不总能说明实际归属，例如实验结果同时服务于数据集详情。
- [评估器服务](https://github.com/langfuse/langfuse/blob/v4.88.0/web/src/features/evals/v2/server/evaluators/evaluatorService.ts) 管理定义和版本。[共享评估逻辑](https://github.com/langfuse/langfuse/tree/v4.88.0/packages/shared/src/server/evals) 包括变量提取、执行、分数标识与错误分类。[后台评估](https://github.com/langfuse/langfuse/tree/v4.88.0/worker/src/features/evaluation) 单独负责匹配、采样、调度及[完成处理](https://github.com/langfuse/langfuse/blob/v4.88.0/worker/src/features/evaluation/evalCompletion.ts)。
- [实验路由](https://github.com/langfuse/langfuse/blob/v4.88.0/web/src/features/experiments/server/router.ts) 把实验运行当作独立对象。数据集提供输入和版本，实验产生运行项，评估消费这些项对应的观测，最终由评分域提供结果查询。

## 重构前

以下箭头表示调用或使用关系，省略单个查询和测试。

```mermaid
flowchart TD
    UI[桌面请求] --> Desktop[desktop 与后台循环]
    Desktop --> Adapter[langfuse 功能路由和业务逻辑]
    Desktop --> Workspace[workspace 资源与工作流]
    SDK[公共 API] --> Resources[资源读写与各域规则]
    Workspace --> Resources
    Adapter --> Tracing[tracing 查询、会话、通用筛选和分页]
    Adapter --> Evals[评估定义、试跑、规则、执行]
    Workspace --> Old[旧评估、实验、导出]
    Evals --> Tracing
    Old --> Store[Store 及跨域读写]
    Tracing --> Store
    Resources --> Store
    Adapter -.参数校验.-> Desktop
```

在基线运行以下命令可复核两个耦合点。31 个源文件引用桌面参数校验，20 个兼容层文件使用 tracing 路径，其中包括路由本身和筛选、分页等通用能力。该计数反映源码依赖面，不能直接当作缺陷数量。

```sh
git grep -l 'desktop::required' 370585468 -- 'src/*.rs' | wc -l
git grep -l 'tracing::' 370585468 -- 'src/langfuse/*rs' | wc -l
```

## 当前模块和依赖

```mermaid
flowchart TD
    UI[桌面] --> Desktop[desktop / workspace / langfuse]
    Public[SDK 与公共 API] --> API[api / workspace_api / otlp]
    Desktop --> Domains[项目、观测、数据集、实验等业务域]
    API --> Domains
    Desktop --> Eval[评估目录与规则]
    Desktop --> Packages[插件管理与授权]
    Desktop --> Jobs[jobs 生命周期]
    Jobs --> DomainJobs[采集、实验、Topics、Recap、导出与监控]
    Jobs --> Worker[评估调度]
    Worker --> Runs[执行与结果提交]
    Eval --> Runs
    Runs --> Registry[评估提供者注册表]
    Registry --> Builtins[代码与模型裁判]
    Registry --> Host[插件宿主]
    Host --> Packages
    Host --> Child[独立脚本进程]
    Host --> Providers[连接、推理、计价与执行追踪]
    Builtins --> Providers
    Runs --> Scores[评分校验与持久化]
    Worker --> Reads[观测投影与实验上下文]
    Domains --> Reads
    Reads --> Repos[各域仓储与共用事务]
    Scores --> Repos
    Packages --> Repos
```

| 业务边界 | 基线问题 | 本次归属与保留约束 |
| --- | --- | --- |
| 接口与范围 | 路由、通用校验和领域操作相互引用，未知过程可能落入观测处理 | [langfuse](../src/langfuse/mod.rs) 负责过程范围、错误、日期及特殊数值序列化，按名称显式分派。公共 API、桌面通道和旧工作区各保留入口。通用校验与分页归 [shared](../src/shared.rs) |
| 观测与分析 | 会话、事件查询和通用表格逻辑集中在 tracing | [observability](../src/observability) 拆分摄取、仓储、追踪、会话、用户和视图。[投影](../src/observability/projections.rs) 供导出、评估和数据集共用。[dashboard](../src/dashboard)、[monitors](../src/monitors.rs)、[topics](../src/topics) 各自负责统计、触发和主题结果 |
| 数据集与实验 | 数据集操作、运行结果和执行循环分散，实验上下文依赖上层处理器 | [datasets](../src/datasets) 管理样本、历史、媒体和批量加入。[experiments](../src/experiments) 负责运行、进度、结果项、上下文和恢复。保留 datasets.* 下旧的运行查询名，归属见清单 |
| 评估与评分 | 多条执行路径各自选择评估方式，通用资源写入可与新版本管理冲突 | [evaluation](../src/evaluation) 管定义、版本、规则、目标和运行。[plugins](../src/plugins) 管包与授权。[scores](../src/scores) 管结果类型、配置、查询和分析。标注队列、评论独立。旧单分数工作流由 legacy 适配 |
| 提示词与技能 | 版本、标签和页面操作与资源通用逻辑混合 | [versions](../src/versions.rs) 复用版本与标签语义，[prompts](../src/prompts) 和 [skills](../src/skills) 负责各自的读写、指标或文件 |
| 模型与网关 | 连接、凭据、推理、路由和计价边界不清 | [providers](../src/providers) 负责有效连接、凭据、推理、计价和追踪。[gateway](../src/gateway) 负责入口、路由、网关连接和预算。Playground 使用自己的流式交互 |
| 项目与数据 | Store 集中承载多种业务查询 | [projects](../src/projects) 处理项目及密钥。[store](../src/store.rs) 提供连接、事务和通知信号。[migrations](../src/migrations.rs) 统一启动顺序。各域通过自己的 repository 扩展同一事务边界 |
| 后台与桌面特性 | 轮询和桌面请求共用生命周期代码，退出顺序影响新任务 | [jobs](../src/jobs.rs) 统一启动与停止，领域模块保留扫描和恢复策略。[exports](../src/exports) 区分下载与定时导出。Agents、Recap、Harbor 保留各自职责和数据范围 |

### 执行和一致性

1. 新建、编辑、试跑、实时规则和历史回填共用[注册表](../src/evaluation/registry.rs)。内置 `CODE`、`LLM_AS_JUDGE` 和 `PLUGIN` 有同一套规范化、能力判断、可用性校验和执行入口。未知类型显式失败。旧 `evals.*` 与 `workspace.evaluate` 保持原有接口，后者仅接受旧单分数评估器。
2. 实时规则处理新观测和实验根观测，领取目标、模型发送前和提交时检查规则状态与修订。新回填在入队时固定评估器版本和名称。旧任务没有版本字段时沿用原有读取行为。后台排除评估器内部追踪，避免递归评分。旧规则按追踪入库时间和 ID 翻页，兼容旧游标和缺少入库时间的记录。实验生成完成时，追踪、带参考答案的实验项和旧评估器的执行占位一起入库。旧规则与实验按项目、追踪和评估器 ID 去重，评分和实验项结果一起提交。旧版自动评分失败或中断后保留占位，避免重复计费。
3. [runs](../src/evaluation/runs.rs) 用规则或回填 ID、评估器 ID 和目标生成稳定标识。模型目标先占位，重启时把未完成记录标为 `INTERRUPTED`。已发送请求的计费状态可能未知，重试需显式创建新回填。实验生成任务单独恢复，已保存的成功和失败项都跳过，中断时尚未落库的实验项仍可重试。[旧版实验](../src/experiments/evaluation.rs)已生成结果但评分中断时保留生成结果，实验显示 `Partial`，实验项记录 `evaluationStatus=Interrupted` 和错误原因。`workspace.evaluate` 显式重评默认使用原参考答案，成功后更新实验项和错误计数。
4. 自动评分的结果与运行终态在同一事务提交。模型发送和结果提交前，按项目、追踪和观测重新读取送评数据，拒绝已过期的样本或参考答案。试跑保留执行追踪，供用量统计和排错，业务评分表保持不变。激活费用只引用与当前定义和有效模型配置匹配的成功试跑，模型插件还要匹配当前授权代次。执行追踪和模型请求发生在结果事务之外。通用资源写入与删除经过[访问检查](../src/evaluation/access.rs)，避免绕过版本、分配与运行记录管理。
5. 关窗后后台继续工作。退出时先停止调度和试跑，再等待 Harbor 关闭。已进入单个项目的同步操作可完成当前步骤。插件宿主只接入 Langfuse 评估，Harbor 的任务与验证器维持独立。

## 防回归和剩余边界

- [过程清单](procedure-owners.tsv) 记录 417 个已注册过程、43 个命名空间、39 个责任模块及查询类型、范围、特殊输出。运行 `node scripts/check-procedures.mjs` 核对基线摘要、分派与归属。仅在审查归属变化后运行 `node scripts/check-procedures.mjs --write`。变更外部契约需要单独审查基线。
- [分派测试](../tests/desktop/procedures.rs) 在临时项目请求每个注册名，并核对范围错误。业务参数不全时允许返回校验错误。具体行为由各域测试、官方 SDK 和桌面验收覆盖。
- 对基线和当前源码用同一页面清单运行静态引用分析，80 个路由的引用集合一致，119 个静态引用未直接匹配注册表，包含带 `client.` 前缀的引用。仍需按实际可达性逐项核对。该结果不能证明全部上游操作均已支持。
- 部分业务入口仍直接消费工作区字段，查询和写入仍共享 Store。今后跨入口复用应提取有明确调用方的领域操作，尤其避免把后台任务接回桌面路由。插件边界与接入示例见[开发指南](evaluator-plugins.md)。
