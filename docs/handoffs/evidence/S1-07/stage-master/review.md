# S1-07 独立验收

- 验收方：Stage 1 阶段主会话（收尾），2026-12-13；分支 `stage/s1-core-engine`，基线 `8f51e6967619a48a7d9e1b41e0ab4d91c23c85bf`。
- 文档化 GetConversation 返回子会话 `37278a7f-c9f8-4db6-b6f0-1cf8b909295b` 为 IDLE，更新时间晚于 05:48:07 封存；交接、退出记录和任务结束声明齐备。验收前及变异恢复后均逐文件核对全部 49 个封存 SHA-256，一致。原作者交接/证据未改。

## 审查与结论

先读 22 个 planner / 6 个 importer 测试，再逐行读完整新模块、metadata/mod/lib diff 与既有 Template/Evaluator 集成接口；不仅依赖作者报告。

| 维度 | 审查结果 |
|---|---|
| 正确性 | 源快照完整保留；按规范化词法源身份排序，规则按数组顺序；每条规则命中后暂停、推演动作再匹配当前路径；Copy Original/Copy 与 Skip 分支正确；目标冲突四策略显式，跨链保守预留避免依赖未审批链腾空路径。|
| 简单性 | 复用现有模板、基础/元数据匹配与 evaluator，没有新框架或无用抽象；新生产模块 565/282 行，职责分离。|
| 架构 | 变更仅限两模块/测试/合成 fixture、最小 observation-only 扩展、导出、双语 locale 与本步文档。S1-07 无依赖、模型或 schema 修改。core 及 all-target 依赖树无 UI、Windows/OS 专用依赖；无生产 OS API、命令执行、unsafe 或文件写入。既有元数据读取是可移植标准库只读 IO；新 planner/importer 零 IO。|
| 安全 | 缺失观察不回读虚拟目标；永久删除、双扩展可执行、覆盖/回收现有目标及冲突/拒绝整链默认取消选择；源/目标/祖先重叠拒绝。导入全部禁用，不猜未证实动作编号，Delete/脚本保留不支持动作，未知规则不变 catch-all。|
| 性能 | 有来源、动作、工作量、路径、内容、INI 大小和重命名尝试边界；namespace 克隆和线性碰撞扫描仍有最坏情况代价，不承诺资源/DoS 时间保证。|

无未解决的阻塞性发现，**独立验收通过**。纯跨平台是源码/依赖边界结论，不等于已在 Linux/macOS 实跑。

## 独立验证

05:55:26–05:55:36 +08:00，使用指定 E: Rust homes、PATH 和显式 stable-x86_64-pc-windows-msvc；rustc/cargo 1.100.1。

- `cargo test -p hajimi-core`：exit 0，**117 passed / 0 failed**（89 既有 +22 planner +6 importer）。
- `cargo clippy -p hajimi-core --all-targets -- -D warnings`：exit 0。
- `cargo fmt --check`：exit 0。
- 风险选择条件反转独立变异：planner suite exit 101，**6 个行为测试失败**；finally 原字节恢复；之后完整测试/lint/fmt 通过，49 个作者 hash 再次一致。
- locale 全量递归：**71 个 scalar leaf key**（含 `_meta.schema_version` 数字元数据），双语 key/参数集合相同；源码发出 key 均存在，实际诊断参数另有 Rust 测试。
- all-target 依赖树已读；无新增依赖。生产/locale/交接 whitespace 检查 exit 0（仅 autocrlf 提示）。
- 原始输出、命令和退出码见本目录的 [results.json](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S1-07/stage-master/results.json)、[test.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S1-07/stage-master/test.txt)、[mutation.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S1-07/stage-master/mutation.txt)、[verify.ps1](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S1-07/stage-master/verify.ps1)。

验收脚本首轮曾漏计数字元数据（70 个字符串而非 71 个 scalar）并混用日志编码；定位为验收脚本问题，改为 scalar 递归和显式 UTF-8，新增 71/117 断言后完整重跑。没有修改产品代码或作者封存证据。

## 必须携带的边界

- 仅内存预览，不是执行授权。来源观察与 namespace 完整性由调用者保证；执行前必须复核真实身份、链接/重解析点、权限、快照、目的冲突、整链审批及 size/mtime 保留约束。
- 目录修改、Extract 无 manifest 明确拒绝；Compress 不推断归档内容。路径仅支持 normalized POSIX/drive-absolute UTF-8，拒绝 UNC/device/相对路径；保守大小写比较可能过度拒绝。
- 旧 INI 是有公开 wire 佐证的基础迁移，不是全量 8.5.1 兼容；所有规则禁用待人工复核。高级过滤、Favourite 顺序、编码猜测/加密等未支持。
- 未实测 Linux/macOS、MSRV 1.80、fuzz、性能/内存峰值或实时依赖漏洞库；未实现/运行真实执行器。
- 不合并 main、不打标签、不推送、不派发 Stage 2；交项目主会话总验收。
