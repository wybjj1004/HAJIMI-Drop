# Stage 6 (M3 / 1.0) 强制加密网络动作、批量回归、签名工具链与 1.0 发行验收交接

> 分支：`stage/s6-network-release`  
> 版本：`1.0.0`  
> 验收日期：2026-12-23

## 1. 核心交付范围（`S6-01` ~ `S6-08`）

1. **强制加密网络动作全栈闭环（`S6-01` ~ `S6-04`，21/21 动作补齐）**
   - `ActionSpec::Upload`：仅支持 `Sftp` / `FtpsExplicit` / `FtpsImplicit`（类型级禁止明文 FTP）；SFTP 强制 `host_key_sha256` 常量时间指纹校验；FTPS 强制 `AUTH TLS + PBSZ 0 + PROT P` 并绑定控制通道 IP 防 FTP Bounce SSRF；
   - `ActionSpec::SendMail`：仅支持 `Smtps` / `StartTls`（类型级禁止明文 SMTP 与跳过证书校验开关），防邮件头 CR/LF 注入，单源附件上限 `25 MiB`；
   - 网络层全量基于纯 Rust `rustls`（`ring`）实现，零 `aws-lc-sys` / `openssl-sys` / `libssh2-sys` 原生构建依赖；SFTP 仅在传输调用期间临时创建单线程 tokio runtime，用完即销毁，常驻托盘 0 MB 额外内存开销；
   - 单 `secret_ref` 凭据模型（支持常规口令与 SFTP SSH 私钥 PEM + 可选口令），内存全程 `Zeroizing` 擦除，前后端双端校验 Win32 `CredWriteW` 2560 字节上限并在弹窗关闭/提交时立刻清空 DOM；
   - 风险与撤销单真源：`Upload` / `SendMail` 令 `step.to = None`、输出写入 `PlanOutput::RemoteTarget`、`hajimi_core::is_high_risk_step` 统一判定高危、`Auto` 监控一律转 `Review`、`Undo` 显式返回不支持；
   - `legacy_import` 对明文 FTP/SMTP 或缺失加密参数一律安全保守降级为 `legacy_unapproved`；双语 `zh-CN.json` / `en-US.json` 键与命名占位符 100% 对齐。
2. **测试卫生、21 动作旧版迁移矩阵与 500 文件批量压测（`S6-05`）**
   - 10 处临时目录/管道命名测试文件全部引入 `AtomicU64` 递增序号，移除 `executor_windows_tests.rs` 本机硬编码绝对路径；
   - 新增 `legacy_import_21_action_matrix_covers_all_dropit_actions_safely` 覆盖全部 21 种原版 DropIt 动作映射/降级；
   - 新增 `stress_batch_tests.rs` 覆盖 500 文件端到端 `Planner -> Executor -> Ledger -> Undo` 与 500 文件 Watcher 事件风暴去重与自产路径抑制。
3. **离线 Ed25519 签名工具链与轮换手册（`S6-06`）**
   - 新增 `crates/hajimi-core/examples/release_sign.rs`（零新增依赖复用生产 `updater` 签名/验签逻辑）、`apps/desktop/scripts/sign-release.ps1` 与 `docs/release/updater-key-rotation.md`；
   - 1.0 实测构建保持 `crates/hajimi-core/src/updater.rs` 中安全占位公钥与 `https://updates.hajimi-drop.example/v1/windows-x64.json`。
4. **Windows 1.0 发行配置与打包脚本（`S6-07`）**
   - 统一工作区、`apps/desktop/package.json`、`apps/desktop/src-tauri/tauri.conf.json` 与 `Cargo.lock` 版本至 `1.0.0`，补充根目录 `LICENSE`（MIT）；
   - 配置 NSIS 中英文安装向导（`installMode: "currentUser"`）与 `apps/desktop/scripts/package-windows-release.ps1`（自动校验 Release 二进制剔除 `lifecycle-probe`/`probe-pipe` 符号并生成 `SHA256SUMS.txt`）。

---

## 2. 自动化门禁与双探针 60 点实测结果

### 2.1 全仓自动化测试与静态检查
- `test-probes.ps1`：通过；
- 前端单测（`pnpm --dir apps/desktop test`）：**87 / 87** 通过（0 失败 0 跳过）；
- 前端生产构建（`tsc --noEmit && vite build`）：26 modules 通过；
- `cargo fmt --all -- --check`：通过；
- `cargo build --offline --locked --workspace` 与 `--release --workspace`：通过；
- 3 特性严格 Clippy（`--workspace --all-targets`、`lifecycle-probe`、`custom-protocol`，均 `-D warnings`）：**0 warnings**；
- 全工作区 Rust 测试（`cargo test --offline --locked --workspace -j 2`，含 Windows 集成测试、M3 网络管线测试与 500 文件批量压测）：**连续 2 次 645 / 645 通过**（0 失败 0 忽略，0 偶发碰撞）。

### 2.2 发行前 5 维度审计核查（0 P0 / 0 P1）
1. **安全与凭据**：生产零明文凭据落盘/回读，无明文 FTP/SMTP 或跳过 TLS 校验开关，所有文件读取经 `FsPlatform`，空闲启动零自动外联。
2. **并发与资源**：SFTP 按需临时单线程 tokio runtime 随调用销毁；IPC、RunKeyMutex、SQLite WAL、异步 `spawn_blocking` 无孤儿线程或死锁。
3. **内存与句柄硬预算**：60 点官方 `s404-probe.ps1` + `s403-probe.ps1` 全绿退出 `0`（见下表）。
4. **前端 CSP / XSS 与多语言**：release CSP 严格同源；生产 TS 零 `innerHTML`/`outerHTML`/`eval`/`new Function` 汇；`zh-CN.json` 与 `en-US.json` 键与占位符 100% 匹配。
5. **许可证净室与静态卫生**：`Cargo.lock` 零 `aws-lc-sys`/`openssl-sys`/`libssh2-sys`；全部 5 个生产 Rust crate 源码 `.unwrap()`/`.expect()` 为 **0 命中**。

### 2.3 官方 60 点 Release 探针整树内存实测（`S404` 41 点 + `S403` 19 点）

原始事件、最大值与 CLI 证据见 [evidence/S6-08/](evidence/S6-08/)；两个探针的 `stderr.txt` 及 `second.stderr.txt` 均为 **0 字节**；`S404` 浮窗 GDI/USER 句柄 `8/9 → 8/9 → 8/8 → 8/9`（零句柄泄漏），`shutdown true true`。

| 探针与稳态 | 采样点数 | 最大进程数 | 最大 Private bytes | MB | MiB | 最大 WS bytes | WS MB | 1.0 预算判定 |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| `s404` `tray_hidden` | 5 | 1 | 4,481,024 | 4.481 | 4.273 | 18,092,032 | 18.092 | 通过（`< 20 MB`） |
| `s404` `floating_visible` | 5 | 1 | 4,452,352 | 4.452 | 4.246 | 18,124,800 | 18.125 | 通过（`≤ 60 MB`） |
| `s404` `floating_destroyed` | 5 | 1 | 4,345,856 | 4.346 | 4.145 | 18,210,816 | 18.211 | 通过（`< 20 MB`） |
| `s404` `settings_open` | 5 | 7 | 198,799,360 | 198.799 | 189.590 | 419,631,104 | 419.631 | 单列观察（WebView2 树） |
| `s404` `settings_closed` | 5 | 1 | 8,359,936 | 8.360 | 7.973 | 34,283,520 | 34.284 | 通过（`≤ 60 MB`） |
| `s404` `minimized` | 1 | 1 | 8,843,264 | 8.843 | 8.434 | 34,795,520 | 34.796 | 通过（`≤ 60 MB`） |
| `s404` `after_exit`（5s 后） | 1 | 0 | 0 | 0.000 | 0.000 | 0 | 0.000 | 零残留 |
| `s403` `tray_initial` | 5 | 1 | 4,419,584 | 4.420 | 4.215 | 17,530,880 | 17.531 | 通过（`< 20 MB`） |
| `s403` `tray_after_close` | 5 | 1 | 8,642,560 | 8.643 | 8.242 | 34,156,544 | 34.157 | 通过（`< 20 MB`） |
| `s403` `tray_after_minimize` | 5 | 1 | 8,593,408 | 8.593 | 8.195 | 34,496,512 | 34.497 | 通过（`< 20 MB`） |
| `s403` `after_exit`（5s 后） | 1 | 0 | 0 | 0.000 | 0.000 | 0 | 0.000 | 零残留 |

---

## 3. Windows 1.0.0 发行打包与离线签名闭环验收

<!-- 修改点(S6-08): 补充 1.0.0 NSIS/Portable 打包实测、SHA-256 核验与 sign-release.ps1 闭环结果 -->

1. **Windows 1.0.0 发行产物（`dist/release-1.0.0/`，由 `.gitignore` 忽略不入库）**
   - 执行 `apps/desktop/scripts/package-windows-release.ps1` 全流程通过：前端生产构建 + 离线 Release CLI (`hajimi-drop.exe`) + Tauri v2 NSIS 打包 (`hajimi-desktop.exe`) + 无探针二进制断言（均确认不含 `lifecycle-probe` / `isolated probe required` / `probe-pipe` / `HAJIMI_DROP_PIPE`）+ `SHA256SUMS.txt` 即时复核 100% 匹配。
   - 产物清单与 SHA-256：
     - `HAJIMI-Drop_1.0.0_x64-setup.exe`（6,321,359 bytes / 6.03 MiB）：`a8b5104dfc2506e4bd2ab49df990fd412734154bdc0afbb875748f9171c40980`
     - `HAJIMI-Drop-1.0.0-windows-x64-portable.zip`（14,911,201 bytes / 14.22 MiB）：`bd355564a12e61fc507d674210387a970e065fcdee2f643feffea6616f3d9b14`
     - `SHA256SUMS.txt`（209 bytes）
2. **`S6-06` 离线 Ed25519 签名工具链闭环实测**
   - 在临时目录执行 `apps/desktop/scripts/sign-release.ps1` 完成 `keygen -> sign -> verify`（基于上述真实 1.0.0 安装包与便携包自动计算 SHA-256 组装清单并验签 `Verification OK`），演练完毕后已清除临时私钥目录。
3. **GA 公开发布前运维提醒**
   - `crates/hajimi-core/src/updater.rs` 当前刻意保持安全占位公钥与 `https://updates.hajimi-drop.example/v1/windows-x64.json`；公开发布正式版前按 `docs/release/updater-key-rotation.md` 轮换真实离线 Ed25519 公钥与发布清单 URL。
