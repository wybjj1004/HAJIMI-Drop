# M0 Spike 定案：Win32NativeFloating + TauriSettings

- 日期：2026-12-13；状态：**架构定案，不是混合方案验收通过**。
- 依据：[已批准设计 §7](2026-12-12-hajimi-drop-design.md#7-原版-21-种动作的分阶段覆盖与路线图)、[S0-03 §11–12](../handoffs/S0-03.md#11-最新-msvc-release-独立复测2026-12-13-0032-轮utc0800)、[证据归档](../handoffs/evidence/S0-03/README.md)。
- Stage4 锁定 **`Win32NativeFloating + TauriSettings`**：悬浮拖放目标使用轻量 Win32 原生窗；设置/规则/审批等复杂界面保留 Tauri。设置关闭时销毁 WebView，而非仅隐藏。

> [!IMPORTANT]
> **排除 PureTauriFloating 有整树内存实测依据；混合方案尚未实现、未测，性能、拖放和视觉交互均须 Stage4 验证。** 按批准设计的回退条件定案，不以尚未补齐的人工项目阻止内存 FAIL 触发回退，也不把回退决定当作 Win32 已达标。

## 1. 门槛和测量口径

原设计写纯托盘 `<20 MB`、悬浮可见 `<=60 MB`（超过即回退）。**十进制 MB = 1,000,000 bytes；二进制 MiB = 1,048,576 bytes**，两者不等价。S0-03 的明确操作口径为 `<20 MiB` / `<=60 MiB`，本报告按此标注历史 PASS/FAIL，不悄悄改写原设计单位。即使按较宽的 60 MiB，144.246 MiB 仍 FAIL；三个稳定托盘状态即使按 20 MB 也通过。单位差异不影响本次架构排除结论。

Stage4 须同时报告原始 bytes / MiB / MB；为消除原设计单位歧义，退出门槛保守采用原设计字面 **托盘 `<20,000,000 bytes`、悬浮可见 `<=60,000,000 bytes`**，亦分别满足 20/60 MiB 口径。不得通过换单位、减少子进程范围或改用 WS 使失败变绿。

- 主指标：宿主加全部观测到、归属本应用的 WebView2 browser/renderer/GPU/utility 等子孙进程的 **Private Bytes 总和**。按 PID+创建时间识别身份，PPID 血缘与 WebView2 profile command line 辅助归属；已发现后代持续追踪至退出，排除无关应用。
- 辅指标：同一归属树 **Working Set（WS）总和**，可能重复共享页；与 Private Bytes 不等价，不用于上述历史主判定。设置关闭后 WS 27.781 MiB 超过 20，不能概称“各种内存均达标”。
- 核心四态先等待约 30 秒稳定，各采 5 次，实际间隔至少 5 秒；以**稳定样本 max**而非均值比较。冷启动仅为启动日志出现后的约 1 秒轮询采样最大值，不是绝对峰值。CIM 非原子快照、读取有开销，轮询间瞬态峰值和短命进程可能遗漏，稳定 max 不构成全时上界。
- 生命周期由 opt-in 原型命令入口调用真实 Tauri 主线程创建/关闭/退出，非合成 drop；不是人工点击托盘或 X 的验收。

## 2. 主要实测结果

最新采样：2026-12-13 00:36–00:41 UTC+08，Windows 11 `10.0.22631`，WebView2 `158.0.4370.61`，MSVC Release；宿主 PID 29384。以下数值三位小数，门槛重算以原始整数 bytes 为准。

| 状态 | n | 进程数 | Private min / median / max (MiB) | WS max (MiB) | 历史 MiB 门槛结论 |
|---|---:|---:|---|---:|---|
| tray_initial | 5 | 1 | 1.773 / 1.773 / **1.773** | 9.660 | PASS `<20` |
| tray_after_settings_close | 5 | 1 | 6.684 / 6.773 / **6.773** | 27.781 | PASS `<20` |
| floating_visible | 5 | 7（宿主+6 WV2） | 144.008 / 144.008 / **144.246** | 348.250 | **FAIL `>60`** |
| tray_after_floating_destroy | 5 | 1 | 8.082 / 8.176 / **8.203** | 33.594 | PASS `<20` |

- 辅助观测：启动后轮询 max 1.859 MiB（5 点，非绝对峰值）；设置打开 max 143.332 MiB（5 点）；设置重开 150.602 MiB、再次关闭 8.199 MiB（各仅单点）。
- 设置两轮创建/销毁及浮窗创建/销毁后，归属树均由 7 降为 1；settings HWND 重建，证明本轮不是隐藏恢复。宿主正常退出 code 0，5 秒后已追踪残留 0，无关 WV2 前后身份集合一致（均 13）。
- `floating_visible` max 144.246 MiB，约为 60 MiB 的 2.404 倍；历史另一轮 152.117 MiB 亦 FAIL（[S0-03 §10](../handoffs/S0-03.md#10-s0-03-msvc-release-实测2026-12-12-2348--2026-12-13-0017utc0800)）。两轮差值不证明优化或唯一根因。本次只排除已测 PureTauriFloating 候选，不断言所有 Tauri 配置都不可能优化。
- 最新 build/test/clippy/fmt 均 exit 0，测试 4/4；阶段主会话独立重跑亦均 exit 0、4/4。**这些测试不证明 Explorer/OS 原生拖放或 DPI 命中。** 本 S0-04 为文档和清理，不复跑已删除原型的构建，也不用空根 workspace 的 cargo test 冒充业务覆盖。

可持续复核的相对证据：
- [逐进程样本](../handoffs/evidence/S0-03/msvc-20261213-0032/memory-samples.jsonl)、[运行事件](../handoffs/evidence/S0-03/msvc-20261213-0032/runtime.jsonl)、[汇总](../handoffs/evidence/S0-03/msvc-20261213-0032/memory-summary.txt)、[整数重算](../handoffs/evidence/S0-03/msvc-20261213-0032/evidence-audit.txt)。
- [本轮命令退出记录](../handoffs/evidence/S0-03/msvc-20261213-0032/verification-results.json)、[独立 raw audit](../handoffs/evidence/S0-03/stage-master-20261213/raw-audit.json)；全部日志与 SHA256 见[归档索引](../handoffs/evidence/S0-03/README.md)。原始本地 target 仍保留但不是未来唯一证据。
- 被测 EXE SHA256 `E1F5DB7341F656F5C439D8C0721583A2DA9EE59A93189D544F8BB1A2056CB997`，见[产物记录](../handoffs/evidence/S0-03/msvc-20261213-0032/release-artifact.txt)。主会话随后重建的 SHA256 `F2EB14E78C27EA119A1F5AB56FC1B6CA9C30719964977EFECF7C4AA231B60727` 不等于被测产物；不宣称二进制逐次可复现。归档不含 EXE 或原型源码，不能单凭这些证据重新构建原型。

## 3. 未测项与不能忽略的风险

1. **Explorer 真实本地文件、目录、混合多项拖放及源完好性未测**，无 native_drop 运行证据。路径单元测试仅覆盖函数，不替代系统拖放链路；浏览器/压缩包虚拟项不在 M0 范围。
2. **100%/150%/200% DPI、跨不同 DPI 多屏、透明外沿/圆角真实点击和拖放命中未测**，后方窗口是否收到输入亦未测。采样辅助进程 `GetDpiForSystem=96` 与目标 `GetDpiForWindow=120`（125%）是不同上下文，不代表目标 100%。`GetWindowRect=136×96` 仅未校准读数，存在 awareness/虚拟化/最小宽因素，不能确认为物理尺寸或 96×96 通过。
3. **退出 stderr `Error removing system tray icon`** 保留在[采样控制台](../handoffs/evidence/S0-03/msvc-20261213-0032/measurement-console.txt)。真实退出码 0、无残留，不消除警告，不证明托盘图标视觉清理正确；幽灵图标/退出视觉状态及上游根因待验证。
4. 混合方案的 Win32 路径、资源释放、线程/窗口消息、DPI 与透明命中均无本轮实现证据；不可借“原生更轻量”承诺结果。

## 4. Stage4 实现职责边界

- Win32 仅作**薄系统集成**：创建/绘制/置顶/命中/DPI/窗口资源生命周期和原生路径采集，收敛在 Windows 平台适配及桌面薄壳边界；不把 Win32/UI/OS 专用依赖引入纯 `hajimi-core`，不在窗口消息回调中实现匹配、递归展开、动作执行或文件业务。
- 本地路径以 Windows UTF-16/OsString/PathBuf 等无损形式贯穿边界，覆盖非 Unicode 路径单元、中文/空格、目录及混合多项；不得 lossy 字符串转换、丢项或把目录冒充文件。跨 IPC 的编码契约需无损且有测试；目录整体/递归语义由核心规则决定。
- 拖放只向统一入口交付待验证路径，**经规范化边界路由 → Planner/ExecutionPlan → 风险/冲突审批 → 执行前二次校验 → 安全执行/账本**。不绕过 Planner 直接移动/删除源；常规低风险后台执行与“总是预览”、高危/冲突审批遵循批准设计，未批准不得静默执行。
- 所有可见文案（含 Win32/托盘/错误）使用 `locales/*.json` 语义 key，核心仅输出结构化 key/参数；不硬编码自然语言。
- TauriSettings 关闭时**销毁 WebView**，仅保留必要 Rust/Win32 常驻；重开重建。不能把隐藏窗口当内存释放，需用进程树证明子进程退出；线程、句柄、拖放注册和托盘图标均须正确撤销。

## 5. Stage4 退出门槛（全部需独立验收）

- [ ] 实现混合窗后重新 Release 测量整树 Private Bytes，核心四态各等待稳定约 30s、至少 5 个间隔至少 5s 的样本，稳定 max 满足托盘 `<20,000,000 bytes`、悬浮可见 `<=60,000,000 bytes`；同步报告 bytes/MiB/MB/WS 与启动、开关转换观测及轮询局限，不宣称捕获绝对峰值。
- [ ] 真实 Explorer 文件、目录、中文/空格、非 Unicode UTF-16 单元及混合多项逐项校验；源内容/路径完整，业务经 Planner 安全链路，补齐边界与路由自动化测试，不以单测代替 OS 交互。
- [ ] Windows 10/11 x64 目标环境，100%/150%/200% 及跨 DPI 多屏下校准目标窗逻辑/物理尺寸；实际点击/拖放透明外沿与圆角并观察后方窗口输入；证据写明硬件/缩放/工具上下文，无法测的矩阵项不能标 PASS。
- [ ] 人工托盘菜单、设置 X、浮窗显示/销毁/重建、设置关闭销毁 WebView、退出图标视觉清理及全树/句柄资源释放；定位并验证图标移除警告消除，或明确遗留风险交验收者决定，不凭 exit 0 关闭该项。
- [ ] 实际业务 workspace 的 build/test/clippy/fmt 和核心安全/本地化边界验证；归档可追溯的原始数据、命令退出码、环境、产物身份与局限；阶段主会话独立复核。若失败，报告失败/阻塞，不降低口径、不宣称 M0 决定已担保 Stage4。

本步骤只定案与清理；Stage4 负责实现、测量及人工验收。[S0-04 交接](../handoffs/S0-04.md)记录清理和未提交状态，阶段总结由阶段主会话编写。
