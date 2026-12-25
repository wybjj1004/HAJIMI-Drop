# HAJIMI-Drop 总实施计划（细粒度多阶段路线图）

关联设计文档：[2026-12-12-hajimi-drop-design.md](../specs/2026-12-12-hajimi-drop-design.md)  
协作机制：[session-protocol.md](../workflow/session-protocol.md)

## 阶段总览（先稳步交付 M0 + M1 共 5 个阶段、33 个原子步骤）

| 阶段 | 目标与交付物 | 分支 | 原子步骤数 | 详细计划 | 状态 |
|---|---|---|---|---|---|
| **Stage 0** | 工程初始化、Windows 工具链就绪、M0 悬浮框原型与内存实测 | `stage/s0-bootstrap-spike` | 4 (`S0-01`~`S0-04`) | [stage-00-bootstrap-spike.md](stage-00-bootstrap-spike.md) | `complete` (`stage-00-done`) |
| **Stage 1** | `hajimi-core` 上半：模型、模板、匹配、规则评估、计划器、旧版 INI 导入 | `stage/s1-core-engine` | 7 (`S1-01`~`S1-07`) | [stage-01-core-engine.md](stage-01-core-engine.md) | `complete` (`stage-01-done`) |
| **Stage 2** | `hajimi-platform` + `hajimi-core` 下半：Windows 适配、原子提交、纯 Rust 归档、SQLite 账本、执行器与条件撤销 | `stage/s2-platform-executor` | 7 (`S2-01`~`S2-07`) | [stage-02-platform-executor.md](stage-02-platform-executor.md) | `complete` (`stage-02-done`) |
| **Stage 3** | 目录监控引擎（防误路由/去抖/补扫/待审队列）、`hajimi-ipc`、`hajimi-cli` | `stage/s3-watcher-ipc-cli` | 5 (`S3-01`~`S3-05`) | [stage-03-watcher-ipc-cli.md](stage-03-watcher-ipc-cli.md) | `complete` (`stage-03-done`) |
| **Stage 4** | `apps/desktop` Tauri v2 壳、可插拔多语言（`zh-CN`/`en-US`）、Fluent UI & 悬浮框视觉精修、预览/规则/监控/历史撤销与 M1 验收（`v0.1.0-m1`） | `stage/s4-desktop-mvp` | 10 (`S4-01`~`S4-10`) | [stage-04-desktop-mvp.md](stage-04-desktop-mvp.md) | `complete` (`stage-04-done`, `v0.1.0-m1`) |
| **Stage 4.5** | 经典 DropIt 高频手势 & 4 字段极速规则 × PecoFence 预览卡片/实时预览/视觉减噪 + 原生目录选择/开机自启/SendTo + 全仓审计 9 P0 / 14 P1 清零 | `stage/s4.5-ux-polish` | 4 + 6 (`S4.5-01`~`S4.5-04`, `S4.5-R1`~`S4.5-R6`) | [stage-04.5-ux-polish.md](stage-04.5-ux-polish.md) / [stage-04.5-audit-remediation.md](stage-04.5-audit-remediation.md) | `complete` (`stage-04.5-done`) |
| **Stage 5 (M2)** | 架构地基演进（A-1~A-6）+ 12 个本地特色动作（AEAD 加解密、二进制 Split/Join、快捷方式/剪贴板/属性/打印/外部打开、列表/播放列表/图库）+ PDF/Office/ID3 扩展元数据 + HTTPS/Ed25519 签名更新 | `stage/s5-local-actions` | 8 + 6 (`S5-01`~`S5-08`, `S5-R1`~`S5-R6`) | [stage-05-local-actions.md](stage-05-local-actions.md) | `complete`（`S5-R6` 收口已随 Stage 6 合并归档） |
| **Stage 6 (M3)** | 强制加密网络动作（SFTP/FTPS 上传 + SMTPS/STARTTLS 邮件）+ 21 动作迁移与批量压测回归 + 离线签名工具链 + 1.0 NSIS/Portable 打包 + 发行前全仓审计 | `stage/s6-network-release` | 8 (`S6-01`~`S6-08`) | [stage-06-network-release.md](stage-06-network-release.md) | `complete` (`v1.0.0`) |
| **Stage 7 (Post-1.0)** | 精确去重、暂存篮、便携版凭据库、Windows 构建验收；可选正式更新源 | `dev` | `S7-01`～`S7-04` 及回归验收 | [stage-07-extensions.md](stage-07-extensions.md) | `in_progress` |

后续候选：规则云/P2P 同步、AI 辅助（必须走 ExecutionPlan 审批）、更多入门包、macOS/Linux 正式适配。

<!-- 修改点(S6-08): 标记 Stage 6 全部完成并合入 main / v1.0.0 -->

## 阶段推进门禁

1. 每个原子步骤由独立**开发子会话**完成 TDD 实现与本地自测，写入 `docs/handoffs/<step-id>.md`，不直接提交 `main`。
2. **阶段主会话**独立核查 `git diff`、重跑测试/clippy、确认未越界后在阶段分支 `git commit`，再派发下一步开发子会话。
3. 本阶段全部步骤完成后，**阶段主会话**写 `docs/handoffs/stage-<NN>-summary.md` 交回**项目主会话**；项目主会话完成整阶段验收并合入 `main` 后，再派发下一阶段主会话。
