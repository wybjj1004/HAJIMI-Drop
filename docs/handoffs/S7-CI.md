# Handoff: S7-CI Windows 开发版只验证与打包

分支 `dev`，基线 `51793bbea211204bacde131a28c1ab512dfbf8f4`。开发会话 `01a2ac69-d040-7e73-91b5-334b1af59234` 与接替后的阶段主会话 `01a2ac4a-79b7-77d0-adc5-6e5f41da91a3` 均已核对为 `gpt-6.3-astra / xhigh`。

## 变更与发布边界

- `.github/workflows/release.yml`：共用一次 Windows 构建，默认 `contents: read`，检出不留凭据，删除引用不构建。推送 `dev` 时按本次 `github.sha` 检出并核对 HEAD，强制完整 CI；包名用 `dev-<完整 SHA>`，发布标签留空。每次推送单独排队，成功后上传 `HAJIMI-Drop-dev-<完整 SHA>-windows-x64`（NSIS、便携 ZIP、重命名后复核的 `SHA256SUMS.txt`，保留 14 天）。未改应用内版本。
- 仅手动发布或推送 `v*` 标签、构建成功且发布标签非空，才进入独立的 `contents: write` 作业。按构建 SHA 检出，下载同一次运行的 artifact，不重复构建。手动 ref、短 SHA、草稿、预发布、说明和可选 CI 保留。已有与请求的 Release 均为预发布才允许移动标签和覆盖资产；手动强制预发布不能覆盖已有正式版。
- `README.md`：区分开发版下载与两种发布操作。`apps/desktop/scripts/test-release-workflow.py`：独立的离线契约测试。`docs/handoffs/S7-CI.md`：本交接单。未改产品、现有门禁或本地打包脚本。

## 本地验证

仓库根目录执行，日志目录 `$d = "$env:TEMP/s7ci-d040-7e73"`。日志仅保留在本机。

| 实际命令 | 退出码 | 结果 |
| --- | ---: | --- |
| `python -I apps/desktop/scripts/test-release-workflow.py ReleaseWorkflow.test_triggers_and_permissions` | 1 | 改动前红灯：只有标签触发，缺少 dev 分支；`workflow-red.log` |
| `python -I apps/desktop/scripts/test-release-workflow.py` | 0 | 最终 7 通过，0 失败；`workflow.log`。本机 Python 3.7、PyYAML 3.13、pwsh 7.7 |
| `pwsh -File apps/desktop/scripts/windows-ci.ps1` | 0 | 前端 107 通过，0 失败/跳过；Rust 43 组汇总 674 通过，0 失败/忽略/过滤，含三项真实隔离剪贴板测试、去重 6、暂存篮 3。见 `windows-ci.log`、`windows-ci.exit.txt` |
| `git diff --check` | 0 | 无空白错误；Git 提示工作区换行策略 |

完整门禁还通过了探针自测、tsc + Vite、rustfmt、工作区构建、严格 Clippy（工作区及桌面 `lifecycle-probe`、`custom-protocol`）。使用 Rust 1.100.1、现有依赖和 Windows 测试自建样本、临时凭据及独立剪贴板，未跳过用例。复测时在单独的 PowerShell 进程中使用新临时目录，以下为本次门禁配置与退出码捕获方式：

```powershell
$d = Join-Path $env:TEMP 's7ci-d040-7e73'  # 本次已新建；复测换新目录
$env:LOCALAPPDATA = $d
$env:PNPM_HOME = $d
$env:XDG_CONFIG_HOME = $d
$env:pnpm_config_verify_deps_before_run = 'false'
$env:pnpm_config_offline = 'true'
$env:CARGO_NET_OFFLINE = 'true'
pwsh -File apps/desktop/scripts/windows-ci.ps1 *> "$d/windows-ci.log"
$rc = $LASTEXITCODE
Set-Content -Encoding ascii -LiteralPath "$d/windows-ci.exit.txt" -Value $rc
exit $rc
```

## 验证限制与交接

离线测试解析真实 YAML，断言触发过滤、权限、发布条件与 artifact 传递；在临时目录运行实际 PowerShell 片段，用合成输入和命令替身覆盖错误 SHA、非法参数、安装包重命名、校验和、缺 ZIP、创建及预发布覆盖保护。未调用远端或执行真实发布。GitHub 事件调度、实际令牌权限和云端产物未验证。

本地门禁已退出，未重复实打包，未提交。阶段主会话接手独立验收、打包复核和提交；项目主会话核对后再仅同步 `dev`，检查同一 SHA 的 Actions、发布作业跳过状态与三份产物。

## 阶段主会话独立验收

工作流契约 7 项通过；重跑 `pwsh -File apps/desktop/scripts/windows-ci.ps1` 退出 0，前端 107 项、Rust 43 组 674 项通过，0 失败/跳过。随后本地提取并执行上述工作流的打包步骤（`VERSION=dev-s7ci-51793bb`，指产品基线，含本步 README），退出 0。日志在 `$env:TEMP/s7-accept-79b7/{windows-ci,pack}.log`。

独立输出目录 `dist/release-dev-s7ci-51793bb/`：NSIS 6,556,154 字节，便携 ZIP 15,324,149 字节，`SHA256SUMS.txt` 两条对应记录复核通过。ZIP 只含桌面与 CLI 可执行文件、`portable.flag`、README、LICENSE；两个可执行文件均通过无探针检查。未运行安装程序。云端请以本步提交的完整 SHA 为准，不用本地包名推断。
