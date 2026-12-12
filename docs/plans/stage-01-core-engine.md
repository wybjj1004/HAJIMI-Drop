# Stage 1 细粒度计划：`hajimi-core` 规则引擎、模板与确定性计划器

所属阶段分支：`stage/s1-core-engine`  
前置依赖：Stage 0 验收合入 `main`。  
本阶段约束：纯跨平台 Rust，零 UI / 零 Windows 专用 API；每个步骤独立 TDD + `cargo test` + `cargo clippy`。

---

### S1-01：`crates/hajimi-core` 骨架、核心模型与结构化 i18n 消息契约
- **文件**：`Cargo.toml`（加入 `crates/hajimi-core`）、`crates/hajimi-core/Cargo.toml`、`crates/hajimi-core/src/{lib.rs,error.rs,i18n.rs,model.rs}`、`crates/hajimi-core/tests/model_tests.rs`。
- **职责**：定义 `schema_version = 1` 的 `Profile`、`Rule`、`TargetKind (File|Directory|Both)`、`FilterMode (All|Any|None)`、`Condition`、`ActionSpec`（先覆盖 M1 7 动作 + 未知动作占位）、`ConflictPolicy`、`ContinueWith`、`OnError`、`MonitorMode (Auto|Review|Paused)`，以及 `LocalizedMessage { key, params }` 结构（严禁写死自然语言错误文案）。
- **验证**：JSON 序列化/反序列化 roundtrip 测试、缺失/不兼容 `schema_version` 校验测试通过。

### S1-02：新式模板占位符解析与展开引擎
- **文件**：`crates/hajimi-core/src/template.rs`、`crates/hajimi-core/tests/template_tests.rs`。
- **职责**：实现 `{name}`、`{ext}`、`{filename}`、`{parent}`、`{date:fmt}`、`{created:fmt}`、`{modified:fmt}`、`{counter}`、`{hash}` 及转义语法的解析与展开，防范路径遍历字符（如文件名含非法字符或 `..` 越界）。
- **验证**：无扩展名文件、多点号文件名、非法路径字符清洗、日期格式错误均返回结构化 `LocalizedMessage`。

### S1-03：旧版 DropIt `%Placeholder%` 语法转换器
- **文件**：`crates/hajimi-core/src/legacy_template.rs`、`crates/hajimi-core/tests/legacy_template_tests.rs`。
- **职责**：将原版 DropIt 常见 `%FileName%`、`%FileExt%`、`%ParentDir%`、`%DateModified%` 等占位符与基础修饰符转换为新式 `{...}` 语法；无法映射的标签保留原文并输出结构化告警列表。
- **验证**：常用旧版占位符全量映射测试 + 未知标签告警测试。

### S1-04：基础条件匹配器（文件/目录、通配符、正则、大小、日期、属性）
- **文件**：`crates/hajimi-core/src/matcher/mod.rs`、`crates/hajimi-core/src/matcher/basic.rs`、`crates/hajimi-core/tests/matcher_basic_tests.rs`。
- **职责**：实现 `TargetKind` 判定、`All`/`Any`/`None` 组合逻辑，以及名称 glob、正则、扩展名、路径、字节大小、创建/修改/访问时间、只读/隐藏属性匹配。
- **验证**：`TargetKind::Directory` 不误匹配子文件、大小写与边界值、非法正则报错测试。

### S1-05：按需元数据与内容匹配器（SHA-256、纯文本内容、图片 EXIF）
- **文件**：`crates/hajimi-core/src/matcher/metadata.rs`、`crates/hajimi-core/tests/matcher_metadata_tests.rs`。
- **职责**：实现懒加载缓存上下文 `LazyFileContext`——仅当规则引用时才计算 SHA-256、读取有大小上限保护的纯文本内容（防大文件 OOM）、解析 JPEG/TIFF EXIF 字段。
- **验证**：未引用 EXIF/Hash 的规则不触发磁盘全量读；超大文件文本匹配受字节上限保护且不崩溃；损坏图片 EXIF 优雅返回不匹配。

### S1-06：规则评估流水线（首条命中即止 + 显式继续 + 命中理由）
- **文件**：`crates/hajimi-core/src/matcher/evaluator.rs`、`crates/hajimi-core/tests/evaluator_tests.rs`。
- **职责**：按优先级评估 `Profile.rules`，默认命中第一条即止；仅 `continue_matching = true` 时继续评估后续规则；为每条命中产出结构化命中理由（用于预览解释）。
- **验证**：默认首条止、显式继续、禁用规则跳过、空条件行为测试。

### S1-07：确定性计划生成器 `Planner` 与旧版 DropIt `.ini` Profile 导入器
- **文件**：`crates/hajimi-core/src/{planner.rs,legacy_import.rs}`、`crates/hajimi-core/tests/{planner_tests.rs,legacy_import_tests.rs}`。
- **职责**：
  - `Planner::build_plan` 生成 `ExecutionPlan`（只读不改磁盘）：记录源快照 `(path, size, mtime_nanos, is_dir)`、单规则多动作路径推演（含 `Copy` 的 `continue_with`）、目标冲突检测（`Skip`/`RenameNew`/`Overwrite`/`TrashExisting`）、高危与双重扩展名可执行文件（`invoice.pdf.exe`）标记且 `default_selected = false`。
  - `import_legacy_dropit_ini` 解析旧版 DropIt 8.5.1 INI 关联文件，保持单动作语义，自动转换占位符，不自动授权永久删除或外部脚本。
- **验证**：多动作流水线路径推演、`.pdf.exe` 默认不勾选、永久删除默认不勾选、旧版 INI 样本导入测试。
- **阶段汇总**：`docs/handoffs/stage-01-summary.md`
