# HAJIMI-Drop

轻量、安全、规则驱动的现代桌面文件自动整理工具（基于 Rust + Tauri v2，Windows 优先、预留跨平台接口）。

## 项目结构

采用现代 Rust Cargo Workspace + Tauri v2 标准分层，核心业务与系统适配/界面完全解耦：

```text
HAJIMI-Drop/
├── Cargo.toml                 # Rust Workspace 根配置
├── locales/                   # 统一多语言映射源（zh-CN.json / en-US.json，支持拿文件直译扩展）
├── docs/
│   ├── architecture.md        # 架构分层、安全边界与跨平台适配说明
│   ├── workflow/              # 三层会话开发协作协议与交接规范
│   ├── specs/                 # 已批准的设计文档与原型实测结论
│   └── plans/                 # 细粒度总计划与各阶段原子步骤计划
├── crates/
│   ├── hajimi-core/           # 跨平台纯核心（模型、模板、匹配、计划、安全执行、账本、监控、迁移）
│   ├── hajimi-platform/       # 平台适配 trait 与各 OS 实现（首版 windows/，后期 macos/ linux/）
│   ├── hajimi-ipc/            # 本地 IPC 协议（供 CLI 与桌面端共用）
│   └── hajimi-cli/            # 薄命令行入口（hajimi-drop）
└── apps/
    └── desktop/               # 标准 Tauri v2 桌面应用（src/ 轻量前端 + src-tauri/ Rust 壳）
```

## 开发前置环境（Windows）

- Git
- Rust stable (`rustup` / `rustc` / `cargo`)
- Visual Studio C++ Build Tools（勾选“使用 C++ 的桌面开发”）
- Node.js + `pnpm`
- Windows WebView2 Runtime

## 常用文档

- [设计文档](docs/specs/2026-12-12-hajimi-drop-design.md)
- [架构说明](docs/architecture.md)
- [总实施计划](docs/plans/master-plan.md)
- [三层会话协作协议](docs/workflow/session-protocol.md)
