# Stage 3 细粒度计划：目录监控引擎、本地 IPC 与 CLI

所属阶段分支：`stage/s3-watcher-ipc-cli`  
前置依赖：Stage 2 验收合入 `main`。

---

### S3-01：规范路径路由器 `WatchRouter` 与忽略过滤器
- **文件**：`crates/hajimi-core/src/watcher/router.rs`、`crates/hajimi-core/src/watcher/ignore.rs`、`crates/hajimi-core/tests/watch_router_tests.rs`。
- **职责**：基于规范化路径组件匹配（最具体路径优先），彻底杜绝 `C:\Inbox` 与 `C:\Inbox-old` 同前缀误路由及多目录重复分发；实现 `.dropitignore`（glob 语法）与内置 OS/浏览器未完成下载临时文件忽略规则。
- **验证**：同前缀目录隔离、嵌套监控目录最具体优先、`.crdownload`/`.part`/`Thumbs.db`/`.dropitignore` 过滤测试。

### S3-02：`WatchEngine` 去抖队列、文件稳定性探测、定时补扫与防循环
- **文件**：`crates/hajimi-core/src/watcher/engine.rs`、`crates/hajimi-core/tests/watch_engine_tests.rs`。
- **职责**：接入 `notify` 事件去抖队列 + 定时全量补扫 + `FileLockProbe` 稳定性探测 + 自触发移动抑制表 + `Ledger::is_anti_retrigger_protected` 检查（已撤销文件在内容变更前不再自动整理）。
- **验证**：递归目录内自移动不死循环、已撤销文件不立即回流、修改已撤销文件内容后恢复触发、补扫兜底漏事件测试。

### S3-03：三模式调度（`Auto`/`Review`/`Paused`）与高危转入持久化待审队列
- **文件**：`crates/hajimi-core/src/watcher/scheduler.rs`、`crates/hajimi-core/tests/watch_scheduler_tests.rs`。
- **职责**：按每个监控目录的 `WatchMode` 调度：`Auto` 自动执行低风险无冲突项，遇到高危（永久删、外部脚本、`.pdf.exe`）或新冲突时自动写入持久化 `review_queue` 并发出事件通知；`Review` 全部入队；`Paused` 不监听不处理。
- **验证**：`Auto` 拦截 `.pdf.exe` 与冲突项入队且重启后仍在队列、`Paused` 零副作用测试。

### S3-04：`crates/hajimi-ipc` 本地通信协议与 Windows Named Pipe
- **文件**：`Cargo.toml`（加入 `crates/hajimi-ipc`）、`crates/hajimi-ipc/Cargo.toml`、`crates/hajimi-ipc/src/{lib.rs,protocol.rs,windows_pipe.rs}`、`crates/hajimi-ipc/tests/ipc_tests.rs`。
- **职责**：定义长度前缀 JSON 请求/响应（`Ping`、`RunPaths`、`GetStatus`、`ReloadConfig`），实现 Windows Named Pipe (`\\.\pipe\hajimi-drop-ipc`) 服务端与客户端（后期 macOS/Linux 可无缝新增 `unix_socket.rs`）。
- **验证**：本地环回并发请求、服务端未启动时快速返回 `ServerUnavailable`、非法帧长度防御测试。

### S3-05：`crates/hajimi-cli` 命令行工具（`hajimi-drop`）
- **文件**：`Cargo.toml`（加入 `crates/hajimi-cli`）、`crates/hajimi-cli/Cargo.toml`、`crates/hajimi-cli/src/main.rs`、`crates/hajimi-cli/tests/cli_tests.rs`。
- **职责**：实现 `check`、`run`（默认 dry-run）、`run --apply`（优先走 `hajimi-ipc` 委托运行中桌面实例，离线时回退直连核心 + SQLite WAL）、`import-legacy`、`undo`。
- **验证**：默认 dry-run 不改动磁盘、IPC 在线委托与离线回退双路径集成测试、`check` 配置校验测试。
- **阶段汇总**：`docs/handoffs/stage-03-summary.md`
