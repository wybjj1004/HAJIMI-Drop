#![cfg(windows)]
#![allow(clippy::unwrap_used)]

use hajimi_core::{
    ledger::{HistoryQuery, Ledger, RunStatus},
    Profile,
};
use hajimi_ipc::{windows_pipe::Pipe, Outcome, Rejection, Request, Response, WirePath};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs,
    io::{BufRead, BufReader},
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt},
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// 修改点(S6-05): 加入原子递增序号避免并发测试同纳秒管道/目录碰撞
static CASE_SEQ: AtomicU64 = AtomicU64::new(0);

struct Case {
    root: PathBuf,
    pipe: String,
}

impl Case {
    fn new() -> Self {
        let pipe = format!(
            "hajimi-cli-test-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            CASE_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let root = std::path::absolute(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target")
                .join(&pipe),
        )
        .unwrap();
        fs::create_dir(&root).unwrap();
        let case = Self { root, pipe };
        case.write("in.txt", "sample");
        case.profile(json!({"type":"rename","template":"sorted.txt"}));
        case
    }
    fn write(&self, name: &str, contents: &str) {
        fs::write(self.root.join(name), contents).unwrap();
    }
    fn profile(&self, action: Value) {
        self.write("p.json", &json!({"schema_version":1,"id":"docs","name":"Docs","rules":[{"id":"r1","name":"Sort","actions":[action]}]}).to_string());
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hajimi-drop"));
        cmd.current_dir(&self.root)
            .env("HAJIMI_DROP_PIPE", &self.pipe)
            .args(args);
        cmd
    }
    fn invoke(&self, args: &[&str], code: i32) -> String {
        output(self.command(args).output().unwrap(), code)
    }
    fn apply(&self, code: i32) -> String {
        self.invoke(&["run", "--config", "p.json", "--apply", "in.txt"], code)
    }
    fn ledger(&self) -> PathBuf {
        self.root.join("history.sqlite")
    }
    fn untouched(&self) {
        assert_eq!(fs::read(self.root.join("in.txt")).unwrap(), b"sample");
        assert!(!self.root.join("sorted.txt").exists());
        assert!(!self.ledger().exists());
    }
    fn pipe(&self) -> Pipe {
        Pipe::named(&self.pipe).unwrap()
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn output(o: Output, code: i32) -> String {
    let text = String::from_utf8([o.stdout, o.stderr].concat()).unwrap();
    assert_eq!(o.status.code(), Some(code), "{text}");
    text
}
fn contains(text: &str, fields: &[&str]) {
    for field in fields {
        assert!(text.contains(field), "missing {field} in {text}");
    }
}

#[test]
fn localized_help_and_ambiguous_flags_never_apply() {
    let c = Case::new();
    contains(
        &c.invoke(&["--help"], 0),
        &["预览", "--apply", "undo", "import-legacy"],
    );
    contains(
        &c.invoke(&["--lang", "en-US", "--help"], 0),
        &["preview", "check", "--config"],
    );
    for flag in ["--dry-run", "--aply", "--apply"] {
        contains(
            &c.invoke(&["run", "--config", "p.json", "--apply", flag, "in.txt"], 2),
            &["cli.usage", "--help"],
        );
    }
    c.untouched();
}

#[test]
fn check_compiles_rules_and_templates_before_any_run() {
    let c = Case::new();
    let args = ["check", "--config", "p.json"];
    contains(&c.invoke(&args, 0), &["cli.valid", "docs"]);
    c.write("p.json", r#"{"schema_version":2,"id":"p","name":"P"}"#);
    contains(&c.invoke(&args, 2), &["profile.schema_version_unsupported"]);
    c.write("p.json",r#"{"schema_version":1,"id":"p","name":"P","rules":[{"id":"r","name":"R","conditions":[{"type":"name_regex","pattern":"["}],"actions":[{"type":"ignore"}]}]}"#);
    contains(
        &c.invoke(&args, 2),
        &["evaluator.rule_invalid", "matcher.regex_invalid"],
    );
    c.profile(json!({"type":"script","command":"private-value"}));
    let error = c.invoke(&args, 2);
    contains(&error, &["action.unsupported"]);
    assert!(!error.contains("private-value"));
    c.profile(json!({"type":"rename","template":"{typo}"}));
    contains(&c.invoke(&args, 2), &["template.placeholder_unknown"]);
    c.profile(json!({"type":"move","destination":"relative.txt"}));
    contains(&c.invoke(&args, 2), &["template.path_invalid"]);
    c.untouched();
}

#[test]
fn default_preview_includes_observations_match_steps_and_no_writes_or_ipc() {
    let c = Case::new();
    let (tx, rx) = mpsc::channel();
    let _server = c
        .pipe()
        .serve(Duration::from_secs(5), move |r| {
            let _ = tx.send(r);
            Response::Pong {}
        })
        .unwrap();
    c.write("p.json",r#"{"schema_version":1,"id":"docs","name":"Docs","rules":[{"id":"r1","name":"Sort","conditions":[{"type":"text_contains","value":"sample"}],"actions":[{"type":"rename","template":"{name}-one.txt"},{"type":"rename","template":"{name}-two.txt"}]}]}"#);
    let out = c.invoke(&["run", "--config", "p.json", "in.txt"], 0);
    contains(
        &out,
        &[
            "cli.preview",
            "in.txt",
            "size",
            "6",
            "mtime_nanos",
            "r1",
            "evaluator.all_matched",
            "in-one.txt",
            "in-one-two.txt",
            "conflict",
            "risks",
            "default_selected",
            "action.rename",
        ],
    );
    assert!(rx.try_recv().is_err());
    assert_eq!(fs::read_dir(&c.root).unwrap().count(), 2);
    c.untouched();
}

#[test]
fn offline_apply_writes_wal_and_undo_survives_restart_but_refuses_edits() {
    let c = Case::new();
    contains(&c.apply(0), &["run_id", "succeeded", "committed"]);
    assert!(!c.root.join("in.txt").exists());
    assert_eq!(fs::read(c.root.join("sorted.txt")).unwrap(), b"sample");
    let db = rusqlite::Connection::open(c.ledger()).unwrap();
    assert_eq!(
        db.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    let ledger = Ledger::open(c.ledger()).unwrap();
    assert_eq!(ledger.run(1).unwrap().unwrap().status, RunStatus::Completed);
    let records = ledger.history(&HistoryQuery::default()).unwrap();
    assert_eq!(records.len(), 2);
    assert!(records
        .iter()
        .any(|r| r.data.committed && r.data.verification.is_some()));
    contains(
        &c.invoke(&["undo", "--config", "p.json", "1"], 0),
        &["undo.succeeded"],
    );
    assert_eq!(fs::read(c.root.join("in.txt")).unwrap(), b"sample");
    assert!(!c.root.join("sorted.txt").exists());
    c.apply(0);
    c.write("sorted.txt", "edited by user");
    contains(
        &c.invoke(&["undo", "--config", "p.json", "2"], 1),
        &["undo.target_modified"],
    );
    assert_eq!(
        fs::read(c.root.join("sorted.txt")).unwrap(),
        b"edited by user"
    );
    assert!(!c.root.join("in.txt").exists());
}

#[test]
fn dangerous_rejected_and_conflicting_chains_cannot_be_approved_by_apply() {
    let c = Case::new();
    c.write("bill.pdf.exe", "sample");
    contains(
        &c.invoke(&["run", "--apply", "--config", "p.json", "bill.pdf.exe"], 1),
        &["risk.deceptive_executable"],
    );
    c.profile(json!({"type":"delete","permanent":true}));
    contains(&c.apply(1), &["risk.permanent_delete"]);
    c.profile(json!({"type":"rename","template":"in.txt"}));
    contains(&c.apply(1), &["source_target_overlap"]);
    c.untouched();
    c.write("sorted.txt", "mine");
    for policy in ["rename_new", "skip", "overwrite", "trash_existing"] {
        c.profile(json!({"type":"rename","template":"sorted.txt","conflict_policy":policy}));
        let preview = c.invoke(&["run", "--config", "p.json", "in.txt"], 0);
        contains(&preview, &[policy, "planner.review_required"]);
        if policy == "rename_new" {
            contains(&preview, &["sorted (1).txt"]);
        }
        contains(&c.apply(1), &["planner.review_required"]);
        assert_eq!(fs::read(c.root.join("sorted.txt")).unwrap(), b"mine");
        assert_eq!(fs::read(c.root.join("in.txt")).unwrap(), b"sample");
        assert!(!c.root.join("sorted (1).txt").exists());
        assert!(!c.ledger().exists());
    }
}

#[test]
fn mixed_inputs_are_planned_together_and_intra_batch_conflict_blocks_apply() {
    let c = Case::new();
    c.write("second.txt", "second");
    let text = c.invoke(
        &[
            "run",
            "--config",
            "p.json",
            "--apply",
            "in.txt",
            "second.txt",
        ],
        1,
    );
    contains(
        &text,
        &[
            "in.txt",
            "second.txt",
            "within_plan",
            "planner.review_required",
        ],
    );
    c.untouched();
}

#[test]
fn uncertain_ledger_summary_is_not_reported_as_success_or_replayed() {
    let c = Case::new();
    drop(Ledger::open(c.ledger()).unwrap());
    let db = rusqlite::Connection::open(c.ledger()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER stop_finish BEFORE UPDATE ON runs BEGIN SELECT RAISE(ABORT,'stop'); END;",
    )
    .unwrap();
    let out = c.apply(3);
    contains(&out, &["cli.uncertain", "run_id", "\"uncertain\":true"]);
    assert!(!out.contains("status.success"));
    assert!(c.root.join("sorted.txt").exists());
    assert_eq!(
        db.query_row("SELECT count(*) FROM runs", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn offline_non_unicode_path_cannot_hit_replacement_character_file() {
    let c = Case::new();
    c.write("\u{fffd}", "mine");
    let out = c
        .command(&["run", "--apply", "--config", "p.json"])
        .arg(OsString::from_wide(&[0xd800]))
        .output()
        .unwrap();
    contains(&output(out, 2), &["cli.path_encoding"]);
    assert_eq!(fs::read(c.root.join("\u{fffd}")).unwrap(), b"mine");
    c.untouched();
}

#[test]
fn online_delegation_preserves_native_units_and_reports_each_outcome() {
    let c = Case::new();
    let (tx, rx) = mpsc::channel();
    let _server = c
        .pipe()
        .serve(Duration::from_secs(5), move |r| {
            let _ = tx.send(r);
            Response::RunPaths {
                outcomes: vec![
                    Outcome::Applied { run_id: 71 },
                    Outcome::NeedsReview,
                    Outcome::Skipped,
                    Outcome::Failed,
                ],
            }
        })
        .unwrap();
    let native = c.root.join(OsString::from_wide(&[0xd800]));
    let out = c
        .command(&[
            "run", "--config", "p.json", "--apply", "in.txt", "目录 x", "third",
        ])
        .arg(&native)
        .output()
        .unwrap();
    contains(
        &output(out, 1),
        &["71", "cli.needs_review", "status.skipped", "status.failed"],
    );
    assert_eq!(
        rx.try_recv().unwrap(),
        Request::RunPaths {
            config: WirePath::from_path(&c.root.join("p.json")),
            profile_id: "docs".into(),
            paths: [
                c.root.join("in.txt"),
                c.root.join("目录 x"),
                c.root.join("third"),
                native
            ]
            .iter()
            .map(|p| WirePath::from_path(p))
            .collect()
        }
    );
    assert!(rx.try_recv().is_err());
    c.untouched();
}

#[test]
fn desktop_success_denial_busy_and_unknown_never_execute_locally_or_retry() {
    let c = Case::new();
    for (response, code, key) in [
        (
            Response::RunPaths {
                outcomes: vec![Outcome::Uncertain],
            },
            3,
            "ipc.outcome_unknown",
        ),
        (
            Response::RunPaths {
                outcomes: vec![Outcome::Applied { run_id: 42 }],
            },
            0,
            "42",
        ),
        (
            Response::Rejected {
                reason: Rejection::Denied,
            },
            1,
            "ipc.denied",
        ),
        (
            Response::Rejected {
                reason: Rejection::Busy,
            },
            1,
            "ipc.busy",
        ),
        (
            Response::Rejected {
                reason: Rejection::ProfileMismatch,
            },
            1,
            "ipc.profile_mismatch",
        ),
        (Response::Pong {}, 3, "ipc.outcome_unknown"),
        (
            Response::RunPaths { outcomes: vec![] },
            3,
            "ipc.outcome_unknown",
        ),
    ] {
        let (tx, rx) = mpsc::channel();
        let server = c
            .pipe()
            .serve(Duration::from_secs(5), move |r| {
                let _ = tx.send(r);
                response.clone()
            })
            .unwrap();
        contains(&c.apply(code), &[key]);
        server.shutdown().unwrap();
        assert_eq!(rx.try_iter().count(), 1);
        c.untouched();
    }
}

#[test]
fn saturated_pipe_does_not_fall_back() {
    let c = Case::new();
    let pipe = c.pipe();
    let _server = pipe
        .serve(Duration::from_secs(30), |_| Response::Pong {})
        .unwrap();
    let _peers: Vec<_> = (0..4)
        .map(|_| {
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(pipe.name())
                .unwrap()
        })
        .collect();
    contains(&c.apply(1), &["ipc.busy"]);
    c.untouched();
}

#[test]
fn migration_keeps_disabled_profile_separate_from_warnings_and_never_overwrites() {
    let c = Case::new();
    c.write("legacy.ini","[Docs]\nRules=*.txt\nAction=Move\nDestination=C:\\Archive\n[Unsafe]\nRules=*.cmd\nAction=Delete");
    let out = c
        .command(&["import-legacy", "legacy.ini"])
        .output()
        .unwrap();
    assert!(out.status.success());
    contains(
        &String::from_utf8(out.stderr).unwrap(),
        &[
            "legacy_import.review_required",
            "unsafe_unknown_or_incomplete_action",
            "entry_index",
        ],
    );
    let profile = Profile::from_json(&String::from_utf8(out.stdout).unwrap()).unwrap();
    assert_eq!(profile.rules.len(), 2);
    assert!(profile
        .rules
        .iter()
        .all(|r| !r.enabled && !r.continue_matching));
    let args = ["import-legacy", "legacy.ini", "--output", "converted.json"];
    c.invoke(&args, 0);
    c.write("converted.json", "mine");
    c.invoke(&args, 1);
    assert_eq!(fs::read(c.root.join("converted.json")).unwrap(), b"mine");
    c.untouched();
}

#[test]
fn locked_source_reports_engine_failure_and_committed_state() {
    let c = Case::new();
    let _locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(c.root.join("in.txt"))
        .unwrap();
    let text = c.apply(1);
    contains(
        &text,
        &["\"committed\":false", "operation_failed", "status.failed"],
    );
    assert_eq!(fs::read(c.root.join("in.txt")).unwrap(), b"sample");
    assert!(!c.root.join("sorted.txt").exists());
    assert_eq!(
        Ledger::open(c.ledger())
            .unwrap()
            .run(1)
            .unwrap()
            .unwrap()
            .status,
        RunStatus::Failed
    );
}

#[test]
fn reserved_history_files_cannot_be_outputs_even_before_db_exists() {
    let c = Case::new();
    for name in [
        "history.sqlite",
        "HISTORY.SQLITE-wal",
        "history.sqlite-shm",
        "history.sqlite-journal",
    ] {
        c.profile(json!({"type":"rename","template":name}));
        contains(&c.apply(1), &["cli.reserved_path"]);
        c.untouched();
    }
}

#[test]
fn partial_match_is_reported_and_directory_is_never_implicitly_expanded() {
    let c = Case::new();
    fs::create_dir(c.root.join("folder")).unwrap();
    c.write("folder/child.txt", "keep");
    let text = c.invoke(
        &["run", "--config", "p.json", "--apply", "in.txt", "folder"],
        1,
    );
    contains(&text, &["cli.no_match", "folder", "succeeded"]);
    assert_eq!(fs::read(c.root.join("sorted.txt")).unwrap(), b"sample");
    assert_eq!(fs::read(c.root.join("folder/child.txt")).unwrap(), b"keep");
}

#[test]
fn undo_rejects_another_profiles_run_in_the_shared_directory() {
    let c = Case::new();
    c.apply(0);
    c.write(
        "other.json",
        r#"{"schema_version":1,"id":"other","name":"Other"}"#,
    );
    contains(
        &c.invoke(&["undo", "--config", "other.json", "1"], 1),
        &["cli.run_mismatch"],
    );
    assert_eq!(fs::read(c.root.join("sorted.txt")).unwrap(), b"sample");
    assert!(!c.root.join("in.txt").exists());
}

#[test]
fn directory_rules_have_real_verified_targets_and_can_be_undone() {
    let c = Case::new();
    fs::create_dir(c.root.join("folder")).unwrap();
    c.write("folder/child.txt", "keep");
    c.write("p.json",r#"{"schema_version":1,"id":"docs","name":"Docs","rules":[{"id":"r1","name":"Sort","target_kind":"directory","actions":[{"type":"rename","template":"sorted"}]}]}"#);
    let text = c.invoke(&["run", "--config", "p.json", "--dry-run", "folder"], 0);
    contains(&text, &["cli.planned", "/sorted", "\"is_dir\":true"]);
    assert!(!c.ledger().exists());
    c.invoke(&["run", "--config", "p.json", "--apply", "folder"], 0);
    assert_eq!(fs::read(c.root.join("sorted/child.txt")).unwrap(), b"keep");
    c.invoke(&["undo", "--config", "p.json", "1"], 0);
    assert_eq!(fs::read(c.root.join("folder/child.txt")).unwrap(), b"keep");
}

#[test]
fn new_conflict_after_freeze_stops_even_a_skip_chain() {
    let c = Case::new();
    c.write("p.json",r#"{"schema_version":1,"id":"docs","name":"Docs","rules":[{"id":"r1","name":"Sort","actions":[{"type":"rename","template":"sorted.txt","on_error":"skip"},{"type":"rename","template":"later.txt"}]}]}"#);
    // Hold the ledger writer so the execution cannot start before the target appears.
    drop(Ledger::open(c.ledger()).unwrap());
    let db = rusqlite::Connection::open(c.ledger()).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut child = c
        .command(&["run", "--apply", "--config", "p.json", "in.txt"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    c.write("sorted.txt", "foreign");
    db.execute_batch("COMMIT").unwrap();
    let result = child.wait_with_output().unwrap();
    let results = reader
        .lines()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap()
        .join("\n");
    contains(&line, &["cli.offline", "later.txt"]);
    contains(&output(result, 1), &["cli.incomplete"]);
    contains(&results, &["status.conflict", "status.skipped"]);
    assert_eq!(fs::read(c.root.join("sorted.txt")).unwrap(), b"foreign");
    assert!(!c.root.join("later.txt").exists());
    assert_eq!(fs::read(c.root.join("in.txt")).unwrap(), b"sample");
}

#[test]
fn missing_target_parent_still_explains_the_unexecutable_plan() {
    let c = Case::new();
    c.profile(json!({"type":"copy","destination":c.root.join("absent/out.txt")}));
    let out = c.invoke(&["run", "--config", "p.json", "in.txt"], 1);
    contains(
        &out,
        &[
            "action.copy",
            "absent/out.txt",
            "planner.rejected",
            "ancestor_authority",
        ],
    );
    assert!(!c.root.join("absent").exists());
    c.untouched();
}

#[test]
fn locale_extensions_fall_back_and_invalid_profile_errors_identify_the_file() {
    let c = Case::new();
    fs::create_dir(c.root.join("locales")).unwrap();
    c.write("locales/custom.json",r#"{"_meta":{"code":"test","name":"Test","native_name":"Test"},"cli":{"valid":"custom-ok"}}"#);
    contains(
        &c.invoke(&["--lang", "test", "check", "--config", "p.json"], 0),
        &["custom-ok"],
    );
    contains(
        &c.invoke(&["--lang", "test", "check", "--config", "missing.json"], 2),
        &["Cannot read", "missing.json"],
    );
    c.untouched();
}

// P1-03 / P1-07a: CLI offline discovery uses shared discover_targets_fixed_point to resolve multi-hop rename_new collisions.
#[test]
fn cli_rename_new_multi_hop_collision_discovers_fixed_point_target() {
    let c = Case::new();
    c.write("sorted.txt", "existing-0");
    c.write("sorted (1).txt", "existing-1");
    c.profile(json!({
        "type": "rename",
        "template": "sorted.txt",
        "conflict_policy": "rename_new"
    }));
    let preview = c.invoke(&["run", "--config", "p.json", "in.txt"], 0);
    contains(&preview, &["sorted (2).txt", "rename_new"]);
    // Still requires explicit review before --apply and leaves both existing files untouched.
    contains(&c.apply(1), &["planner.review_required"]);
    assert_eq!(fs::read(c.root.join("sorted.txt")).unwrap(), b"existing-0");
    assert_eq!(
        fs::read(c.root.join("sorted (1).txt")).unwrap(),
        b"existing-1"
    );
    assert!(!c.root.join("sorted (2).txt").exists());
}

#[test]
fn cli_m2_check_dry_run_output_and_apply_summary_split_join_shortcut_properties() {
    let c = Case::new();
    // 1. `check` rejects invalid M2 configs (empty change_properties, blocked open_with, non-.lnk).
    c.profile(json!({ "type": "change_properties" }));
    contains(
        &c.invoke(&["check", "--config", "p.json"], 2),
        &["empty_properties_update"],
    );

    c.profile(json!({
        "type": "open_with",
        "executable": "C:\\Windows\\System32\\cmd.exe",
        "arguments": []
    }));
    contains(
        &c.invoke(&["check", "--config", "p.json"], 2),
        &["invalid_executable"],
    );

    c.profile(json!({
        "type": "create_shortcut",
        "destination": c.root.join("bad.txt")
    }));
    contains(
        &c.invoke(&["check", "--config", "p.json"], 2),
        &["invalid_shortcut_extension"],
    );

    // 2. Multi-file CreateList (CSV with formula neutralization) + CreateGallery offline HTML5.
    c.write("=calc.txt", "formula-name");
    let list_dest = c
        .root
        .join("files.csv")
        .to_string_lossy()
        .replace('\\', "/");
    let gal_dest = c.root.join("gal.html").to_string_lossy().replace('\\', "/");
    c.write(
        "p.json",
        &json!({
            "schema_version": 1,
            "id": "m2",
            "name": "M2",
            "rules": [{
                "id": "r-sum",
                "name": "Summarize",
                "actions": [
                    { "type": "create_list", "destination": list_dest, "format": "csv" },
                    { "type": "create_gallery", "destination": gal_dest, "title": "Drop <Gallery>" }
                ]
            }]
        })
        .to_string(),
    );
    contains(
        &c.invoke(&["check", "--config", "p.json"], 0),
        &["cli.valid"],
    );
    let dry = c.invoke(
        &[
            "run",
            "--config",
            "p.json",
            "--dry-run",
            "=calc.txt",
            "in.txt",
        ],
        0,
    );
    contains(
        &dry,
        &[
            "batch_aggregate",
            "action.create_list",
            "action.create_gallery",
        ],
    );
    assert!(!c.root.join("files.csv").exists());

    let apply = c.invoke(
        &[
            "run",
            "--config",
            "p.json",
            "--apply",
            "=calc.txt",
            "in.txt",
        ],
        0,
    );
    contains(&apply, &["status.success"]);
    let csv = fs::read_to_string(c.root.join("files.csv")).unwrap();
    assert!(csv.contains("'=calc.txt,"));
    assert!(csv.contains("in.txt,"));
    let html = fs::read_to_string(c.root.join("gal.html")).unwrap();
    assert!(html.contains("Drop &lt;Gallery&gt;"));
    assert!(!html.to_ascii_lowercase().contains("<script"));

    // 3. Split (LocalMulti) -> Join roundtrip + CreateShortcut + ChangeProperties.
    let big_data = vec![b'Z'; 9000];
    fs::write(c.root.join("big.bin"), &big_data).unwrap();
    let parts_dir = c.root.join("parts");
    fs::create_dir(&parts_dir).unwrap();
    c.profile(json!({
        "type": "split",
        "destination_dir": parts_dir.to_string_lossy().replace('\\', "/"),
        "chunk_bytes": 4096,
        "delete_source": false
    }));
    let split_dry = c.invoke(&["run", "--config", "p.json", "big.bin"], 0);
    contains(
        &split_dry,
        &["local_multi", "big.part0001", "big.bin.hajimi.parts.json"],
    );
    c.invoke(&["run", "--config", "p.json", "--apply", "big.bin"], 0);
    assert!(parts_dir.join("big.part0001").exists());
    assert!(parts_dir.join("big.part0003").exists());

    c.profile(json!({
        "type": "join",
        "destination": c.root.join("rejoined.bin").to_string_lossy().replace('\\', "/"),
        "delete_parts": false
    }));
    c.invoke(
        &[
            "run",
            "--config",
            "p.json",
            "--apply",
            "parts/big.bin.hajimi.parts.json",
        ],
        0,
    );
    assert_eq!(fs::read(c.root.join("rejoined.bin")).unwrap(), big_data);

    c.write(
        "p.json",
        &json!({
            "schema_version": 1,
            "id": "m2-sys",
            "name": "M2 Sys",
            "rules": [{
                "id": "r-sys",
                "name": "LinkAndProps",
                "actions": [
                    {
                        "type": "create_shortcut",
                        "destination": c.root.join("in.lnk").to_string_lossy().replace('\\', "/"),
                        "arguments": "",
                        "description": "CLI shortcut"
                    },
                    {
                        "type": "change_properties",
                        "modified_unix_seconds": 1700000000
                    }
                ]
            }]
        })
        .to_string(),
    );
    c.invoke(&["run", "--config", "p.json", "--apply", "in.txt"], 0);
    assert!(c.root.join("in.lnk").exists());
}

#[test]
fn cli_m2_blocks_high_risk_actions_on_apply() {
    let c = Case::new();
    let existing = c.root.join("occupied.csv");
    fs::write(&existing, b"keep-me").unwrap();
    let parts_dir = c.root.join("parts");
    fs::create_dir(&parts_dir).unwrap();

    for (action, expected_risk) in [
        (
            json!({
                "type": "open_with",
                "executable": "C:\\Program Files\\Viewer\\view.exe",
                "arguments": ["--open"]
            }),
            "risk.external_script",
        ),
        (json!({ "type": "print" }), "risk.print_action"),
        (
            json!({
                "type": "split",
                "destination_dir": parts_dir.to_string_lossy().replace('\\', "/"),
                "chunk_bytes": 4096,
                "delete_source": true
            }),
            "risk.delete_source",
        ),
        (
            json!({
                "type": "create_list",
                "destination": existing.to_string_lossy().replace('\\', "/"),
                "format": "csv",
                "conflict_policy": "overwrite"
            }),
            "risk.replace_existing",
        ),
    ] {
        c.profile(action);
        let out = c.apply(1);
        contains(&out, &[expected_risk, "planner.review_required"]);
    }
    assert_eq!(fs::read(&existing).unwrap(), b"keep-me");
    c.untouched();
}

#[test]
fn s5_r3_cli_blocks_crafted_join_manifest_listing_app_files() {
    use hajimi_core::fs_ops::manifest;
    use hajimi_platform::windows_fs::WindowsFs;
    use std::path::Path;

    let c = Case::new();
    let out_dir = c.root.join("out");
    fs::create_dir(&out_dir).unwrap();
    // Create a real history.sqlite beside p.json in c.root.
    let db_path = c.ledger();
    drop(Ledger::open(&db_path).unwrap());

    let fs_plat = WindowsFs::new();
    let sha_file = |path: &Path| -> String {
        let m = manifest(&fs_plat, path).unwrap();
        m.entries[Path::new("")]
            .sha256
            .unwrap()
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect()
    };

    for delete_parts in [true, false] {
        c.profile(json!({
            "type": "join",
            "destination": out_dir.join("joined.bin").to_string_lossy().replace('\\', "/"),
            "delete_parts": delete_parts,
            "conflict_policy": "skip"
        }));
        let profile_path = c.root.join("p.json");
        let profile_bytes = fs::read(&profile_path).unwrap();
        let db_bytes = fs::read(&db_path).unwrap();
        let mut total = profile_bytes.clone();
        total.extend_from_slice(&db_bytes);
        let combined_tmp = out_dir.join("combined.tmp");
        fs::write(&combined_tmp, &total).unwrap();
        let total_sha = sha_file(&combined_tmp);
        fs::remove_file(&combined_tmp).unwrap();
        let chunk_bytes = (profile_bytes.len().max(db_bytes.len()) as u64).max(4096);
        let crafted = json!({
            "schema_version": 1,
            "original_filename": "joined.bin",
            "total_bytes": total.len(),
            "chunk_bytes": chunk_bytes,
            "sha256": total_sha,
            "parts": [
                { "index": 1, "filename": "p.json", "size": profile_bytes.len(), "sha256": sha_file(&profile_path) },
                { "index": 2, "filename": "history.sqlite", "size": db_bytes.len(), "sha256": sha_file(&db_path) }
            ]
        });
        c.write("evil.hajimi.parts.json", &crafted.to_string());
        let out = c.invoke(
            &[
                "run",
                "--config",
                "p.json",
                "--apply",
                "evil.hajimi.parts.json",
            ],
            1,
        );
        contains(&out, &["cli.reserved_path"]);
        assert!(profile_path.is_file());
        assert!(db_path.is_file());
        assert!(!out_dir.join("joined.bin").exists());
    }
}

#[test]
fn s5_r3_cli_ipc_outcome_length_mismatch_fails_closed() {
    let c = Case::new();
    c.write("second.txt", "another");
    let server = c
        .pipe()
        .serve(Duration::from_secs(5), |_| Response::RunPaths {
            // Only 1 outcome returned for 2 input paths -> must fail closed with exit 3.
            outcomes: vec![Outcome::Applied { run_id: 42 }],
        })
        .unwrap();
    let out = c.invoke(
        &[
            "run",
            "--config",
            "p.json",
            "--apply",
            "in.txt",
            "second.txt",
        ],
        3,
    );
    server.shutdown().unwrap();
    contains(&out, &["ipc.outcome_unknown"]);
    assert_eq!(fs::read(c.root.join("in.txt")).unwrap(), b"sample");
    assert_eq!(fs::read(c.root.join("second.txt")).unwrap(), b"another");
}

#[test]
fn vault_offline_blocks_only_matched_credential_actions_and_keeps_delegation() {
    for artifact in ["credentials.hjvault", "credentials.hjvault.enabled"] {
        let c = Case::new();
        c.write(artifact, "unusable");
        c.write("p.json", &json!({"schema_version":1,"id":"docs","name":"Docs","rules":[
          {"id":"enc","name":"Encrypt","conditions":[{"type":"name_glob","pattern":"*.txt"}],"actions":[
          {"type":"encrypt","destination":c.root.join("out.enc"),"secret_ref":c.pipe,"delete_source":false}]},
          {"id":"plain","name":"Rename","conditions":[{"type":"name_glob","pattern":"*.bin"}],"actions":[{"type":"rename","template":"moved.bin"}]}
        ]}).to_string());
        c.invoke(&["check", "--config", "p.json"], 0);
        c.invoke(&["run", "--config", "p.json", "--dry-run", "in.txt"], 0);
        contains(&c.apply(1), &["cli.vault_requires_desktop"]);
        c.untouched();
        let server = c
            .pipe()
            .serve(Duration::from_secs(5), |request| {
                assert!(matches!(request, Request::RunVaultPaths { .. }));
                Response::RunPaths {
                    outcomes: vec![Outcome::Applied { run_id: 93 }],
                }
            })
            .unwrap();
        contains(&c.apply(0), &["93"]);
        server.shutdown().unwrap();
        c.untouched();
        c.write("plain.bin", "ok");
        c.invoke(&["run", "--config", "p.json", "--apply", "plain.bin"], 0);
        assert!(c.root.join("moved.bin").is_file());
        c.invoke(&["undo", "--config", "p.json", "1"], 0);
        assert!(c.root.join("plain.bin").is_file());
        assert!(!c.root.join("out.enc").exists());
    }
}

#[test]
fn vault_portable_exe_guards_external_config_and_its_own_data_files() {
    let c = Case::new();
    let exe = c.root.join("app/hajimi-drop.exe");
    let data = c.root.join("app/data");
    fs::create_dir_all(&data).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_hajimi-drop"), &exe).unwrap();
    let run = |file: &str, code: i32| {
        output(
            Command::new(&exe)
                .current_dir(&c.root)
                .env("HAJIMI_DROP_PIPE", &c.pipe)
                .args(["run", "--config", "p.json", "--apply", file])
                .output()
                .unwrap(),
            code,
        )
    };
    c.profile(json!({"type":"encrypt","destination":c.root.join("out.enc"),"secret_ref":c.pipe,"delete_source":false}));
    fs::write(data.join("credentials.hjvault"), []).unwrap();
    contains(&run("in.txt", 1), &["cli.vault_requires_desktop"]);
    let server = c
        .pipe()
        .serve(Duration::from_secs(5), |request| {
            assert!(matches!(request, Request::RunVaultPaths { .. }));
            Response::Rejected {
                reason: Rejection::ProfileMismatch,
            }
        })
        .unwrap();
    contains(&run("in.txt", 1), &["ipc.profile_mismatch"]);
    server.shutdown().unwrap();
    c.write("app/portable.flag", "");
    fs::remove_file(data.join("credentials.hjvault")).unwrap();
    c.write("app/data/credentials.hjvault.enabled", "");
    contains(&run("in.txt", 1), &["cli.vault_requires_desktop"]);
    c.profile(json!({"type":"rename","template":"sorted.txt"}));
    contains(
        &run("app/data/credentials.hjvault.enabled", 1),
        &["cli.reserved_path"],
    );
    c.profile(json!({"type":"copy","destination":data.join("credentials.hjvault")}));
    contains(&run("in.txt", 1), &["cli.reserved_path"]);
    c.untouched();
    c.profile(json!({"type":"rename","template":"sorted.txt"}));
    run("in.txt", 0);
    assert!(c.root.join("sorted.txt").is_file());
}

#[test]
fn vault_offline_cannot_move_a_directory_containing_a_copied_vault() {
    let c = Case::new();
    fs::create_dir_all(c.root.join("backup/data")).unwrap();
    c.write("backup/data/credentials.hjvault", "fixture");
    c.write("p.json", &json!({"schema_version":1,"id":"docs","name":"Docs","rules":[
        {"id":"rename","name":"Rename","target_kind":"directory","actions":[{"type":"rename","template":"renamed"}]}
    ]}).to_string());
    c.invoke(&["run", "--config", "p.json", "--apply", "backup"], 1);
    assert!(c.root.join("backup/data/credentials.hjvault").is_file());
    assert!(!c.root.join("renamed").exists());
}

#[test]
fn vault_files_are_not_import_inputs_or_outputs() {
    let c = Case::new();
    c.write(
        "legacy.ini",
        "[Docs]\nRules=*.txt\nAction=Move\nDestination=C:\\Archive",
    );
    for name in ["credentials.hjvault", "Credentials.HjVault.ENABLED"] {
        contains(
            &c.invoke(&["import-legacy", "legacy.ini", "--output", name], 1),
            &["cli.reserved_path"],
        );
        assert!(!c.root.join(name).exists());
        c.write(name, "fixture");
        contains(
            &c.invoke(&["import-legacy", name], 1),
            &["cli.reserved_path"],
        );
    }
}

#[test]
fn vault_files_are_reserved_even_before_creation() {
    let c = Case::new();
    for name in ["credentials.hjvault", "credentials.hjvault.enabled"] {
        c.profile(json!({"type":"rename","template":name}));
        contains(&c.apply(1), &["cli.reserved_path"]);
        c.untouched();
        c.write(name, "fixture");
        c.profile(json!({"type":"rename","template":"sorted.txt"}));
        contains(
            &c.invoke(&["run", "--config", "p.json", "--apply", name], 1),
            &["cli.reserved_path"],
        );
        assert_eq!(fs::read(c.root.join(name)).unwrap(), b"fixture");
        c.untouched();
    }
}

// 修改点(P1 CLI 安全边界测试): 验证离线 CLI 保护同级桌面配置文件（watches.json/profiles.json/profile-*.json 等）
// 且拒绝 UNC/设备路径与目录联接点作为 --config。
#[test]
fn cli_offline_protects_sibling_desktop_configs_and_rejects_unsafe_config_paths() {
    let c = Case::new();
    c.write("watches.json", r#"{"schema_version":1,"folders":[]}"#);
    c.write(
        "profile-work.json",
        r#"{"schema_version":1,"id":"work","name":"Work","rules":[]}"#,
    );

    // 1. 不存在的同级应用配置文件不允许作为输出目标
    for target_name in [
        "profiles.json",
        "floating.json",
        "startup.json",
        "language.txt",
        "portable.flag",
    ] {
        c.profile(json!({"type":"rename","template":target_name}));
        contains(&c.apply(1), &["cli.reserved_path"]);
        c.untouched();
    }

    // 2. 已存在的同级应用配置文件与 profile-*.json 槽位不允许作为输入被移动/重命名，也不允许被覆盖
    c.profile(json!({"type":"rename","template":"stolen.json"}));
    for existing_name in ["watches.json", "profile-work.json"] {
        let out = c.invoke(&["run", "--config", "p.json", "--apply", existing_name], 1);
        contains(&out, &["cli.reserved_path"]);
    }
    c.profile(json!({"type":"rename","template":"watches.json","conflict_policy":"overwrite"}));
    contains(&c.apply(1), &["cli.reserved_path"]);
    assert!(c.root.join("watches.json").is_file());
    assert!(c.root.join("profile-work.json").is_file());
    c.untouched();

    // 3. 拒绝 UNC 与 Win32 设备路径作为 --config
    contains(
        &c.invoke(&["check", "--config", r"\\server\share\profile.json"], 2),
        &["cli.read_failed"],
    );
    contains(
        &c.invoke(&["check", "--config", r"\\?\C:\profile.json"], 2),
        &["cli.read_failed"],
    );

    // 4. 拒绝通过 NTFS 目录联接点读取 --config
    let real_dir = c.root.join("real-cfg");
    let link_dir = c.root.join("link-cfg");
    fs::create_dir(&real_dir).unwrap();
    fs::write(
        real_dir.join("p.json"),
        r#"{"schema_version":1,"id":"docs","name":"Docs","rules":[]}"#,
    )
    .unwrap();
    let mklink = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &link_dir.to_string_lossy(),
            &real_dir.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(mklink.status.success(), "mklink /J failed: {mklink:?}");
    let via_junction = link_dir.join("p.json");
    contains(
        &c.invoke(&["check", "--config", &via_junction.to_string_lossy()], 2),
        &["cli.read_failed"],
    );
    let _ = fs::remove_dir(&link_dir);
}
