# S7-CI2：Windows 短路径下的文件测试夹具

`dev` 基线 `9848281`。开发会话 `01a2ad7c-2dbd-71b2-989d-4a5313db1ba9`（gpt-6.3-astra / high）；阶段验收由 `01a2abbe-cfdd-75e1-9bfb-64d7bd1ba3e7` 交接给 `01a2ad93-37b5-79d0-ba87-d0cf9409354c`。

## 失败原因和修复

[Windows Actions 51791014098](https://github.com/wybjj1004/HAJIMI-Drop/actions/runs/51791014098) 在 `cargo test --offline --locked --workspace -j 2` 中止，桌面端 147 通过、11 失败。使用文件的 11 项便携库测试中，10 项直接返回 `UnsafePath`，只有写锁冲突测试在原 `tests.rs:344` 期待 `Io`、实际得到 `UnsafePath`。云端日志未记录临时目录的实际路径，具体触发条件仍是推断。

本机用同一 NTFS 目录的长路径和 8.3 短名做对照。旧夹具取自 `std::env::temp_dir()`。短名与句柄返回的长路径不一致，`WindowsFs` 在校验祖先时返回 `Unsupported`，凭据库将它映射为 `UnsafePath`。用目录联接作为临时目录也能复现相同的 11 项失败。

| 仅测试代码 | 修复 |
| --- | --- |
| `apps/desktop/src-tauri/src/portable_vault/tests.rs` | 在 Cargo 的 `OUT_DIR` 内创建独立凭据库样本。 |
| `crates/hajimi-platform/tests/{windows_fs_tests,executor_windows_tests,undo_windows_tests,windows_actions_tests}.rs` | 在测试程序旁创建隔离目录，保留原命名、清理和安全断言。 |
| `crates/hajimi-platform/src/windows_fs.rs` 的测试模块 | 将清理测试移到测试程序旁，并断言已调用元数据失败回调，避免创建文件前就报错也被算作成功。 |

生产路径校验、CI 和依赖不变。构建目录仍须位于普通本地路径下，并给完整样本路径留出空间（`WindowsFs` 上限为 240 个 UTF-8 字节）。

## 复现与验收

在启用 8.3 名称的 Windows 卷上，分别对基线和修复版执行下列命令。使用独立 PowerShell 进程，仅将进程内的 `TMP`、`TEMP` 换成短名；长路径对照组改用 `$env:HAJIMI_TEST_TEMP`。

```powershell
$env:HAJIMI_TEST_TEMP = Join-Path $env:TEMP "HAJIMI test $PID"
New-Item -ItemType Directory -Path $env:HAJIMI_TEST_TEMP | Out-Null
$short = cmd.exe /d /c 'for %I in ("%HAJIMI_TEST_TEMP%") do @echo %~sI'
if (!$short -or $short -eq $env:HAJIMI_TEST_TEMP) { throw 'No 8.3 alias on this volume' }
$env:TEMP = $env:TMP = $short
cargo test --offline --locked -p hajimi-desktop portable_vault::tests -- --test-threads=2
cargo test --offline --locked -p hajimi-platform --test windows_fs_tests --test executor_windows_tests --test undo_windows_tests --test windows_actions_tests -- --test-threads=2
cargo test --offline --locked -p hajimi-platform --lib windows_fs::tests -- --test-threads=2
```

| 短名环境 | 修复前 | 修复后（退出码 0） |
| --- | --- | --- |
| `portable_vault::tests` | 2 通过、11 失败，退出 101 | 13/13 |
| `windows_fs_tests`、`executor_windows_tests`、`undo_windows_tests` | 各抽一项，长路径成功，短名返回 `Unsupported` | 完整目标分别 11/11、19/19、16/16 |
| `windows_actions_tests` | 11 通过、4 失败：两项 `Unsupported`，两项 ShellLink 读回长名而期望短名 | 15/15 |
| `--lib windows_fs::tests` | 清理测试可能在注入前提前返回错误 | 3/3，确认执行回调 |

首轮 `cargo test -p hajimi-platform windows_fs` 只命中 3 项库测试，集成测试全部被过滤。表中集成结果取自明确指定的 `--test` 目标。开发会话修正了测试中触发严格 Clippy 的 `unwrap()`，复测通过。

## 最终门禁与交接

- 阶段主会话在 8.3 短名环境执行 `pwsh -File apps/desktop/scripts/windows-ci.ps1`，退出 0。前端 116 项、Rust 43 组 709 项（含桌面端 158 项）通过，0 失败、跳过或过滤。含探针自测、前端构建、rustfmt、工作区构建和严格 Clippy（含桌面 `lifecycle-probe`、`custom-protocol`）。定向复测不重复计数。
- 证据：`E:\HAJIMI-Drop-s7-ci2-phase-37b5` 中的 `old-short-desktop.log`、`long-*.log`、`short-*.log`、`windows-ci-short.log` 和 `windows-ci-short.exit.txt`。项目主会话另做的目录联接对照见 `E:\HAJIMI-Drop-s7-ci2-accept-9848281` 的 `old.log`、`new.log`（2/13 → 13/13）。
- 构建环境：D 盘空间不足时，开发会话曾清理 `target/debug/incremental` 编译缓存。初轮凭据库验证改用 `E:\HAJIMI-Drop-s7-ci2-build`；平台和最终验收沿用 `CARGO_TARGET_DIR=E:\HAJIMI-Drop-s7-5230-build`、`CARGO_INCREMENTAL=0`、`CARGO_PROFILE_DEV_DEBUG=0`、`CARGO_BUILD_JOBS=4` 及 [S7-CI 的离线设置](S7-CI.md)。
- 开发会话已停写，测试进程已退出。交项目主会话推送 `dev`，核验同一提交的 Actions、NSIS、便携 ZIP、校验清单和发布作业跳过状态。
