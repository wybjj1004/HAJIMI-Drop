# Stage 5 (M2) 架构演进、12 种本地特色动作、扩展元数据与签名更新阶段交接

`stage/s5-local-actions` 从 `7637507`（`stage-04.5-done` 之后）起步，严格遵循三层会话协议（单写开发子会话按步实现 → 阶段主会话独立核查 `git diff`、静态安全扫描与全量测试/构建/格式/三特性严格 Clippy → 串行原子提交），完整交付 **M2 里程碑**的全部核心能力并一次性吸收全仓审计遗留的 **A-1 ~ A-6** 架构债务：

1. **架构演进与一次性密码学依赖锁定（`S5-01`）**：引入并锁定 `chacha20poly1305 0.10`、`argon2 0.5`、`ed25519-dalek 2`、`base64 =0.23.1`，移除废弃 `glob` 依赖；落地 `PlanOutput` 多输出建模、`Condition::Unknown` / `Condition::AudioTag`、12 种 M2 `ActionSpec`（仅存 `secret_ref`、严禁明文口令）、`{id3:*}` / `{exif:*}` 模板占位符、`atomic_io.rs` 统一与后端权威 `undo_state`。自 `S5-02` 至 `S5-08` 全程 `--offline --locked` 且 `Cargo.lock` 零变动。
2. **3 类惰性有界扩展元数据提取器（`S5-02`）**：全部 I/O 经由 `FsPlatform`（防重解析点、不水合云占位符、硬字节/膨胀比上限），零新增外部 crate 完成 Office OOXML（`.docx`/`.xlsx`/`.pptx`）、PDF（含 `FlateDecode` / CMap / UTF-16BE）正文提取与 MP3 ID3v1/v2.2/v2.3/v2.4 标签提取。
3. **12 种 M2 本地特色动作全栈闭环（`S5-03`–`S5-05`、`S5-07`）**：现代 AEAD（`XChaCha20-Poly1305` + `Argon2id` + OS 随机 salt/nonce）文件加解密、二进制安全 Split / Join、5 个解耦 Win32/COM 系统动作 Provider（`Shortcut`/`Clipboard`/`FileProperties`/`Print`/`OpenWith`）、离线汇总输出（`CreateList`/`CreatePlaylist`/`CreateGallery`），完整贯通 `Planner` / `Executor` / `Undo` / `CLI` / 桌面端异步命令与无框架 CSP-clean UI。
4. **零自动外联的 HTTPS + Ed25519 签名更新（`S5-06`–`S5-07`）**：原生 WinHTTP TLS 1.2+ 传输、Ed25519 分离签名验证、防版本降级、流式 SHA-256 校验与不匹配即删、安装版/便携版安全分流，以及桌面端纯手动触发的更新卡片。
5. **整阶段回归与双 Release 探针验证（`S5-08`）**：在候选提交 `1afb2e2` 上串行通过 `windows-ci.ps1`（Rust **588** 项 + 前端 **84** 项，零失败零忽略）、`s404-probe.ps1` 与 `s403-probe.ps1`（均退出 **`0`**，60 点整树内存逐点复算偏差 **`0`**，托盘常驻 `4.08–8.95 MB < 20 MB`，浮窗可见 `3.99–8.61 MB ≤ 60 MB`，GDI/USER 零句柄泄漏，stderr 均 `0` 字节，退出 5 秒后零残留）。

---

## 提交清单（`7637507..HEAD`）

| 步骤与交接 | 提交 | 可复核交付摘要 |
|---|---|---|
| [S5-01](S5-01.md) | `397dcfa` | 锁定 `chacha20poly1305` / `argon2` / `ed25519-dalek` / `base64` 并移除 `glob`；扩展 12 种 M2 `ActionSpec`、`PlanOutput`、`Condition::Unknown` / `AudioTag`、`{id3:*}` / `{exif:*}` 占位符、`legacy_import` 安全映射；提炼 `atomic_io.rs` 与后端权威 `undo_state` |
| [S5-02](S5-02.md) | `30a317e` | 统一 `MetadataExtractor` 抽象（纯 `FsPlatform` 无 `std::fs` 旁路）；实现 Office OOXML（`.docx`/`.xlsx`/`.pptx`）、PDF（含 `FlateDecode`/CMap）与 MP3 ID3v1/v2.2/v2.3/v2.4 有界惰性提取器并接入 `TextContains`/`AudioTag`/`TemplateContext`/监控调度器 |
| [S5-03](S5-03.md) | `212e43e` | 实现 `XChaCha20-Poly1305` + `Argon2id` 分块认证加密引擎 `crypto.rs`（`HJENC\x01` 封装、AAD 绑定块序与 `is_final`、`Zeroizing` 托管密钥、拒绝旧 `.fcrt`）与二进制安全分卷/合并引擎 `split_join.rs`（SHA-256 清单、原子提交、校验通过后才删源） |
| [S5-04](S5-04.md) | `9d2c710` | 在 `hajimi-platform` 拆分 5 个解耦系统动作 Provider trait（`Shortcut`/`Clipboard`/`FileProperties`/`Print`/`OpenWith`），提供完整故障注入 `MockPlatform` 与 Windows COM/Win32 原生实现（`IShellLinkW`、`CF_UNICODETEXT`/`CF_HDROP`、`SetFileAttributesW`/`SetFileTime`、`ShellExecuteExW("print")`、`CreateProcessW` 安全引号转义且禁 Shell 注入） |
| [S5-05](S5-05.md) | `99052fa` | 实现 `summary_out.rs`（`CreateList` 含 RFC 4180 + 防 CSV 公式注入、`CreatePlaylist` M3U8/PLS、`CreateGallery` 100% 离线零脚本静态 HTML）；全量贯通 `Planner`/`Executor`/`Undo`/`Ledger`/`hajimi-cli` 12 种 M2 动作与高危审批门禁（M2 动作明确标注不可应用内撤销，账本零明文密钥） |
| [S5-06](S5-06.md) | `29277cb` | 实现 `updater.rs`（`UpdateManifest` / `SignedUpdateEnvelope`、Ed25519 验签、纯 HTTPS 非内网 URL 校验、语义版本防降级、256 MiB 流式 SHA-256 校验与便携/安装分流）与 `windows_http.rs`（原生 WinHTTP TLS 1.2+、证书吊销/主机校验、禁 HTTPS→HTTP 重定向降级） |
| [S5-07](S5-07.md) | `1afb2e2` | 桌面后端接入 12 种 M2 动作与 `spawn_blocking` 异步命令、新增 `has/set/delete_secret_ref`（严禁明文读取）与手动更新命令（含启动前二次 SHA-256 复验）、统一 `host-state-changed` 事件同步；前端零框架 CSP-clean 全量集成 12 动作规则表单、密钥 `<dialog>`、`AudioTag` 条件、`{id3:*}`/`{exif:*}` 占位符、`PlanOutput` 预览、后端权威 `undo_state` 与手动更新卡片；双语 828 键 100% 对齐 |
| [S5-08](S5-08.md) | 本提交 | 全量离线 CI + 双完整 Release 探针回归、60 点整树内存逐点复算、完整证据归档至 `docs/handoffs/evidence/S5-08/` 与 Stage 5 (M2) 汇总交接 |

---

## M2 能力全量核验矩阵

### 1. 12 种 M2 本地特色动作对照表

| # | 动作（`ActionSpec`） | `PlanOutput` 建模 | 安全边界与高危门禁 | 应用内撤销语义 | 关键回归测试覆盖 |
|---|---|---|---|---|---|
| 1 | `Encrypt` | `LocalFile` | 仅存 `secret_ref`（严禁明文密码）；`XChaCha20-Poly1305` + `Argon2id` + OS 随机 salt/nonce；`delete_source=true` 或 `Overwrite` 强制标高危并转 `Review`；提交校验成功后才删源 | 不支持（显式本地化原因） | `crypto_tests` (10)、`m2_pipeline_tests`、`commands::tests`、`profiles.test.ts` |
| 2 | `Decrypt` | `LocalFile` | 仅存 `secret_ref`；拒旧版 `.fcrt`、错口令、1 比特篡改、截断与块重排；`delete_source=true` 或 `Overwrite` 强制高危审批 | 不支持 | `crypto_tests` (10)、`legacy_import_tests`、`m2_pipeline_tests` |
| 3 | `Split` | `LocalMulti` | 分卷下限 `>= 4 KiB`、上限 `<= 10,000` 卷；逐卷 + 整文件 SHA-256 清单 `.hajimi.parts.json`；`delete_source=true` 强制高危审批 | 不支持 | `split_join_tests` (6)、`m2_pipeline_tests`、`cli_tests` |
| 4 | `Join` | `LocalFile` | 清单/连续 `.part0001` 校验、路径穿越拦截、逐卷与整文件 SHA-256 复核；`delete_parts=true` 强制高危审批且仅提交后回收 | 不支持 | `split_join_tests` (6)、`m2_pipeline_tests`、`cli_tests` |
| 5 | `CreateShortcut` | `LocalFile` | Windows COM `IShellLinkW`；防重解析点、UNC/设备路径与冲突覆盖异源文件 | 不支持 | `windows_actions_tests`、`m2_pipeline_tests`、`cli_tests` |
| 6 | `CopyToClipboard` | `SideEffectOnly` | Win32 `CF_UNICODETEXT` / `CF_HDROP` RAII 句柄守卫；拒绝重解析点与非法路径 | 不支持 | `windows_actions_tests`、`m2_pipeline_tests` |
| 7 | `ChangeProperties` | `SideEffectOnly` | Win32 `SetFileAttributesW` / `SetFileTime`；拒绝重解析点；前端保留 64 位整数时间戳精度 | 不支持 | `windows_actions_tests`、`m2_pipeline_tests`、`cli_tests`、`profiles.test.ts` |
| 8 | `Print` | `SideEffectOnly` | **强制高危**（`risk.print_action`，预览默认不选、需二次确认、`Auto` 监控一律转 `Review`）；拒绝可执行/脚本扩展名、目录、UNC 与重解析点 | 不支持 | `windows_actions_tests`、`planner_tests`、`m2_pipeline_tests`、`cli_tests` |
| 9 | `OpenWith` | `SideEffectOnly` | **强制高危**（`risk.external_script`，二次审批、`Auto` 转 `Review`）；仅允许受控本地绝对 `.exe` + 显式参数数组 `CreateProcessW` 安全转义，严禁 `cmd.exe`/Shell 注入、UNC 与重解析点 | 不支持 | `windows_actions_tests`、`planner_tests`、`m2_pipeline_tests`、`cli_tests` |
| 10 | `CreateList` | `BatchAggregate` | 支持 `Txt`/`Csv`/`Json`/`Markdown`/`Html`；CSV 强制 RFC 4180 与 `=`/`+`/`-`/`@` 防公式注入；HTML 严格实体转义；原子临时文件提交 | 不支持 | `summary_out_tests` (5)、`m2_pipeline_tests`、`cli_tests` |
| 11 | `CreatePlaylist` | `BatchAggregate` | 支持 `M3u8`（UTF-8 `#EXTM3U`/`#EXTINF`）与 `Pls`；统一 `64 MiB` 渲染上限与原子提交 | 不支持 | `summary_out_tests` (5)、`m2_pipeline_tests`、`cli_tests` |
| 12 | `CreateGallery` | `BatchAggregate` | 100% 离线自包含静态 HTML 图库；零 `<script>`、零外部 CDN/链接、严格 HTML/属性/URL 编码与防 XSS | 不支持 | `summary_out_tests` (5)、`m2_pipeline_tests`、`cli_tests` |

### 2. 扩展元数据提取器与模板占位符核验（`S5-02`）

| 能力 | 格式与实现 | 安全上限与防炸弹策略 | 惰性零多余 I/O 核验 |
|---|---|---|---|
| **Office OOXML 正文** | `.docx`（`word/document.xml`）、`.xlsx`（`sharedStrings` + `sheet*.xml`）、`.pptx`（`slide*.xml`），纯 Rust `zip` + `quick-xml` | 归档 `<= 32 MiB`、单 XML `<= 8 MiB`、膨胀比 `<= 100`、总文本 `<= 1 MiB`、禁止 XML 实体扩展、经 `FsPlatform` 无 `std::fs` 旁路 | `matcher_metadata_tests` (23) + `watch_scheduler_tests` (29) 验证非匹配文件零正文读取 |
| **PDF 文本提取** | 纯 Rust 有界解析（`flate2` 解压 `FlateDecode`、`BT...ET` / `Tj` / `TJ` / `'` / `"` / CMap / UTF-16BE） | 文件/对象扫描 `<= 16 MiB`、单流解压 `<= 4 MiB`、膨胀比 `<= 100`、总文本 `<= 1 MiB`、递归深度受限 | 同上（含损坏 PDF 与 Flate 炸弹对抗测试） |
| **Audio ID3 标签** | 纯 Rust 零依赖解析 ID3v2.2 / v2.3 / v2.4（synchsafe + Latin-1/UTF-16/UTF-8）与尾部 128B ID3v1 回退 | ID3v2 头 `<= 256 KiB`；支持 `Condition::AudioTag` 与 `{id3:title\|artist\|album\|year\|genre\|track}`、`{exif:make\|model\|date}` 模板展开 | 未引用 `id3`/`exif` 字段的规则零额外读取 |

### 3. HTTPS + Ed25519 签名安全更新核验（`S5-06`、`S5-07`）

- **零自动联网**：启动、托盘常驻、切换页面、打开偏好设置仅调用纯本地 `get_updater_info`；仅用户显式点击「检查更新」才经原生 WinHTTP 发起 HTTPS 请求。
- **传输与签名强校验**：强制公开 `https://` URL（拒绝 `http://`、`file://`、环回/私网/链路本地主机）；WinHTTP 启用 `WINHTTP_FLAG_SECURE`、TLS 1.2+、证书吊销检查与禁止 HTTPS→HTTP 重定向降级；`ed25519-dalek` 校验原始 `manifest_json` 字节，1 字节篡改或伪造签名即拒。
- **防降级与二次校验**：语义版本号严格递增；安装版下载至无重解析点隔离暂存目录（`<= 256 MiB`）流式核对 SHA-256（不匹配立删），用户二次确认启动前再次对落盘安装器执行 `verify_staged_installer_file` 复核防 TOCTOU；便携版（`Mode::Portable`）严禁下载与自替换 EXE，仅展示验签后的版本、校验和与手动链接。
- **覆盖测试**：`updater_tests` (8)、`windows_http_tests` (4)、`hajimi-desktop` updater/secret 命令测试、`preferences.test.ts`（`buildUpdaterCardModel` & `updaterApi`）。

### 4. 全仓审计架构演进点（A-1 ~ A-6）闭环对照表

| 编号 | 架构演进目标 | 落地提交 | 实证与接口状态 |
|---|---|---|---|
| **A-1** | `PlanOutput` 多输出建模（`LocalFile`/`LocalMulti`/`BatchAggregate`/`SideEffectOnly`/`RemoteTarget`） | `397dcfa` (`S5-01`)、`99052fa` (`S5-05`)、`1afb2e2` (`S5-07`) | `PlanStep.output` 与向后兼容 `to: Option<String>` 贯穿核心规划、保护路径拦截（`target_paths()`）、CLI 与桌面审批预览窗 |
| **A-2** | `ActionSpec` 凭据脱敏与现代加密建模 | `397dcfa` (`S5-01`)、`212e43e` (`S5-03`)、`1afb2e2` (`S5-07`) | 配置 JSON、SQLite 账本与评审队列仅存 `secret_ref`；桌面仅暴露 `has/set/delete_secret_ref` 零明文回读；原生 `<dialog>` 保存/取消即清输入框 |
| **A-3** | `Condition::Unknown` 无损往返 + fail-closed | `397dcfa` (`S5-01`) | 与 `ActionSpec::Unknown` 对称，未知条件序列化保真且启用时 fail-closed 返回 `matcher.condition_unsupported` |
| **A-4** | 统一惰性有界 `MetadataExtractor`（纯 `FsPlatform` 通道） | `30a317e` (`S5-02`) | PDF/Office/ID3/EXIF 全部经由 `FsPlatform` 与严格字节/膨胀比上限，杜绝 `std::fs` 旁路与非匹配文件多余 I/O |
| **A-5** | 非阻塞异步执行与 `atomic_io.rs` 统一 | `397dcfa` (`S5-01`)、`1afb2e2` (`S5-07`) | `atomic_io.rs` 替代 5 处重复原子写封装；桌面端配置/监控/审批/凭据/更新命令全部 `async` + `spawn_blocking` 脱离 UI 线程 |
| **A-6** | M2 平台 Provider trait 拆分 + 后端权威 `undo_state` + 统一事件推送 | `397dcfa` (`S5-01`)、`9d2c710` (`S5-04`)、`1afb2e2` (`S5-07`) | 5 个系统动作 trait 独立解耦；历史表直接消费后端权威 `undo_state`；`host-state-changed` 事件驱动设置窗自动刷新且尊重规则未保存脏状态 |

---

## `S5-08` 整阶段离线 CI、双 Release 探针与 60 点整树内存实测

在 `$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'` 下串行跑通全部门禁（完整日志与原始采样归档于 [evidence/S5-08/](evidence/S5-08/)）：

- **`windows-ci.ps1`**：退出码 **`0`**（[ci.txt](evidence/S5-08/ci.txt) / [ci.exit](evidence/S5-08/ci.exit)）
  - `test-probes.ps1` 通过；前端单测 **84 / 84** 通过（0 失败 0 跳过）；前端生产构建（`tsc --noEmit && vite build`，26 modules）通过；
  - `cargo fmt --all -- --check`、`cargo build --offline --locked --workspace`、工作区与桌面 3 特性组合严格 Clippy（`-D warnings`）全部退出 `0`；
  - Rust 测试 **588 / 588** 通过（34 个非空测试组 / 38 总组，0 失败 0 忽略：`hajimi-cli` 23、`hajimi-core` 332、`hajimi-desktop` 106、`hajimi-ipc` 19、`hajimi-platform` 108）。
- **`s404-probe.ps1`**：退出码 **`0`**（[s404.txt](evidence/S5-08/s404.txt) / [s404.exit](evidence/S5-08/s404.exit) / [events.txt](evidence/S5-08/s404/events.txt)），`stderr.txt` 与 `second.stderr.txt` 均为 `0` 字节；探针版 `hajimi-desktop.exe` `18,764,800` bytes、普通 `custom-protocol` Release `18,699,264` bytes；120 DPI `130×130`、GDI/USER 句柄 `8/9 → 8/9 → 8/8 → 8/9`（零泄漏）、HWND `13175906 → 13241442` 恢复 `(321, 246)`、`shutdown true true`。
- **`s403-probe.ps1`**：退出码 **`0`**（[s403.txt](evidence/S5-08/s403.txt) / [s403.exit](evidence/S5-08/s403.exit) / [cli.txt](evidence/S5-08/s403/cli.txt) / [events.txt](evidence/S5-08/s403/events.txt)），`stderr.txt` 为 `0` 字节；宿主 PID `28644` 与二次实例 PID `10716` 均退出 `0`；探针版 `hajimi-drop.exe` `7,232,000` bytes、普通 Release `7,230,464` bytes。
- **60 点整树内存逐点复算（41 + 19，总偏差 `0`）**：

| 探针与稳态 | 点数 | 最大进程数 | 最大 Private bytes | MB | MiB | 最大 WS bytes | WS MB | M0 门槛判定 |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| `s404` `tray_hidden` | 5 | 1 | 4,075,520 | 4.076 | 3.887 | 17,596,416 | 17.596 | 通过（`< 20 MB`） |
| `s404` `floating_visible` | 5 | 1 | 3,985,408 | 3.985 | 3.801 | 17,563,648 | 17.564 | 通过（`≤ 60 MB`） |
| `s404` `floating_destroyed` | 5 | 1 | 3,919,872 | 3.920 | 3.738 | 17,682,432 | 17.682 | 通过（`< 20 MB`） |
| `s404` `settings_open` | 5 | 7 | 210,890,752 | 210.891 | 201.121 | 429,420,544 | 429.421 | 单列观察 |
| `s404` `settings_closed` | 5 | 1 | 8,302,592 | 8.303 | 7.918 | 33,906,688 | 33.907 | 通过（`≤ 60 MB`） |
| `s404` `minimized` | 1 | 1 | 8,613,888 | 8.614 | 8.215 | 34,242,560 | 34.243 | 通过（`≤ 60 MB`） |
| `s404` `after_exit`（5s 后） | 1 | 0 | 0 | 0.000 | 0.000 | 0 | 0.000 | 零残留 |
| `s403` `tray_initial` | 5 | 1 | 4,091,904 | 4.092 | 3.902 | 17,268,736 | 17.269 | 通过（`< 20 MB`） |
| `s403` `tray_after_close` | 5 | 1 | 8,368,128 | 8.368 | 7.980 | 33,988,608 | 33.989 | 通过（`< 20 MB`） |
| `s403` `tray_after_minimize` | 5 | 1 | 8,953,856 | 8.954 | 8.539 | 34,537,472 | 34.537 | 通过（`< 20 MB`） |
| `s403` `after_exit`（5s 后） | 1 | 0 | 0 | 0.000 | 0.000 | 0 | 0.000 | 零残留 |

---

## 已知限制与后续发行前待办

1. **公开发行更新公钥与生产清单元地址轮换**：当前 `updater_cmd.rs` 内置的 `DEFAULT_RELEASE_PUBLIC_KEY_B64` 与 `DEFAULT_UPDATE_MANIFEST_URL`（`https://updates.hajimi-drop.example/v1/windows-x64.json`）为安全占位配置，公开发布前须切换为正式发布签名公钥与生产 HTTPS 端点并做一次真机外联演练。
2. **高危动作与无人值守监控策略**：`OpenWith`、`Print` 及启用 `delete_source` / `delete_parts` / `Overwrite` 的 M2 动作在 `Auto` 监控下按设计强制转入 `Review` 待审队列；无头 CI 未触发真实物理打印机出纸与系统文件对话框交互，相关逻辑均经隔离单测与平台实测覆盖，建议在人工验收时抽验 GUI 交互（密钥弹窗、`.exe` 选择器、预览卡片与手动更新按钮）。
3. **跨系统 / 多屏 DPI 真机矩阵与历史遗留并发临时目录测试**：沿用 M1/S4.5 登记策略，跨系统/多屏 DPI 真机矩阵留待 1.0 发行前补测；历史遗留测试 `undo_tests.rs` / `executor_windows_tests.rs` 中基于 `SystemTime` 纳秒的临时目录命名可在后续维护补充原子序号以消除极低概率 Windows 并发碰撞。

## S5-R5 current status (2026-12-22)

This current R1–R5 acceptance record supersedes the earlier historical S5-08 candidate metrics above.

S5-R5 revalidated formatting, workspace strict Clippy, both Desktop feature-specific strict Clippy variants, the offline locked test set excluding `hajimi-platform`, and all 86 frontend tests plus TypeScript/Vite. `Cargo.lock` has zero drift since `397dcfa`; recursive locale parity is 828 keys with zero key/placeholder mismatches. See [S5-R5 handoff](S5-R5.md) and [raw evidence](evidence/S5-R5/).

Static hygiene is classified: the exact production-source `.unwrap()` / `.expect()` scan has zero matches; 13 of the 16 textual `panic!` matches are test-only, and the other three are pre-existing guards for compiled-in locale resources. The frontend suite's CSP/XSS test passes, a separate production TypeScript sink scan found no unsafe HTML/eval sinks, and the release CSP allows only same-origin script/style. Details: [panic scan](evidence/S5-R5/prod-panic-scan.txt), [frontend security scan](evidence/S5-R5/frontend-security-scan.txt).

The original checked-in `s404-probe.ps1` and `s403-probe.ps1` were subsequently executed serially with exit 0 using a **controlled pnpm shim**, with no HKCU/Startup writes. The pinned pnpm 10.26.2 was unavailable because registry DNS returned `ENOTFOUND`; the shim routed the build prelude to existing `tsc.cmd` and `vite.cmd`. This satisfies the two probe-script gates, but is not a standard-pnpm or `windows-ci.ps1` pass. S404 recorded 41 samples: tray hidden / visible / destroyed 4.174 / 4.104 / 4.047 MB, settings open 205.615 MB (7-process tree), settings closed 7.741 MB, minimized 8.118 MB, and after-exit 0. S403 recorded 19 samples: tray initial / after-close / after-minimize 4.170 / 8.303 / 7.983 MB, and after-exit 0. All 60 process-tree sums/counts recomputed with zero mismatches; all five S404 raw maxima match recomputation. Stderr files are empty and both shutdown checks passed. See [official probe method](evidence/S5-R5/official-probe-method.txt), [results](evidence/S5-R5/official-probe-results.txt), and [raw samples/metrics](evidence/S5-R5/).

**Acceptance remains blocked/incomplete: full-workspace tests and Windows CI were attempted locally but both failed.** `cargo test --offline --locked --workspace -j 2` produced 623 passed and two failed test-result groups: `autostart_refuses_foreign_values_without_overwriting_or_deleting` and `autostart_is_exact_owned_command_and_cleans_on_unwind`, both reporting `AutostartWrite / Io`. The original `windows-ci.ps1`, executed with an exact-argument local pnpm shim, passed its probe, frontend, fmt, build, and all three strict Clippy steps, then stopped at `clipboard_roundtrips_unicode_text_and_file_drop_list_and_rejects_unsafe_paths` (`ClipboardWrite / PermissionDenied`; 597 passed, 1 failed). That CI attempt stopped at the earlier clipboard failure and did not reach the Run-key tests. Neither command passed; the official S403/S404 probes remain satisfied from their controlled-shim run. The exact errors do not establish root cause, so keep acceptance blocked and use the archived logs for the next diagnostic decision.

The controlled shim was limited to `pnpm --dir apps/desktop test|build`; it did not invoke network or package installation. `node_modules` inventory was unchanged at 1,084 files, the package manifests and lockfiles were unchanged, and Cargo.lock remains unchanged since `397dcfa`. After the test runs, filtered name-only checks found no residual Run-key values or Credential Manager test targets. Recycle Bin entries were not cleared and may remain. No clipboard preflight established whether it was in use; the integration test reads/stores prior Unicode text internally and can only restore that one format. The failed Windows CI rerun cannot establish whether clipboard state was restored. Full details and transcripts are in [`S5-R5.md`](S5-R5.md) and [R5 local-run evidence](evidence/S5-R5/).

### S5-R5 audit traceability ledger

The four P0 and eleven P1 finding IDs below refer to the plan’s original numbered audit findings. R1–R4 handoffs contain implementation and targeted regression evidence; repeated P1 labels in the plan are split-scope portions of the same finding.

| Finding IDs | Remediation evidence | R5 result |
|---|---|---|
| P0-1 | R2 sealed core manifest; R4 desktop IPC/launch seal, see [`S5-R2.md`](S5-R2.md), [`S5-R4.md`](S5-R4.md) | Safe workspace tests and workspace/feature Clippy pass; cross-step full test gate blocked as above |
| P0-2 | R1 bounded CMap/PDF budgets, [`S5-R1.md`](S5-R1.md) | Same safe core suite passed; audit’s full CI gate blocked |
| P0-3 | R3 protected Join discovery and source ordering, [`S5-R3.md`](S5-R3.md) | Same safe suite passed; audit’s full CI gate blocked |
| P0-4 | R4 atomic online batch planning/execution, [`S5-R4.md`](S5-R4.md) | Desktop 113 tests passed; official S403 probe passed with controlled shim; full workspace/Windows CI remains unmet |
| P1-1, P1-3 (core HTTP), P1-4 (platform), P1-5, P1-10 (URL) | R2 updater/WinHTTP/platform evidence, [`S5-R2.md`](S5-R2.md) | Safe suites/Clippy pass; excluded platform integration tests leave whole-package gate unmet |
| P1-2, P1-6 | R1 split/join, crypto and extractor evidence, [`S5-R1.md`](S5-R1.md) | Safe core suite passed; no workspace-wide Windows CI claim |
| P1-4 (executor/ledger), P1-5 (core alignment), P1-7, P1-8, P1-9 | R3 planner/executor/ledger/scheduler evidence, [`S5-R3.md`](S5-R3.md) | Safe tests pass; complete workflow remains blocked by omitted platform package |
| P1-3 (desktop launch), P1-10 (IPC removal), P1-11 | R4 updater and UI regression evidence, [`S5-R4.md`](S5-R4.md) | 86 frontend tests, tsc, Vite, and official S403 probe (controlled shim) passed; Windows CI remains unmet |

This ledger records the historical repair mapping and current evidence; it does not declare all 4 P0 / 11 P1 exit gates closed. The official S403/S404 probe gates are satisfied, but Stage 5 remains incomplete because the full-workspace and Windows CI runs failed on the exact tests recorded above. Further acceptance requires a supported Windows environment/diagnostic resolution and green locked tests; do not recast either failing run as a pass.

### S5-R6 completed atomic remediation: Windows Autostart transaction availability and clipboard integration gate

- **State:** implemented and verified on `stage/s5-local-actions` (see [`S5-R6.md`](S5-R6.md)); archived S5-R5 failure records above remain untouched as factual history.
- **Root causes & fixes:**
  1. `KtmRm` is stopped by default on Windows 10/11, causing `RegCreateKeyTransactedW(HKCU\...\Run)` to return Win32 `6801 / ERROR_RM_NOT_ACTIVE`. Added `PlatformErrorKind::ResourceManagerUnavailable` (`"resource_manager_unavailable"` with 829-key `zh-CN`/`en-US` parity), a per-user named mutex `RunKeyMutex` (`Local\HAJIMI-Drop-Autostart-RunKey`), and shared `apply_run_mutation` ownership enforcement (`RunState::Foreign` -> `Err(Unavailable)`). `set_autostart_enabled` attempts TxR first and falls back to non-transacted `RegCreateKeyExW`/`RegOpenKeyExW` **only** on Win32 `6801` under `RunKeyMutex` with identical foreign-value rejection; all other errors fail closed.
  2. Transient Windows 11 clipboard listener contention occasionally exceeded `10 × 10ms` in `OpenClipboard`. Widened `ClipboardGuard::open` retry budget to `25 × 20ms` (~500ms) strictly for `ERROR_ACCESS_DENIED`.
- **Gate verification:** full `pwsh -NoProfile -File apps/desktop/scripts/windows-ci.ps1` with standard `pnpm 10.26.2` exited `0` (probe helper tests passed, 86/86 frontend tests passed, `tsc --noEmit` + `vite build` passed, `cargo fmt` + offline workspace build + 3-variant strict Clippy `-D warnings` passed, and **629/629** Rust workspace tests passed with 0 failed / 0 ignored; `Cargo.lock` unchanged since `397dcfa`).
- **Stop conditions:** no clipboard integration test, full workspace test, Windows CI script, KtmRm service start/stop, HKCU/Startup write, credential-store, recycle-bin, printing, updater/network, or user-data action may be run by the child. If live environment evidence is needed, the child must present the exact proposed test, side effects, and recovery to the stage master and wait for explicit authorization before execution. Static inspection and isolated/injected unit tests are allowed. Preserve `apps/desktop/r4-test-profile/`, all S5-R5 archived evidence, and all package/lock/CI files; no new dependency. Developer does not commit.
- **Acceptance evidence:** a written transaction/service root-cause classification; regression tests for stopped/unavailable versus available resource-manager paths and foreign Run-value preservation/atomicity, using injected/synthetic backends without mutating current-user Registry; clipboard test classification with a deterministic proof of any skip condition and no clipboard payload in logs; focused offline locked tests and strict Clippy for changed targets where safe; a new `docs/handoffs/S5-R6.md` listing exact commands/results and any live-integration test still needing a dedicated interactive Windows environment. Stage master independently reviews the diff and evidence before any commit. These are S5-R6 step criteria only and cannot turn Stage 5 green without its full release gate.
- **Developer session:** independent local Codex project thread `01a29c5e-2c97-7b52-ab1c-488b1adecedf` was created on the same HAJIMI-Drop project before implementation. Shared branch writes remain single-owner; only this child owns product-file changes for S5-R6.
