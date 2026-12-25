# Stage 7：文件整理扩展与便携凭据库本地验收

本地 `dev` 产品提交至 `c16de32`，基线 `b916210`。[阶段计划](../plans/stage-07-extensions.md)的本地必做项已通过。安装版和旧便携版继续使用 Windows 凭据管理器；便携版可在「通用设置 → 规则凭据」显式创建独立空库。[使用和恢复说明](../../README.md#让凭据随便携目录一起移动)。

## 提交与验收范围

| 步骤 | 提交 | 验收要点 |
| --- | --- | --- |
| 既有实现和阶段计划 | `f19fad7`、`ba14de7`、`0fe2322` | 保留原去重、暂存篮及阶段计划，后续分别复验。 |
| [S7-R1](S7-R1.md) | `e53c035` | 真实 Win32 独立窗口站，剪贴板 Unicode、文件列表、占用和权限错误。 |
| [S7-01](S7-01.md) | `ae42401` | 一次性预览、取消、保留副本与变更复查；浏览器模拟 IPC，宿主在隔离样本上替换回收站末端。 |
| [S7-02](S7-02.md) | `51793bb` | 真实浮窗接收合成文件拖放，跨目录收集、去重、移除、清空、预览取消和关闭收集后正常执行；另测窄屏模拟 IPC。 |
| [S7-CI](S7-CI.md) | `8aeb2fa` | `dev` 按提交构建、上传开发产物，不进入发布作业；本地核验工作流契约。 |
| [S7-03A](S7-03A.md) | `0fc9a16` | 版本化加密库、原子写、错密、损坏与锁定回归。 |
| [S7-03B](S7-03B.md) | `a41d72e` | 管理、规则、监控与委托共用同一凭据路由。锁定或异常不切回系统；离线只阻止需要凭据的计划。 |
| [S7-03C](S7-03C.md) | `c16de32` | 中英文设置、规则内解锁、保留未提交编辑、备份恢复、复制后重开及安装模式兼容。 |

B 原开发会话中断后，确认无残留命令才交由 `01a2aceb-b462-7b31-ab23-c58ea7e8664a` 续接。B 独立验收提交后再派 `01a2acf3-f38e-78f1-8660-9d659bcb3a41` 完成 C。两个开发会话均停写交接，阶段主独立复测并提交。

## 独立验收与可复查证据

本机 Windows，日志根目录 `$d = "$env:TEMP/s7-accept-5230"`。测试均使用隔离合成数据。以下复测不重复计入完整门禁。

- B：`cargo fmt --all -- --check`、`cargo clippy --offline --locked -p hajimi-desktop -p hajimi-platform -p hajimi-ipc -p hajimi-cli -j 2 --all-targets -- -D warnings` 和同四包 `cargo test --offline --locked … -j 2 -- --test-threads=2` 退出 0，335 项通过。见 `b-lint.log`、`b-test.log`。此前单独构建 platform 缺少依赖 rlib，联合测试及完整工作区均通过。
- 完整门禁：`pwsh -File apps/desktop/scripts/windows-ci.ps1` 退出 0，前端 116 项，Rust 43 组 709 项，0 失败、跳过或过滤。包含探针自测、前端构建、rustfmt、工作区构建与严格 Clippy（含桌面两个特性变体）。日志 `windows-ci-alt.log` 和 `windows-ci-alt.exit.txt`。`python -I apps/desktop/scripts/test-release-workflow.py` 7 项通过。
- 首轮本地 D 盘空间不足，桌面链接写 PDB 报 `LNK1318 LIMIT`（`windows-ci.log`）。保留旧产物，改用独立 `CARGO_TARGET_DIR=E:\HAJIMI-Drop-s7-5230-build`，门禁进程设置 `CARGO_INCREMENTAL=0`、`CARGO_PROFILE_DEV_DEBUG=0`、`CARGO_BUILD_JOBS=4`，不改仓库配置或跳过检查。pnpm 临时配置沿用 [S7-CI](S7-CI.md) 的离线方式。下次构建请确认空间或沿用独立目录。
- 按 [C 交接单](S7-03C.md) 重跑浏览器及真实 WebView2 脚本，退出 0。`$env:TEMP/s703c-vault-78f1/browser-9XyN0w` 为 22 张模拟 IPC 截图，`native-Iu3n03` 为 19 张真实截图。检查了中文创建、英文长引用和缺库恢复，覆盖 520×780 深色窄屏、980×680 浅色、125% 缩放及键盘焦点。

## 本地开发包

将仓库工作流的打包步骤提取到 `$d/package.ps1`，`VERSION=dev-s703c-5230`，正式 release 构建，退出 0。`$d/pack.log` 记录两可执行文件的无探针断言和改名后 SHA-256 复核。新目录 `dist/release-dev-s703c-5230/` 保留以下三文件；未覆盖旧包。

| 文件 | 字节 |
| --- | ---: |
| `HAJIMI-Drop-dev-s703c-5230-windows-x64-portable.zip` | 15,405,709 |
| `HAJIMI-Drop-dev-s703c-5230-windows-x64-setup.exe` | 6,597,927 |
| `SHA256SUMS.txt` | 235 |

ZIP 只含桌面端、CLI、`portable.flag`、README 和 LICENSE。解压后用其中两个程序再次跑真实宿主。首次辅助脚本读取托盘菜单时出现 COM 错误，改为在测试进程内等待可访问的「退出」菜单项后复测。`$d/packaged/native-TBXcwM/run.log` 和 19 张截图记录 5 次正常退出：创建和保存、CLI 委托加密、手动锁定及错密重试、关窗托盘仍解锁、退出后复制到中文目录、重开默认锁定、规则内解锁及委托解密结果与原样本逐字节一致、缺库拒绝及恢复、隔离安装模式。扫描 794 个非程序和非截图文件未发现合成口令明文。安装模式用无便携标记和数据目录的程序及独立 APPDATA，未运行 NSIS 安装器；未测跨机、物理移动介质、读屏或真实网络发送。

## 交给项目主会话

- GitHub `workflow` 授权待确认。项目主会话复核后仅同步 `dev`，按实际推送的完整提交 SHA 核验 Windows Actions、跳过发布作业、两份产物和校验和。以上本地包名不代表云端版本。
- 不合并 `main`、不打标签、不发布。S7-04 正式更新源暂不执行。
- 配置备份不含凭据库。退出后成对备份 `data/credentials.hjvault` 与 `data/credentials.hjvault.enabled`。若启动前两者均已丢失，无法与从未启用的旧便携目录区分。主密码遗失无法恢复。
