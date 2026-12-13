# Stage 3 交接 · 目录监控、本地 IPC 与 CLI

`stage/s3-watcher-ipc-cli` 的五个步骤已提交，阶段主会话和项目主会话均已独立验收。项目主以合并提交 `a223042` 合入 `main`，并打上 `stage-03-done` 标签。阶段代码提交截至 `2efe847`，阶段总结提交为 `6fcbe0f`。

| 步骤 | 提交 | 已验证的行为 |
| --- | --- | --- |
| [S3-01](S3-01.md) | `4785368` | 路径按组件匹配，嵌套目录取最具体项，过滤临时文件与 `.dropitignore` 规则。递归默认关闭的修正在 S3-03。 |
| [S3-02](S3-02.md) | `cf2834f` | 事件去抖、稳定性与锁探测、补扫、自移动抑制、撤销后防回流。 |
| [S3-03](S3-03.md) | `73b94e7` | Auto 只执行已冻结的低风险无冲突项。高危、冲突和计划拒绝持久化待审。Review 全入队，Paused 跳过。批次部分失败仍保留事件。 |
| [S3-04](S3-04.md) | `8fb94c8` | 四类请求与响应，4 字节小端长度、正文上限 1 MiB。实测本地管道访问列表、并发、UTF-16 往返、超时与停服。 |
| [S3-05](S3-05.md) | `2efe847` | `check` 校验规则，`run` 默认只预览，`--apply` 优先委托。离线使用冻结计划、二次校验和 SQLite WAL。迁移规则默认禁用，条件撤销拒绝覆盖用户修改。 |

## 阶段主会话独立复验

Windows x64 MSVC，Rust 1.100.1。使用 `E:\hajimi-tools\rustup` 与 `E:\hajimi-tools\cargo`，PATH 前置后者的 `bin`。以下命令均退出 0。

| 命令 | 结果 |
| --- | --- |
| `cargo test -p hajimi-core --offline --test watch_scheduler_tests --test watch_engine_tests --test watch_router_tests --test executor_tests` | 30 项通过。冲突或源变化即使配置 `Skip` 也停止 Auto 链，手动入口保留原行为。 |
| `cargo test -p hajimi-ipc --offline` | 12 项通过，含 5,000 条路径往返和结果未知时只发送一次。 |
| `cargo test -p hajimi-cli --offline` | 20 项真实子进程测试通过，含在线委托、离线执行、账本故障、文件和目录撤销。 |
| `cargo test --workspace --offline` | `2efe847` 提交后 333 项通过，0 失败、0 忽略。含三项语言目录一致性测试。 |
| `cargo clippy --workspace --all-targets --offline -- -D warnings`、`cargo fmt --check` | 均通过。另核对中英文 130 个条目的键和占位符一致，CLI 直接引用的 45 个键均存在。 |

## 项目主独立验收

在与 `main` 合并结果相同的 Stage 3 提交树上重新运行 `cargo test --workspace --offline`、`cargo clippy --workspace --all-targets --offline -- -D warnings` 和 `cargo fmt --check`，均退出 0。项目主复核了工作区边界、Stage 3 计划、架构约束、CLI 冻结后执行/撤销、IPC 单次请求与禁止重放，以及阶段总结记录的接入前提和未测范围。

额外使用隔离目录和真实 `hajimi-drop.exe` 验证中文带空格文件名。默认预览未创建账本，离线执行两次重命名后，按 `run_id` 逆序撤销，原名和内容均恢复。

## 接入约定与剩余限制

- 宿主需注入平台独占锁探测，周期调用 `poll_and_schedule`。部分失败时仍需消费 `SchedulerError.events` 和 `failures`，避免重放整批。监控缺少 Hidden 观察值时，依赖它的启用文件规则转待审。解压输出树也转待审。自移动抑制依赖大小和修改时间，同签名替换可能延迟重新触发。
- 桌面宿主需匹配可信配置和 Profile，重新规划并审批，共用配置目录下的 `history.sqlite`。仅首次打开管道返回 `ServerUnavailable` 允许离线执行。CLI 退出码 `3` 表示结果不确定，先核查历史和实际文件。原生路径不能由本地字符串模型表示时拒绝离线处理。
- 在线测试使用隔离的真实 Windows 管道与受控回调。停服会等待已进入的同步回调返回。未联调桌面应用，未实测跨账户、跨主机、CLI 跨卷或非 Windows 执行。
- S3-03 首次全量复验中，既有 `complete_directory_undo_restores_or_removes_only_verified_tree` 报过一次 Windows 错误 183。单项和同候选全量复跑通过，后续阶段回归未复现，原因未确定。
