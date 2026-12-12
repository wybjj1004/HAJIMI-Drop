# HAJIMI-Drop 架构说明

## 1. 分层原则

- **`crates/hajimi-core`（零 UI、零 OS 专用依赖）**：承载全部业务语义与数据安全边界，任何功能必须先在 `hajimi-core` 有自动化测试，再暴露给 CLI 或桌面端。
- **`crates/hajimi-platform`（薄系统适配层）**：通过 trait 封装操作系统能力（回收站、系统凭据库、开机自启、独占文件锁探测、外壳集成）。首版仅实现 `windows/`，后期适配 macOS / Linux 只需补充对应 OS 模块与打包流程，不重写核心。
- **`crates/hajimi-ipc`（薄本地通信协议层）**：定义长度前缀 JSON 协议与 Windows Named Pipe（后期 Unix Socket）收发，供 `hajimi-cli` 与 `apps/desktop/src-tauri` 共同依赖。
- **`crates/hajimi-cli`（薄命令行入口）**：`run` 默认 dry-run，`run --apply` 优先委托运行中的桌面实例执行以共享防循环抑制表。
- **`apps/desktop`（Tauri v2 薄桌面壳 + 轻量前端）**：最小化到托盘后销毁主设置窗口释放 WebView2 内存；所有文案全部走 `locales/*.json` 映射。

## 2. 核心数据流与安全铁律

```text
触发入口（悬浮拖放 / 托盘 / 目录监控 / CLI）
  → 事件去抖与规范路径路由（防同前缀误路由、跳过临时文件与 .dropitignore）
  → 规则匹配（默认首条命中即止，显式 continue_matching 才继续；单规则多动作流水线）
  → 确定性处理计划 ExecutionPlan（源快照 size/mtime、命中理由、冲突与高危标记）
  → 常规直出 或 预览审批（高危/双重扩展名 .pdf.exe 默认不勾选；Auto 遇高危入 Review 队列）
  → 执行前二次校验（源变化/新冲突拒绝执行，绝不静默改计划）
  → 安全提交（同盘原子重命名；跨盘临时文件/目录校验提交后删源；失败仅清理 OwnedArtifacts）
  → SQLite WAL 账本（逐项结果 + 带校验条件撤销 + 防回流保护）
```

## 3. 多语言映射架构

- 统一真相源：`locales/zh-CN.json`（默认主语言）、`locales/en-US.json`（内置英文）。
- Rust 核心层仅产出结构化消息 key 与参数（如 `risk.deceptive_executable`），不在核心写死自然语言文案。
- 运行时自动扫描用户/便携数据目录下的 `locales/*.json`（读取 `_meta: { code, name, native_name }`）；译者只需复制 JSON 翻译放入目录即可热扩展新语言，缺失 key 自动回退 `en-US` → `zh-CN`。
