# Stage 4.5 细粒度计划：经典 DropIt 操作逻辑 × PecoFence / 现代桌面体验精修

所属阶段分支：`stage/s4.5-ux-polish`（从 `main` 的 `v0.1.0-m1` 之后切出）  
前置依赖：Stage 4 / M1（`v0.1.0-m1`）已合入 `main`。  
核心参考：
- **经典 DropIt 8.5**（`docs/handoffs/evidence/S1-03/GuideEN.txt`）：浮窗高频手势、4 字段极速规则表单、原生目录选择、列表快捷键、复制/跨 Profile 复制、未命中一键建规则、开机自启与 SendTo；
- **DayuanJiang/PecoFence**（`ui/settings.html`、`docs/THEMES.md`）：Windows 11 Fluent 2 深/浅双色语义体系、可视化样式预览卡片、`ⓘ` 轻提示减噪、外观调参桌面实时预览；
- **近几年现代桌面工具（Dropover / Hazel / Files App / LocalSend）**：轻盈圆角磨砂目标、自然语句式规则可读性、柔和语义胶囊标签、渐进披露与明确单主按钮。

**不可退让红线**：零重型前端框架、100% 离线、零硬编码文案（`zh-CN.json` 与 `en-US.json` key 严格一致）、严守 `tauri.conf.json` CSP（零内联样式/脚本）、纯 Win32 浮窗守住托盘 `< 20 MB` / 浮窗 `≤ 60 MB` 内存红线、高危/冲突必经 `ExecutionPlan` 审批；不做多实例并发、不做无审批永久删/擦除或硬编码 RC4 加密。

---

### S4.5-01：原生目录/文件选择、开机自启与 PecoFence 视觉减噪
- **文件**：`apps/desktop/src-tauri/src/{commands.rs,lifecycle.rs,main.rs}`（以及必要时 `apps/desktop/src-tauri/src/paths.rs` 或原生对话框模块）、`apps/desktop/index.html`、`apps/desktop/src/style.css`、`apps/desktop/src/main.ts`、`apps/desktop/src/views/FloatingTarget.ts`、`locales/{zh-CN,en-US}.json` 及对应 Rust/前端单测。
- **职责**：
  1. 提供纯 Win32 原生文件夹选择与图片文件选择 Tauri 命令（不引入臃肿依赖），在偏好设置（浮窗图片）处接入「浏览…」按钮，为规则目标和监控目录复用做好接口。
  2. 接入 `hajimi-platform` 已有的 `AutostartProvider`，在偏好设置新增「开机自启动」与「启动时隐藏到托盘」开关。
  3. 参考 PecoFence 减噪升级偏好设置：主题（跟随系统/浅色/深色）与浮窗 4 套样式改用**可视化缩略预览卡片**点击即选；将常驻长说明收进标题旁 **`ⓘ` 轻提示**，界面干净克制。
- **验证**：`pnpm --dir apps/desktop test`、`pnpm --dir apps/desktop build`、`cargo test --offline --locked -p hajimi-desktop`、双特性严格 Clippy、`cargo fmt --all -- --check`、`zh-CN`/`en-US` key 一致性测试全部通过。

### S4.5-02：悬浮框经典 DropIt 高频手势、多格式自定义图标与实时预览
- **文件**：`apps/desktop/src-tauri/src/{drop_window.rs,tray.rs,lifecycle.rs,probe.rs}`、`apps/desktop/src/views/FloatingTarget.ts`、`apps/desktop/index.html`、`apps/desktop/src/style.css`、`locales/{zh-CN,en-US}.json`。
- **职责**：
  1. **经典 DropIt 高频手势**：
     - 浮窗底部单行显示**当前活动 Profile 名称**（替代固定 `"拖放文件"`）；
     - 鼠标滚轮（`WM_MOUSEWHEEL`，可在设置中开关）直接循环切换活动 Profile 并实时刷新浮窗显示与持久化；
     - 双击浮窗（`WM_LBUTTONDBLCLK`）快速隐藏到托盘；
     - 「锁定浮窗位置」开关：锁定时仅按住 `Shift` 才允许拖动，防止拖放误移；
     - 「贴边自动隐藏」开关：贴近屏幕边缘时缩窄为半透明提示边，鼠标靠近滑出；
     - 按住 `Ctrl` 拖入文件夹到浮窗时，以安全的 **`Review` 模式 + 非递归**加入监控并通知确认（绝不静默启用 `Auto`）。
  2. **外观与实时预览**：
     - `FloatingSettings` 向后兼容扩展尺寸预设（`small` 84px / `medium` 104px 默认 / `large` 128px）及上述行为开关（均 `#[serde(default)]`）；
     - 自定义图标除 BMP 外支持 PNG / JPG / ICO 解码为 32-bit DIB，保留圆角透明外沿穿透与图片失效自动回退（支持按 Profile 独立绑定图标）；
     - 在设置页切换样式卡片、尺寸或拖动透明度滑块时，桌面浮窗**实时刷新预览**。
- **验证**：新增多 DPI 尺寸、滚轮切换、锁位+Shift、图片解码/回退、旧版 `floating.json` 兼容单测；全套桌面测试与严格 Clippy 通过；Release 探针确认托盘 `< 20 MB`、浮窗 `≤ 60 MB`、零 GDI/USER 句柄泄漏。

### S4.5-03：经典 DropIt 4 字段极速规则交互、快捷操作与未命中建规则
- **文件**：`apps/desktop/src/views/{RulesView.ts,DropPreview.ts,viewFormat.ts}`、`apps/desktop/src/views/viewFormat.test.ts`、`apps/desktop/src/style.css`、`locales/{zh-CN,en-US}.json`。
- **职责**：
  1. **4 字段极速规则表单 ↔ 高级模式无缝共用底层模型**：
     - 新建/编辑规则默认呈现经典 DropIt 4 字段：**① 规则名称 → ② 匹配文件（单行支持 `;` 多通配符与 `/` 排除、小开关切正则）→ ③ 执行动作 → ④ 目标位置（原生「浏览文件夹…」按钮 + 分类「插入占位符 ▾」下拉菜单，按文件/日期/EXIF/内容分组并附真实示例）**；规则 ID 自动生成；
     - 复杂多条件组（大小/日期/EXIF/内容 `All/Any/None`）、多动作流水线与 `continue_matching` 折叠在「高级条件与多步流水线」展开区，双向同步且不丢失手写字段。
  2. **高频列表效率与自然语句可读性（DropIt + Hazel）**：
     - 每行规则用清晰自然摘要呈现（`名称 · *.jpg; *.png → 移动到 D:\图片\{modified:YYYY-MM}`）；
     - 支持**双击行编辑**、**复制规则（Duplicate）**、**复制到其他 Profile（Copy to...）**、`Ctrl+N` 新建、`Del` 删除、`Ctrl+Click` 快捷启停；
     - 空配置状态提供 3 张一键入门安全示例模板卡片（按文件类型整理 / 快速压缩归档 / 照片按日期分类）。
  3. **审批预览窗联动**：
     - 预览中清晰展示单文件元信息（完整路径/大小/修改时间），对未命中规则的文件提供 **`+ 为 *.ext 创建规则`** 快捷入口直达规则编辑并预填模式；完整保留高危默认不选与二次批准铁律。
- **验证**：保留全部既有 47 项前端单测绿灯，并补充 4 字段 ↔ 高级模式往返、复制/跨 Profile 复制、快捷键与未命中建规则单测；`pnpm --dir apps/desktop build` 通过。

### S4.5-04：监控/历史精修、SendTo 系统集成与整阶段 CI/探针回归
- **文件**：`crates/hajimi-platform/src/windows.rs`（或 Shell/SendTo 适配模块）、`apps/desktop/src-tauri/src/{commands/operations.rs,lifecycle.rs}`、`apps/desktop/src/views/{WatchesView.ts,HistoryView.ts}`、`apps/desktop/src/style.css`、`locales/{zh-CN,en-US}.json`、`docs/handoffs/stage-04.5-summary.md`。
- **职责**：
  1. 监控页添加目录接入**原生「浏览文件夹…」按钮**，每条目录用 `SettingsCard` + 三态分段开关（`自动` / `待审` / `暂停`），`.dropitignore` 收进折叠区；历史页精简筛选条与撤销状态胶囊。
  2. 接入资源管理器「发送到（SendTo）」菜单集成开关（含便携模式退出清理选项）与全量 Profiles + 设置一键备份/恢复。
  3. 在 `$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'` 执行全量离线 CI（`windows-ci.ps1`）及完整 Release 探针（`s404-probe.ps1`、`s403-probe.ps1`），逐点复算 60 点整树内存达标并归档证据至 `docs/handoffs/evidence/S4.5-04/`，输出 `docs/handoffs/stage-04.5-summary.md` 交回项目主会话终验。
- **验证**：`windows-ci.ps1`、`s404-probe.ps1`、`s403-probe.ps1` 全部退出 0，M0 内存红线与退出零残留全部达标。
