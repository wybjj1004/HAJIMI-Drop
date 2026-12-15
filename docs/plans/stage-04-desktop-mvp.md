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
- **职责**：监控目录增删与 `Auto`/`Review`/`Paused` 切换、`.dropitignore` 编辑、持久化 `Review` 队列一键审批；历史按文件名/规则/时间筛选、逐项或整批验证撤销；完成全量端到端验证。
- **验证**：`cargo test --workspace`、`cargo clippy --workspace`、`pnpm build` 全部通过。

---

### S4-08：主设置窗壳层重构（PecoFence Windows 11 Fluent 布局、深浅主题与窗口适配）
- **参考**：`DayuanJiang/PecoFence`（`ui/settings.html` 的 Windows 11 Fluent 视觉规范）与经典 DropIt 紧凑桌面应用习惯；**不引入重型前端框架**，严格遵守 `tauri.conf.json` CSP（零内联脚本/样式）与全量 `locales/*.json` 多语言查表（零硬编码）。
- **文件**：`apps/desktop/src-tauri/src/lifecycle.rs`、`apps/desktop/index.html`、`apps/desktop/src/style.css`、`apps/desktop/src/main.ts`、`apps/desktop/src/views/FloatingTarget.ts`、`locales/{zh-CN,en-US}.json`（及主题工具/测试模块）。
- **职责**：
  1. 窗口壳层：主设置窗设定合理默认尺寸（如 `980×680`、最小 `720×520`、居中打开）与系统标题栏深/浅色同步，同时严格保留关闭/最小化即销毁 WebView 与纯托盘 `< 20 MB` 内存契约。
  2. Fluent 导航与主题系统：重构为**左侧 NavigationView 侧边栏（含系统自带 `Segoe Fluent Icons` / `Segoe MDL2 Assets` 图标与待审角标）+ 右侧内容区**；落地 Windows 11 深色/浅色语义 CSS Token（`system` / `dark` / `light` 三态切换并持久化），偏好设置与悬浮框设置区块改造成 Windows 11 `SettingsCard`（图标 + 标题 + 副标题 + 右侧控件）。
- **验证**：`pnpm --dir apps/desktop test`（含主题切换/回退测试）、`pnpm --dir apps/desktop build`、`cargo test -p hajimi-desktop`、`cargo clippy`、`zh-CN.json` 与 `en-US.json` key 一致性测试全部通过。

### S4-09：业务视图精修（经典 DropIt 紧凑规则表、审批弹窗、监控与历史卡片化）
- **文件**：`apps/desktop/src/views/{RulesView.ts,DropPreview.ts,WatchesView.ts,HistoryView.ts,panel.ts}`、`apps/desktop/src/style.css`、`locales/{zh-CN,en-US}.json`（按需补 UI 文案 key）。
- **职责**：
  1. **规则与配置（`RulesView.ts`）**：参考经典 DropIt Associations 风格——顶部紧凑 Profile 操作条（切换/新建/导出/导入旧 `.ini`），规则列表改为高辨识度紧凑行/卡片（拖拽手柄、序号、启用开关、名称、条件摘要徽章、动作与目标摘要、排序与展开编辑），展开区按基础/条件/动作清晰分层，占位符可一键点击插入，保留底部粘性保存栏及既有草稿冲突恢复契约。
  2. **预览审批（`DropPreview.ts`）**：改造为 Fluent 模态对话框，清晰呈现来源、命中规则与原因、步骤路径流向（`from → to`）、冲突/高危语义色徽章与高危二次确认区，逐项结果使用清晰状态徽章。
  3. **监控、待审与历史（`WatchesView.ts`、`HistoryView.ts`）**：采用 SettingsCard 风格统一监控目录、模式状态标签、`.dropitignore` 折叠编辑、待审恢复卡片与历史筛选/撤销面板，**不破坏既有审批认领、丢包恢复与撤销校验逻辑**。
- **验证**：`pnpm --dir apps/desktop test`、`pnpm --dir apps/desktop build`、`cargo test -p hajimi-desktop` 全部通过，所有既有 DOM 交互和恢复测试保持绿灯。

### S4-10：原生 Win32 悬浮拖放框视觉精修、经典 DropIt 右键快捷菜单与 M1 收口验收
- **文件**：`apps/desktop/src-tauri/src/{drop_window.rs,tray.rs,lifecycle.rs,commands.rs,probe.rs}`、`apps/desktop/src/views/FloatingTarget.ts`、`locales/{zh-CN,en-US}.json`。
- **职责**：
  1. **原生视觉升级**：保持纯 Win32 无 WebView 架构、圆角外沿透明穿透与 R1 命中/隐藏保存/UTF-16 整批拒绝契约；向后兼容扩展 `FloatingSettings.style`（`#[serde(default)]`，支持 `glass` 默认磨砂质感、`fluent_dark`、`fluent_light`、`classic`），无自定义 BMP 或图片失效回退时，用原生 GDI/32-bit DIB 绘制细腻圆角渐变底面、1px 玻璃高光描边、居中精绘拖放箭头图标与简洁小标题（支持 Per-Monitor DPI 清晰缩放与非抢焦点悬停高光），保留有效 BMP 自定义换肤；偏好设置页同步提供样式预设选择。
  2. **经典 DropIt 浮窗右键快捷菜单**：在浮窗接收 `WM_RBUTTONUP` / `WM_CONTEXTMENU` 时弹出原生多语言快捷菜单——切换活动 Profile 子菜单（带当前勾选并持久化）、打开规则与设置、暂停/恢复全部监控、隐藏悬浮框、退出；零硬编码文案。
  3. **M1 最终回归与探针**：在 `CARGO_TARGET_DIR=E:\hajimi-s4-stage04-target` 运行全量 `windows-ci.ps1`、`s404-probe.ps1`、`s403-probe.ps1`，确认 M0 内存红线（托盘 `< 20 MB`、浮窗 `≤ 60 MB`、退出零残留），并更新 `docs/handoffs/stage-04-summary.md` 与证据归档。
- **M1 放行策略（用户已拍板）**：本机 Win11 完成核心自动化 + 探针 + 桌面闭环验证后可放行合入 `main` 并打标签 `v0.1.0-m1`；12 组跨系统/多屏 DPI 真机矩阵登记为 M1 已知待补项，留待 1.0 发行前补测。
- **阶段汇总**：`docs/handoffs/stage-04-summary.md`
