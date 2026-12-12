# S0-03 关键纯证据归档

归档时间：2026-12-13；归档步骤：S0-04。为原型清理后及未来合入 main 保留决策依据，22 个白名单纯证据文件以 Copy-Item 逐字节复制；来源均为仓库内 target/s0-03 下同名轮次目录，未改写任何历史原始数据。*.log 被忽略，因此仅将扩展名换为 *.txt，内容/编码/BOM/换行均未转换。清单 SHA256 针对实际字节，不包含清单自身。[.gitattributes](.gitattributes)（[本机文件](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/.gitattributes)）以 `* -text` 禁止 Git 对本归档自动转换换行，避免合入/checkout 后哈希失真；不禁用 diff 或空白检查。

> [!WARNING]
> 原始 memory-samples 的 command_line、executable_path 和日志含本机绝对路径、用户 profile/进程信息，可能有隐私；本地路径按历史原样保留，外发前须另行审查。复制前检查可用 SECRET/CSRF/TOKEN/PASSWORD/API_KEY 环境值未出现在白名单文件；未读取或导出环境值，不包含凭据转储。不得为脱敏覆盖这些原始证据，如需公开应另产派生副本并标注。

## 证据边界

- 不含原型源码、测量/验证程序、EXE、Cargo 缓存；无法单凭归档重建/重跑已删除原型。原 target 证据/程序/缓存仍留本机，但不是未来唯一决策依据。
- 最新采样与 build/test/clippy/fmt 日志来自 msvc-20261213-0032；主会话独立 build/test/clippy 及 raw-audit 来自 stage-master-20261213。主会话 fmt exit 0 由 S0-03 §12 记录，该目录无独立 fmt 日志，不伪造补件。
- 额外必要元信息仅 baseline、release-artifact、measurement-exit、sampling-review、unrelated-webview2 和主会话 *.exit.txt，用于环境/被测产物身份/退出码/归属与轮询局限核对。
- 被测产物 E1F5DB... 与后续主会话重建 F2EB14... 不同；不保证二进制可复现。
- memory-samples 33 行；核心四态各 5 样本。Private Bytes 整树 stable max 1.773 / 6.773 / 144.246 / 8.203 MiB；floating FAIL，不是混合方案 PASS。
- measurement-console.txt 中的 Error removing system tray icon 未删除；exit 0、无残留并不证明图标视觉状态通过。Explorer 拖放/DPI/多屏/边缘命中均未测；单元测试不替代 OS 拖放。

## 文件索引与来源

源路径 = `target/s0-03/<轮次>/<原文件名>`；下面 txt 若对应 log，即仅扩展名改名。每个归档文件提供仓库相对链接和本机 file:// 链接。

| 归档（仓库浏览） | 原文件名 | 本机链接 |
|---|---|---|
| [msvc-20261213-0032/baseline.txt](msvc-20261213-0032/baseline.txt) | `baseline.log` | [baseline.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/baseline.txt) |
| [msvc-20261213-0032/build.txt](msvc-20261213-0032/build.txt) | `build.log` | [build.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/build.txt) |
| [msvc-20261213-0032/clippy.txt](msvc-20261213-0032/clippy.txt) | `clippy.log` | [clippy.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/clippy.txt) |
| [msvc-20261213-0032/evidence-audit.txt](msvc-20261213-0032/evidence-audit.txt) | `evidence-audit.log` | [evidence-audit.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/evidence-audit.txt) |
| [msvc-20261213-0032/fmt.txt](msvc-20261213-0032/fmt.txt) | `fmt.log` | [fmt.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/fmt.txt) |
| [msvc-20261213-0032/measurement-console.txt](msvc-20261213-0032/measurement-console.txt) | `measurement-console.log` | [measurement-console.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/measurement-console.txt) |
| [msvc-20261213-0032/measurement-exit.txt](msvc-20261213-0032/measurement-exit.txt) | `measurement-exit.log` | [measurement-exit.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/measurement-exit.txt) |
| [msvc-20261213-0032/memory-samples.jsonl](msvc-20261213-0032/memory-samples.jsonl) | `memory-samples.jsonl` | [memory-samples.jsonl](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/memory-samples.jsonl) |
| [msvc-20261213-0032/memory-summary.txt](msvc-20261213-0032/memory-summary.txt) | `memory-summary.txt` | [memory-summary.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/memory-summary.txt) |
| [msvc-20261213-0032/release-artifact.txt](msvc-20261213-0032/release-artifact.txt) | `release-artifact.log` | [release-artifact.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/release-artifact.txt) |
| [msvc-20261213-0032/runtime.jsonl](msvc-20261213-0032/runtime.jsonl) | `runtime.jsonl` | [runtime.jsonl](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/runtime.jsonl) |
| [msvc-20261213-0032/sampling-review.md](msvc-20261213-0032/sampling-review.md) | `sampling-review.md` | [sampling-review.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/sampling-review.md) |
| [msvc-20261213-0032/test.txt](msvc-20261213-0032/test.txt) | `test.log` | [test.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/test.txt) |
| [msvc-20261213-0032/unrelated-webview2.json](msvc-20261213-0032/unrelated-webview2.json) | `unrelated-webview2.json` | [unrelated-webview2.json](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/unrelated-webview2.json) |
| [msvc-20261213-0032/verification-results.json](msvc-20261213-0032/verification-results.json) | `verification-results.json` | [verification-results.json](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/msvc-20261213-0032/verification-results.json) |
| [stage-master-20261213/build.exit.txt](stage-master-20261213/build.exit.txt) | `build.exit.txt` | [build.exit.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/stage-master-20261213/build.exit.txt) |
| [stage-master-20261213/build.txt](stage-master-20261213/build.txt) | `build.log` | [build.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/stage-master-20261213/build.txt) |
| [stage-master-20261213/clippy.exit.txt](stage-master-20261213/clippy.exit.txt) | `clippy.exit.txt` | [clippy.exit.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/stage-master-20261213/clippy.exit.txt) |
| [stage-master-20261213/clippy.txt](stage-master-20261213/clippy.txt) | `clippy.log` | [clippy.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/stage-master-20261213/clippy.txt) |
| [stage-master-20261213/raw-audit.json](stage-master-20261213/raw-audit.json) | `raw-audit.json` | [raw-audit.json](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/stage-master-20261213/raw-audit.json) |
| [stage-master-20261213/test.exit.txt](stage-master-20261213/test.exit.txt) | `test.exit.txt` | [test.exit.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/stage-master-20261213/test.exit.txt) |
| [stage-master-20261213/test.txt](stage-master-20261213/test.txt) | `test.log` | [test.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/stage-master-20261213/test.txt) |

## 校验与导航

- [SHA256SUMS.txt](SHA256SUMS.txt) · [本机清单](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/SHA256SUMS.txt)
- [README.md](README.md) · [本机 README](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S0-03/README.md)
- [M0 定案](../../../specs/m0-spike-result.md) · [本机定案](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/specs/m0-spike-result.md)
- [S0-04 交接](../../S0-04.md) · [本机交接](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S0-04.md)
- [S0-03 历史交接 §11–12](../../S0-03.md)；历史 target 链接仅作当时路径记录，本索引为 durable 入口。

校验应从本目录按 SHA256SUMS.txt 逐条 Get-FileHash（SHA256）比对，原始 *.log 仅按上述映射改名；所有副本须与仍在本机的源文件 SHA256 相同。原始 PowerShell 输出包含尾随空格/末尾空行，须原样保留，不能为通过空白 lint 改写历史输出。
