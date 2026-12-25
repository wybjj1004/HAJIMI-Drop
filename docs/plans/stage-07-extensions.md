# Stage 7：文件整理扩展与便携版凭据库

按[三层会话协议](../workflow/session-protocol.md)执行。项目主会话负责范围、验收和远端交付；阶段主会话在 `dev` 逐步核验并提交；开发子会话每次只接一个步骤，在同一本地仓库自测并写 `docs/handoffs/<步骤号>.md`，不提交。所有独立 Codex 会话使用项目主会话的同一模型。只用 `dev`、`main`，不建阶段分支或其他工作树。

接手基线：`main` 与远端 `dev` 为 `b916210`，本地 `dev` 已有 `f19fad7`（去重）、`ba14de7`（暂存篮），保留原提交。以下按顺序执行，不把已有提交当作验收证据。

## 第一批：恢复可验证的开发版

- [x] **S7-R1 剪贴板**。检查 `crates/hajimi-platform/{src/windows_actions.rs,tests/windows_actions_tests.rs}`，复现历史 `ClipboardWrite / PermissionDenied`，区分实现、占用和会话环境。用 `cargo test --offline --locked -p hajimi-platform --test windows_actions_tests clipboard` 验证 Unicode 文本、文件列表及不安全路径拒绝。禁止吞掉权限错误或跳过真实集成测试。保护用户剪贴板，不读取或记录私有内容。
- [x] **S7-01 精确去重验收**。用隔离样本覆盖同内容异名、同大小异内容、保留至少一个副本、扫描后内容变化和取消。复核 `dedup.rs`、Tauri 命令和 `DedupView.ts` 的预览、确认与回收站边界，不永久删除。运行 `cargo test --offline --locked -p hajimi-core --test dedup_tests`。
- [x] **S7-02 暂存篮验收**。用跨目录样本实际操作浮窗收集、去重、移除、清空、统一预览与取消，检查关闭收集后的正常拖放。核查 `basket.rs`、生命周期和 `BasketView.ts`，运行 `cargo test --offline --locked -p hajimi-core --test basket_tests`。两项均须检查真实渲染、键盘焦点、窄窗口、错误恢复；标明哪些只用模拟后端验证。
- [x] **S7-CI 开发版构建（本地）**。复核 `pwsh -File apps/desktop/scripts/windows-ci.ps1` 完整退出码。为 `.github/workflows/release.yml` 提供仅校验和打包、不创建或覆盖 Release/标签的验证路径，保留现有发布契约。阶段交回已验收提交和本地证据。
- [ ] **S7-CI 云端验证（项目主会话）**。待 GitHub `workflow` 授权就绪，项目主会话核对后仅同步 `dev`，检查同一提交的 Windows Actions、NSIS、便携 ZIP 与 SHA256SUMS。区分本地通过和云端通过。

## 第二批：便携版与交付

- [x] **S7-03A 存储与回归**。复用既有 `SecretStore` 和成熟的 Argon2id、XChaCha20-Poly1305 库，版本化加密文件，限制参数和输入大小，原子保存。覆盖创建、重开、错误密码、损坏、写入失败和锁定；失败保留原库。只用合成凭据，禁止明文持久化、回显或记录。
- [x] **S7-03B 宿主集成**。仅便携模式显式启用；安装版和未启用的旧配置保持原行为。已启用后锁定或错误不得静默回退到系统凭据库。核验规则、监控、CLI 委托和关闭时的行为，避免覆盖或自动迁移用户现有凭据。
- [x] **S7-03C 设置与验收**。双语创建、解锁、加锁和恢复提示，实测拷贝隔离便携目录后重开解锁、错误重试和安装版兼容。完成全量门禁，在独立新目录打包，不覆盖旧产物。
- [ ] **S7-04 正式更新源（可选）**。发布源、正式公钥和发布授权确认后才替换占位配置；签名私钥始终由发布者离线保管。保留手动检查和签名验证。

每步独立核对差异、测试结果和未测项，再提交并转交写入权。本地交付、验收范围与剩余事项见[阶段总结](../handoffs/stage-07-summary.md)。发布、打标签及合入 `main` 与开发版验证分开。
