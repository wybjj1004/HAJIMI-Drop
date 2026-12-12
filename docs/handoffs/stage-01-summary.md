# Stage 1 总结：规则引擎、模板与确定性计划器

- 日期：2026-12-13（+08:00）。阶段分支：`stage/s1-core-engine`。
- 阶段起点：`74d9a52e1a434f368c2c7601f5c2f58e2a35ae28`；功能完成点：`a3fbf73d56fd8b6d89595ffb944b1cf6081970ba`。
- 状态：**S1-01～S1-07 均已独立验收提交，整阶段回归通过，交项目主会话总验收。尚未合入 main，不代表 M1 应用或真实执行器完成。**
- 唯一工作仓库：`D:\Program_code\cloudflare_worker\HAJIMI-Drop`；未访问旧版源码目录。本次收尾没有修改前六步实现、已封存交接、依赖、schema、路线图或协议。
- 依据：[session-protocol.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/workflow/session-protocol.md)、[stage-01-core-engine.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/plans/stage-01-core-engine.md)。本会话不合并 main、不打标签、不推送、不派发 Stage 2。

## 1. 提交清单与交付范围

以下七个功能提交按顺序均在本阶段分支上。测试数为各步验收时累计通过数；整阶段最新实跑见第 2 节。

| 步骤 | 完整 commit | 内容 / 交接 | 累计测试 |
|---|---|---|---:|
| S1-01 | `a5689c51e829e185112acc863ed2c33e783aab41` | 版本化 Profile/Rule/Condition/ActionSpec、保守默认值、未知动作保留、结构化 i18n 错误；[S1-01.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S1-01.md) | 16 |
| S1-02 | `825cf5caef525dc3e613facd9752531087f53190` | 模板解析/转义、显式元数据展开、日期 token、可移植组件校验与插值清洗；[S1-02.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S1-02.md) | 30 |
| S1-03 | `2b94d66b29bc24255cc2e2936aa14f162ad87515` | 旧 `%Placeholder%` 转换，未知/不支持项原文保留并告警；[S1-03.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S1-03.md) | 43 |
| S1-04 | `af98e78513575c2e7b1dbaeef945727a90495e21` | 文件/目录、All/Any/None、glob/regex/扩展名/路径/大小/日期/属性匹配；[S1-04.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S1-04.md) | 60 |
| S1-05 | `932282d1e37c952c3b62d5af3290dd763c058be8` | 懒加载 SHA-256、有界 UTF-8 文本与 JPEG/TIFF EXIF、成功/失败缓存、unknown 保守匹配；[S1-05.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S1-05.md) | 75 |
| S1-06 | `8f51e6967619a48a7d9e1b41e0ab4d91c23c85bf` | 顺序、可暂停规则评估，默认首命中止、显式继续、结构化理由；[S1-06.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S1-06.md) | 89 |
| S1-07 | `a3fbf73d56fd8b6d89595ffb944b1cf6081970ba` | 确定性内存计划、快照/路径推演/冲突/整链风险审批、旧 INI 基础导入；[S1-07.md](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/S1-07.md) | 117 |

公开实现入口：[lib.rs](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/crates/hajimi-core/src/lib.rs)、[planner.rs](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/crates/hajimi-core/src/planner.rs)、[legacy_import.rs](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/crates/hajimi-core/src/legacy_import.rs)。唯一 workspace member 是 `hajimi-core`；没有桌面 UI、平台执行器或监控实现。

## 2. 独立验收与整阶段实测

### 环境

每条 shell 显式定位唯一仓库，设置 `RUSTUP_HOME=E:\hajimi-tools\rustup`、`CARGO_HOME=E:\hajimi-tools\cargo`，PATH 前置 `E:\hajimi-tools\cargo\bin`；显式 `RUSTUP_TOOLCHAIN=stable-x86_64-pc-windows-msvc`。实测 rustc/cargo 1.100.1、clippy 0.1.100、rustfmt 1.11.0-stable。未修改代理、权限或凭据。

### S1-07 独立复验

子会话 `37278a7f-c9f8-4db6-b6f0-1cf8b909295b` 已通过文档化 GetConversation 确认为 IDLE，且更新晚于最终封存。最终交接/退出记录齐备，49 个 SHA-256 文件全部一致，非仅凭 IDLE 或作者报告通过。

05:55:27–05:55:36 +08:00，独立阅读全部新测试、完整模块、集成 diff 后运行：

| 命令 / 检查 | 结果 |
|---|---|
| `cargo test -p hajimi-core` | exit 0，117 passed / 0 failed |
| `cargo clippy -p hajimi-core --all-targets -- -D warnings` | exit 0 |
| `cargo fmt --check` | exit 0 |
| 风险默认选择布尔反转变异 | exit 101，6 个测试按预期失败；finally 原字节恢复，再跑全套通过 |
| locale 全量递归与参数集合、源码 key 覆盖 | exit 0，71 个 scalar leaf key 一致（含数字 schema 元数据），32 个静态发出 key 均存在 |
| 作者封存清单恢复后复核 | 49/49 hash 一致；原作者证据未改 |

详见 [独立审查记录](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S1-07/stage-master/review.md)、[命令及退出码](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/S1-07/stage-master/results.json)。验收未发现未解决的阻塞项，未改产品代码。

### 所有功能提交后的整阶段回归

运行点 `a3fbf73d56fd8b6d89595ffb944b1cf6081970ba`，时间 05:57:09–05:57:10 +08:00；其后只有本总结及阶段证据文档新增。

| 命令 | 结果 | 原始证据 |
|---|---|---|
| `cargo test --workspace` | **exit 0，117 passed / 0 failed** | [workspace-test.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/stage-01/workspace-test.txt) |
| `cargo clippy --workspace --all-targets -- -D warnings` | **exit 0** | [workspace-clippy.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/stage-01/workspace-clippy.txt) |
| `cargo fmt --check` | **exit 0** | [workspace-fmt.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/stage-01/workspace-fmt.txt) |
| `cargo tree --workspace --target all --edges normal,build,dev` | exit 0；人工核查无 UI / Windows 或其他 OS 专用依赖 | [workspace-dependencies.txt](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/stage-01/workspace-dependencies.txt) |

机读记录：[results.json](file:///D:/Program_code/cloudflare_worker/HAJIMI-Drop/docs/handoffs/evidence/stage-01/results.json)。117 项由 1 个 metadata 单测 +116 个集成测试组成：model16、template14、legacy-template13、basic17、metadata14、evaluator14、planner22、importer6；文档测试 0。没有忽略或失败测试。

## 3. 架构与安全红线核查

- **跨平台 core**：源码不依赖 UI、Win32、`std::os::*`、进程执行或 unsafe；all-target 正常/build/dev 依赖图亦无 UI/OS 专用依赖。chrono 禁用 clock 默认功能；SHA-256 使用纯软件配置。此为源码/依赖边界审查，不等于 Linux/macOS 已实测。
- **结构化消息**：错误、告警、命中理由与风险通过 `LocalizedMessage { key, params }`；双语 key/参数集合相等。reason 参数是稳定机器标识，不把源路径/内容作为自然语言错误。locale 元数据与翻译文本在值上不同属正常，不要求翻译值一致。
- **读取与规划分离**：既有 LazyFileContext 仅按需标准库只读 IO；planner/importer 零 IO、零墙钟、零随机。planner 只消费显式 source/namespace/content/date/counter 观察，缺失内容不从虚拟目的路径补读。
- **多动作与后续规则**：Move/Rename 更新 current；Copy Original 保持、Copy 分支转副本；Skip 不切换；之后 evaluator 匹配当前路径而非原路径命中队列。size/mtime 是保留约束，变更路径后的其他元数据降为 unknown。
- **整链审批**：唯一选择单元为 PlanChain。永久删除、双扩展可执行、覆盖/移走现有目标以及冲突/拒绝均默认不选；不能按子步骤选择绕过。Overwrite 和 TrashExisting 不混用语义，不能替换其他计划输出或受保护输入源。跨链全局预留目标，避免依赖尚未批准的前链腾空路径。
- **导入不授权**：单关联单动作、continue_matching=false，`;/|` 保持 OR。所有导入规则 enabled=false；Delete/脚本/未知或不完整动作保存为不支持动作，手动启用也过不了动作预检。fixture 手工合成，没有从旧目录取样或复制实现。

## 4. 遗留边界与后续整合注意

> [!WARNING]
> ExecutionPlan 是预览数据，不是执行许可。源快照、词法路径校验、schema 反序列化成功均不能替代真实文件身份、权限、用户审批和执行前二次校验。

1. **尚无真实执行**：没有 Executor、平台回收站/锁/凭据、归档实现、历史账本、撤销、监控、IPC 或 UI。后续执行器必须复核源身份/size/mtime、链接/重解析点、目的真实路径、权限和冲突；计划偏离必须拒绝或刷新，不能静默改计划。TrashExisting 不得降级永久覆盖。
2. **manifest 缺口**：目录动作（Ignore 除外）及 Extract 因缺少递归/成员 manifest 明确 Rejected；不是成功的空计划。Compress 只推演归档输出但继续原输入，不伪造新归档内容/大小。后续补齐前不得宣称七动作可完整执行。
3. **路径范围**：planner 仅 normalized POSIX / drive-absolute UTF-8；拒绝 UNC/device、相对、遍历、重复/尾分隔符和非法组件。大小写词法身份保守比较，可能在大小写敏感文件系统多报冲突；不等价 OS 别名/Unicode normalization/full-casefold。非 Unicode 文件名和 POSIX 字面反斜杠不在当前契约。
4. **观察一致性**：namespace 完整性由调用者保证，省略项代表调用者观察为不存在；源快照非原子身份保证。元数据缓存需显式新建 context 刷新；失败也缓存，hash 读取仍可能遇到竞争或大/特殊流。模板 date/counter/hash 均由调用者给定，UTC 与保留元数据约束须执行端遵守。
5. **旧版兼容是基础迁移**：公开示例仅佐证 `$0/$2/$4/$7` 等局部 wire；不声称完整 DropIt 8.5.1 INI 兼容。Favourite/顺序、复杂过滤、混合文件夹规则、未知编号、编码猜测、加密、多行等需人工复核或拒绝；未知占位符保留并告警。所有导入规则禁用不是导入失败，也不是自动授权。
6. **资源与性能**：planner/importer/文本/EXIF 有输入限制，但基础 glob/regex、Profile 总体、hash 时长、命名空间克隆/碰撞扫描的最坏代价无吞吐、内存峰值或 DoS 时间保证。执行器/外部入口还需按真实场景实施资源预算；本阶段未做 fuzz/压力或性能承诺。
7. **验证覆盖范围**：仅指定 Windows MSVC stable 实跑，未实测 Linux/macOS、声明 MSRV Rust1.80、实时依赖漏洞库/发布许可证总审计，也未测试真实磁盘动作、权限、OS 身份/并发攻击。跨平台依赖审查不可替代多系统 CI。
8. **后续接口衔接**：当前计划为内存类型，尚无持久计划序列化/稳定 selected_ids；后续需确保选择标识绑定整链，保持 evaluator 与原 Profile 索引配对，并补齐 manifest/动作元数据保留测试。这是衔接边界记录，非本会话派发 Stage 2。

## 5. 交回项目主会话

- 七个功能提交与本总结分别提交；最终阶段 HEAD 以 Git 为准（总结不自引用自身 SHA）。
- 保留阶段分支及工作目录，提交后要求 `git status --porcelain` 无输出；本会话最终回报实际 SHA 与干净状态。
- 项目主会话复核上述提交、证据、限制后自行决定合入 main；本会话没有合并、打标签或启动下一阶段。
