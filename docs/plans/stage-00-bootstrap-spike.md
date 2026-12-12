# Stage 0 细粒度计划：工程初始化与 M0 悬浮框原型验证

所属阶段分支：`stage/s0-bootstrap-spike`（抛弃型原型分支：`spike/m0-floating-target`）  
验收标准：Windows 工具链可用，实测并书面定案悬浮拖放窗架构（`PureTauriFloating` 或 `Win32NativeFloating`），`main` 保持干净无原型垃圾代码。

---

### S0-01：创建独立仓库、现代目录规范与文档基线（项目主会话已完成）
- **范围**：`D:\Program_code\cloudflare_worker\HAJIMI-Drop` 初始化 `main` 分支、`.gitignore`、`.editorconfig`、`Cargo.toml`、`README.md`、`docs/architecture.md`、`docs/workflow/session-protocol.md`、`docs/specs/`、`docs/plans/`、`locales/{zh-CN,en-US}.json`。
- **验证**：`git status` 干净、`git log -1` 存在初始提交。

### S0-02：本机开发环境就绪核验（Rust + MSVC Build Tools + Tauri CLI）
- **范围**：检查并指引/确认 Windows 本机具备 `rustc`/`cargo`（Rust stable）、Visual Studio C++ Build Tools（MSVC x64）、`pnpm`、WebView2 Runtime。
- **验证**：在临时目录执行最小 `cargo check` 或 `rustc --version` + `link.exe` 检查均通过；若环境缺失，明确列出安装命令/步骤并暂停等待用户安装确认，不绕过环境要求。
- **交接文件**：`docs/handoffs/S0-02.md`

### S0-03：M0 抛弃型原型 — 托盘常驻内存与透明置顶悬浮框拖放实测
- **范围**：在独立分支 `spike/m0-floating-target` 搭建最小 Tauri v2 窗口原型：
  1. 系统托盘 + 主设置窗关闭后销毁释放 WebView；
  2. 96×96 无边框透明置顶悬浮框监听本地文件/文件夹原生拖放路径。
- **验证**：
  - Release 构建并实测纯托盘态内存（目标 `< 20 MB`）与悬浮框可见态内存（阈值 `<= 60 MB`）；
  - 实测本地文件、本地文件夹拖放路径准确性，及高 DPI / 透明边缘点击表现。
- **交接文件**：`docs/handoffs/S0-03.md`（记录实测数据，不合并原型代码到 `main`）

### S0-04：输出 M0 架构定案文档并清理抛弃型分支
- **范围**：基于 `S0-03` 实测数据编写 `docs/specs/m0-spike-result.md`，明确锁定 Stage 4 悬浮框实现方案（`PureTauriFloating` 或 `Win32NativeFloating + TauriSettings`），删除 `spike/m0-floating-target` 分支。
- **验证**：`main` / `stage/s0-bootstrap-spike` 中无残留原型源码，仅保留 `docs/specs/m0-spike-result.md` 与交接记录。
- **交接文件**：`docs/handoffs/S0-04.md`、`docs/handoffs/stage-00-summary.md`
