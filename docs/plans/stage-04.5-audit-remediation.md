# Stage 4.5 审计整改计划（合入 `main` 前 P0/P1 清零：`S4.5-R1` ~ `S4.5-R6`）

所属阶段分支：`stage/s4.5-ux-polish`（基于 `4722652` 继续串行推进）  
审计依据：独立全仓只读审计报告（会话 `27f3306e-c9e1-407f-ae8e-8a2e7e5a052e`：`audit_report.md`）与项目主会话独立核验发现。  
整改目标：**100% 清零全部 9 项 P0 致命缺陷与 14 项 P1 高危缺陷**（合入 `main` 前必过门槛），并守住零新外部拉网依赖（`--offline --locked`）、零重型框架、零 CSP 违规、零硬编码文案与 M0 内存/零残留红线。

> **架构债务衔接（留待 Stage 5 (M2) 规划阶段一并统筹）**：A-1（`PlanOutput` 多输出枚举）、A-2（`ActionSpec` 凭据脱敏）、A-3（`Condition::Unknown`）、A-4（可注册 `MetadataExtractor`）、A-5（`Mutex<Host>` 拆分执行池）、A-6（M2 平台 Provider trait 拆分与后端 `undo_state`）及部分 P2/P3 卫生清理将在 Stage 4.5 清零合入 `main` 后作为 Stage 5 (M2) 首步基础架构设计吸收；本整改包优先攻克所有 P0/P1 安全、防丢数据、死锁、可用性与前端高危 Bug，并提前固化 `SecretStore` 命名空间隔离（P1-04）。

**统一构建与验证环境**：所有 Cargo / Rust / 探针脚本统一设置 `$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'`。

---

## `S4.5-R1`：核心安全边界、防 DoS 炸弹与归档预检修复（`hajimi-core`）

- **覆盖缺陷**：`P0-05`、`P0-06`、`P0-07`（核心侧）、`P0-08`、`P0-09`、`P1-05b`、`P1-13a`
- **范围文件**：`crates/hajimi-core/src/{lib.rs,template.rs,archive.rs,planner.rs,legacy_template.rs,legacy_import.rs,matcher/basic.rs,matcher/metadata.rs,watcher/ignore.rs,watcher/scheduler.rs}` 及对应 `crates/hajimi-core/tests/*`、`locales/{zh-CN,en-US}.json`（若新增本地化错误键如 `archive.bomb_suspected`）。
- **核心契约与修复**：
  1. **`P0-07` 共享 Windows 保留设备名校验**：在 `hajimi-core` 提炼唯一共享函数 `pub fn is_windows_reserved_name(component: &str) -> bool`（统一 `split('.').next().trim_end_matches(' ')`，覆盖 `CON`/`PRN`/`AUX`/`NUL`/`CONIN$`/`CONOUT$`/`CLOCK$`、`COM0..=9,¹²³`、`LPT0..=9,¹²³`），`template.rs` 与 `archive.rs` 共同调用（`windows_fs.rs` 在 `S4.5-R3` 接入）。
  2. **`P0-08` BiDi/RTLO 欺骗拦截与软删除隔离名修复**：
     - `planner::deceptive()` 与 `template::illegal()` 增加 Unicode 双向/零宽控制符检测（`U+061C`、`U+200E..=U+200F`、`U+202A..=U+202E`、`U+2066..=U+2069`）；
     - `planner::deceptive()` 补全高危扩展名列表（`.wsf`、`.wsh`、`.jse`、`.vbe`、`.cpl`、`.msc`、`.msp`、`.mst`、`.jar`、`.reg`、`.scf`、`.url`、`.chm`、`.inf`）；
     - 仅对源文件名和用户模板生成的目标名运行 `deceptive()`，排除内部软删除隔离文件名；软删除隔离名改为确定性短前缀（不再随 `SystemTime::now()` 在 `discover_targets`/`build_verified` 间漂移），严格约束在 255 UTF-16 code units 内并经路径安全校验。
  3. **`P0-09` & `P1-05b` 归档 `zip_preflight`、512 MiB 上限对齐与压缩比炸弹防线**：
     - `archive::zip_preflight` 取消全文盲扫 `PK\x05\x06`/`PK\x06\x06`，仅检查文件末尾 65,557 字节（EOCD + 64 KiB comment 窗口）定位真实 EOCD，验证 `central_directory_offset + central_directory_size == eocd_offset`（或 ZIP64 等价偏移）且 EOCD 结束位置严格等于 `file_len`，不再误杀 Store 存储的嵌套 `.docx`/`.xlsx`/`.zip`；
     - `extract` / `extract_verified` 统一使用 `archive_manifest()`（`MAX_ARCHIVE = 512 MiB`）与 `preview_extract` 对齐；
     - 为 ZIP / 7z / tar.gz 增加压缩比炸弹防线（例如已解压字节 `> 10 MiB` 且 `expanded / compressed.max(1) > 100` 时立即中止并返回本地化错误键）及 `tar.gz` EOF 后冗余零块上限。
  4. **`P0-05` `kamadak-exif` 子 IFD 炸弹封堵与 JPEG APP1 流式提取**：
     - 对 JPEG（`FF D8`）仅流式扫描并提取 `APP1`（`FF E1` + `Exif\0\0`，硬上限 64 KiB）段（同时允许 `>16 MiB` 相机原图正常读取文件头 APP1）；
     - 在调用 `kamadak-exif` 前增加极简 TIFF IFD 预校验器：每个 IFD 最多允许 1 个 `ExifIFDPointer`（`0x8769`）、1 个 `GPSInfoIFDPointer`（`0x8825`）、1 个 `InteropIFDPointer`（`0xa005`），维护已访问偏移集合防环/防复用，总 IFD `<= 16` 且总条目数 `<= 4,096`，违规即安全返回 `None`。
  5. **`P0-06` 消除 `glob 0.3.4` 指数回溯与 `legacy_template` 指数 OOM**：
     - 在 `hajimi-core` 内基于已有 `regex` crate（**零新增外部依赖，`Cargo.lock` 保持离线锁定**）实现线性时间 glob 编译器（带 `size_limit(256 * 1024)`，保持 `NameGlob`/`PathGlob`/`IgnoreFilter` 既有通配语义与错误键），替换 `matcher/basic.rs` 与 `watcher/ignore.rs` 对 `glob::Pattern` 的递归回溯调用；并限制 `.dropitignore` `<= 64 KiB`、规则 `<= 1,024` 条、单模式 `<= 512` 字节；
     - `legacy_template.rs::replace_date_separator` 限制 `to.len() <= 4`、总修饰符 `<= 8`、累积 `format.len() <= 64`（超限返回 `None` 标为不支持修饰符）。
  6. **`P1-13a` 旧版 DropIt INI 约束降级与永真测试修复**：
     - `legacy_import.rs` 遇到未迁移约束字段（如 `Filters=`、`Overwrite=` 等会改变匹配集合或覆盖风险的约束）时，不再产出可一键执行的无约束动作，改为降级为 `ActionSpec::Unknown`（或保留未批准占位）并附明确告警；
     - 修复 `crates/hajimi-core/tests/legacy_import_tests.rs:L60-L93` 永真断言，精确断言 `ActionSpec::Unknown`、具体告警 `reason` 与 `a**b` 的拒绝行为。
- **验收门禁**：`cargo test --offline --locked -p hajimi-core`、`cargo clippy --offline --locked -p hajimi-core --all-targets -- -D warnings`、`cargo fmt --all -- --check`、若增 i18n 键则 `pnpm --dir apps/desktop test` 校验双语键一致。必须包含针对上述全部 6 组问题的对抗性回归测试。

---

## `S4.5-R2`：核心计划器、执行器、账本、撤销与监控可靠性修复（`hajimi-core`）

- **覆盖缺陷**：`P1-06`（核心侧）、`P1-07`、`P1-08`、`P1-09`（b/c/d 核心侧）、`P1-10`
- **范围文件**：`crates/hajimi-core/src/{fs_ops.rs,planner.rs,executor.rs,ledger.rs,ledger/review.rs,undo.rs,matcher/metadata.rs,watcher/engine.rs,watcher/ignore.rs,watcher/router.rs,watcher/scheduler.rs}` 及对应测试（以及 `crates/hajimi-platform/src/{lib.rs,mock.rs,windows_fs.rs}` 中若需同步更新 `NodeMetadata`/`FsPlatform` trait 签名，保证整个 workspace 编译测试全绿）。
- **核心契约与修复**：
  1. **`P1-06` `Planner` 二次校验、冲突修复与公共不动点探测**：
     - `build_verified` 对所有最终落盘目标（含 `RenameNew` 后缀目标与 `within_plan` 冲突目标）执行磁盘存在性二次校验；若 `PlanSource.content.sha256` 已存在，强校验其与 `manifest` 单文件 SHA-256 严格一致；
     - 修正 `occupied.is_dir` 分支：目标位置为目录时允许安全的 `RenameNew`/`Skip`，同时严禁 `Overwrite` 跨文件/目录类型覆盖；
     - 在 `hajimi-core` 提炼公共迭代不动点目标探测函数 `discover_targets_fixed_point`（供 CLI 与 `S4.5-R4` 桌面 `Host::plan_at` 共同复用）。
  2. **`P1-07` `Executor` / `Ledger` / `Undo` 持久化与防回流修复**：
     - 启动恢复阶段扫描并清理过期或已结案的孤立 `watch_intents`，杜绝路径及其后代永久致盲；仅在 `committed == true`（或真实落盘不确定态）时写入 `watch_receipts`，防止提交前 `Cancelled`/`Failed` 永久吞掉未执行文件；
     - 为 `anti_retrigger` 表增加索引列 `path_key`（复用 `ledger/review.rs::key()`，兼容旧库幂等迁移），将 `is_anti_retrigger_protected` 改为 `WHERE path_key = ?1` 索引查询并正确尊重 `mtime_nanos` 与 `expires_at_ms`；
     - `Undo::record` 改为先执行 `Undo::recovery` 检查、`bind_ancestors` 防替换绑定与 `source.parent()` 前置校验，再申领 `undo_claims`；若在真实文件系统提交前失败则释放 claim 允许重试；
     - `Executor::replace` 与 `Executor::run` 使用 RAII 守卫或统一尾部清理路径，确保任何提前返回都不漏临时文件清理与 `ledger.finish()`；恢复查询避免因挂钟时间回拨失效（改用单调/明确状态条件而非 `started_at_ms <= now`）。
  3. **`P1-08` 消除 `std::fs` 旁路、惰性求值与 `manifest` 取消点**：
     - `NodeMetadata` 补充 `pub hidden: Option<bool>`（同步更新 `WindowsFs` 与 `MockFs`）；将 `metadata.rs`、`engine.rs::compute_sha256`、`ignore.rs::from_dir` 的文件读取全部收口至 `FsPlatform`（确保 `FILE_FLAG_OPEN_REPARSE_POINT` + 不水合云占位符 + 严格字节上限）；
     - `scheduler` 改为按廉价条件先筛再按需惰性读取内容/EXIF/哈希，透传已验证 SHA-256 避免重复全量计算；检测 `{hash}` 改为检查已解析 `Template` AST（不再被 `{{hash}}` 转义字面量误触发）；
     - 为 `fs_ops::manifest()` 接入 `OperationControl` 取消检查点。
  4. **`P1-09b/d` & `P1-10` 监控容错、内存上界与嵌套 `Paused` 屏障**：
     - `WatchEngine::start()` 单目录缺失/不可用改为降级记录告警不中止其余有效监控目录；
     - `WatchEngine::poll()` 先完成 ledger 查询再移出 `debounce_queue`，且仅在整批/单条成功交接后再写入 `seen_emitted`，防止瞬时 `SQLITE_BUSY` 永久吞丢同批文件；
     - `WatchScheduler::process` 传入 `NodeMetadata.hidden`，修复 `FileAttribute::Hidden` 规则在 Auto 监控中全量失效；
     - 为 `self_move_suppressions` 与 `seen_emitted` 设立容量上限（如 50,000）并在补扫时淘汰已过期且已不存在/超出当前路由根的条目；`mpsc::channel()` 换为 `mpsc::sync_channel(8192)` 溢出时置 `need_rescan` 标记；
     - 修复 `WatchRouter::route` 与 `scan_dir`：当路径命中更具体的 `Paused`（或非递归覆盖边界）子目录时阻止穿透回落至父级 `Auto` 递归监控目录。
- **验收门禁**：`cargo test --offline --locked --workspace -j 2`、`cargo clippy --offline --locked --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`，含上述全部场景的新增回归单测。

---

## `S4.5-R3`：Windows 平台层、WIC 图像、凭据隔离与命名管道 IPC 加固（`hajimi-platform` + `hajimi-ipc` + `hajimi-cli`）

- **覆盖缺陷**：`P0-01`、`P0-07`（平台侧）、`P1-01`、`P1-02a`、`P1-03`、`P1-04`、`P1-05a`、`P1-09c`
- **范围文件**：`crates/hajimi-platform/{Cargo.toml,src/windows.rs,src/windows_fs.rs,src/windows_image.rs,tests/*}`、`crates/hajimi-core/src/fs_ops.rs`（仅跨盘 mtime 容差与 MOTW 透传）、`crates/hajimi-ipc/src/{protocol.rs,windows_pipe.rs}`、`crates/hajimi-ipc/tests/*`、`crates/hajimi-cli/{Cargo.toml,src/run.rs,tests/*}`、`apps/desktop/scripts/s403-probe.ps1`（仅在需要传 `--features hajimi-cli/probe-pipe` 时同步更新）。
- **核心契约与修复**：
  1. **`P0-01` `TrashProvider::move_to_trash` 接入 `IFileOperationProgressSink` 杜绝静默永删**：
     - 在 `crates/hajimi-platform/Cargo.toml` 为已锁定的 `windows = "=0.58.0"` 启用离线已缓存特性 `"implement"`（确认 `Cargo.lock` 零拉网变更）；
     - 实现 COM `IFileOperationProgressSink` 并传入 `operation.DeleteItem(&item, Some(&sink))`：`PreDeleteItem(dw_flags, _)` 检出 `(dw_flags & TSF_DELETE_RECYCLE_IF_POSSIBLE) == 0` 时返回 `E_ABORT` 拒绝降级永久删除；`PostDeleteItem(..., psi_newly_created)` 检出 `psi_newly_created.is_none()` 时置失败标记，`recycle_completion` 强制返回 `Err(Kind::Unavailable)` 绝不报告成功。
  2. **`P0-07b` & `P1-01` & `P1-05a` & `P1-09c` `WindowsFs` 与 `FileLockProbe` 修复**：
     - `windows_fs.rs::path_check` 复用 `hajimi_core::is_windows_reserved_name`；
     - `windows_fs.rs::streams()` 白名单放行 `:Zone.Identifier:$DATA`（其余未知 ADS 继续拒绝），跨盘复制安全拷贝 `Zone.Identifier` 避免剥离 MOTW；
     - `windows_fs.rs::eligible()` 放宽为安全本地文件系统（NTFS / ReFS / exFAT / FAT32），跳过不支持卷上的硬链接/ADS 查询；`fs_ops::copy_tree` 以 SHA-256 + 字节数为完整性权威，将 mtime 校验放宽至 `<= 2s`（兼容 FAT32 2 秒与 exFAT 10ms 粒度）；
     - `WindowsFs::create_file` 的 `desired_access` 补加 `DELETE`（`0x0001_0000`），确保错误清理分支 `FileDispositionInfo` 不报 `ERROR_ACCESS_DENIED`；
     - `WindowsPlatform::is_available` 对 `FILE_ATTRIBUTE_READONLY` 文件改用 `GENERIC_READ` + `FILE_SHARE_READ` + `FILE_FLAG_OPEN_REPARSE_POINT` 探测，消除只读文件永久饥饿。
  3. **`P1-02a` `windows_image.rs` 杜绝 UNC 外连、TOCTOU 与 WIC 编解码器欺骗**：
     - 拒绝 UNC（`\\`/`//`/`\/`/`/\`）、设备路径与符号链接/重解析点；
     - 改为以 `FILE_FLAG_OPEN_REPARSE_POINT` 打开只读句柄读入受限内存缓冲（`<= 16 MiB`），经 `IWICStream::InitializeFromMemory` + `CreateDecoderFromStream` 解码，并严格断言 `decoder.GetContainerFormat()` 属于 `{GUID_ContainerFormatPng, GUID_ContainerFormatJpeg, GUID_ContainerFormatIco, GUID_ContainerFormatBmp}`。
  4. **`P1-04` `SecretStore` 命名空间隔离与敏感内存清零**：
     - `WindowsPlatform::{get,set,delete}_secret` 校验 `secret_ref` 仅允许 `[A-Za-z0-9._-]`（长度 `1..=128`），强制拼接 `HAJIMI-Drop:` 前缀写入/读取/删除 `CREDENTIALW::TargetName`；
     - 判空 `CredentialBlob.is_null()` 当 `CredentialBlobSize > 0`；在 `CredFree` 前使用 `ptr::write_volatile` + `compiler_fence(Ordering::SeqCst)` 清零敏感缓冲区。
  5. **`P1-03` Windows 命名管道 IPC 多重边界加固**：
     - `Pipe::default()` 按当前登录用户 SID 哈希派生（`\\.\pipe\hajimi-drop-ipc-{sid_hash}`，彻底防跨用户抢注与 DoS，同时保留跨路径 `ProfileMismatch` 正常连通）；
     - 服务端 SDDL 增加 Medium-IL 强制标签 `S:(ML;;NW;;;ME)`，`verify_owner` 同步核验对端/服务端令牌完整性级别 `>= SECURITY_MANDATORY_MEDIUM_RID`；
     - 客户端连接权限收敛为 `GENERIC_READ | GENERIC_WRITE`；
     - `Request::RunPaths` 校验 `paths.len() <= 2048`（超限在执行前即拒）；区分连接超时（5s）与执行读超时（60s）；移除服务端回复后无界阻塞 `stream.read(&mut [0])` 防止 4 个慢连接饿死线程池；
     - `hajimi-cli` 仅在 `cfg(any(debug_assertions, feature = "probe-pipe"))` 下接受 `HAJIMI_DROP_PIPE`（生产 Release 构建完全忽略环境变量覆盖），同步在 `crates/hajimi-cli/Cargo.toml` 声明空特性 `probe-pipe = []` 并在 `apps/desktop/scripts/s403-probe.ps1` 构建探针时传入 `hajimi-cli/probe-pipe`（以及更新 CLI 复用 `S4.5-R2` 公共 `discover_targets_fixed_point`）。
- **验收门禁**：`cargo test --offline --locked --workspace -j 2`、`cargo clippy --offline --locked --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`、`Cargo.lock` 零拉网变更。必须包含 `IFileOperationProgressSink` 拒降级逻辑测试、`:Zone.Identifier:$DATA` 实机 Windows 集成测试、`create_file` 清理测试、只读文件 `FileLockProbe` 测试、WIC 拒 UNC/伪装容器测试、`SecretStore` 命名空间测试、IPC 超限 `paths.len()` 与慢连接测试。

---

## `S4.5-R4`：桌面后端死锁消除、备份事务安全、启动容错与浮窗 Win32 加固（`apps/desktop/src-tauri`）

- **覆盖缺陷**：`P0-02`、`P0-03`、`P0-04`、`P1-02b`、`P1-06c`、`P1-09a`、`P1-11`、`P1-12`、`P1-13b`、`P1-14d/e`（后端侧）
- **范围文件**：`apps/desktop/src-tauri/src/{i18n.rs,lifecycle.rs,main.rs,backup.rs,startup.rs,drop_window.rs,commands.rs,commands/profiles.rs,commands/operations.rs}` 及对应测试。
- **核心契约与修复**：
  1. **`P0-04` 彻底解除主线程死锁与 8 个阻塞 UI 同步命令**：
     - `i18n.rs::load_locale` 在调用 `window.set_title(...)` 前释放 `language.0` 互斥锁；审查全桌面后端，严禁持任何 `Mutex` 跨越 `window.*` / `app.run_on_main_thread` 调用；
     - 将 `lifecycle.rs` 中 6 个拖放审批命令（`get_pending_drop_previews`、`refresh_drop_preview`、`get_drop_execution_result`、`get_recent_drop_execution_results`、`approve_drop_preview`、`reject_drop_preview`）与 `drop_window.rs` 中 2 个命令（`get_floating_settings`、`set_floating_settings`）全部改为 `#[tauri::command(async)]`；
     - 新增 `#[tauri::command(async)] dismiss_drop_execution_result(id: String)` 供前端点「完成」后从近期结果缓存中移除（支撑 `P1-14e`）。
  2. **`P0-02` & `P0-03` & `P1-13b` & `P1-02b` 备份恢复安全与事务回滚**：
     - `backup.rs` 改为单遍强类型反序列化（借助自定义 Map Visitor 或严格检查拒绝 JSON 重复键；限制 `profiles.len() <= 256`、`watches.len() <= 256`、`profile_images.len() <= 256`）；拒绝 `floating.image`、`floating.profile_images` 及 `startup.rs` 对话框 `initial_dir` 中的 UNC/设备/重解析点路径；
     - `profiles.rs::replace_catalog_and_watches` 强制将恢复的 `MonitorMode::Auto` 监控项全部降级为 `MonitorMode::Review`（在 `BackupRestoreSummary` 增加 `pub watches_downgraded: usize`），**绝不在备份恢复后触发自动规则执行**；
     - 写盘前先校验 `floating.json` / `startup.json` 路径合法、先构建/预验证新配置并在同目录暂存当前配置文件快照；任何写入或重载失败时按逆序回滚快照，仅全部成功后才清理旧 `profile-*.json` 槽位与暂存快照。
  3. **`P1-06c` & `P1-09a` 桌面多轮冲突探测与缺失监控目录降级启动**：
     - `commands.rs` `Host::plan_at` 改用 `hajimi-core` 公共 `discover_targets_fixed_point`，解决 `a.txt` + `a (1).txt` 双碰撞报错；
     - `Config::prepare`（[commands.rs:L110-L120](file:///d:/Program_code/cloudflare_worker/HAJIMI-Drop/apps/desktop/src-tauri/src/commands.rs#L110-L120)）遇缺失/离线监控目录时不再返回 `Err` 崩溃退出整个应用，而是降级保留记录并标记暂停/离线（不启动该目录监听），确保用户可正常打开设置修复。
  4. **`P1-11` & `P1-12` & `P1-14d` 浮窗 Win32 健壮性与 `GetAsyncKeyState`**：
     - `drop_window.rs` 的 `Ctrl`+拖放改用 `GetAsyncKeyState(VK_CONTROL)` 检查最高位 `((state as u16) & 0x8000) != 0`（提取纯函数便于单测）；
     - 补齐 `WM_DPICHANGED` `l != 0` 判空、`WM_PAINT` `BeginPaint` 非空判断、`paint_dib_surface` `checked_mul`、`detect_snap_edge` 饱和算术防多屏负坐标溢出；
     - 所有调用 WIC/Win32 API 的分支先释放 `WINDOW` `RefCell` 借用，彻底消除重入 `BorrowMutError`；
     - `WM_TIMER` 贴边自动折叠前检查 `dragging || menu_open`；启动定位通过 `MonitorFromPoint(MONITOR_DEFAULTTONEAREST)` 将保存坐标钳制到当前有效监视器工作区；`WM_DPICHANGED` 重建后重算并恢复贴边半透明状态；关停时先置停机标志防止向已销毁 HWND `PostMessageW`；
     - `set_floating_settings` 保存前自动裁剪不在当前 Profile 集合中的失效 `profile_images` 键（且拒绝 UNC/重解析点）。
- **验收门禁**：`cargo test --offline --locked -p hajimi-desktop`、`cargo clippy --offline --locked -p hajimi-desktop --all-targets -- -D warnings`、双特性（`lifecycle-probe` / `custom-protocol`）严格 Clippy、`cargo fmt --all -- --check`。含死锁并发、备份 `Auto -> Review` + `poll_watch` 零执行、备份失败字节级回滚、重复键/UNC 拒绝、缺失监控目录冷启动存活、桌面双碰撞、`detect_snap_edge` 极值、副屏拔除坐标钳制与 `dismiss_drop_execution_result` 单测。

---

## `S4.5-R5`：前端 6 项 P1 交互、状态同步与本地化修复（`apps/desktop/src` + `locales`）

- **覆盖缺陷**：`P1-14`（a–f 全 6 项）+ `zh-CN.json:L636` 错字修复 + `package.json` 测试入口覆盖
- **范围文件**：`apps/desktop/package.json`、`apps/desktop/src/api/{index.ts,dialogs.ts}`、`apps/desktop/src/main.ts`、`apps/desktop/src/views/{ruleDrag.ts,ruleForm.ts,RulesView.ts,FloatingTarget.ts,DropPreview.ts,WatchesView.ts,HistoryView.ts,viewFormat.ts,*.test.ts}`、`locales/{zh-CN,en-US}.json`。
- **核心契约与修复**：
  1. **`P1-14a` 规则拖拽自动滚动**：`ruleDrag.ts` 检测并滚动实际滚动容器 `.content`（若无则回退 `window`），补充真实容器滚动单测。
  2. **`P1-14b` 4 字段快捷匹配同步与空值清理**：对纯 `extension`/`exif`/`size` 等无 `name_glob` 规则在字段 ② 首次键入 `unshift` 新条件时立即同步重绘高级条件区避免旧索引闭包误删；清空字段 ② 时移除对应 `name_glob` 而非留下 `{ pattern: "" }` 破坏 `All` 规则。
  3. **`P1-14c` 备份恢复草稿清理与全视图刷新**：备份恢复成功后清除 `hajimi.profile-draft.v1` 草稿，同步刷新 Rules / Watches / Review 角标 / DropPreview；给 `localStorage` 草稿读写补 `try/catch` 损坏自愈；当 `watches_downgraded > 0` 时展示清晰双语提示说明已将自动监控安全降级为待审。
  4. **`P1-14d` 浮窗残留 Profile 图像自动裁剪**：`FloatingTarget.ts` 渲染与保存前自动过滤不在当前 `availableProfiles` 中的旧 `profile_images` 键，且空路径不锁死保存。
  5. **`P1-14e` 执行结果关闭持久化与审批按钮状态**：`DropPreview.ts` 点击结果弹窗「完成」时调用后端 `dismiss_drop_execution_result`，关闭重开设置窗不再复活旧结果；审批窗 0 勾选或未勾选高危二次确认时明确禁用执行按钮。
  6. **`P1-14f` 全前端统一本地化消息格式化**：提炼统一的 `formatLocalizedMessage(locale, message)`（复用参数翻译、错误原因映射与 1-based `condition_index`），接入 `DropPreview.ts`、`WatchesView.ts`、`HistoryView.ts`，消除原始英文错误键与 `条件 0` 泄露；修正 `zh-CN.json:L636` 错字；将 `package.json` `test` 命令覆盖所有新增测试文件。
- **验收门禁**：`pnpm --dir apps/desktop test`、`pnpm --dir apps/desktop build`、`zh-CN.json`/`en-US.json` 键与占位符 100% 一致性测试、零 CSP/XSS 静态扫描通过。

---

## `S4.5-R6`：整阶段回归、双 Release 探针复核与审计闭环归档

- **范围文件**：`docs/handoffs/S4.5-R6.md`、`docs/handoffs/evidence/S4.5-R6/*`、`docs/handoffs/stage-04.5-summary.md`。
- **执行门禁**（统一 `$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'`）：
  1. `pwsh -NoProfile -File apps/desktop/scripts/windows-ci.ps1` → 退出 `0`；
  2. `pwsh -NoProfile -File apps/desktop/scripts/s404-probe.ps1` → 退出 `0`；
  3. `pwsh -NoProfile -File apps/desktop/scripts/s403-probe.ps1` → 退出 `0`；
  4. 逐点复算 60 点整树内存（0 偏差，托盘/隐藏 `< 20 MB`、浮窗可见 `≤ 60 MB`、stderr 为空、退出 5 秒零残留）；
  5. 归档最新证据至 `docs/handoffs/evidence/S4.5-R6/`，在 `docs/handoffs/stage-04.5-summary.md` 追加「全仓审计 P0/P1 整改闭环对照表」（9 P0 + 14 P1 逐项列明修复提交与回归测试），交回项目主会话独立终验后合入 `main` 并打标签 `stage-04.5-done`。
