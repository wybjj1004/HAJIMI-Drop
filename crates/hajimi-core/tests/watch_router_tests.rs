use hajimi_core::model::MonitorMode;
use hajimi_core::watcher::{IgnoreFilter, WatchFolder, WatchRouter, DROPITIGNORE_FILENAME};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn folder(id: &str, path: &str, recursive: bool) -> WatchFolder {
    WatchFolder {
        id: id.to_owned(),
        path: PathBuf::from(path),
        profile_id: format!("profile-{id}"),
        mode: MonitorMode::Auto,
        recursive,
    }
}

#[test]
fn sibling_prefix_folders_do_not_collide() {
    let router = WatchRouter::new(vec![folder("inbox", r"C:\Inbox", true)]);

    let matched = router.route(Path::new(r"C:\Inbox\report.pdf"));
    assert_eq!(matched.map(|f| f.id.as_str()), Some("inbox"));

    assert!(router
        .route(Path::new(r"C:\Inbox-old\report.pdf"))
        .is_none());
    assert!(router.route(Path::new(r"C:\Inbox2\report.pdf")).is_none());
    assert!(router.route(Path::new(r"C:\Inbox")).is_none());
}

#[test]
fn nested_watch_folders_prefer_most_specific_regardless_of_order() {
    let router = WatchRouter::new(vec![
        folder("root", r"C:\Inbox", true),
        folder("deep", r"C:\Inbox\Urgent\VIP", true),
        folder("mid", r"C:\Inbox\Urgent", true),
    ]);

    assert_eq!(
        router
            .route(Path::new(r"C:\Inbox\Urgent\VIP\contract.pdf"))
            .map(|f| f.id.as_str()),
        Some("deep")
    );
    assert_eq!(
        router
            .route(Path::new(r"C:\Inbox\Urgent\invoice.pdf"))
            .map(|f| f.id.as_str()),
        Some("mid")
    );
    assert_eq!(
        router
            .route(Path::new(r"C:\Inbox\misc\note.txt"))
            .map(|f| f.id.as_str()),
        Some("root")
    );
    assert!(router.route(Path::new(r"D:\Other\file.txt")).is_none());
}

#[test]
fn non_recursive_folder_matches_only_direct_children() {
    let router = WatchRouter::new(vec![folder("flat", r"C:\FlatInbox", false)]);

    assert_eq!(
        router
            .route(Path::new(r"C:\FlatInbox\direct.txt"))
            .map(|f| f.id.as_str()),
        Some("flat")
    );
    assert!(router
        .route(Path::new(r"C:\FlatInbox\nested\child.txt"))
        .is_none());
}

#[test]
fn omitted_recursive_setting_defaults_to_false_and_explicit_true_is_preserved(
) -> Result<(), Box<dyn std::error::Error>> {
    let omitted: WatchFolder =
        serde_json::from_str(r#"{"id":"flat","path":"C:\\Inbox","profile_id":"p","mode":"auto"}"#)?;
    assert!(!omitted.recursive);

    let explicit: WatchFolder = serde_json::from_str(
        r#"{"id":"deep","path":"C:\\Inbox","profile_id":"p","mode":"auto","recursive":true}"#,
    )?;
    assert!(explicit.recursive);
    let router = WatchRouter::new(vec![omitted]);
    assert!(router
        .route(Path::new(r"C:\Inbox\nested\child.txt"))
        .is_none());
    let router = WatchRouter::new(vec![explicit]);
    assert_eq!(
        router
            .route(Path::new(r"C:\Inbox\nested\child.txt"))
            .map(|folder| folder.id.as_str()),
        Some("deep")
    );
    Ok(())
}

#[test]
fn normalizes_separators_dot_segments_verbatim_prefix_and_windows_case() {
    let router = WatchRouter::new(vec![folder("inbox", r"C:\Inbox\Sub\", true)]);

    assert_eq!(
        router
            .route(Path::new("c:/inbox/sub/file.txt"))
            .map(|f| f.id.as_str()),
        Some("inbox")
    );
    assert_eq!(
        router
            .route(Path::new(r"\\?\C:\INBOX\Sub\.\nested\..\file.txt"))
            .map(|f| f.id.as_str()),
        Some("inbox")
    );
    assert!(router
        .route(Path::new(r"C:\Inbox\Sub\..\Sub-other\file.txt"))
        .is_none());
}

#[test]
fn builtin_ignore_rules_filter_temp_downloads_and_os_artifacts() {
    let filter = IgnoreFilter::builtin_only();

    let ignored_cases = [
        r"C:\Inbox\archive.zip.crdownload",
        r"C:\Inbox\video.mp4.PART",
        r"C:\Inbox\download.tmp",
        r"C:\Inbox\draft.temp",
        r"C:\Inbox\installer.download",
        r"C:\Inbox\Thumbs.db",
        r"C:\Inbox\THUMBS.DB",
        r"C:\Inbox\desktop.ini",
        r"C:\Inbox\.DS_Store",
        r"C:\Inbox\~$QuarterlyReport.docx",
        r"C:\Inbox\.dropitignore",
    ];

    for case in ignored_cases {
        assert!(
            filter.is_ignored(Path::new(case)),
            "expected builtin filter to ignore {case}"
        );
    }

    let kept_cases = [
        r"C:\Inbox\QuarterlyReport.docx",
        r"C:\Inbox\photo.jpg",
        r"C:\Inbox\part_one.pdf",
        r"C:\Inbox\template.xlsx",
    ];

    for case in kept_cases {
        assert!(
            !filter.is_ignored(Path::new(case)),
            "expected builtin filter to keep {case}"
        );
    }
}

#[test]
fn dropitignore_globs_comments_and_directory_rules_work() {
    let rules = r#"
# Comment line
   # Indented comment

*.bak
secret_*.txt
build/*.log
cache/
nested/tmp/
"#;
    let filter = IgnoreFilter::from_dropitignore_str(rules);

    assert!(filter.is_ignored(Path::new("notes.bak")));
    assert!(filter.is_ignored(Path::new("sub/notes.bak")));
    assert!(filter.is_ignored(Path::new("secret_keys.txt")));
    assert!(filter.is_ignored(Path::new("build/output.log")));
    assert!(filter.is_ignored(Path::new("cache/item.bin")));
    assert!(filter.is_ignored(Path::new("nested/tmp/scratch.dat")));

    assert!(!filter.is_ignored(Path::new("docs/output.log")));
    assert!(!filter.is_ignored(Path::new("public_keys.txt")));
    assert!(!filter.is_ignored(Path::new("nested/keep/data.dat")));
}

#[test]
fn ignore_filter_loads_from_dir_or_falls_back_to_builtin() -> Result<(), Box<dyn std::error::Error>>
{
    // 修改点(S6-05): 加入进程号与原子序号避免并发测试同纳秒目录碰撞
    static IGNORE_DIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let seq = IGNORE_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hajimi_s3_01_ignore_{}_{nanos}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;

    let fallback = IgnoreFilter::from_dir(&dir)?;
    assert!(fallback.is_ignored(Path::new("file.crdownload")));
    assert!(!fallback.is_ignored(Path::new("custom.skip")));

    fs::write(dir.join(DROPITIGNORE_FILENAME), "*.skip\n")?;
    let loaded = IgnoreFilter::from_dir(&dir)?;
    assert!(loaded.is_ignored(Path::new("custom.skip")));
    assert!(loaded.is_ignored(Path::new("Thumbs.db")));

    fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn strict_editor_rejects_bad_globs_and_nul() {
    for text in ["[", "abc\0def", "///"] {
        assert!(IgnoreFilter::checked(text).is_err());
    }
    assert!(IgnoreFilter::checked("\u{feff}*.bak\n# comment")
        .is_ok_and(|f| f.is_ignored(Path::new("x.bak"))));
}

#[test]
fn overlapping_star_ignore_glob_runs_in_linear_time() {
    let pattern = format!("{}*b\n", "*a".repeat(18));
    let filter = IgnoreFilter::from_dropitignore_str(&pattern);
    let target = "a".repeat(40);
    let start = std::time::Instant::now();
    assert!(!filter.is_ignored(Path::new(&target)));
    assert!(
        start.elapsed() < std::time::Duration::from_millis(50),
        "ignore glob took {:?}",
        start.elapsed()
    );
}

#[test]
fn oversized_dropitignore_file_rules_and_patterns_are_bounded(
) -> Result<(), Box<dyn std::error::Error>> {
    // > 64 KiB content
    let oversized_file = format!("{}\n", "a".repeat(65)).repeat(1100);
    assert!(oversized_file.len() > 64 * 1024);
    assert!(IgnoreFilter::checked(&oversized_file).is_err());

    // > 1024 rules
    let too_many_rules: String = (0..1025).map(|i| format!("f{i}.dat\n")).collect();
    assert!(too_many_rules.len() <= 64 * 1024);
    assert!(IgnoreFilter::checked(&too_many_rules).is_err());
    let bounded = IgnoreFilter::from_dropitignore_str(&too_many_rules);
    assert!(bounded.is_ignored(Path::new("f0.dat")));
    assert!(!bounded.is_ignored(Path::new("f1024.dat")));

    // > 512-byte single pattern
    let long_pattern = format!("{}.dat\n", "x".repeat(510));
    assert!(long_pattern.trim().len() > 512);
    assert!(IgnoreFilter::checked(&long_pattern).is_err());
    let skipped = IgnoreFilter::from_dropitignore_str(&format!("{long_pattern}*.keep\n"));
    assert!(skipped.is_ignored(Path::new("a.keep")));
    assert!(!skipped.is_ignored(Path::new(long_pattern.trim())));

    // Disk loading via from_dir enforces all three limits too.
    // 修改点(S6-05): 加入进程号与原子序号避免并发测试同纳秒目录碰撞
    static LIMIT_DIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let seq = LIMIT_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hajimi_s45_ignore_limits_{}_{nanos}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;
    for bad in [&oversized_file, &too_many_rules, &long_pattern] {
        fs::write(dir.join(DROPITIGNORE_FILENAME), bad)?;
        assert!(IgnoreFilter::from_dir(&dir).is_err());
    }
    fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn nested_paused_or_non_recursive_child_blocks_fallthrough_to_parent_auto() {
    let mut parent = folder("parent-auto", r"C:\Inbox", true);
    parent.mode = MonitorMode::Auto;
    let mut paused_child = folder("child-paused", r"C:\Inbox\Private", false);
    paused_child.mode = MonitorMode::Paused;
    let mut flat_child = folder("child-flat", r"C:\Inbox\Flat", false);
    flat_child.mode = MonitorMode::Review;

    let router = WatchRouter::new(vec![parent, paused_child, flat_child]);

    // Direct child of Paused folder resolves to Paused (not parent Auto).
    assert_eq!(
        router
            .route(Path::new(r"C:\Inbox\Private\secret.pdf"))
            .map(|f| (f.id.as_str(), f.mode)),
        Some(("child-paused", MonitorMode::Paused))
    );
    // Deep descendant under non-recursive Paused child MUST NOT fall through to parent Auto.
    assert!(router
        .route(Path::new(r"C:\Inbox\Private\sub\deep\secret.pdf"))
        .is_none());
    // Deep descendant under non-recursive Review child MUST NOT fall through to parent Auto.
    assert!(router
        .route(Path::new(r"C:\Inbox\Flat\nested\doc.txt"))
        .is_none());
    // Sibling subtree outside the child boundary still routes to parent Auto.
    assert_eq!(
        router
            .route(Path::new(r"C:\Inbox\Public\sub\ok.txt"))
            .map(|f| f.id.as_str()),
        Some("parent-auto")
    );
}

// 修改点(P1 .dropitignore 仅目录规则测试): 验证 trailing '/' 规则只匹配目录及其子路径，不误匹配同名普通文件。
#[test]
fn dropitignore_trailing_slash_rules_match_directories_not_regular_files() {
    let filter = IgnoreFilter::from_dropitignore_str("cache/\nnested/tmp/\n");

    // 仅目录规则不匹配同名普通文件
    assert!(!filter.is_ignored(Path::new("cache")));
    assert!(!filter.is_ignored(Path::new("sub/cache")));
    assert!(!filter.is_ignored(Path::new("nested/tmp")));

    // 匹配目录本身及目录内子文件
    assert!(filter.is_ignored_dir(Path::new("cache")));
    assert!(filter.is_ignored_dir(Path::new("sub/cache")));
    assert!(filter.is_ignored_dir(Path::new("nested/tmp")));
    assert!(filter.is_ignored(Path::new("cache/item.bin")));
    assert!(filter.is_ignored(Path::new("nested/tmp/scratch.dat")));
}
