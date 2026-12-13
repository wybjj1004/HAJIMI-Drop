# Stage 2 总结：平台抽象、安全执行器、归档、SQLite 账本与条件撤销

- 日期：2026-12-13（+08:00）。阶段分支：`stage/s2-platform-executor`。
- 阶段起点：`16e64182c0390164d7ddbc8572ad2557725a6b93`；功能完成点：`ebf29bccccfb4188a6e3653a1f3450b384916dac`。
- 状态：**S2-01～S2-07 均已独立验收提交，整阶段回归通过，交回项目主会话总验收。未合入 `main`，未打 tag，未推送。**
- 唯一工作仓库：`D:\Program_code\cloudflare_worker\HAJIMI-Drop`；未修改旧版 `DropIt_v8.5.1_Source`。

## 1. 提交清单与交付范围

以下七个功能提交按顺序位于 `stage/s2-platform-executor` 分支。累计测试数为各步验收时的 workspace 通过数；整阶段最终实测见第 2 节。

| 步骤 | 完整 commit | 内容 / 交接 | 累计测试 |
|---|---|---|---:|
| S2-01 | `4e38c8b296b312a0995a13c72025b9aae947fc3e` | 跨平台 trait 接口（`TrashProvider` / `SecretStore` / `AutostartProvider` / `FileLockProbe` / `PlatformServices`）与内存故障注入 `MockPlatform`；[S2-01.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S2-01.md) | 129 |
| S2-02 | `ef3ae21f689b12f400f3f19a4ac377ab3ae3bfc6` | Windows 平台适配 `WindowsPlatform`（`IFileOperation` 回收站、Credential Manager、事务化 HKCU Run 自启、独占写句柄锁探测）；[S2-02.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S2-02.md) | 141 |
| S2-03 | `bd176d3c55e9ca25417dad85686baf36547ae2af` | 安全文件操作 `fs_ops`、`FsPlatform` authority 契约、流式复制校验与 `OwnedArtifacts` 无递归删除清理；[S2-03.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S2-03.md) | 178 |
| S2-04 | `08858dbcd3aacb8d61ad37f7ae6a2c56e6e73bb4` | 纯 Rust ZIP / 7z / tar.gz 压缩与解压引擎、路径/炸弹防护、回读校验与 owned 发布；[S2-04.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S2-04.md) | 204 |
| S2-05 | `763c3d63f373801dc7a13266ed4586060ce1faf8` | 持久化 SQLite WAL `Ledger`（runs / action_records / anti_retrigger / review_queue、schema 迁移、参数化查询与分页）；[S2-05.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S2-05.md) | 222 |
| S2-06 | `01f9b9b1b73b1b740c7b82e0951bd97e34780384` | `Executor` 七动作执行、原生 `WindowsFs` authority、默认回收站 Delete、`Overwrite`/`TrashExisting` 安全替换与结构化 `cleanup_failures`；[S2-06.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S2-06.md) | 252 |
| S2-07 | `ebf29bccccfb4188a6e3653a1f3450b384916dac` | 条件撤销 `Undo`（schema v2 可信来源标记 + 一次性 `undo_claims`、链式倒序恢复、防回流）与故障注入/重启恢复测试；[S2-07.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S2-07.md) | 273 |

Workspace 成员：`hajimi-core`、`hajimi-platform`（依赖方向为 `hajimi-platform -> hajimi-core`，`hajimi-core` 无反向平台/Win32 依赖）。

## 2. 最终独立核查结果

运行点：`ebf29bccccfb4188a6e3653a1f3450b384916dac`（工具链：`RUSTUP_HOME=E:\hajimi-tools\rustup`、`CARGO_HOME=E:\hajimi-tools\cargo`，Windows MSVC offline）。

| 检查项 | 命令 / 范围 | 结果 |
|---|---|---|
| 全量测试 | `cargo test --workspace --offline` | **exit 0；273 passed / 0 failed / 0 ignored**（doc-tests 0） |
| 静态检查 | `cargo clippy --workspace --all-targets --offline -- -D warnings` | **exit 0** |
| 格式检查 | `cargo fmt --check` | **exit 0** |
| 双语键一致性 | `locales/zh-CN.json` 与 `locales/en-US.json` | **完全一致**（20 个顶层命名空间 / 85 个递归叶键；测试内参数占位符全量一致） |
| 空白/换行检查 | `git diff --check` | **exit 0** |

273 项测试分布：
- `hajimi-core`（205 项）：单元测试 1、`archive_tests` 26、`evaluator_tests` 14、`executor_tests` 2、`fs_ops_tests` 37、`ledger_tests` 18、`legacy_import_tests` 6、`legacy_template_tests` 13、`matcher_basic_tests` 17、`matcher_metadata_tests` 14、`model_tests` 16、`planner_tests` 22、`template_tests` 14、`undo_tests` 5。
- `hajimi-platform`（68 项）：单元测试 2、`executor_windows_tests` 19、`platform_tests` 12、`undo_windows_tests` 16、`windows_fs_tests` 9、`windows_platform_tests` 10。

## 3. 已知限制与风险

1. **无跨系统原子性**：Shell 回收站、NTFS/TxF 文件事务与 SQLite WAL 无法跨系统原子提交。OS 已成功但账本/防回流持久化失败时，系统保留 `Started` + `undo_claims` 并返回 `uncertain`，禁止自动重放，需上层/人工审查。
2. **标准用户态安全边界**：采用 `FILE_FLAG_OPEN_REPARSE_POINT` + handle 属性检查、`FILE_ID_INFO` 身份与完整 manifest 二次校验；不阻塞祖先目录在线 WRITE/reparse 变更，不防范恶意管理员、内核态攻击或直接篡改 SQLite 数据库。
3. **平台与文件事务范围**：`WindowsFs` 复用已弃用的 TxF 文件事务，仅支持标准权限本地盘符 NTFS；不可用时 fail-closed 保源/保原目标。尚未实测 Linux/macOS、Windows 10/11 多版本矩阵、网络共享/ReFS/FAT、真实第二物理卷或声明 MSRV（`hajimi-core` 1.93）。
4. **物理故障与性能未实测**：未实测物理断电、进程强杀（SIGKILL/TerminateProcess）、真实满盘、硬件故障或大规模 run/归档吞吐与 RSS 基准；恢复与故障边界由真实 close/reopen、SQLite trigger、文件锁及 `OperationControl` 注入覆盖。
5. **撤销与归档业务边界**：`Delete`（回收/永久）、`Compress`、`Extract`、`Ignore` 明确不支持应用内撤销；`Overwrite`/`TrashExisting` 撤销仅处理本次新产物，不恢复已处置旧目标；v1 历史记录因无可信来源标记不可自动授权撤销。归档拒绝 ZIP64、加密归档、RAR 与 GNU/PAX tar 扩展。
6. **测试副作用与依赖审计**：Windows 回收站真实集成测试会留下少量可回收测试 fixture，不清空用户回收站。未完成在线 RustSec / `cargo-audit` 实时漏洞库审计。

## 4. 交回项目主会话

- `S2-01`～`S2-07` 与本总结均已提交至 `stage/s2-platform-executor`，工作区干净。
- 未合并 `main`、未打 tag、未启动 Stage 3，交回项目主会话复核并决定后续合入。
