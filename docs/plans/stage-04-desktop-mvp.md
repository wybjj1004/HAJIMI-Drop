# Stage 4 细粒度计划：Tauri 桌面壳、多语言与 M1 MVP 界面

所属阶段分支：`stage/s4-desktop-mvp`  
前置依赖：Stage 3 验收合入 `main`，且严格遵循 `docs/specs/m0-spike-result.md` 的悬浮窗架构定案。

---

### S4-01：初始化 `apps/desktop`（Tauri v2 + Vite + 轻量 TypeScript）与便携/安装路径探测
- **文件**：`Cargo.toml`（加入 `apps/desktop/src-tauri`）、`apps/desktop/{package.json,tsconfig.json,vite.config.ts,index.html}`、`apps/desktop/src-tauri/{Cargo.toml,tauri.conf.json,src/main.rs,src/paths.rs}`。
- **职责**：搭建极简无臃肿依赖的 Tauri v2 壳；实现便携模式（同目录 `portable.flag` 或可写 `data/`）与安装模式（`%APPDATA%\HAJIMI-Drop`）统一路径解析。
- **验证**：`pnpm build`、`cargo check --workspace` 与便携/安装路径解析单测通过。

### S4-02：可插拔多语言引擎（`zh-CN` 主语言 / `en-US` / 运行时 `locales/*.json`）
- **文件**：`locales/{zh-CN.json,en-US.json}`、`apps/desktop/src-tauri/src/i18n.rs`、`apps/desktop/src/i18n/index.ts`、`apps/desktop/src/i18n/i18n.test.ts`（及 Rust 侧 key 一致性测试）。
- **职责**：打包内置 `zh-CN`（默认）与 `en-US`；提供 Tauri 命令 `list_locales`/`load_locale` 自动扫描数据目录 `locales/*.json`（读取 `_meta`）；缺失 key 自动回退 `en-US` → `zh-CN`；前端与托盘菜单全部查表渲染，零硬编码。
- **验证**：`zh-CN.json` 与 `en-US.json` key 集合完全一致测试、外部放入临时 `ja-JP.json` 热识别与缺失 key 回退测试。

### S4-03：系统托盘、闲时销毁主窗与 IPC 服务宿主
- **文件**：`apps/desktop/src-tauri/src/{tray.rs,lifecycle.rs,commands.rs}`。
- **职责**：托盘图标与多语言右键菜单（打开设置、显示/隐藏悬浮框、暂停全部监控、退出）；关闭/最小化主设置窗时销毁 WebView 实例保持纯托盘态 `< 20 MB`；启动后台 `WatchEngine` 与 `hajimi-ipc` Named Pipe 服务。
- **验证**：单实例防重复启动、关窗后托盘仍响应 `hajimi-drop run --apply` IPC 请求并测得常驻内存达标。

### S4-04：悬浮拖放目标框（按 M0 结论落地）与执行路由
- **文件**：`apps/desktop/src-tauri/src/drop_window.rs`、`apps/desktop/src/views/FloatingTarget.ts`。
- **职责**：按 `docs/specs/m0-spike-result.md` 实现悬浮拖放框（支持换图/透明度/位置记忆）；拖入文件/文件夹后先调用 `Planner::build_plan`，常规无冲突低风险项按设置直出，若开启“总是预览”或存在冲突/高危则拉起主窗口的 `PreviewModal`。
- **验证**：低风险文件拖入直出并记录历史；`.pdf.exe` 或冲突文件自动弹出预览审批。

### S4-05：预览审批弹窗 `PreviewModal`
- **文件**：`apps/desktop/src/views/PreviewModal.ts`、`apps/desktop/src/api/index.ts`。
- **职责**：展示来源路径、命中规则与结构化原因、展开目标、冲突/高危标记；高危与双重扩展名默认不勾选；支持单选/全选、刷新重算计划、提交执行并逐项展示 `Success/Skipped/Stale/Conflict/Failed` 结果。
- **验证**：前端构建通过 + 手动核验 Stale/Conflict 拒执提示与逐项反馈。

### S4-06：Profile / 规则可视化编辑器与旧版 DropIt `.ini` 导入向导
- **文件**：`apps/desktop/src/views/RulesView.ts`。
- **职责**：支持多 Profile 切换/导入导出、规则拖拽排序、条件组（`All`/`Any`/`None`）、单规则多动作配置、显式 `continue_matching` 开关、占位符提示、以及选择旧版 DropIt `.ini` 预览迁移告警后导入。
- **验证**：创建/编辑/持久化规则后重启保持不变；导入旧版 `.ini` 正确展示告警与转换结果。

### S4-07：监控目录/待审队列面板、历史与撤销面板及 M1 端到端验收
- **文件**：`apps/desktop/src/views/{WatchesView.ts,HistoryView.ts}`、`apps/desktop/src/main.ts`。
- **职责**：监控目录增删与 `Auto`/`Review`/`Paused` 切换、`.dropitignore` 编辑、持久化 `Review` 队列一键审批；历史按文件名/规则/时间筛选、逐项或整批验证撤销；完成全量端到端验证并打里程碑 tag `v0.1.0-m1`。
- **验证**：`cargo test --workspace`、`cargo clippy --workspace`、`pnpm build` 全部通过，端到端检查清单 100% 绿灯。
- **阶段汇总**：`docs/handoffs/stage-04-summary.md`
