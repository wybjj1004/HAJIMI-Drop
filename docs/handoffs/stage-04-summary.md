# Stage 4 桌面 MVP 交接

`stage/s4-desktop-mvp` 从 `8576018` 起步，十步产品实现（`S4-01`–`S4-10`）及 `S4-04 R1` 浮窗命中返修均已独立验收并提交至 `fd78112`。最新候选 `fd78112` 在本机 Windows 11 x64（`10.0.22631`，120 DPI）已完成**全量离线 CI（`windows-ci.ps1` 退出 0，Rust 408 项 + 前端 47 项零失败）**与**两套完整 Release 探针（`s404-probe.ps1` 与 `s403-probe.ps1` 均退出 0，60 点整树 Private Bytes 逐点复算达标，stderr 为空，退出零残留）**。按用户已拍板的 M1 放行策略，本阶段已满足合入 `main` 并打标签 `v0.1.0-m1` 的全部本机自动化、探针与闭环门槛；12 组跨系统/多屏 DPI 真机矩阵及部分手工桌面目视项已登记为 M1 已知待补项，留待 1.0 发行前补测。

## 候选包含的改动

| 步骤与交接 | 提交 | 可复核的行为 |
|---|---|---|
| [S4-01](S4-01.md) | `6c2fb25` | Tauri 设置、便携与安装路径解析 |
| [S4-02](S4-02.md) | `d02b697` | 内置简中和英文、动态语言包识别与缺项回退 |
| [S4-03](S4-03.md) | `e437dc6` | 单实例、托盘、按需创建设置、CLI 管道和后台监控 |
| [S4-04](S4-04.md) | `048138d` | Win32 浮窗、原生路径入口、低风险直出和审批分流 |
| [S4-05](S4-05.md) | `f9d7c6e` | 冻结计划与逐项结果。真实 WebView2 覆盖成功、跳过、源变化、冲突、失败和高危批准重置 |
| [S4-06](S4-06.md) | `2954bd2` | 多配置、规则编辑、排序、导入导出和旧 INI 预览迁移 |
| [S4-07](S4-07.md) | `95bc286` | 三种监控模式、忽略文件、持久待审、历史、条件撤销、Windows CI 与探针 |
| [S4-04 R1](S4-04.md#2026-12-15-浮窗返修交接) | `623f26a` | 统一圆角区域与实体底色修复 Explorer 命中、隐藏保存不弹显与未配对 UTF-16 整批拒绝 |
| [S4-08](S4-08.md) | `42f2e8f` | Windows 11 Fluent / PecoFence 主设置窗壳层、NavigationView 侧边栏、`SettingsCard`、深/浅/跟随系统三态主题与标题栏同步（`980×680`、最小 `720×520`、居中） |
| [S4-09](S4-09.md) | `0471144` | 经典 DropIt 紧凑规则表（Profile 工具条、Toggle Switch、条件/动作目标摘要、三段编辑器、等宽占位符芯片）、Fluent 审批弹窗、监控/待审/历史卡片化与实时角标同步 |
| [S4-10](S4-10.md) | `fd78112` | 原生 Win32 32-bit DIB 精绘浮窗（`glass`/`fluent_dark`/`fluent_light`/`classic` 向后兼容样式、抗锯齿矢量图标、DPI 缩放标题、非抢焦点悬停高光）与经典 DropIt 多语言右键快捷菜单（含 Profile 切换子菜单） |

另有 `dfcee4a` 更新项目会话流程，`27541b7` 校正 S4-05 界面证据，`9e43a0c` 归档 S4-07 证据，`4236e2e` 增补 `S4-08`–`S4-10` UI 精修计划与三层协作映射。

## `fd78112`（S4-10 / M1 终验候选）独立回归与探针

在仓库根目录、外置 `$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'` 与 PowerShell 7.7.1（解锁桌面）下串行执行全部门禁与探针：

```powershell
$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'
pwsh -NoProfile -File apps/desktop/scripts/windows-ci.ps1
pwsh -NoProfile -File apps/desktop/scripts/s404-probe.ps1
pwsh -NoProfile -File apps/desktop/scripts/s403-probe.ps1
```

- **全量离线 CI**：[ci.txt](evidence/S4-10/ci.txt) 与 [ci.exit](evidence/S4-10/ci.exit) 退出码 `0`。覆盖 `test-probes.ps1`、前端 **47 项**单测（0 失败 0 跳过）、`tsc --noEmit` + Vite 生产构建（23 modules）、`cargo fmt --all -- --check`、`cargo build --offline --locked --workspace`、工作区与 `hajimi-desktop`（默认 / `lifecycle-probe` / `custom-protocol`）严格 Clippy（`-D warnings`），以及 `cargo test --offline --locked --workspace -j 2` 共 **408 项** Rust 测试（31 组，0 失败、0 忽略、0 过滤，含完整 EXIF、未配对 UTF-16、Windows 平台/回收站/凭据集成测试、四样式 × 四 DPI 离屏 DIB 像素与右键菜单单测）。
- **完整 Release 探针**：[s404.exit](evidence/S4-10/s404.exit)（宿主机 PID 27132，120 DPI 实测 140×140）与 [s403.exit](evidence/S4-10/s403.exit)（宿主机 PID 35412）均退出 `0`，stderr 均为 0 字节，退出 5 秒后归属进程为零。探针版 `hajimi-desktop.exe` 为 `15,560,192` bytes，普通 `custom-protocol` Release 为 `15,453,696` bytes。
- **原生精绘与持久化证据**：[s404 事件](evidence/S4-10/s404/events.txt) 记录 `floating_saved visible=false x=321 y=246 opacity=54`、`floating_paint center=ffcd60 beside=6c573f alpha=224`（`ffcd60` 对应默认 `Glass` 样式 `#60cdff` 居中拖放箭头、`6c573f` 对应 `#3f576c` 磨砂渐变底面）、`floating_saved visible=true x=321 y=246 opacity=88`、`floating_destroyed gdi=8 user=8` 与销毁重建 HWND `11276154` → `11407226` 恢复 `(321, 246)`；低风险混合文件+目录直出、总是预览与 `.pdf.exe` 双扩展名分流预览、关窗与最小化两次销毁 WebView 均通过。[s403 管道记录](evidence/S4-10/s403/cli.txt) 与 [事件](evidence/S4-10/s403/events.txt) 显示二次启动退出 0、三项 CLI（中文重命名 0 / `.pdf.exe` 待审 1 / Profile 不匹配 1）与真实目录监控通知全部正常。
- **60 点整树内存复算（41 + 19）**：按 [s404 采样](evidence/S4-10/s404/samples.jsonl) 与 [s403 采样](evidence/S4-10/s403/samples.jsonl) 逐点核对 `sum(tree.private) == private`、`sum(tree.ws) == ws` 与 `tree.len == processes`（0 偏差），全部满足 M0 Private Bytes 门槛（隐藏/销毁 `< 20,000,000` bytes，浮窗可见 `≤ 60,000,000` bytes）：

| 状态（`fd78112` `s404` 探针） | 进程 | Private bytes | MB | MiB | WS bytes | WS MB | WS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| 托盘，浮窗隐藏（`tray_hidden`） | 1 | 3,239,936 | 3.240 | 3.090 | 15,966,208 | 15.966 | 15.227 |
| 浮窗显示（`floating_visible`） | 1 | 3,166,208 | 3.166 | 3.020 | 15,863,808 | 15.864 | 15.129 |
| 浮窗销毁，重建前（`floating_destroyed`） | 1 | 3,121,152 | 3.121 | 2.977 | 15,970,304 | 15.970 | 15.230 |
| 设置打开，单列开销（`settings_open`） | 7 | 209,981,440 | 209.981 | 200.254 | 441,638,912 | 441.639 | 421.180 |
| 设置关闭，浮窗可见（`settings_closed`） | 1 | 7,319,552 | 7.320 | 6.980 | 32,043,008 | 32.043 | 30.559 |

`s404` 转换期最大观测为 `246,632,448` / `465,379,328` bytes（`transition_8`，7 进程打开设置期间）；`s403` 的 `tray_initial`、`tray_after_close`、`tray_after_minimize` 稳定 Private 最大值分别为 `3,252,224`（`3.252 MB`）/ `7,049,216`（`7.049 MB`）/ `7,340,032`（`7.340 MB`）bytes（WS 最大值 `15,572,992` / `31,633,408` / `32,169,984` bytes），两探针 `after_exit` 均为 `0` 进程、`0` bytes。

## S4-04 浮窗返修与独立检查

Windows 11 单屏 125% 下，旧版 `s7d` 的无图浮窗左上为 (1154,501)，宽高均为 140 物理像素。专用 Explorer 窗口截图内预计中心为 (500,400)。无浮窗时已确认该点能清除选择。显示浮窗后，将 `中文 文件.txt` 和 `甲 目录` 一起拖向该点，未收到预览。点击该点仍清空后窗选择，从 (500,371) 起拖能框选后窗两项。两份原件内容保留，账本没有运行、待审或动作记录。[收尾前事件](evidence/S4-04-r1/s7d/before-teardown.txt)只有初始化和显示。[完整事件](evidence/S4-04-r1/s7d/events.txt)的三次投递均由后续自动步骤触发，宿主[退出 0](evidence/S4-04-r1/s7d/exit.txt)。工具未独立列出浮窗，坐标按缩放换算。实色 BMP 对照 `s7e` [显示后](evidence/S4-04-r1/s7e/events.txt)桌面锁屏，阶段主停止专用宿主，[退出 -1](evidence/S4-04-r1/s7e/exit.txt)，没有执行拖放。

原作者用离屏测试复现了中心像素为透明色。[返修](S4-04.md#2026-12-15-浮窗返修交接)改用统一圆角区域和实体底色，去掉保存设置时的强制显示和重新定位。阶段主[独立检查](evidence/S4-04-r1/checks.txt)覆盖桌面包默认配置 63 项、探针配置 64 项，两轮均零失败、零过滤。真实未配对 UTF-16 路径与普通路径整批拒绝，原件与 `U+FFFD` 同名对照文件均完好。离屏测试覆盖四种 DPI 的几何区域和 120 DPI 的默认绘制、洋红色 BMP、图片失效回退。格式、两种特性的严格 Clippy、Release 构建和探针脚本检查通过。探针版 15,493,120 bytes，普通版 15,413,760 bytes。

返修后的完整 Release 探针已串行通过，[s404](evidence/S4-04-r1/s404.exit)（PID 17188，120 DPI 实测 140×140）与 [s403](evidence/S4-04-r1/s403.exit)（PID 18072）均退出 0，stderr 为空，退出 5 秒后归属进程为零。[s404 事件](evidence/S4-04-r1/s404/events.txt)第 2 步命中 `floating_saved visible=false x=321 y=246 opacity=54`、`floating_paint center=665d12 beside=665d12 alpha=224` 与 `floating_saved visible=true x=321 y=246 opacity=88`；浮窗销毁重建 HWND 由 `986280` 变为 `1576104` 且恢复 `(321, 246)`。[s403 管道记录](evidence/S4-04-r1/s403/cli.txt)与[事件](evidence/S4-04-r1/s403/events.txt)显示二次启动、三项 CLI（0/1/1）及真实监控通知均正常。合计 60 点（41 + 19）整树样本已按 [s404 采样](evidence/S4-04-r1/s404/samples.jsonl) 与 [s403 采样](evidence/S4-04-r1/s403/samples.jsonl) 逐点复算，均满足 M0 Private Bytes 门槛（隐藏/销毁 `<20,000,000` bytes，可见 `<=60,000,000` bytes）：

| 状态（R1 探针） | 进程 | Private bytes | MB | MiB | WS bytes | WS MB | WS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| 托盘，浮窗隐藏 | 1 | 3,915,776 | 3.916 | 3.734 | 19,304,448 | 19.304 | 18.410 |
| 浮窗显示 | 1 | 3,780,608 | 3.781 | 3.605 | 19,283,968 | 19.284 | 18.391 |
| 浮窗销毁，重建前 | 1 | 3,727,360 | 3.727 | 3.555 | 19,484,672 | 19.485 | 18.582 |
| 设置打开，单列开销 | 7 | 184,614,912 | 184.615 | 176.062 | 404,959,232 | 404.959 | 386.199 |
| 设置关闭，浮窗可见 | 1 | 7,585,792 | 7.586 | 7.234 | 33,591,296 | 33.591 | 32.035 |

R1 转换观测最大值为 206,917,632 / 417,284,096 bytes（7 进程，打开设置期间）；`s403` 的 `tray_initial`、`tray_after_close`、`tray_after_minimize` 稳定 Private 最大值分别为 3,809,280 / 7,237,632 / 7,643,136 bytes（WS 最大值 18,898,944 / 31,207,424 / 31,633,408 bytes）。

隔离桌面手验使用同版 R1 探针（15,493,120 bytes）：
- `r1a`（默认无图浮窗，120 DPI 140×140，`always_preview=true`）：[收尾前事件](evidence/S4-04-r1/r1a/before-teardown.txt)记录真实 Explorer 拖入 `R1 混合\中文 文件.txt` 与 `R1 混合\甲 目录` 触发 `native_drop paths=2 preview=true`、`pending_previews count=1`、`preview_window_open id=drop-28756-1 label=settings`，关闭设置后浮窗保持可见；[收尾前配置](evidence/S4-04-r1/r1a/before-teardown.json)记录拖动后位置由 `(1154, 501)` 持久化为 `[1616, 470]`；[账本摘录](evidence/S4-04-r1/r1a/ledger.txt)确认两原件完好且 `runs|action_records|review_queue` 为 `0|0|0`；[完整事件](evidence/S4-04-r1/r1a/events.txt)收尾[退出 0](evidence/S4-04-r1/r1a/exit.txt)。
- `r1b`（有效 `solid.bmp` 实测）：显示浮窗（HWND 986902）后因用户按 Esc 暂停未执行交互，约 1,800 秒后超时收尾，[事件](evidence/S4-04-r1/r1b/events.txt)记录 `shutdown true true`，[退出 1](evidence/S4-04-r1/r1b/exit.txt)，[stderr](evidence/S4-04-r1/r1b/stderr.txt) 为 `tray.start_failed`。
- `r1c`（保存后图片失效回退实测）：已备隔离目录，尚未启动。

下文完整 CI 和内存数据对应 `95bc286`。

## `95bc286` 的独立回归

在仓库根目录、已缓存依赖的 PowerShell 7.4+ 下串行执行。CI 含本机 Windows 集成测试，使用隔离样本，回收站可能保留测试文件。探针在解锁桌面执行。构建取自外置 `release`，两个脚本分别复制 `lifecycle-probe` Release 到仓库 `target` 下的便携目录，并重建普通 `custom-protocol` Release。

```powershell
$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'
pwsh -NoProfile -File apps/desktop/scripts/windows-ci.ps1
pwsh -NoProfile -File apps/desktop/scripts/s404-probe.ps1
pwsh -NoProfile -File apps/desktop/scripts/s403-probe.ps1
```

- [CI 日志](evidence/S4-07/ci.txt)及[退出码](evidence/S4-07/ci.exit)记录离线探针测试、前端 38 项、生产构建、`cargo fmt --all -- --check`、锁定依赖的 workspace build、workspace 和两种桌面特性严格 Clippy 均成功。`cargo test --offline --locked --workspace -j 2` 共 400 项通过，失败、忽略、过滤均为 0，含损坏或超大 EXIF、未配对 UTF-16 单元和非 Unicode 管道输入。早期因 D 盘容量跳过 EXIF 的结果已由本轮覆盖。
- [s404](evidence/S4-07/s404.exit) 和 [s403](evidence/S4-07/s403.exit) 脚本各退出 0。主机分别为 PID 50512 和 18872，探针文件各 15,489,024 bytes。普通版 `release\hajimi-desktop.exe` 为 15,423,488 bytes。现场目录为 `target/s404-f87a81a1598646a1960390cd8732baf4` 和 `target/s403-eeb9ab696b7544dc883f8fd8c7667908`。手验探针另存于外置 `stage407-acceptance\probe.exe`。
- [管道记录](evidence/S4-07/s403/cli.txt)显示二次启动正常返回。关设置后，中文文件改名成功，双扩展名转待审，配置路径不匹配被拒，三项 CLI 分别退出 0、1、1。真实监控新文件产生通知事件。

## `95bc286` 的 Release 常驻内存达标

Windows 11 x64 `10.0.22631`，单屏 1920×1080，WebView2 `158.0.4370.61`。目标窗 120 DPI，112 逻辑像素对应实测 140×140 物理像素。[s404 逐进程数据](evidence/S4-07/s404/samples.jsonl)与[事件](evidence/S4-07/s404/events.txt)按时间对应。每态先等 30 秒再取 5 点，最短间隔 5.102 秒。下表为各列独立最大值。判定用整树 Private Bytes，隐藏或销毁须低于 20,000,000 bytes，可见须不超过 60,000,000 bytes。

| 状态 | 进程 | Private bytes | MB | MiB | WS bytes | WS MB | WS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| 托盘，浮窗隐藏 | 1 | 3,129,344 | 3.129 | 2.984 | 15,650,816 | 15.651 | 14.926 |
| 浮窗显示 | 1 | 3,092,480 | 3.092 | 2.949 | 15,679,488 | 15.679 | 14.953 |
| 浮窗销毁，重建前 | 1 | 3,047,424 | 3.047 | 2.906 | 15,679,488 | 15.679 | 14.953 |
| 设置打开，单列开销 | 7 | 182,087,680 | 182.088 | 173.652 | 401,154,048 | 401.154 | 382.570 |
| 设置关闭，浮窗可见 | 1 | 6,922,240 | 6.922 | 6.602 | 31,526,912 | 31.527 | 30.066 |

启动单点 Private/WS 为 3,117,056 / 15,273,984 bytes。转换观测最大值为 207,491,072 / 419,004,416 bytes，出现在打开设置期间。窗口 5832932 关闭销毁，重建为 400558480，最小化后再次销毁。[s403 采样](evidence/S4-07/s403/samples.jsonl)中 `tray_after_close` 与 `tray_after_minimize` 的 Private 最大值分别为 6,918,144 和 7,229,440 bytes，[事件](evidence/S4-07/s403/events.txt)均显示浮窗可见。

两个探针按 PID、创建时间、父进程和独立 WebView2 数据目录追踪归属。合计 60 个点的进程数、Private 和 WS 已逐点复算。两个宿主都报告 `shutdown true true`、退出 0、stderr 空，退出 5 秒后归属进程为零。CIM 轮询可能漏掉短命进程和瞬时峰值。退出前的 GDI/USER 计数只覆盖记录时点，托盘图标视觉清理仍需人工观察。

## 业务实测与恢复边界

- S4-06 的 `s6b` 初始为 Sort、Archive、Final pass，按钮上移后 Archive 在首位。`s6e` 从 `legacy-import` 切回 `docs`，真实拖动 Archive 到末尾并保存。点击 X 已销毁设置，探针再次关闭报错退出 1。`s6f`、`s6g` 冷启动分别核实按新顺序完成两项和选中配置、排序持久化，均退出 0。
- S4-07 的 [s7a 账本](evidence/S4-07/s7a/ledger.txt)和 [s7b 账本](evidence/S4-07/s7b/ledger.txt)摘录展示运行、待审决定及逐步结果。真实页面保存 `*.bak`、暂停转浅层 Review，绑定 `docs` 与当前 `zzz` 分离。A 批准一次并成功撤销。重开后 B、C 保留，预置递归 Auto 目录自动处理普通文件，高危项留待审。B 核对后改源，执行被拒。新版本只入队一次。文件名筛选仅返回对应运行的两行。
- 在隔离库中注入认领事务回滚，[真实窗口重建](evidence/S4-07/s7b/events.txt)后仅 #5 待查。主动查询确认未提交才恢复核对，账本未增加运行。多项同时丢回包由模拟 IPC 与生产脚本覆盖。部分复制成功后第二目标冲突、重启补扫不重放、组合筛选、整批倒序、目标变化和原位占用拒绝见 [S4-07 独立实测](S4-07.md#阶段主独立实测)及 CI 日志。
- 数据目录依赖支持事务的可写本地 NTFS。旧库缺审批证据的记录只可核对历史或拒绝，缺指纹的旧行按路径、大小和时间保守抑制。未完成的写入意图可能持续阻止目标自动处理。大型旧库升级耗时和真实断电恢复未实测。

## M1 已知延期项（1.0 发行前补测）

按用户已拍板的 M1 放行策略（见 `docs/plans/stage-04-desktop-mvp.md`）：本机 Win11 完成核心自动化 CI、完整 Release 探针与桌面闭环验证后可放行合入 `main` 并打标签 `v0.1.0-m1`；以下人工目视与跨设备项正式登记为 M1 已知待补项，留待 1.0 发行前补测：

1. **12 组跨系统 / 多屏 DPI 真机矩阵（延期至 1.0 前补测）。** Windows 10 与 Windows 11 x64 分别覆盖 100%（96 DPI）、150%（144 DPI）、200%（192 DPI）单屏及两两组合双向跨屏（编号 `10-A/B/C`、`11-A/B/C`、`10-AB/AC/BC`、`11-AB/AC/BC`），逐屏核对 `GetDpiForWindow`、物理边界、拖动锚点、清晰度与透明外沿/圆角后方测试窗输入穿透。当前本机单屏 125%（120 DPI）已完成尺寸、像素、拖动保位、重建及 4 种 DPI 离屏几何/DIB 单测覆盖。完整标准见 [M0 退出门槛](../specs/m0-spike-result.md#5-stage4-退出门槛全部需独立验收)。
2. **本机交互式目视抽验项（留待桌面手工体验复核）。** 新版 Fluent 深/浅主题主设置窗、紧凑规则表、原生 4 样式浮窗悬停与右键 Profile 切换子菜单、有效 BMP 冷启动（`r1b`）、图片失效回退（`r1c`）及托盘溢出区右键菜单/退出图标视觉清理，均已由离线单测与自动化探针覆盖逻辑与像素，可在日常实机使用中补充目视确认。
