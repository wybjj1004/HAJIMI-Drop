# HAJIMI-Drop 三层会话开发协作协议

本项目严格采用 **项目主会话 → 阶段主会话 → 开发子会话** 的三层独立会话模式。通过 Codex 项目内的独立会话创建阶段主会话和开发子会话；禁止用临时子代理代替开发会话。所有会话共用该项目指定的本地仓库目录，确保每一步都有独立上下文、单一写入者、独立验收与清晰的 Git 提交。

## 1. 角色职责与权限

| 层级 | 会话命名规范 | 职责范围 | Git 权限 |
|---|---|---|---|
| **项目主会话（Project Master）** | `HAJIMI-Drop 项目主会话` | 维护总路线图、设计文档与架构红线；整阶段验收（核查提交、测试、架构一致性）；合入 `main` 并打标签；创建并派发下一阶段的**阶段主会话** | 负责将已验收的 `stage/*` 分支合并到 `main` |
| **阶段主会话（Stage Master）** | `[Stage N] HAJIMI-Drop 阶段主会话：<阶段名>` | 负责单个阶段的分支（如 `stage/s1-core-engine`）；按阶段计划**一次派发一个开发子会话**；收到步骤完成后独立核查 `git diff`、重跑测试与 `clippy`、通过后执行 `git commit`；全部步骤完成后写阶段总结交回项目主会话 | 负责在 `stage/*` 分支上校验并提交每一步 |
| **开发子会话（Dev Child）** | `[SN-XX] <步骤简述>` | 仅实现指定单个原子步骤（严格遵循 TDD 与步骤接口契约）；在本地自测通过后写入交接单 `docs/handoffs/<SN-XX>.md` 并结束 | **默认不执行 `git commit`**（保留干净改动交阶段主会话校验提交；禁止推送或合并 `main`） |

## 2. 严格推进流程

1. **项目主会话 → 派发阶段主会话**：
   - 确认上一阶段已合入 `main` 且工作区干净；
   - 在当前 Codex 项目中使用 `mcp__codex_app__create_thread` 创建真实本地阶段会话；title 采用 `[Stage N] HAJIMI-Drop 阶段主会话：<阶段名>`，target 指向现有项目与授权本地仓库，正文指明阶段分支名与 `docs/plans/stage-NN-*.md`。项目 ID 从 `mcp__codex_app__list_projects` 核对；`projectId` 属于 `target` 对象，不是根参数。
2. **阶段主会话 → 逐一派发开发子会话**：
   - 在 `stage/sN-*` 分支上，一次只派发一个未完成步骤；通过 `mcp__codex_app__create_thread` 在当前 Codex 项目内创建本地独立开发会话，title 采用 `[SN-XX] <步骤简述>`，target 必须指向本项目和同一授权本地仓库；工具参数结构为 `target: { type: "project", projectId: <项目 ID>, environment: { type: "local" } }`；
   - 新开发会话开始前先核实当前工作区状态、现有写入者及上一提交。共享工作区里任一时刻仅允许一个开发会话写产品文件；阶段主会话等待当前开发者停写、无运行中的构建/测试并完成交接后，才能验收提交和派发下一步。无须工具链支持并经用户指定其他模型时，使用项目现有 Codex 配置；不得切换到未经授权的服务、会话或凭据；
   - 使用 `mcp__codex_app__wait_threads` 按工具支持的 thread ID/host ID 等待状态更新；需要核查轮次和交接内容时使用 `mcp__codex_app__read_thread`。超时不得解释为开发完成或写入权转移；若线程仍活跃，使用 `mcp__codex_app__send_message_to_thread` 请求状态，不得重复派发相同步骤或覆盖共享工作区；
   - **独立校验**：检查 `git status` / `git diff` 是否越界、是否违反安全红线或硬编码文案，重新运行该步骤要求的全部测试与 lint；
   - 校验不通过：新建修复子会话或明确退回原因，**不提交脏代码**；
   - 校验通过：在阶段分支执行结构化提交（如 `feat(core): S1-01 add versioned rule models`），然后派发下一步开发子会话。
3. **阶段完成 → 交回项目主会话验收**：
   - 本阶段所有原子步骤均已提交后，阶段主会话运行整阶段回归验证，写入 `docs/handoffs/stage-NN-summary.md`（列出 commit 列表、测试命令与结果、遗留风险），回报给用户 / 项目主会话；
   - 项目主会话复核后合并 `stage/sN-*` 到 `main`，再派发 `Stage N+1` 阶段主会话。

## 3. 交接单模板（`docs/handoffs/<STEP-ID>.md`）

```markdown
# Handoff: <STEP-ID> <标题>

- 所属阶段分支：`stage/sN-...`
- 变更文件：<文件清单>
- 自测命令与实测结果：<实际执行的命令与退出码/通过数量>
- 已知限制与风险：<明确写出未测边界>
```

## 4. Codex 项目会话的创建、等待与交接

- 所有阶段主会话和开发子会话均在 HAJIMI-Drop 当前 Codex 项目中创建，target 使用本地环境，并明确指向本项目现有仓库；不得另建并行工作树来绕过共享工作区的单一写入者限制。创建采用 `mcp__codex_app__create_thread` 等当前文档化 Codex 工具，不使用未文档化接口、外部 Agent 或 shell 中的会话 API。
- 创建开发会话时，在 prompt 中写明步骤范围、允许读写的仓库路径、当前分支/基线、相邻接口和契约、验证命令、交接格式、提交权限及明确禁止的外部副作用。开发子会话不得自行提交、合并、推送或启动下一步；阶段主会话独立验收后提交。
- 创建参数遵循工具 schema：`projectId` 必须嵌套在 `target` 中（`target: { type: "project", projectId, environment: { type: "local" } }`），不能作为根参数；通过 `mcp__codex_app__list_projects` 获取并核对项目 ID。
- 记录返回的 thread ID。使用当前可用的 `mcp__codex_app__wait_threads` 等待可观察的线程/轮次状态，再用 `mcp__codex_app__read_thread` 核验轮次详情、最终交接和工具输出；若该运行环境未暴露等待工具，则通过 `read_thread` 及支持的列表接口观察状态。超时或暂时没有新消息不代表完成、停止或交出写入权。必要时用 `mcp__codex_app__send_message_to_thread` 索取检查点。收到最终交接后仍需核验工作区 diff、准确交接单、测试退出码、后台命令退出，以及输出稳定性。
- 若 API 或权限拒绝创建，保留真实错误并报告；不得伪造身份、改用未授权会话或 API、覆盖现有写入者、在他人运行时抢写工作区。维持当前步骤 blocker，继续其他独立工作。

## 5. Antigravity 宿主环境的三层嵌套子会话约定（用户授权）

在 Antigravity 宿主环境下（无 `mcp__codex_app__create_thread` 工具），经用户明确授权，采用 Antigravity 官方原生 **三层嵌套子会话（`define_subagent` / `invoke_subagent`）** 自动持续推进，同样严守独立上下文、单一写入者与独立验收纪律（严禁调用未文档化的本机内部 RPC / shell 会话 API）：

- **项目主会话（Project Master）**：当前顶层主对话。维护总路线图与阶段计划，不直接编写产品业务代码；通过 `define_subagent`（`EnableWriteTools: true`, `EnableSubagentTools: true`）与 `invoke_subagent`（`Workspace: "inherit"`）为每个阶段派发独立的**阶段主会话**；阶段完成后独立核验 diff/测试/探针证据，合入 `main`、打标签，再规划并派发下一阶段主会话。
- **阶段主会话（Stage Master）**：每个阶段由独立子会话担任，负责单个 `stage/*` 分支，不直接编写产品业务代码；按阶段计划一次仅通过 `invoke_subagent`（`EnableWriteTools: true`, `EnableSubagentTools: false`, `Workspace: "inherit"`）派发一个**开发子会话**；待该开发子会话结束并产出 `docs/handoffs/<STEP-ID>.md` 后，独立核查 `git status`/`git diff`、重跑该步测试/fmt/严格 Clippy/前端构建，校验通过后于 `stage/*` 执行 `git commit`，再派发下一步；全部步骤完成后执行整阶段回归与探针并提交 `docs/handoffs/stage-NN-summary.md` 交回项目主会话。
- **开发子会话（Dev Child）**：每个原子步骤对应一个全新独立子会话，仅实现单步目标、遵循 TDD 本地自测并写入 `docs/handoffs/<STEP-ID>.md`；**默认不执行 `git commit` / 合并 / 推送**。
