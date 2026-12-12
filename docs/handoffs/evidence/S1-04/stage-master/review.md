# S1-04 独立验收

- 阶段主会话 5efdbdbb-c298-4e97-9672-0344d3473a04；2026-12-13 04:02 +08。
- 基线 stage/s1-core-engine / 2b94d66。GetConversation 两次确认 RUN_STATE_IDLE，开发最终回复与03:59本次交接及后台退出声明齐备；退出记录的28项SHA-256在独立验证恢复后全匹配。
- 完整审查未跟踪 matcher/mod.rs、basic.rs、641行表驱动测试，以及导出/依赖锁/locales tracked diff。只实现本步，不涉及UI/OS、递归枚举或后步内容加载器。
- 正确性：TargetKind仅针对当前候选；All/Any/None三值逻辑保证未知元数据不经None反转为成功；空集合行为明确。所有配置按原序先验证，不能被目标或短路掩盖。glob/regex/extension/数值日期边界均有行为测试。
- 可读性/性能：单一BasicMatcher编译后复用，原模型未改；无需手写正则或重复模式解析；每候选词法路径/Unicode小写存在分配但无磁盘I/O。仅必要两项成熟库，锁新增5包无升级；许可与声明MSRV审查见dependency-summary，未把声明当实测。
- 安全：不泄漏模式或依赖自然语言错误；完整locale leaf keys60项一致，3类新增消息参数一致。词法匹配不是路径授权，Candidate真实性仍由调用方负责。
- 独立实验：删除unknown guard，目标测试0 passed / 1 failed，exit101；finally字节恢复。之后cargo test -p hajimi-core为60 passed，clippy --all-targets -- -D warnings与fmt --check均exit0；git diff --check通过，证据见同目录输出/results.json。

## 结论

批准阶段提交，无阻塞项。未实测Linux/macOS、Rust1.80、漏洞库或复杂glob压力；不支持POSIX字面反斜杠名或Unicode归一化身份匹配。外部Profile资源限制、Hash/Text/EXIF混合组合及unknown可解释理由交后续步骤；不得将当前unsupported错误丢弃后当作不匹配。
