# Stage 5 (M2) 细粒度计划：架构演进、12 种本地特色动作、扩展元数据与签名更新

所属阶段分支：`stage/s5-local-actions`（从 `main` 的 `stage-04.5-done` 之后切出）  
前置依赖：Stage 4.5（含全仓审计 9 P0 / 14 P1 清零）已合入 `main` 并打标签 `stage-04.5-done`。  
关联设计文档：[2026-12-12-hajimi-drop-design.md](../specs/2026-12-12-hajimi-drop-design.md)（§5、§6.5、§7 阶段 2）  
架构债务吸收：同步落地全仓审计报告建议的 **A-1 ~ A-6** 基础架构演进点（`PlanOutput` 多输出建模、`ActionSpec` 凭据脱敏、`Condition::Unknown` 兜底、惰性有界 `MetadataExtractor`、非阻塞执行与 `atomic_write` 统一、M2 平台 Provider trait 拆分与后端 `undo_state`/事件推送）。

**不可退让红线**：
- 零重型前端框架、严守 `tauri.conf.json` CSP（零内联样式/脚本、零 `innerHTML`）、零硬编码文案（`locales/zh-CN.json` 与 `en-US.json` key 与占位符 100% 一致）；
- 主线默认 100% 离线、零遥测（安全更新检查仅在用户显式点击后发起 HTTPS 请求，绝不在启动或后台自动外联）；
- 现代加密仅允许 **AEAD（XChaCha20-Poly1305）+ Argon2id + OS 随机 salt/nonce**，彻底禁止 RC4、硬编码密钥与旧版 `.fcrt` 兼容，配置 JSON 与 SQLite 账本仅存 `secret_ref` 绝不落盘明文口令；
- 所有高危动作（`OpenWith`、`Print`、永久删除、欺骗性双重扩展名/BiDi 等）必须经 `ExecutionPlan` 二次审批且在 `Auto` 监控下强制转入 `Review` 待审队列；
- 生产 Rust 代码零 `.unwrap()`/`.expect()`；守住 M0 内存红线（托盘/隐藏 `< 20 MB`、浮窗可见 `≤ 60 MB` Private Bytes，零 GDI/USER 句柄泄漏与退出零残留）；
- 统一构建环境：所有 Cargo / Rust / 探针脚本统一设置 `$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'`。

---

### S5-01：M2 核心模型演进、架构地基与密码学依赖锁定（A-1 / A-2 / A-3 / A-6 基础）
- **文件**：`crates/hajimi-core/{Cargo.toml,src/model.rs,src/planner.rs,src/template.rs,src/legacy_import.rs,tests/*}`、`Cargo.lock`、`apps/desktop/src-tauri/src/{atomic_io.rs,commands.rs,commands/operations.rs,drop_window.rs,i18n.rs,startup.rs,backup.rs}`、`locales/{zh-CN,en-US}.json`。
- **职责**：
  1. **密码学依赖审核与一次性锁定**：为 `hajimi-core` 引入并锁定纯 Rust 审计级依赖 `chacha20poly1305`、`argon2`、`ed25519-dalek`（`default-features = false` 最小特性，复用已锁定 `getrandom` / `zeroize` / `sha2` / `quick-xml` / `flate2` / `zip`；同时移除 `crates/hajimi-core/Cargo.toml` 中已废弃未用的 `glob` 依赖），更新并提交 `Cargo.lock`；自 `S5-02` 起全程保持 `--offline --locked` 且 `Cargo.lock` 零变动。
  2. **A-3 `Condition::Unknown` & M2 条件扩展**：为 `Condition` 补齐与 `ActionSpec::Unknown` 对称的 `Unknown(UnknownCondition)`（无损 JSON 往返，启用时 fail-closed 返回 `matcher.condition_unsupported`）；新增 `Condition::AudioTag { tag: AudioTagField, value: String, case_sensitive: bool }`（`Title`/`Artist`/`Album`/`Year`/`Genre`/`Track`）。
  3. **A-1 `PlanOutput` & A-2 12 种 M2 `ActionSpec` 建模**：
     - 扩展 `ActionSpec` 新增 12 种 M2 本地动作：`Encrypt`（`destination`, `secret_ref`, `delete_source: bool`, `conflict_policy`, `on_error`）、`Decrypt`（`destination`, `secret_ref`, `delete_source: bool`, `conflict_policy`, `on_error`）、`Split`（`destination_dir`, `chunk_bytes: u64`, `delete_source: bool`, `conflict_policy`, `on_error`）、`Join`（`destination`, `delete_parts: bool`, `conflict_policy`, `on_error`）、`CreateShortcut`（`destination`, `arguments`, `description`, `conflict_policy`, `on_error`）、`CopyToClipboard`（`mode: ClipboardMode`, `on_error`）、`ChangeProperties`（`read_only: Option<bool>`, `hidden: Option<bool>`, `modified_unix_seconds: Option<i64>`, `on_error`）、`Print`（`on_error`）、`OpenWith`（`executable: String`, `arguments: Vec<String>`, `on_error`）、`CreateList`（`destination`, `format: ListFormat`, `conflict_policy`, `on_error`）、`CreatePlaylist`（`destination`, `format: PlaylistFormat`, `conflict_policy`, `on_error`）、`CreateGallery`（`destination`, `title`, `conflict_policy`, `on_error`）；严禁明文密码字段，`secret_ref` 必须通过严格字符集校验；
     - 为 `PlanStep` 补齐 `pub output: PlanOutput`（`LocalFile(String)` / `LocalMulti(Vec<String>)` / `BatchAggregate(String)` / `SideEffectOnly` / `RemoteTarget(String)`），保持 `to: Option<String>` 完全向后兼容；
     - `Template` 扩展支持 `{id3:title|artist|album|year|genre|track}` 与 `{exif:make|model|date}` 占位符解析、校验与安全展开；
     - 更新 `legacy_import.rs` 对旧版 M2 动作的迁移映射（`Print`/`OpenWith` 标高危默认禁用；旧版 RC4 `Encrypt`/`Decrypt` 显式拒绝迁移并给出安全告警）。
  4. **桌面后端基础收口（A-6 / P3-3）**：提炼共享 `apps/desktop/src-tauri/src/atomic_io.rs`（PID + 原子序号 + 重解析点防线 + `MoveFileExW`）替代 5 处重复原子写封装；在历史列表行 `Row` 增加后端权威 `undo_state` 枚举字段（为前端消除重复判定铺路）。
- **验证**：先执行一次 `cargo fetch` 缓存 3 个新 crate，随后 `cargo fmt --all -- --check`、`cargo test --offline --locked --workspace -j 2`、工作区与桌面三特性严格 Clippy（`-D warnings`）、`pnpm --dir apps/desktop test` 全绿。

### S5-02：惰性有界扩展元数据提取器（PDF / Office / Audio ID3，吸收 A-4）
- **文件**：`crates/hajimi-core/src/matcher/{mod.rs,metadata.rs,extractors.rs,evaluator.rs}`、`crates/hajimi-core/src/watcher/scheduler.rs`、`crates/hajimi-core/tests/{matcher_metadata_tests.rs,watch_scheduler_tests.rs}`。
- **职责**：
  1. 建立统一的惰性有界 `MetadataExtractor` 抽象，所有文件 I/O 严格经由 `FsPlatform`（`FILE_FLAG_OPEN_REPARSE_POINT` + 不水合云占位符 + 硬上限），杜绝 `std::fs` 旁路。
  2. **Office 正文提取（`.docx` / `.xlsx` / `.pptx`）**：基于已锁定 `zip` + `quick-xml`，按扩展名与 ZIP 魔数预检后仅提取文档正文 XML（`word/document.xml`、`xl/sharedStrings.xml`+`xl/worksheets/sheet*.xml`、`ppt/slides/slide*.xml`），强制限制归档大小 `<= 32 MiB`、单 XML 条目 `<= 8 MiB`、膨胀比 `<= 100`、总提取文本 `<= 1 MiB`；防范 XML 实体扩展与 ZIP 炸弹。
  3. **PDF 文本提取（`.pdf`）**：纯 Rust 有界解析器（基于已有 `flate2` 解压 `FlateDecode` 流，零新增依赖），支持标准文本对象 `BT...ET` 中的 `Tj`/`TJ`/`'`/`"` 字符串及基础 `CMap`/UTF-16BE 文本提取，强制限制文件头/对象扫描 `<= 16 MiB`、单流解压 `<= 4 MiB`、膨胀比 `<= 100`、总文本 `<= 1 MiB` 与递归深度上限。
  4. **Audio ID3 标签提取（`.mp3`）**：纯 Rust 零依赖有界解析器，支持 ID3v2.2 / v2.3 / v2.4（synchsafe 长度校验、扩展头跳过、Latin-1 / UTF-16 BOM / UTF-8 解码，头上限 `<= 256 KiB`）与尾部 128 字节 ID3v1 回退，提取 `title`/`artist`/`album`/`year`/`genre`/`track`。
  5. **规则评估与模板打通**：`Condition::TextContains` 自动惰性调度纯文本/PDF/Office 提取器；`Condition::AudioTag` 调度 ID3 提取器；`TemplateContext` 与监控调度器按需惰性填充 `{id3:*}` 与 `{exif:*}`（绝不对未引用这些字段的规则产生任何内容 I/O）。
- **验证**：覆盖正常 `.docx`/`.xlsx`/`.pptx`、纯文本/FlateDecode `.pdf`、ID3v1/v2.3/v2.4 `.mp3`、损坏文件与高膨胀比 Office/PDF 炸弹的对抗单测；确认非匹配文件零额外读取；`cargo test --offline --locked -p hajimi-core` 与严格 Clippy 通过。

### S5-03：现代 AEAD 文件加解密与二进制安全 Split / Join 引擎
- **文件**：`crates/hajimi-core/src/{lib.rs,crypto.rs,split_join.rs}`、`crates/hajimi-core/tests/{crypto_tests.rs,split_join_tests.rs}`、`locales/{zh-CN,en-US}.json`。
- **职责**：
  1. **`crypto.rs` 现代认证加密（`XChaCha20-Poly1305` + `Argon2id`）**：
     - 定义明确的自描述二进制封装格式（固定魔数 `HJENC\x01` + KDF 参数 `m/t/p` + 16 字节随机 salt + 24 字节随机 base nonce + 分块大小 `64 KiB`）；
     - 派生 32 字节密钥后使用 `Zeroizing` 托管内存；每块以 `base_nonce XOR chunk_index` + AAD（header + chunk_index + `is_final` 标志）进行 AEAD 认证加密/解密，防块重排、中间截断与尾部拼接攻击；
     - 严格通过 `FsPlatform` 临时文件写入 → 校验回读 header/完整性 → 原子提交；`delete_source = true` 仅在目标原子提交成功且校验通过后才允许执行，任意失败绝不触碰源文件且自动清理本次临时产物；
     - 显式拒绝旧版 `.fcrt` / 未知魔数 / 错误口令 / 任意 1 比特篡改。
  2. **`split_join.rs` 二进制安全分卷与合并**：
     - `Split`：按配置分卷大小（强制安全上下限如 `>= 4 KiB`、分卷数 `<= 10,000`）流式切分为 `{stem}.part0001`..`{stem}.partNNNN` 并生成带逐卷 SHA-256 与整文件 SHA-256 的 JSON 清单 `{filename}.hajimi.parts.json`；全部写入临时名校验后统一提交，失败自动清理本次新建临时文件且保留源；
     - `Join`：优先从 `.hajimi.parts.json` 清单（或连续 `.part0001` 序列）校验全部卷存在、无路径穿越与逐卷哈希后流式重组至临时文件，比对整文件 SHA-256 通过后原子提交；`delete_parts = true` 仅在目标提交成功后才回收分卷与清单。
- **验证**：覆盖空文件、单字节、多块（> 256 KiB）加解密 roundtrip、错口令/篡改 1 字节/截断末块拒绝、旧 `.fcrt` 拒绝、Split/Join 字节级一致、缺卷/改卷/中途故障注入不删源测试；`cargo test --offline --locked -p hajimi-core` 与严格 Clippy 通过。

### S5-04：M2 平台适配层（5 个系统动作 Provider）与安全实现
- **文件**：`crates/hajimi-platform/{Cargo.toml,src/lib.rs,src/mock.rs,src/windows_actions.rs,tests/windows_actions_tests.rs}`。
- **职责**：
  1. 在 `crates/hajimi-platform/src/lib.rs` 定义 5 个清晰解耦的 trait（吸收 A-6）及统一 `PlatformOperation` 错误码：
     - `ShortcutProvider`（创建 `.lnk`，防重解析点、遵守冲突策略不覆盖异源文件）
     - `ClipboardProvider`（写入文本/路径 `CF_UNICODETEXT` 或文件列表 `CF_HDROP`）
     - `FilePropertiesProvider`（更新 `ReadOnly`/`Hidden` 属性与可选 `modified` 时间戳，拒绝重解析点）
     - `PrintProvider`（调用 OS 默认打印，拒绝可执行/脚本扩展名、目录与重解析点）
     - `OpenWithProvider`（以受控绝对本地 `.exe` + 显式参数数组直接启动进程，严禁 `cmd.exe`/shell 解释器注入、严禁 UNC/重解析点）
  2. 在 `crates/hajimi-platform/src/mock.rs` 实现 5 个 trait 的完整可观测、可故障注入 Mock。
  3. 在 `crates/hajimi-platform/src/windows_actions.rs` 实现 Windows 原生 COM/Win32 适配（COM `IShellLinkW`、`OpenClipboard`/`SetClipboardData` RAII、`SetFileAttributesW`/`SetFileTime`、`ShellExecuteExW("print")`、`CreateProcessW` 带安全命令行引号转义）。
- **验证**：`MockPlatform` 故障注入测试 + Windows 隔离目录实测（`.lnk` 创建与回读、文件属性修改/恢复、剪贴板 UTF-16 文本 roundtrip、`OpenWith` 参数引号转义与 UNC/非 `.exe` 拒绝、`Print` 可执行文件拒绝）；`cargo test --offline --locked -p hajimi-platform` 与严格 Clippy 通过。

### S5-05：汇总输出动作（List / Playlist / Gallery）与 `Planner` / `Executor` / `CLI` 12 动作全量贯通
- **文件**：`crates/hajimi-core/src/{lib.rs,summary_out.rs,planner.rs,executor.rs,undo.rs,ledger.rs}`、`crates/hajimi-core/tests/*`、`crates/hajimi-cli/src/{run.rs,output.rs}`、`crates/hajimi-cli/tests/*`、`locales/{zh-CN,en-US}.json`。
- **职责**：
  1. **`summary_out.rs` 汇总输出引擎**：
     - `CreateList`：支持 `Txt`、`Csv`（RFC 4180 转义 + 防 CSV 公式注入 `=`/`+`/`-`/`@` 前置保护）、`Json`、`Markdown`、`Html`（严格实体转义）；
     - `CreatePlaylist`：支持 `M3u8`（UTF-8 `#EXTM3U` + `#EXTINF` 元数据）与 `Pls`；
     - `CreateGallery`：生成 100% 离线自包含静态 HTML 图库（严格 HTML/属性/URL 转义、零 `<script>`、零外部 CDN/资源链接、仅允许安全相对路径或 `file:///` 编码路径），所有输出均经临时文件原子提交。
  2. **`Planner` + `Executor` + `Undo` + `Ledger` 完整贯通**：
     - 完整支持全部 12 种 M2 动作的计划预览（含 `PlanOutput` 精确展示 1→N / N→1 / 无路径副作用）与执行前二次校验；
     - 风险门禁：`OpenWith`（`risk.external_script`）、`Print`（`risk.print_action`）、以及带 `delete_source: true` / `delete_parts: true` / `Overwrite` 的动作强制标为高危（预览默认不勾选、需二次确认、`Auto` 监控一律转 `Review`）；
     - 扩展 `Executor` 通过可选注入的 `M2Services`（或 `PlatformServices` 扩展 trait，保持已有 M1 调用点兼容）执行 `SecretStore` 与 5 个平台动作；SQLite 账本与评审记录永不存明文密钥（仅存 `secret_ref`）；
     - `undo.rs` 明确标记 12 种 M2 动作均不支持应用内撤销并返回准确本地化原因 key（与设计文档 §6.3 一致），绝不制造虚假安全感。
  3. **`hajimi-cli` 对齐**：支持校验、dry-run 预览与 `--apply` 执行全部 12 种 M2 动作（含正确接入 `WindowsPlatform` 凭据库与 5 个系统动作 provider）。
- **验证**：覆盖 12 种动作的 Planner/Executor/Undo/CLI 端到端单测与故障注入测试（含 CSV 注入防护、HTML XSS 转义、高危 `Auto -> Review` 拦截、密钥缺失报错不泄密）；`cargo test --offline --locked --workspace -j 2` 与严格 Clippy 通过。

### S5-06：HTTPS + Ed25519 签名安全更新模块（零自动外联）
- **文件**：`crates/hajimi-core/src/{lib.rs,updater.rs}`、`crates/hajimi-core/tests/updater_tests.rs`、`crates/hajimi-platform/src/{lib.rs,mock.rs,windows_http.rs}`、`crates/hajimi-platform/tests/windows_http_tests.rs`、`locales/{zh-CN,en-US}.json`。
- **职责**：
  1. **`updater.rs` 签名与清单校验核心**：
     - 定义版本化更新清单 `UpdateManifest`（`schema_version`, `version`, `published_at`, `installer_url`, `installer_sha256`, `portable_url`, `portable_sha256`, `notes_url`）与分离签名包装 `SignedUpdateEnvelope`（`manifest_json`, `signature_base64`）；
     - 使用 `ed25519-dalek` 对原始 `manifest_json` 字节执行内置公钥签名校验（支持测试注入公钥）；强制所有 URL 必须为合法 `https://`（拒绝 `http://`、`file://`、内网/非法主机）；语义版本号严格比较（拒绝降级与重复版本）；
     - 制品下载至统一隔离临时目录并强制核对 SHA-256（大小上限 `<= 256 MiB`），校验不通过立即删除临时文件。
  2. **安装版 vs 便携版安全分流**：
     - 便携版（`Mode::Portable`）：仅返回已验签的新版本信息、校验和与安全下载链接，**绝不下载自替换 EXE**；
     - 安装版（`Mode::Installed`）：验签 + 下载 + SHA-256 核验全部通过后返回已验证本地临时安装器路径，仅在用户显式二次确认下由桌面端移交执行。
  3. **`windows_http.rs` 原生 WinHTTP HTTPS 传输**：
     - 定义 `HttpsClient` trait（`get_bytes_bounded`、`download_to_file_bounded`）+ `MockHttpsClient`；
     - Windows 实现采用系统原生 WinHTTP（`WINHTTP_FLAG_SECURE`、仅允许 TLS 1.2+、强制开启证书吊销/主机校验、禁止 HTTPS→HTTP 重定向降级、自动支持系统代理、显式连接与读取超时）；离线 CI 不发起真实外网请求。
- **验证**：覆盖有效 Ed25519 签名通过、伪造/篡改 1 字节签名拒绝、HTTP 明文 URL 拒绝、版本降级拒绝、SHA-256 不匹配清理临时文件、便携版禁止自替换等完整单测；`cargo test --offline --locked --workspace -j 2` 与严格 Clippy 通过。

### S5-07：桌面端 M2 完整 UI 集成、凭据引用管理、事件同步与手动更新面板
- **文件**：`apps/desktop/src-tauri/src/{commands.rs,commands/operations.rs,commands/profiles.rs,lifecycle.rs,main.rs,updater_cmd.rs}`、`apps/desktop/index.html`、`apps/desktop/src/{main.ts,style.css,api/*,views/*}`、`locales/{zh-CN,en-US}.json`。
- **职责**：
  1. **后端命令、凭据管理与事件同步（A-5 / A-6 / 6.1）**：
     - 接入全部 12 种 M2 动作到桌面 `Host` 规划/审批/执行链路（异步命令 + `spawn_blocking`，不阻塞 UI 线程）；
     - 新增凭据管理 Tauri 异步命令（`has_secret_ref` / `set_secret_ref` / `delete_secret_ref`，严禁提供向 WebView 返回明文密码的命令！）；
     - 新增手动检查更新异步命令（`check_for_updates` / `download_verified_installer` / `launch_verified_installer`，仅用户手动点击触发，零启动自动联网）；
     - 后端状态变更（Profile 切换/备份恢复/Ctrl+拖放加监控/待审变更）推送统一 `host-state-changed` 事件，设置窗自动刷新保持单一真相源；前端 `HistoryView` 直接使用后端权威 `undo_state` 字段删除重复的 6 分支撤销判定代码。
  2. **极简高效的 M2 前端界面（零重型框架、严守 CSP）**：
     - 规则表单（4 字段极速表单 + 折叠高级区）支持选择与配置全部 12 种 M2 动作（加密/解密带「设置密钥…」安全弹窗且永不回显密码、Split/Join 分卷配置、OpenWith 原生选择 `.exe` 与高危提示、List/Playlist/Gallery 格式与目标、Clipboard/Properties/Shortcut/Print）；
     - 高级条件区支持 `AudioTag` 条件与 PDF/Office 文档正文说明；占位符下拉菜单开放 `{id3:*}` 与 `{exif:*}` 真实有效占位符；
     - 审批预览窗清晰展示 `PlanOutput`（多输出/批汇总/无路径副作用）与 `OpenWith`/`Print` 高危醒目警示；
     - 偏好设置新增「检查更新」卡片（显示版本、便携/安装模式、手动检查按钮、验签与校验结果）；
     - 同步更新 `locales/zh-CN.json` 与 `locales/en-US.json`（100% 键与占位符一致）。
- **验证**：`pnpm --dir apps/desktop test`（新增 M2 规则表单/预览/更新卡片/凭据 UI/后端 `undo_state` 单测）、`pnpm --dir apps/desktop build`、`cargo test --offline --locked -p hajimi-desktop`、三特性严格 Clippy、`cargo fmt --all -- --check`、零 CSP/XSS 静态扫描通过。

### S5-08：Stage 5 (M2) 整阶段回归、双 Release 探针与 M2 里程碑归档
- **文件**：`docs/handoffs/S5-08.md`、`docs/handoffs/evidence/S5-08/*`、`docs/handoffs/stage-05-summary.md`。
- **职责**：
  1. 在 `$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'` 下串行跑通全量离线 CI 与两套完整 Release 探针：
     - `pwsh -NoProfile -File apps/desktop/scripts/windows-ci.ps1`
     - `pwsh -NoProfile -File apps/desktop/scripts/s404-probe.ps1`
     - `pwsh -NoProfile -File apps/desktop/scripts/s403-probe.ps1`
  2. 逐点复算 60 点整树内存（偏差 0，托盘/隐藏 `< 20 MB`、浮窗可见 `≤ 60 MB` Private Bytes，stderr 0 字节，退出 5 秒零残留），核验 M2 全部 12 种动作、3 类扩展元数据、签名更新与架构演进（A-1~A-6）闭环。
  3. 归档完整证据至 `docs/handoffs/evidence/S5-08/`，提交 `docs/handoffs/stage-05-summary.md` 交回项目主会话独立终验（合入 `main` 并打标签 `stage-05-done` / `v0.2.0-m2`）。
- **验证**：全部脚本退出码 `0`、`Cargo.lock` 稳定、`git status` 干净，M0 内存与安全红线 100% 达标。
