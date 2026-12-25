# HAJIMI-Drop

HAJIMI-Drop 是一款 Windows 文件整理工具。把文件拖到悬浮框，就能按规则分类、移动或重命名。你也可以先收集不同目录的文件，预览整批操作后再决定是否执行。

[![License: CC BY-NC-SA 4.0](https://img.shields.io/badge/License-CC%20BY--NC--SA%204.0-lightgrey.svg)](LICENSE)

## 快速开始

本文介绍 `dev` 开发版。登录 GitHub，在 [Windows 开发版构建](https://github.com/wybjj1004/HAJIMI-Drop/actions/workflows/release.yml?query=branch%3Adev+event%3Apush) 中打开一次成功的运行，下载 **Artifacts** 下的压缩包并解压。安装版运行 `*-setup.exe`；便携版还需解压其中的 `*-portable.zip`，保留 `portable.flag`，运行 `hajimi-desktop.exe`。

第一次使用，建议先拿几个文件副本试跑：从托盘选择 **打开设置 → 规则与配置 → 预设规则**，指定整理根目录，添加需要的分类并 **保存更改**。在 **暂存篮** 开启 **收集拖到悬浮框的项目**，再拖入副本，点击 **生成统一预览**。核对目标路径后再批准。

| 想做什么 | 从哪里开始 | 关键操作 |
| --- | --- | --- |
| [跨目录分批收集，一次整理](docs/usage.md#暂存篮) | 暂存篮 | 先开启收集。关闭后，普通拖放可能直接执行。 |
| [找出内容相同的文件](docs/usage.md#重复清理) | 重复清理 | 勾选的是要移入回收站的副本，每组至少留一份。 |
| [换电脑后继续使用规则凭据](docs/usage.md#便携凭据库) | 通用设置 → 规则凭据 | 主密码无法找回。创建的是空库，不会导入 Windows 凭据。 |
| [先预览再从命令行执行](docs/usage.md#命令行) | `hajimi-drop.exe` | 默认仅预览，确认后再加 `--apply`。 |

便携包内阅读 README 时，可打开 [在线使用指南](https://github.com/wybjj1004/HAJIMI-Drop/blob/dev/docs/usage.md) 查看操作示例、备份和故障处理。

## 核心特性

- **规则与多配置集工作台**
  - 支持多套独立配置集（新建、切换、重命名、导入 JSON / 旧版 DropIt `.ini`、导出 JSON 以及安全删除配置）。
  - 内置 8 类开箱即用文件分类预设（图片、视频、音频、文档、压缩包、安装包、代码与字体），支持自定义整理根目录、单独或一键批量添加，以及规则编辑内快捷填入/追加扩展名。
  - 基础与高级双标签编辑器：支持适用对象（文件 / 文件夹 / 全部）、匹配模式（全部满足 / 任一满足 / 全部不满足 / 继续匹配）、多条件组合、懒加载元数据提取（Office OOXML、PDF、MP3 ID3、EXIF）、占位符模板与多步动作链。
  - 规则列表支持**双向半高跟手拖动排序**与键盘上下移动，松手一次性提交，取消无痕回滚。
- **原生轻量悬浮拖放框与系统托盘**
  - 悬浮拖放框基于纯 Win32 原生窗口绘制（零 WebView2 驻留开销），支持 4 种内置样式（`glass` / `fluent_dark` / `fluent_light` / `classic`）、36–160 px 自由尺寸、透明度调节、贴边自动隐藏、滚轮切换配置集以及按配置集绑定自定义图标。
  - 设置窗口按需创建、关闭释放，兼顾现代界面与低内存驻留。
- **目录监控与待审队列**
  - 支持多目录自动监控、`.dropitignore` 忽略规则、全局暂停/恢复与手动重新扫描；高风险动作（永久删除、覆盖冲突等）自动拦截转入「待审队列」由用户逐项确认。
- **暂存篮与重复清理**
  - 暂存篮按路径收集最多 500 项，使用生成预览时选中的配置。重复清理按大小、首尾抽样和完整 SHA-256 比对内容，确认前可更换保留的副本。
- **SQLite WAL 账本与条件验证撤销**
  - 所有操作先落盘意图再执行文件系统变更；历史与撤销页自动关联配对执行意图与结果，孤立未终结意图明确提示待核验，支持按状态、关键字与日期区间筛选及单条/整批条件撤销。
- **命令行工具（`hajimi-drop`）**
  - 默认 dry-run 预览，显式 `--apply` 执行；桌面宿主运行时自动通过本地 Named Pipe IPC 委托执行，保证监控防回环与配置可信校验集中一致。
- **安装版 / 便携版双模式与双语本地化**
  - 支持标准安装模式（`%APPDATA%\HAJIMI-Drop`）与便携模式（`portable.flag` 或程序同级 `data/` 目录）。
  - 内置简体中文（`zh-CN`）与英文（`en-US`）完整双语界面，支持在数据目录 `locales/*.json` 扩展自定义语言包。

## 安全与隐私边界

- **凭据与规则分开保存**：配置、配置备份、待审队列与 SQLite 账本只记录凭据引用 `secret_ref`。安装版及未启用独立库的便携版沿用当前用户的 Windows 凭据管理器。便携版也可选择单独的加密库。WebView 只能查询凭据是否存在，不能回读已保存的明文。
- **网络访问**：本地整理和查重无需联网。上传、发信和服务器指纹探测会连接指定服务器，启用目录监控前请核对关联规则。更新检查由用户手动触发，正式更新源尚未启用。
- **路径与执行安全**：核心与平台层拒绝 UNC 路径、Win32/NT 设备路径及符号链接/联接点（Reparse Point）；删除到回收站失败绝不降级为永久删除。

### 让凭据随便携目录一起移动

1. 在便携版打开 **通用设置 → 规则凭据 → 创建便携库…**。设置并确认独立的主密码，阅读提示并勾选确认。主密码按原样区分空格，长度为 1–1024 个 UTF-8 字节。请使用强密码并另行妥善保管，**遗忘后无法找回，备份也需要原主密码**。
2. 创建成功后，所有配置的规则改用新的空库，不会迁移、覆盖或删除 Windows 凭据。编辑规则，在 **高级条件与动作链 → 密钥引用 → 设置凭据…** 中为需要的引用重新录入动作口令或私钥。凭据更改立即生效，影响使用该引用的所有规则，取消规则编辑不会撤销它们。
3. 每次启动后，在「规则凭据」或规则编辑器里解锁。**关闭或最小化设置窗口不会锁定**，托盘中的监控和委托执行仍可取用凭据。离开前点击「立即锁定」或从托盘退出。锁定限制后续读取，不撤回已交给在途动作的凭据。库锁定或不可用时不会改用 Windows 凭据。

**备份与恢复**：一键配置备份不含凭据库。先从托盘退出，再复制整个便携目录，或将 `data/credentials.hjvault` 和 `data/credentials.hjvault.enabled` 成对备份到安全位置。复制后检查这两个文件都在；如果启动前两者均丢失，应用无法区分该目录和从未启用独立库的旧目录。错密可重新输入；文件缺失、损坏或持续无法解锁时，退出应用，检查介质、权限和版本，保留现有文件的副本，再从同一份备份恢复两文件，用原主密码解锁。不要删除标记或新建空库来修复。

**命令行**：先启动对应的便携桌面端并解锁，再对该端已加载的配置执行 `hajimi-drop run --config <profile.json> --apply <paths...>`。CLI 不接收主密码。检测到便携库或无法确认其状态时，离线 `--apply` 会拒绝包含加密、解密、上传或发信步骤的整批计划。检查、预览和不需要凭据的整理不要求解锁。

## 项目结构

采用 Rust Cargo Workspace + Tauri v2 分层架构，核心引擎零 UI / 零 OS 依赖：

```text
HAJIMI-Drop/
├── Cargo.toml                 # Rust Workspace 根配置
├── LICENSE                    # CC BY-NC-SA 4.0 许可协议正文
├── locales/                   # 内置多语言映射源（zh-CN.json / en-US.json）
├── docs/
│   ├── architecture.md        # 架构分层、安全边界与跨平台适配说明
│   ├── usage.md               # 整理、查重、便携凭据库和命令行操作指南
│   ├── workflow/              # 协作协议与交接规范
│   ├── specs/                 # 产品与技术设计文档
│   └── plans/                 # 阶段实施计划
├── crates/
│   ├── hajimi-core/           # 跨平台纯业务引擎（模型、模板、匹配、计划、安全执行、账本、撤销、监控、归档、加解密、迁移）
│   ├── hajimi-platform/       # 平台适配 trait 与 OS 实现（Windows Win32 / COM / WIC / Credential Manager + Mock）
│   ├── hajimi-ipc/            # 本地长度前缀 JSON IPC 协议（Windows Named Pipes）
│   └── hajimi-cli/            # 薄命令行入口（hajimi-drop）
└── apps/
    └── desktop/               # Tauri v2 桌面应用（无框架 TypeScript 前端 + Rust 宿主）
```

## 开发前置环境（Windows）

- Git
- Rust stable（`rust-version = 1.93` for desktop/cli/core；workspace 最低 `1.80`）
- Visual Studio C++ Build Tools（勾选「使用 C++ 的桌面开发」）
- Node.js 24+ 与 `pnpm`（`pnpm@10.26.2`）
- PowerShell 7.4+（`pwsh`，用于 CI / 探针 / 打包脚本）
- Windows WebView2 Runtime

## 常用开发与构建命令

```powershell
# 首次构建先准备依赖，后续脚本使用锁定的离线 Cargo 依赖
pnpm --dir apps/desktop install --frozen-lockfile
cargo fetch --locked

# 运行完整本地 CI 门禁（探针自测 + 前端单测与构建 + rustfmt + workspace 构建 + 严格 Clippy + 全量测试）
pwsh -File apps/desktop/scripts/windows-ci.ps1

# 前端测试与生产构建
pnpm --dir apps/desktop test
pnpm --dir apps/desktop build

# 启动桌面开发模式
pnpm --dir apps/desktop tauri dev

# 命令行工具（默认仅预览，加 --apply 执行）
cargo run -p hajimi-cli -- --help
cargo run -p hajimi-cli -- run --config <profile.json> <paths...>
cargo run -p hajimi-cli -- run --config <profile.json> --apply <paths...>

# 打包 Windows 发行版（NSIS 安装包 + 便携 ZIP + SHA256SUMS.txt）
pwsh -File apps/desktop/scripts/package-windows-release.ps1
```

## GitHub Actions 自动构建与发布

在 **Actions → Build and Release Windows** 查看[构建流程](.github/workflows/release.yml)。只验证开发版时，推送 `dev` 即可。**Run workflow 用于发布**，即使选择的是 `dev`。

- **推送 `dev`（仅验证）**：以本次推送的完整提交 SHA 检出代码，强制运行完整 Windows CI 并打包。构建作业只有仓库只读权限，不创建、移动或覆盖标签和 Release。
  - 选择对应 SHA 的成功运行，在 **Artifacts** 下载 `HAJIMI-Drop-dev-<完整 SHA>-windows-x64`（保留 14 天），解压后按 `SHA256SUMS.txt` 核对 NSIS 安装包和便携 ZIP。
- **手动发布（Run workflow）**：
  - 可在页面下拉框选择分支，或在 `ref` 中手动填写任意分支名、40 位完整提交 SHA 或短 SHA。
  - 在 `release_tag` 中自定义发布编号（如 `v1.0`、`v1.0.1`、`beta`、`v1.0.1-beta.1`），含 `alpha`/`beta`/`rc`/`dev`/`preview`/`nightly` 标记时默认识别为 **Pre-release**。
  - 可选是否先运行完整 CI 检查、是否保存为草稿及附加自定义更新说明。
- **标签触发**：推送 `v*` 格式标签自动执行完整 Windows CI 校验、打包 NSIS 安装包 + 便携 ZIP + `SHA256SUMS.txt` 并创建 GitHub Release。

两种发布方式都直接使用本次构建的 artifact。已有正式 Release 不可覆盖；仅当已有和本次 Release 均为预发布时，才允许更新同名标签和资产。

## 常用文档

- [Windows 使用指南](docs/usage.md)
- [设计文档](docs/specs/2026-12-12-hajimi-drop-design.md)
- [架构说明](docs/architecture.md)
- [总实施计划](docs/plans/master-plan.md)
- [三层会话协作协议](docs/workflow/session-protocol.md)

## 许可证（License）

Copyright © 2026 HAJIMI-Drop Contributors

本项目采用 **[Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International (CC BY-NC-SA 4.0)](LICENSE)** 国际许可协议发布：

- **署名（BY）**：使用、复制、修改或再分发本项目时，须保留原作者署名与本许可协议声明，并说明所做的修改。
- **非商业性使用（NC）**：**严禁任何形式的商业化使用、商业销售、付费捆绑或以盈利为目的的分发与运营**。
- **相同方式共享（SA）**：基于本项目修改、转换或派生的任何作品，必须以相同的 **CC BY-NC-SA 4.0** 协议发布和共享。

完整法律条款请查阅根目录 [LICENSE](LICENSE) 文件。
