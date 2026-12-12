# Sampling scope and review (before result interpretation)

Session: e4c297c6-88d0-4222-94d7-4db678f26eb0. Only S0-03; repository D:/Program_code/cloudflare_worker/HAJIMI-Drop.

- Reused prior measurement script by copying it into this fresh evidence directory. Prior script/logs were not edited. Kept the cached executable path separate from the new output directory.
- Reviewed prototype lifecycle command parser and dispatch: opt-in command file invokes real settings creation/close, floating creation/destroy and app.exit through run_on_main_thread. No synthetic DragDrop, mouse injection or Explorer operation.
- No prototype source/config/lockfile changes needed. Callers, fixtures, exports and production workspace therefore require no changes.
- New script refuses existing logs/control files and any already-running prototype instance/profile processes rather than overwriting or killing them. Removed forced host kill fallback; normal exit failure is an error.
- Process identities retained by PID + CreationDate. New descendants are discovered recursively from live tracked parents in the current snapshot (avoids using stale parent PIDs); already-discovered children remain tracked after parent exit. WebView2 profile command line supplies fallback attribution; no other prototype/profile may be running at launch. Raw samples also include executable path and command line.
- CIM snapshots and private/workingset counters are sequential polling observations, not atomic whole-system snapshots or an absolute startup peak. Transient processes that start and finish between polls may be missed. Startup samples begin after the started event, explicitly called cold_start_polling.
- Stable core states settle approximately 30 seconds and collect five samples separated by at least five seconds; waiting also updates ownership tracking. .NET Thread.Sleep controls experimental sampling timing, not waiting for an agent/session.
- Added assert-based min/median/max self-check before launch and lifecycle/count/exit checks after sampling. Independent audit script recomputes integer-byte sums, sample counts/timestamps and identities from persisted raw data, not just the formatted report.
- Working Set sum may double-count shared pages; comparison uses only total Private Bytes, binary MiB. Threshold failure is an experiment finding, not a reason to suppress the report or change architecture.
- Native Explorer file/folder/mixed drop, DPI scaling/multimonitor and transparent-edge physical input are not covered. Read-only Win32 window enumeration is not a screenshot or a native input test.
- Command lines/raw process metadata can contain local paths; review privacy before sharing externally.
