# Stage 00 总结：工程基线与 M0 悬浮框定案

- 日期：2026-12-13（UTC+08）；阶段主会话：`f50978d8-038e-4363-ac8a-d022cbca01cf`。
- 唯一仓库：`D:\Program_code\cloudflare_worker\HAJIMI-Drop`；交回分支：`stage/s0-bootstrap-spike`。
- **状态：Stage 0 的环境/实验交付、架构定案与清理已验收提交，交项目主会话总验收；不是所有 GUI 验证通过，也不是 Stage4 混合方案已经达标。**
- 本会话未合并/推送 main、未打版本标签、未派发 Stage1；未读取或修改旧版项目。

## 1. 原子步骤与提交

| 步骤 | 提交 | 结果及边界 |
|---|---|---|
| S0-01 工程与文档基线 | `e832d71`（既有 main） | 独立仓库、空 Rust workspace、分层/多语言/阶段计划；本轮未改 |
| S0-02 首轮环境阻塞记录 | `bef5d24` | 历史阻塞如实保留，不视作成功 |
| S0-02 基础环境复验 | `f83a733` | Rust GNU 最小程序和 MSVC C/SDK 探针通过；当时不证明 Rust MSVC/Tauri 构建，见[交接](S0-02.md) |
| S0-03 MSVC Release 实测及独立验收 | `76266bd` | MSVC build/test/clippy/fmt 通过，整树浮窗内存 FAIL，接受实验结论而非 GUI 全项通过；见[交接 §11–12](S0-03.md) |
| S0-04 定案、归档、协议和清理 | `0106540` | 锁定 Win32NativeFloating + TauriSettings，删除抛弃型本地分支/源码，保留关键原始证据；见[交接](S0-04.md) |
| 阶段总结 | 本文件所在提交 | 由阶段主会话单独提交，完整提交号以 `git log` 为准，避免自引用提交哈希 |

以上提交除既有 main 基线外均在阶段分支，待项目主会话总验收合入。

## 2. 独立会话与执行规范

- 依次通过文档化 `ConversationService/CreateConversation` 派发独立开发会话，**两次请求均显式 `model='pro'`**：
  - [S0-03 MSVC Release 实测](conversation://e4c297c6-88d0-4222-94d7-4db678f26eb0)。
  - [S0-04 M0 定案与清理](conversation://d1b0c7dd-41a9-4c21-9da8-1b994c389df6)。
- 每次创建后使用 `schedule(DurationSeconds=60)` 让出回合等待，通知后核对 GetConversation 与交接/证据文件；未将早期 IDLE 当任务完成。S0-03 曾在后台采样继续时短暂 IDLE，待最终交接和退出后才验收。
- S0-03 验收后才回切阶段分支并提交；S0-04 最终 IDLE 后独立检查、提交。开发会话未提交、未推送、未合并。
- [会话协议](../workflow/session-protocol.md)已写入显式 pro、schedule 等待、IDLE 不等于完成及证据验收规则。只使用正常 token 和文档化 API，没有修改权限、网络/TLS 或凭据配置。

## 3. 实测与架构结论

最新采样 Windows 11 `10.0.22631`、WebView2 `158.0.4370.61`，MSVC Release，核心四态各等待稳定约30秒、采5点，间隔至少5秒。主指标是**宿主+全部观测归属 WebView2 后代 Private Bytes 总和**；WS 仅辅助，不能与主指标混用。

| 状态 | 进程数 | Private Bytes 稳定 max | 结论 |
|---|---:|---:|---|
| 初始纯托盘 | 1 | 1.773 MiB | 低于20 MiB，亦低于20 MB |
| 设置销毁后纯托盘 | 1 | 6.773 MiB | 归属 WebView2 全退出；Private 达标，WS 27.781 MiB不能称达标 |
| 悬浮可见 | 7 | **144.246 MiB** | 超过60 MiB，约2.404倍；历史另一轮152.117 MiB亦 FAIL |
| 悬浮销毁后纯托盘 | 1 | 8.203 MiB | 归属 WebView2 全退出；Private 达标 |

应用正常退出 code0，追踪进程残留0；但 stderr 有 `Error removing system tray icon`，无残留不证明托盘图标视觉清理正确。

依据已批准设计 §7 回退规则，Stage4 锁定 **Win32NativeFloating + TauriSettings**。排除已测 PureTauriFloating 有数据支撑；**混合方案本阶段未实现、未测，不承诺其性能/交互通过**。Stage4 具体职责、安全路由和退出门槛见[定案](../specs/m0-spike-result.md)。该文区分 MB/MiB，Stage4 保守按十进制20/60 MB验收并同时报告 bytes/MiB/MB，不回写历史口径。

## 4. 验证命令及实际结果

工具链仅在命令子进程设置 `RUSTUP_HOME=E:\hajimi-tools\rustup`、`CARGO_HOME=E:\hajimi-tools\cargo`、PATH 前置 cargo bin，显式 `+stable-x86_64-pc-windows-msvc`。没有全局配置变更；依赖使用离线缓存。

原型删除前，开发会话与阶段主会话各自运行以下命令，**全部 exit0**（test均4 passed/0 failed）：

```powershell
# 历史执行命令：原型现已按授权删除，不是清理后可直接运行的入口。
cargo +stable-x86_64-pc-windows-msvc build --release --manifest-path spike/m0-floating-target/src-tauri/Cargo.toml --offline --locked
cargo +stable-x86_64-pc-windows-msvc test --manifest-path spike/m0-floating-target/src-tauri/Cargo.toml --offline --locked
cargo +stable-x86_64-pc-windows-msvc clippy --manifest-path spike/m0-floating-target/src-tauri/Cargo.toml --all-targets --offline --locked -- -D warnings
cargo +stable-x86_64-pc-windows-msvc fmt --manifest-path spike/m0-floating-target/src-tauri/Cargo.toml -- --check
```

- 主会话独立从原始整数 bytes 重算33行样本、进程数/5点/间隔/零残留，与报告一致；未仅凭子会话宣称接受结果。
- 清理后为纯文档/证据变更：重验归档清单24项 SHA256、22对源副本逐字节一致、暂存 Git blob 的SHA256全部一致；`* -text`仅用于证据目录保留原字节，未关闭diff检查。
- 新编写文档的 `git diff --cached --check` 通过；原始历史证据有CRLF/尾随空白等诊断，保留字节而非“修复”证据。完整 `--check`不宣称全绿。
- 根 workspace 仍 `members=[]`，没有业务 crate。未用空workspace测试伪装整阶段业务回归通过；S0-03的4项测试只覆盖路径/测量命令解析，不等于OS拖放。
- 对main的差异仅文档及纯证据；主Cargo/架构/批准设计/阶段计划/locales未改。main仍为 `e832d7187ff984b36f756a11db827c42b706c343`。

## 5. 清理与持续可审计证据

- `spike/m0-floating-target` tip为预期f83a733、stage祖先、无独有提交且无worktree占用，使用 `git branch -d` 正常删除。
- 定向删除原型目录内15个未跟踪文件及随后为空的spike父目录，清单见[S0-04](S0-04.md)。没有 `git clean`，未删除根target日志/构建缓存，未把原型代码/EXE合入stage或main。
- 归档入口：[证据索引](evidence/S0-03/README.md)、[SHA256清单](evidence/S0-03/SHA256SUMS.txt)、[原始进程样本](evidence/S0-03/msvc-20261213-0032/memory-samples.jsonl)、[独立复算](evidence/S0-03/stage-master-20261213/raw-audit.json)。本地target不再是未来唯一依据。
- 归档不含源码、测量脚本、EXE或缓存，不能仅凭归档重建抛弃型原型；不宣称逐次构建二进制可复现。
- 本阶段主会话自建 `.planning/` 为协调中间文件，不纳入交付；提交总结及最终验证后转存本会话工件目录，保留记录并恢复仓库干净。

## 6. 遗留风险与项目主会话验收

1. Explorer真实文件/目录/混合多项拖放路径及源完好性未测，单元测试不得代替系统交互。
2. 100%/150%/200%与跨DPI多屏、透明边缘/圆角点击及拖放命中、后方窗口输入待人工；本轮窗口DPI120和136×96只读未校准观察不能算通过。
3. 命令入口验证真实生命周期，不等于人工托盘/X点击；图标移除警告及幽灵图标风险须Stage4验证。
4. CIM轮询非原子快照，可能漏瞬态峰值/短命进程；稳定max不是全时上界。Private/WS与MB/MiB不得混用。
5. 原生混合方案必须在Stage4实现后重新Release整树测量，并补齐真实拖放/DPI/命中/资源释放和安全/本地化边界测试。
6. 原始进程command_line含本机路径/profile信息，公开仓库或外发前需审查隐私；脱敏应另产派生副本，不覆盖原始证据。

项目主会话请复核提交范围、归档哈希、定案与上述未测边界；认可后再合入main并派发Stage1。本阶段不替项目主会话执行总验收合并。
