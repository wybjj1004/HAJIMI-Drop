# Stage 6 (M3) 细粒度计划：加密网络动作、批量压测回归、签名工具链、1.0 打包与发行前全仓审计

所属阶段分支：`stage/s6-network-release`（从 `main` 的 `stage-05-done` 之后切出）  
前置依赖：Stage 5（M2 + S5-R1~R6 全量门禁与双探针通过）已合入 `main` 并打标签 `stage-05-done`。  
关联设计文档：[2026-12-12-hajimi-drop-design.md](../specs/2026-12-12-hajimi-drop-design.md)（§2、§3、§6.2–§6.5、§7 阶段 3）

**不可退让红线**：
- 补齐全部 **21 / 21** 原版 DropIt 动作，新增的 `Upload` 与 `SendMail` **类型级强制加密传输**（仅允许 SFTP / FTPS Explicit / FTPS Implicit、SMTPS / STARTTLS；绝不提供明文 FTP 或明文 SMTP，绝不提供跳过证书校验开关）；
- 零明文凭据落盘：配置 JSON、SQLite 账本、待审队列、备份与错误诊断仅保存 `secret_ref`，真实凭据/SSH 私钥仅存 OS 凭据库并在内存 `Zeroizing` 托管（校验 Win32 `CredWriteW` 2560 字节上限）；
- 强制高危与零后台自动联网：`Upload` / `SendMail` 预览默认不勾选、需二次审批、`Auto` 监控 100% 转 `Review`、显式标注不可应用内撤销；启动与托盘常驻零自动外联；
- SFTP 强制 `host_key_sha256` 常量时间固定校验；FTPS 强制 `PROT P` 且 PASV/EPSV 锁定已验控制通道 IP 防 FTP Bounce；拨号前拦截环回/链路本地/云元数据/未指定地址并绑定已验 `SocketAddr` + 原 `host` SNI 防 DNS 重绑定；
- 守住 M0 内存与静态卫生红线：托盘 `< 20 MB`、浮窗 `<= 60 MB` Private Bytes、GDI/USER 0 泄漏、退出 5s 零残留；生产 Rust 零 `.unwrap()`/`.expect()`、严守 release CSP、双语 100% 对齐；`S6-01` 锁定 `Cargo.lock` 后全程 `--offline --locked`；
- 1.0 实测构建保持 `updater.rs` 安全占位公钥与 `updates.hajimi-drop.example`，同时交付完整离线 Ed25519 密钥生成/清单签名工具与一键轮换手册；
- 1.0 产物：Windows NSIS `.exe` 安装包（中英文向导、普通用户权限安装）+ 便携版 `.zip`（含 `portable.flag` 与 `hajimi-drop.exe`）+ `SHA256SUMS.txt`，Release 二进制确认剔除 `lifecycle-probe` / `probe-pipe`。

---

### S6-01：一次性加密网络依赖锁定 + 核心模型 / Planner / 旧版导入
- **文件**：`crates/hajimi-platform/Cargo.toml`、`Cargo.lock`、`crates/hajimi-core/src/{model.rs,planner.rs,executor.rs,legacy_import.rs}`、`crates/hajimi-core/tests/*`。
- **职责**：
  1. 在 `hajimi-platform` 一次性引入并锁定 `russh` + `russh-sftp`、`suppaftp`（`rustls`）、`lettre`（同步 `rustls`）等 MIT/Apache-2.0 依赖，核查 `cargo tree` **严禁引入 `aws-lc-sys`/`openssl-sys`/`libssh2-sys`**（若 `ring` 在离线 MSVC 存在构建摩擦则 FTPS/SMTP 切换 `native-tls`）。此后步骤全程 `--offline --locked` 且 `Cargo.lock` 零变动。
  2. `model.rs` 新增 `UploadProtocol { Sftp, FtpsExplicit, FtpsImplicit }`、`SmtpSecurity { Smtps, StartTls }` 及 `ActionSpec::{Upload, SendMail}`（同步更新 `KnownAction` 与 `Deserialize` 白名单与校验辅助）。
  3. `planner.rs` 校验主机/端口/用户名/邮箱/模板/`secret_ref`/`host_key_sha256`，拒绝目录源，输出 **`step.to = None` + `step.output = PlanOutput::RemoteTarget(uri)`**，写入强制高危标记 `risk.network_upload` / `risk.network_mail`。
  4. `executor.rs` 将 `is_high_risk_step` 公开为单真源并纳入 `Upload`/`SendMail`；在 `M2Services` 上新增带默认拒绝实现的 `upload_file` 与 `send_mail`。
  5. `legacy_import.rs` 对 DropIt `Upload` / `Send by Mail` 执行保守处理（绝不自动启用、明文或不完整一律降级 `legacy_unapproved` 并附评审告警）。
- **验证**：`cargo build --offline --locked --workspace` 与 `hajimi-core` 全量测试通过。

### S6-02：`hajimi-platform` 网络传输层与 Mock 实现
- **文件**：`crates/hajimi-platform/src/{lib.rs,network_actions.rs,mock.rs,windows.rs}`、`crates/hajimi-platform/tests/network_actions_tests.rs`。
- **职责**：
  1. `lib.rs` 扩展 `PlatformOperation::{NetworkUpload, MailSend}`，新增 `NetworkUploadProvider` 与 `MailSendProvider` trait 及脱敏请求结构。
  2. `network_actions.rs` 实现：DNS 预解析与 IP 安全过滤（拦截 `0.0.0.0`/`::`/环回/链路本地/云元数据/多播广播、允许人工审批后 RFC1918 内网）、单 `secret_ref` 密码或 SSH 私钥 JSON/PEM 解析与 `Zeroizing` 擦除、SFTP 强制 SHA-256 主机密钥固定（按需单线程临时 `tokio` runtime 用完即 `drop`，常驻 0 MB）、FTPS 强制 `PROT P` + PASV 同源 IP 锁定、SMTPS/STARTTLS 纯文本+有界 MIME 附件与头注入防护、超时（连接 15s / I/O 30s / 总计 120s）与取消。
  3. `mock.rs` 与 `windows.rs`（`WindowsPlatform` / `WindowsM2Services`）完整接入。
- **验证**：`cargo test --offline --locked -p hajimi-platform`（覆盖错主机指纹、SSRF/环回/169.254 拦截、头注入、超限与错误零凭据回显）与严格 Clippy 通过。

### S6-03：`Executor` / `Undo` / `Watcher` / `hajimi-cli` 贯通
- **文件**：`crates/hajimi-core/src/{executor.rs,undo.rs,watcher/scheduler.rs}`、`crates/hajimi-cli/src/{output.rs,run.rs}`、`crates/hajimi-core/tests/m3_network_pipeline_tests.rs`、`crates/hajimi-cli/tests/cli_tests.rs`。
- **职责**：执行器经 `FsPlatform::open_read` 绑定源快照与体积上限（`Upload <= 256 MiB`、`SendMail` 附件 `<= 25 MiB`）调用 `M2Services`，账本写入脱敏 `RemoteTarget`；确认 `Undo` 显式拒绝、`Auto` 监控强制路由至 `Review`、CLI NDJSON 完整输出 `RemoteTarget`。
- **验证**：`hajimi-core` 与 `hajimi-cli` 离线全测通过。

### S6-04：`apps/desktop` 前后端闭环与双语对齐
- **文件**：`apps/desktop/src-tauri/src/{commands.rs,commands/operations.rs,updater_cmd.rs,backup.rs}`、`apps/desktop/src/api/{profiles.ts,profileText.ts}`、`apps/desktop/src/views/{ruleForm.ts,viewFormat.ts,RulesView.ts,DropPreview.ts}`、`apps/desktop/src/**/*.test.ts`、`locales/{zh-CN.json,en-US.json}`。
- **职责**：
  1. 桌面后端 `action_key` 新增 `upload`/`send_mail`；`requires_approval` 复用 `hajimi_core::executor::is_high_risk_step`；`set_secret_ref_with` 校验 `<= 2560` 字节上限；验证 `UndoState::NotSupported` 与备份零明文。
  2. 前端接入 `upload`/`send_mail` 表单字段；复用 `openSecretRefDialog`（支持 SFTP 密码 / Ed25519 SSH 私钥切换并在提交/关闭时立即清零 DOM）；**补齐 `DropPreview.ts` 的 `remote_target` 预览分支**。
  3. 双语词条补全并维持 100% 键与占位符对齐，严守 release CSP。
- **验证**：前端单测 + `pnpm build` + `hajimi-desktop` 测试与三特性 Clippy 全绿。

### S6-05：测试卫生清理、21 动作旧版 INI 矩阵与批量压测回归
- **文件**：含 `SystemTime::now()` 临时目录命名的测试文件、`crates/hajimi-platform/tests/executor_windows_tests.rs`、`crates/hajimi-core/tests/legacy_import_tests.rs`、`crates/hajimi-core/tests/stress_batch_tests.rs`。
- **职责**：
  1. 全部测试临时目录与管道名补充 `AtomicU64` 递增序号，消除 Windows 并发纳秒碰撞；
  2. 去除 `executor_windows_tests.rs:598` 硬编码 `D:/Program_code/...` 路径；
  3. 补齐 21 动作完整旧版 DropIt INI 迁移/降级回归矩阵；
  4. 新增 500–1000 文件端到端 `Planner -> Executor -> Ledger -> Undo` 与 `Watcher` 事件风暴批量压测回归。
- **验证**：`windows-ci.ps1` 连续运行 2 次 0 失败。

### S6-06：Ed25519 密钥生成与更新清单签名工具链
- **文件**：`crates/hajimi-core/examples/release_sign.rs`、`apps/desktop/scripts/sign-release.ps1`、`docs/release/updater-key-rotation.md`。
- **职责**：复用既有 `updater::sign_manifest_envelope` / `verify_signed_envelope` 实现离线 `keygen` / `sign-manifest` / `verify-manifest` 闭环与轮换手册；`updater.rs` 保持安全占位公钥与 `updates.hajimi-drop.example`。
- **验证**：临时密钥端到端完成密钥生成、清单签名与验签闭环测试。

### S6-07：版本号升至 `1.0.0` 与 Windows 1.0 发行打包
- **文件**：`Cargo.toml`、`apps/desktop/package.json`、`apps/desktop/src-tauri/tauri.conf.json`、`apps/desktop/scripts/package-windows-release.ps1`。
- **职责**：
  1. 统一版本至 `1.0.0`，配置 Tauri NSIS 安装器（中英文向导、`currentUser` 免管理员权限）；
  2. 编写一键打包脚本，产出 NSIS `.exe`、Portable `.zip`（含 `hajimi-desktop.exe`、`hajimi-drop.exe`、`portable.flag`、`README.md`、`LICENSE`）与 `SHA256SUMS.txt` 至 `dist/release-1.0.0/`；
  3. 强制断言 Release 二进制剔除 `lifecycle-probe` / `probe-pipe`。
- **验证**：全部产物生成且 `Get-FileHash` 与 `SHA256SUMS.txt` 100% 匹配。

### S6-08：发行前全仓审计、双探针复验与 1.0 交付
- **职责**：按安全凭据、并发资源、60 点整树内存/句柄硬预算（原版 `s404-probe.ps1` + `s403-probe.ps1`）、CSP/XSS/多语言、许可证净室与静态卫生 5 个维度执行全仓审计，修复全部 P0/P1，归档 `docs/handoffs/stage-06-summary.md` 与 `docs/handoffs/evidence/S6-08/`，合并 `main` 并打标 `v1.0.0`，输出 `dist/release-1.0.0/` 产物与手工真机实测清单。
