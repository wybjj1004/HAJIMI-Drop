# Stage 2 细粒度计划：平台适配、安全执行底座与条件撤销账本

所属阶段分支：`stage/s2-platform-executor`  
前置依赖：Stage 1 验收合入 `main`。  
本阶段约束：所有“删源”与“失败清理”路径必须有故障注入回归测试；核心引擎仍通过 trait 依赖平台层。

---

### S2-01：`crates/hajimi-platform` 跨平台 trait 接口与内存 Mock
- **文件**：`Cargo.toml`（加入 `crates/hajimi-platform`）、`crates/hajimi-platform/Cargo.toml`、`crates/hajimi-platform/src/{lib.rs,mock.rs}`。
- **职责**：定义 `TrashProvider`、`SecretStore`、`AutostartProvider`、`FileLockProbe` 与组合 `PlatformServices` trait；提供测试用 `MockPlatform`（可注入回收站失败、文件被锁等故障）。
- **验证**：`cargo test -p hajimi-platform` 编译与 Mock 行为单测通过。

### S2-02：Windows 平台适配实现
- **文件**：`crates/hajimi-platform/src/windows.rs`、`crates/hajimi-platform/tests/windows_platform_tests.rs`。
- **职责**：在 `#[cfg(windows)]` 下实现 Win32 回收站、Windows Credential Manager、当前用户开机自启（注册表 Run 键，无管理员权限要求）、独占写句柄文件锁探测。
- **验证**：在隔离临时目录验证独占锁探测（被打开句柄返回 `false`，关闭后返回 `true`）与回收站调用；凭据测试使用独立测试前缀并在结束后清理。

### S2-03：安全文件操作与临时产物守卫 `OwnedArtifacts`
- **文件**：`crates/hajimi-core/src/fs_ops.rs`、`crates/hajimi-core/tests/fs_ops_tests.rs`。
- **职责**：实现 `OwnedArtifacts` 清理守卫（失败/取消只删本次新建的临时文件或本次新建的空目录，严禁递归删除已有目录）；实现同盘原子重命名、跨盘文件“同目录临时文件 → SHA-256 校验 → 重命名提交 → 删源”、以及文件夹跨盘“临时目录逐文件复制校验 → 目录重命名提交 → 删源”。
- **验证**：故障注入测试覆盖复制中断、已有非空目标目录保护、校验不匹配禁止删源。

### S2-04：纯 Rust 归档模块（ZIP / 7z / tar.gz）
- **文件**：`crates/hajimi-core/src/archive.rs`、`crates/hajimi-core/tests/archive_tests.rs`。
- **职责**：使用纯 Rust 库实现 `ZIP`、`7z`、`tar.gz` 的压缩与解压（防范 Zip Slip 路径穿越）；输出先写入临时归档并验证可读性/条目完整性后才提交，失败绝不触碰源文件。
- **验证**：三种格式 roundtrip 字节一致测试、Zip Slip 恶意相对路径拦截测试、压缩失败保留源文件测试。

### S2-05：SQLite WAL 账本 `Ledger`（历史、防回流与待审队列）
- **文件**：`crates/hajimi-core/src/ledger.rs`、`crates/hajimi-core/tests/ledger_tests.rs`。
- **职责**：实现 SQLite WAL 初始化与 schema 迁移，建表：`runs`、`action_records`、`anti_retrigger`、`review_queue`；提供分页检索（按文件名/规则/时间段）与并发安全读写（busy_timeout）。
- **验证**：重启持久化测试、过滤查询测试、并发读写不锁死测试。

### S2-06：安全执行器 `Executor`（二次校验 + M1 7 动作完整执行）
- **文件**：`crates/hajimi-core/src/executor.rs`、`crates/hajimi-core/tests/executor_tests.rs`。
- **职责**：按 `ExecutionPlan` 与用户勾选 `selected_ids` 执行 7 个 M1 动作（`Move`/`Copy`/`Rename`/`Delete`/`Ignore`/`Compress`/`Extract`）；每项执行前二次核验源快照 `(size, mtime)` 与目标冲突状态，偏离即返回 `Stale`/`Conflict` 拒绝静默改计划；逐项落盘到 `Ledger`。
- **验证**：预览后修改源文件返回 `Stale`、预览后目标出现新文件返回 `Conflict`、部分失败不掩盖成功项、多动作中段失败按 `on_error` 策略处理。

### S2-07：带校验的条件撤销与防回流登记
- **文件**：`crates/hajimi-core/src/undo.rs`、`crates/hajimi-core/tests/undo_tests.rs`。
- **职责**：支持按单个记录或整批 `Run` 撤销 `Move`/`Rename`/`Copy`：原路径被占、目标文件被修改或缺失时跳过且绝不覆盖；成功恢复后写入 `anti_retrigger`；`Delete`/`Compress`/`Extract` 明确拒绝应用内撤销并返回结构化说明 key。
- **验证**：正常撤销、原位被占跳过、副本被用户编辑后跳过、回收站/压缩记录不可撤销测试。
- **阶段汇总**：`docs/handoffs/stage-02-summary.md`
