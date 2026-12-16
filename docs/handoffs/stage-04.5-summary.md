# Stage 4.5 体验精修阶段交接（经典 DropIt × PecoFence）

`stage/s4.5-ux-polish` 从 `4fb36bf` 起步，四步原子产品改动（`S4.5-01`–`S4.5-04`）均按三层会话协议由独立开发子会话实现并经阶段主会话独立核查 diff、重跑全套单测/构建/格式/严格 Clippy 后串行提交至 `3ffb236`。候选 `3ffb236` 在本机 Windows 11 x64（120 DPI、解锁桌面）已完成**全量离线 CI（`windows-ci.ps1` 退出 `0`，Rust **435** 项 + 前端 **69** 项零失败零忽略，零修改 `Cargo.lock`）**与**两套完整 Release 探针（`s404-probe.ps1` 与 `s403-probe.ps1` 均退出 `0`，60 点整树内存逐点复算 0 偏差且全部满足 M0 Private Bytes 红线，stderr 均为 0 字节，退出 5 秒后归属进程为零）**。

## 提交清单（`4fb36bf..3ffb236`）

| 步骤与交接 | 提交 | 可复核的行为 |
|---|---|---|
| [S4.5-01](S4.5-01.md) | `8fefb66` | 纯 Win32 `IFileOpenDialog` 原生文件夹与图像选择器、接入 `AutostartProvider`（「开机自启动」与「启动时隐藏到托盘」`startup.json` 原子持久化）、PecoFence 减噪偏好设置（主题与 4 套浮窗样式可视化缩略预览卡片、`ⓘ` 轻提示） |
| [S4.5-02](S4.5-02.md) | `6839046` | 经典 DropIt 浮窗高频手势（底部单行显示活动 Profile 名、`WM_MOUSEWHEEL` 滚轮切配置、`WM_LBUTTONDBLCLK` 双击收起至托盘、锁定位置 + `Shift` 拖动、贴边自动隐藏半透明感应条、`Ctrl`+拖入文件夹以安全 `Review` + 非递归加入监控并通知确认）、向后兼容 `FloatingSettings`（`small` 84px / `medium` 104px / `large` 128px）、纯 Win32 WIC 多格式（PNG/JPG/ICO/BMP）32-bit 预乘 BGRA 解码与按 Profile 绑定图标、设置修改实时预览 |
| [S4.5-03](S4.5-03.md) | `a72653e` | 经典 DropIt 4 字段极速规则表单（① 名称 → ② 匹配文件支持 `;` 多通配符与 `/` 排除及正则切换 → ③ 动作 → ④ 目标位置含原生「浏览文件夹…」与分类「插入占位符 ▾」）↔ 可折叠高级模式无损共用底层模型；自然语言规则摘要、双击编辑、复制/跨 Profile 复制、`Ctrl+N` / `Del` / `Ctrl+Click` 快捷键、空配置 3 张安全入门模板；审批预览窗单文件元信息与未命中 `+ 为 *.ext 创建规则` 直达（保留高危默认不选与二次批准铁律） |
| [S4.5-04](S4.5-04.md) | `3ffb236` | 监控页原生「浏览文件夹…」、`SettingsCard` + 内联三态分段开关（`自动`/`待审`/`暂停`）、折叠 `.dropitignore`；历史页紧凑单行筛选条与撤销状态胶囊；资源管理器「发送到（SendTo）」COM 快捷方式集成（含便携模式退出清理选项与 `--send-to` 单实例命名管道/冷启动转发）；全量 Profiles + 设置一键原子备份与先验校验恢复；整阶段 CI 与双 Release 探针证据归档 |

## `3ffb236` 整阶段离线 CI 与 Release 探针回归

在仓库根目录、外置 `$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'` 下串行执行：

```powershell
$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'
pwsh -NoProfile -File apps/desktop/scripts/windows-ci.ps1
pwsh -NoProfile -File apps/desktop/scripts/s404-probe.ps1
pwsh -NoProfile -File apps/desktop/scripts/s403-probe.ps1
```

- **全量离线 CI**：[ci.txt](evidence/S4.5-04/ci.txt) 与 [ci.exit](evidence/S4.5-04/ci.exit) 退出码 `0`。
  - `test-probes.ps1`：通过。
  - 前端单测：`pnpm --dir apps/desktop test` 共 **69 项**通过、0 失败（较 M1 基线 47 项净增 22 项，覆盖主题/浮窗预览卡片、4 字段↔高级双向无损往返、复制/跨 Profile 复制、快捷键、入门模板、未命中建规则、监控三态分段与 `.dropitignore` 折叠、历史撤销状态胶囊、SendTo 与全量备份 IPC、`zh-CN`/`en-US` key 100% 一致性及 `index.html` CSP 静态核查）。
  - 前端生产构建：`pnpm --dir apps/desktop build`（`tsc --noEmit && vite build`，26 modules）通过。
  - Rust 格式/离线构建/严格 Clippy：`cargo fmt --all -- --check`、`cargo build --offline --locked --workspace`、工作区与 `hajimi-desktop`（默认 / `lifecycle-probe` / `custom-protocol`）严格 Clippy（`-D warnings`）全部退出 `0`，`Cargo.lock` 全程零修改。
  - Rust 测试：`cargo test --offline --locked --workspace -j 2` 共 **435 项**通过（27 个非空测试组，0 失败、0 忽略；较 M1 基线 408 项净增 27 项，含 Win32 原生对话框、WIC 多格式图像解码、SendTo 隔离目录所有权保护、`NameGlob` `;`/`/` 匹配、跨 Profile 复制规则、`Ctrl`+拖入安全监控、`DropPaths` IPC 与全量备份/恢复测试）。
- **完整 Release 探针**：
  - [s404.exit](evidence/S4.5-04/s404.exit) 退出 `0`（现场目录 `target/s404-1502a7be10ac424ebe77bb05cb01ce3f`，`stderr.txt` 与 `second.stderr.txt` 均为 `0` 字节，退出 5 秒后归属进程为 `0`）。探针版 `hajimi-desktop.exe` 为 `16,555,520` bytes，普通 `custom-protocol` Release 为 `16,498,176` bytes。
  - [s404 事件](evidence/S4.5-04/s404/events.txt) 记录：120 DPI 下默认 `Medium`（104 逻辑像素）实测 `130×130` 物理像素，`floating_saved visible=false/true x=321 y=246 opacity=54/88`，`floating_paint center=ffcd60 beside=6d583f alpha=224`，GDI/USER 句柄计数 `floating_show (gdi=8 user=9)` → `floating_hide (gdi=8 user=9)` → `floating_destroyed (gdi=8 user=8)` → `floating_rebuilt (gdi=8 user=9)`（零句柄泄漏），销毁重建 HWND `3082470` → `3213542` 恢复 `(321, 246)`；低风险混合文件+目录直出、总是预览与 `.pdf.exe` 双扩展名分流预览、关窗与最小化两次销毁 WebView 及 `shutdown true true` 全部通过。
  - [s403.exit](evidence/S4.5-04/s403.exit) 退出 `0`（现场目录 `target/s403-9c0fc367ae8746529b3c7b9c153b4dd2`，宿主 PID `38128`，二次实例 PID `34840` 退出 `0`，`stderr.txt` 为 `0` 字节，退出 5 秒后归属进程为 `0`）。[s403 管道记录](evidence/S4.5-04/s403/cli.txt)与[事件](evidence/S4.5-04/s403/events.txt)验证二次启动退出 `0`、三项 CLI（中文重命名 `0` / `.pdf.exe` `NeedsReview` `1` / `ProfileMismatch` `1`）、真实目录监控通知及 `shutdown true true` 全部正常。

## 60 点整树内存逐点复算（41 + 19）

按 [s404 采样](evidence/S4.5-04/s404/samples.jsonl)（41 点）与 [s403 采样](evidence/S4.5-04/s403/samples.jsonl)（19 点）逐点核对 `sum(tree.private) == private`、`sum(tree.ws) == ws` 与 `tree.len == processes`，**60 点偏差为 0**，全部满足 M0 Private Bytes 门槛（隐藏/销毁 `< 20,000,000` bytes，浮窗可见 `≤ 60,000,000` bytes）：

| 探针与状态 | 采样点数 | 最大进程数 | 最大 Private bytes | MB | MiB | 最大 WS bytes | WS MB | WS MiB | M0 门槛判定 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| `s404` `tray_hidden`（托盘，浮窗隐藏） | 5 | 1 | 3,235,840 | 3.236 | 3.086 | 15,839,232 | 15.839 | 15.105 | 通过（`< 20 MB`） |
| `s404` `floating_visible`（浮窗显示） | 5 | 1 | 3,207,168 | 3.207 | 3.059 | 15,892,480 | 15.892 | 15.156 | 通过（`≤ 60 MB`） |
| `s404` `floating_destroyed`（浮窗销毁） | 5 | 1 | 3,170,304 | 3.170 | 3.023 | 16,048,128 | 16.048 | 15.305 | 通过（`< 20 MB`） |
| `s404` `settings_open`（设置打开，单列开销） | 5 | 7 | 196,120,576 | 196.121 | 187.035 | 417,828,864 | 417.829 | 398.473 | 单列观察 |
| `s404` `settings_closed`（设置关闭，浮窗可见） | 5 | 1 | 6,975,488 | 6.975 | 6.652 | 31,907,840 | 31.908 | 30.430 | 通过（`≤ 60 MB`） |
| `s404` `minimized`（最小化销毁 WebView） | 1 | 1 | 7,876,608 | 7.877 | 7.512 | 32,292,864 | 32.293 | 30.797 | 通过（`≤ 60 MB`） |
| `s404` `after_exit`（退出 5 秒后） | 1 | 0 | 0 | 0.000 | 0.000 | 0 | 0.000 | 0.000 | 零残留 |
| `s403` `tray_initial`（启动托盘常驻） | 5 | 1 | 3,190,784 | 3.191 | 3.043 | 15,425,536 | 15.426 | 14.711 | 通过（`< 20 MB`） |
| `s403` `tray_after_close`（关窗后常驻） | 5 | 1 | 7,217,152 | 7.217 | 6.883 | 29,704,192 | 29.704 | 28.328 | 通过（`< 20 MB`） |
| `s403` `tray_after_minimize`（最小化后常驻） | 5 | 1 | 7,692,288 | 7.692 | 7.336 | 29,970,432 | 29.970 | 28.582 | 通过（`< 20 MB`） |
| `s403` `after_exit`（退出 5 秒后） | 1 | 0 | 0 | 0.000 | 0.000 | 0 | 0.000 | 0.000 | 零残留 |

`s404` 转换期最大观测为 `transition_8`（打开设置期间，7 进程：`226,713,600` Private / `435,990,528` WS bytes）；两探针退出后归属进程均为 `0`。

## 架构与安全红线核验

- **零重型框架 & 100% 离线**：纯 TypeScript + CSS 与纯 Rust/Win32 COM（`IFileOpenDialog` / `IFileSaveDialog` / WIC / `IShellLinkW`），全程零网络依赖、`Cargo.lock` 零变更。
- **严守 `tauri.conf.json` CSP**：静态扫描确认零内联 `style=`、零 `<style>`、零内联脚本、`onclick=` 及 `innerHTML`。
- **零硬编码文案**：`locales/zh-CN.json` 与 `locales/en-US.json` key 集合及参数由自动化单测验证 100% 一致。
- **审批与安全边界不变**：`Ctrl`+拖入文件夹严格仅以 `MonitorMode::Review` + `recursive: false` 加入监控；SendTo `--send-to` 路径经 `DesktopHost::drop_paths` 完整走 `ExecutionPlan` 高危/冲突审批门禁；全量备份恢复在修改磁盘前全量预检，不自动开启 OS 自启/SendTo，不自动执行任何规则；预览窗高危默认不选与二次批准保持不变。

## 已知限制与待人工目视复核项

1. **原生 GUI 弹窗与真机桌面交互手势**：无头 CI 与自动化探针不弹出阻塞式系统文件对话框（`IFileOpenDialog`/`IFileSaveDialog`）或修改测试机真实 HKCU/SendTo，也未注入合成鼠标滚轮/物理双击/`Shift` 拖动/贴边滑出/Explorer 右键 SendTo 点击；上述逻辑均已拆分为纯函数与隔离目录/Mock 后端单测覆盖，建议在日常桌面实机使用时补充目视与交互抽验。
2. **EXIF 模板占位符边界**：`hajimi-core::Template::parse` 当前支持文件/日期/计数器占位符而未实现 `{exif:...}` 目标路径插值（EXIF 匹配条件已支持）；占位符菜单的 EXIF/照片分组提供合法照片日期占位符并标注 EXIF 条件入口，确保所有插入模板均可通过 `Planner::validate_profile`。
3. **12 组跨系统 / 多屏 DPI 真机矩阵**：仍按 M1 登记策略留待 1.0 发行前补测。
