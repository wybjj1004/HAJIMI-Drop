# S1-02 执行记录

- 2026-12-13：读取协议、阶段全局约束/S1-02、架构、批准设计第 6 节、S1-01 handoff 与当前 core 接口；工作区初始干净，分支 stage/s1-core-engine，HEAD a5689c51e829e185112acc863ed2c33e783aab41。
- 使用 TDD / ponytail / verification；已有批准计划，不重做访谈；按用户限制不运行计划初始化、不写 .planning、不建 worktree、不派发审查代理、不提交。
- 作用域：新增 template.rs / template_tests.rs，必要 lib 导出、core Cargo manifest / lock、双语 locale、S1-02 handoff 与本 evidence 目录。现有调用方仅模型保存模板字符串，无展开调用需要迁移；S1-07 将消费本步 API。
- Ruling: 提供编译后 Template::parse + expand，显式 Rename / Destination 模式；清洗不可信插值并返回结构化告警，拒绝可信模板或最终组件中的遍历/非法名称。保留驱动器绝对路径、UNC、POSIX 路径；不把模板安全当成磁盘沙箱或授权。
- Ruling: 日期仅支持 YYYY / MM / DD / HH / mm / ss 和安全分隔符（- _ . 空格），不支持 strftime；使用调用方传入的 NaiveDateTime，无时钟/时区/磁盘访问。chrono 仅启用 std，禁用 clock 与全部默认特性，避免 OS 专用依赖。
- Ruling: 花括号用 {{ / }} 转义，反斜杠保持目的目录分隔符语义，不用作转义。父目录/hash/counter/日期均由调用方提供，缺失按需返回模板 key，不使用 profile.json_invalid。
- 依赖预检：cargo info chrono exit 0，最新 0.4.46，MIT OR Apache-2.0，声明 MSRV 1.62.0（workspace 1.80）；后续记录实际解析依赖树。Context7 当前无列出的文档工具，沿用 S1-01 已报告未启用事实，不探测/绕过；检查 Cargo 官方包信息与下载源码元数据。

## 待完成

- [x] 测试先行、实测 RED（缺公开 API 与 12 项实际行为断言），实现后 GREEN。
- [x] 安全边界自审与变异检查。
- [x] 最终 test / clippy / fmt / diff 空白检查及完整 handoff。

## 实测进度与审查

- red-api.txt：cargo test exit 101，E0432 缺少模板 API，0 模板测试执行；随后仅添加空行为 API 以取得真正断言 RED。
- red-behavior.txt：exit 101，S1-01 16/16 通过，模板 0/12 通过，全部断言失败；不是用编译错误冒充行为 RED。
- red-drive-provenance.txt：附加安全测试，exit 101，1 failed；可信冒号不能把插值字母或空扩展名前缀拼成绝对驱动器。
- green-first.txt：exit 0，16 模型 + 13 模板通过。
- format-and-clippy-first.txt：fmt exit 0；clippy exit 101，根因为测试用了 workspace 禁止的 expect_err（9 处），而非生产错误；依 S1-01 测试惯例改为 err().ok_or(...)?，未屏蔽 lint。
- 自审发现：空扩展名独占路径组件可令 `{ext}/out` 变成 `/out`，或令 `out/{ext}` 退化成父目录。先写 red-empty-component.txt 实测 exit 101 / 1 failed，再在逐段追加时跟踪组件边界拒绝空插值组件。保留 `{name}{ext}` 合法的无扩展名组合。
- green-empty-component.txt：fmt/test/clippy 均 exit 0，16 模型 + 14 模板通过；单元/文档各 0 项。
- 工具错误记录：一次多余 edit_file 精确替换未找到（函数已具有所需返回类型，无文件改变）；未反复尝试。
- 维护信息查询 search_web 返回 401 Unauthorized（搜索服务 API 凭据错误），停止此路径，不更换身份、不探测或绕过；不声明已核验 upstream 最后提交/issue 或实时漏洞库。已用正常 Cargo registry 获取当前包和声明元数据；新依赖仅 chrono + num-traits + build-only autocfg，均 MIT OR Apache-2.0，声明 MSRV 分别 1.62 / 1.60 / 1.0，无 clock/UI/OS 依赖。
- 按用户限制仅作者五轴自审，无外部审查子代理；阶段主会话仍须独立验收。自审重点：可信路径结构、不可信插值、组合后的保留名/尾点/遍历、驱动器来源、空插值组件、转义不递归展开、错误 key 参数与双语映射。

- 最终：30/30 集成测试通过（模型16、模板14），test/clippy/fmt 退出码均0；变异实测3个模板测试失败，finally恢复后重跑全绿。末次交接同步写入时间：2026-12-13T02:17:41.5278315+08:00。无后台写文件任务；不提交，交阶段主会话独立验收。
