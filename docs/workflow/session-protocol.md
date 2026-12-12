# HAJIMI-Drop 三层会话开发协作协议

本项目严格采用 **项目主会话 → 阶段主会话 → 开发子会话** 的三层独立会话模式（均通过 Antigravity `ConversationService` 创建独立新会话，而非临时子代理），确保每一步都有独立验收、干净的 Git 提交与清晰的上下文隔离。

## 1. 角色职责与权限

| 层级 | 会话命名规范 | 职责范围 | Git 权限 |
|---|---|---|---|
| **项目主会话（Project Master）** | `HAJIMI-Drop 项目主会话` | 维护总路线图、设计文档与架构红线；整阶段验收（核查提交、测试、架构一致性）；合入 `main` 并打标签；创建并派发下一阶段的**阶段主会话** | 负责将已验收的 `stage/*` 分支合并到 `main` |
| **阶段主会话（Stage Master）** | `[Stage N] HAJIMI-Drop 阶段主会话：<阶段名>` | 负责单个阶段的分支（如 `stage/s1-core-engine`）；按阶段计划**一次派发一个开发子会话**；收到步骤完成后独立核查 `git diff`、重跑测试与 `clippy`、通过后执行 `git commit`；全部步骤完成后写阶段总结交回项目主会话 | 负责在 `stage/*` 分支上校验并提交每一步 |
| **开发子会话（Dev Child）** | `[SN-XX] <步骤简述>` | 仅实现指定单个原子步骤（严格遵循 TDD 与步骤接口契约）；在本地自测通过后写入交接单 `docs/handoffs/<SN-XX>.md` 并结束 | **默认不执行 `git commit`**（保留干净改动交阶段主会话校验提交；禁止推送或合并 `main`） |

## 2. 严格推进流程

1. **项目主会话 → 派发阶段主会话**：
   - 确认上一阶段已合入 `main` 且工作区干净；
   - 创建新会话（标签 `["hajimi-drop", "stage-master", "stage-N"]`），指明仓库路径 `D:\Program_code\cloudflare_worker\HAJIMI-Drop`、阶段分支名与对应 `docs/plans/stage-NN-*.md`。
2. **阶段主会话 → 逐一派发开发子会话**：
   - 在 `stage/sN-*` 分支上，一次只派发一个未完成步骤（标签 `["hajimi-drop", "dev-child", "stage-N", "SN-XX"]`）；
   - 等待该开发子会话进入 `RUN_STATE_IDLE` 并检查 `docs/handoffs/<SN-XX>.md`；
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

## 4. Antigravity 创建新会话参考（PowerShell 5.1）

所有新会话统一通过本地 `ConversationService/CreateConversation` 创建（需先读取 `conversations` 技能规范，使用环境变量 `ANTIGRAVITY_LS_ADDRESS`、`ANTIGRAVITY_CSRF_TOKEN`、`ANTIGRAVITY_PROJECT_ID`）：

```powershell
$headers = @{
  "Content-Type"             = "application/json"
  "Connect-Protocol-Version" = "1"
  "x-antigravity-csrf-token" = $env:ANTIGRAVITY_CSRF_TOKEN
}
$body = @{
  projectId = $env:ANTIGRAVITY_PROJECT_ID
  title     = "[SN-XX] 步骤标题"
  tags      = @("hajimi-drop", "dev-child", "stage-N", "SN-XX")
  prompt    = @(@{ text = "工作目录为 D:\Program_code\cloudflare_worker\HAJIMI-Drop ..." })
} | ConvertTo-Json -Depth 5
Invoke-RestMethod -Method Post `
  -Uri "http://$($env:ANTIGRAVITY_LS_ADDRESS)/product.v1.ConversationService/CreateConversation" `
  -Headers $headers `
  -Body ([System.Text.Encoding]::UTF8.GetBytes($body))
```

查询子会话运行状态使用 `GetConversation` 检查 `state.runState`（`RUN_STATE_IDLE` 表示当前轮次结束）。
