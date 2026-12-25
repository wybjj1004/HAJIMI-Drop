//! Integration tests for S5-04 M2 action providers (`MockPlatform` and native Windows adapters).

use hajimi_platform::{
    mock::{MockPlatform, RecordedOpenWith, RecordedPropertyChange, RecordedShortcut},
    ActionPlatformServices, ClipboardContent, ClipboardProvider, FilePropertiesProvider,
    FilePropertiesUpdate, OpenWithProvider, PlatformError, PlatformErrorKind, PlatformOperation,
    PrintProvider, ShortcutProvider, ShortcutRequest,
};
use std::{
    error::Error,
    path::{Path, PathBuf},
};

type TestResult = Result<(), Box<dyn Error>>;

#[cfg(windows)]
#[path = "support/clipboard.rs"]
mod clipboard;

#[test]
fn action_services_are_object_safe_and_mock_records_all_five_providers() -> TestResult {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<MockPlatform>();

    let mock = MockPlatform::default();
    let svc: &dyn ActionPlatformServices = &mock;

    svc.create_shortcut(&ShortcutRequest {
        target: Path::new(r"C:\work\report.pdf"),
        link_path: Path::new(r"C:\links\report.lnk"),
        arguments: "--view",
        description: "Quarterly report",
        working_dir: Some(Path::new(r"C:\work")),
        overwrite: false,
    })?;
    svc.write_clipboard(&ClipboardContent::Text("hello 世界".to_owned()))?;
    svc.write_clipboard(&ClipboardContent::Files(vec![
        PathBuf::from(r"C:\work\a.txt"),
        PathBuf::from(r"C:\work\b.txt"),
    ]))?;
    let update = FilePropertiesUpdate {
        read_only: Some(true),
        hidden: Some(false),
        modified_unix_seconds: Some(1_735_689_600),
    };
    svc.change_properties(Path::new(r"C:\work\report.pdf"), &update)?;
    svc.print_file(Path::new(r"C:\work\report.pdf"))?;
    svc.open_with(
        Path::new(r"C:\Tools\viewer.exe"),
        &["--page".to_owned(), "2".to_owned()],
        Path::new(r"C:\work\report.pdf"),
    )?;

    assert_eq!(
        mock.recorded_shortcuts(),
        vec![RecordedShortcut {
            target: PathBuf::from(r"C:\work\report.pdf"),
            link_path: PathBuf::from(r"C:\links\report.lnk"),
            arguments: "--view".to_owned(),
            description: "Quarterly report".to_owned(),
            working_dir: Some(PathBuf::from(r"C:\work")),
            overwrite: false,
        }]
    );
    assert_eq!(
        mock.recorded_clipboard(),
        vec![
            ClipboardContent::Text("hello 世界".to_owned()),
            ClipboardContent::Files(vec![
                PathBuf::from(r"C:\work\a.txt"),
                PathBuf::from(r"C:\work\b.txt"),
            ]),
        ]
    );
    assert_eq!(
        mock.recorded_property_changes(),
        vec![RecordedPropertyChange {
            path: PathBuf::from(r"C:\work\report.pdf"),
            update,
        }]
    );
    assert_eq!(
        mock.recorded_prints(),
        vec![PathBuf::from(r"C:\work\report.pdf")]
    );
    assert_eq!(
        mock.recorded_open_with(),
        vec![RecordedOpenWith {
            executable: PathBuf::from(r"C:\Tools\viewer.exe"),
            arguments: vec!["--page".to_owned(), "2".to_owned()],
            target: PathBuf::from(r"C:\work\report.pdf"),
        }]
    );
    Ok(())
}

#[test]
fn mock_action_fault_injection_and_input_validation_never_record_failed_calls() -> TestResult {
    let mut mock = MockPlatform::default();

    // Input validation fails cleanly with InvalidInput and records nothing.
    assert_eq!(
        mock.create_shortcut(&ShortcutRequest {
            target: Path::new(""),
            link_path: Path::new(r"C:\a.lnk"),
            arguments: "",
            description: "",
            working_dir: None,
            overwrite: false,
        }),
        Err(PlatformError::new(
            PlatformOperation::ShortcutCreate,
            PlatformErrorKind::InvalidInput
        ))
    );
    assert_eq!(
        mock.write_clipboard(&ClipboardContent::Text("bad\0text".to_owned())),
        Err(PlatformError::new(
            PlatformOperation::ClipboardWrite,
            PlatformErrorKind::InvalidInput
        ))
    );
    assert_eq!(
        mock.write_clipboard(&ClipboardContent::Files(vec![])),
        Err(PlatformError::new(
            PlatformOperation::ClipboardWrite,
            PlatformErrorKind::InvalidInput
        ))
    );
    assert_eq!(
        mock.change_properties(Path::new(r"C:\a.txt"), &FilePropertiesUpdate::default()),
        Err(PlatformError::new(
            PlatformOperation::FileProperties,
            PlatformErrorKind::InvalidInput
        ))
    );
    assert_eq!(
        mock.print_file(Path::new("")),
        Err(PlatformError::new(
            PlatformOperation::Print,
            PlatformErrorKind::InvalidInput
        ))
    );
    assert_eq!(
        mock.open_with(
            Path::new(r"C:\app.exe"),
            &["bad\0arg".to_owned()],
            Path::new(r"C:\a.txt")
        ),
        Err(PlatformError::new(
            PlatformOperation::OpenWith,
            PlatformErrorKind::InvalidInput
        ))
    );

    // Fault injection across all 5 M2 PlatformOperation codes.
    let ops = [
        PlatformOperation::ShortcutCreate,
        PlatformOperation::ClipboardWrite,
        PlatformOperation::FileProperties,
        PlatformOperation::Print,
        PlatformOperation::OpenWith,
    ];
    for op in ops {
        mock.set_failure(op, Some(PlatformErrorKind::PermissionDenied));
        let err = match op {
            PlatformOperation::ShortcutCreate => mock
                .create_shortcut(&ShortcutRequest {
                    target: Path::new(r"C:\src.txt"),
                    link_path: Path::new(r"C:\dst.lnk"),
                    arguments: "",
                    description: "",
                    working_dir: None,
                    overwrite: false,
                })
                .err(),
            PlatformOperation::ClipboardWrite => mock
                .write_clipboard(&ClipboardContent::Text("ok".to_owned()))
                .err(),
            PlatformOperation::FileProperties => mock
                .change_properties(
                    Path::new(r"C:\src.txt"),
                    &FilePropertiesUpdate {
                        read_only: Some(true),
                        hidden: None,
                        modified_unix_seconds: None,
                    },
                )
                .err(),
            PlatformOperation::Print => mock.print_file(Path::new(r"C:\doc.pdf")).err(),
            PlatformOperation::OpenWith => mock
                .open_with(Path::new(r"C:\app.exe"), &[], Path::new(r"C:\doc.pdf"))
                .err(),
            _ => None,
        }
        .ok_or("expected injected failure")?;
        assert_eq!(
            err,
            PlatformError::new(op, PlatformErrorKind::PermissionDenied)
        );
        mock.set_failure(op, None);
    }

    assert!(mock.recorded_shortcuts().is_empty());
    assert!(mock.recorded_clipboard().is_empty());
    assert!(mock.recorded_property_changes().is_empty());
    assert!(mock.recorded_prints().is_empty());
    assert!(mock.recorded_open_with().is_empty());
    Ok(())
}

#[cfg(windows)]
mod windows_tests {
    use super::*;
    use hajimi_platform::{
        windows::{WindowsM2Services, WindowsPlatform},
        windows_actions::{
            format_windows_command_line, open_with_working_dir, read_clipboard_files,
            read_clipboard_text, read_shortcut_target, validate_open_with_executable,
            validate_print_target, verify_canonical_executable_path, WindowsActions,
            BLOCKED_OPEN_WITH_EXECUTABLES, SHLLINK_HEADER,
        },
        SecretStore,
    };
    use std::{
        ffi::OsString,
        fs,
        os::windows::{ffi::OsStringExt, fs::MetadataExt},
        process::Command,
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY};

    static FIXTURE_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Result<Self, Box<dyn Error>> {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let seq = FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::current_exe()?.with_file_name(format!(
                "HAJIMI-Drop-S5-04-{label}-{}-{stamp}-{seq}",
                std::process::id()
            ));
            fs::create_dir(&root)?;
            Ok(Self(root))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if self.0.exists() {
                clear_readonly_recursive(&self.0);
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn clear_readonly_recursive(path: &Path) {
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.is_dir() && (meta.file_attributes() & 0x0400 == 0) {
                if let Ok(entries) = fs::read_dir(path) {
                    for entry in entries.flatten() {
                        clear_readonly_recursive(&entry.path());
                    }
                }
            }
            if meta.is_file() {
                let mut perms = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(path, perms);
            }
        }
    }

    fn create_junction(link: &Path, target: &Path) -> Result<(), Box<dyn Error>> {
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()?;
        if !status.success() {
            return Err("mklink /J failed".into());
        }
        Ok(())
    }

    #[test]
    fn windows_platform_implements_action_services_bundle() -> TestResult {
        fn assert_action_bundle<T: ActionPlatformServices + Send + Sync>() {}
        assert_action_bundle::<WindowsActions>();
        assert_action_bundle::<WindowsPlatform>();
        Ok(())
    }

    #[test]
    fn shortcut_create_roundtrip_conflict_and_reparse_protection() -> TestResult {
        let dir = TempDir::new("shortcut")?;
        let target = dir.0.join("目标文档.txt");
        fs::write(&target, b"shortcut target")?;
        let work_dir = dir.0.join("workdir");
        fs::create_dir(&work_dir)?;

        let link_path = dir.0.join("report-快捷方式.lnk");
        let actions = WindowsActions;
        actions.create_shortcut(&ShortcutRequest {
            target: &target,
            link_path: &link_path,
            arguments: "--open \"alpha beta\"",
            description: "S5-04 test shortcut",
            working_dir: Some(&work_dir),
            overwrite: false,
        })?;

        let (read_target, read_args, read_desc) = read_shortcut_target(&link_path)?;
        assert_eq!(
            read_target.to_string_lossy().to_ascii_lowercase(),
            target.to_string_lossy().to_ascii_lowercase()
        );
        assert_eq!(read_args, "--open \"alpha beta\"");
        assert_eq!(read_desc, "S5-04 test shortcut");

        // overwrite = false must refuse to overwrite an existing file and leave it intact.
        let other = dir.0.join("other.txt");
        fs::write(&other, b"other")?;
        let conflict = actions
            .create_shortcut(&ShortcutRequest {
                target: &other,
                link_path: &link_path,
                arguments: "--clobber",
                description: "should fail",
                working_dir: None,
                overwrite: false,
            })
            .err()
            .ok_or("expected conflict rejection when overwrite = false")?;
        assert_eq!(conflict.operation, PlatformOperation::ShortcutCreate);
        let (still_target, still_args, _) = read_shortcut_target(&link_path)?;
        assert_eq!(
            still_target.to_string_lossy().to_ascii_lowercase(),
            target.to_string_lossy().to_ascii_lowercase()
        );
        assert_eq!(still_args, "--open \"alpha beta\"");

        // overwrite = true atomically updates an existing regular .lnk.
        actions.create_shortcut(&ShortcutRequest {
            target: &other,
            link_path: &link_path,
            arguments: "--updated",
            description: "updated desc",
            working_dir: None,
            overwrite: true,
        })?;
        let (updated_target, updated_args, updated_desc) = read_shortcut_target(&link_path)?;
        assert_eq!(
            updated_target.to_string_lossy().to_ascii_lowercase(),
            other.to_string_lossy().to_ascii_lowercase()
        );
        assert_eq!(updated_args, "--updated");
        assert_eq!(updated_desc, "updated desc");

        // Even with overwrite = true, refuse to overwrite a foreign non-shortcut file named *.lnk.
        let foreign_lnk = dir.0.join("foreign.lnk");
        fs::write(&foreign_lnk, b"not-a-shell-link-file")?;
        assert_eq!(
            actions.create_shortcut(&ShortcutRequest {
                target: &other,
                link_path: &foreign_lnk,
                arguments: "",
                description: "",
                working_dir: None,
                overwrite: true,
            }),
            Err(PlatformError::new(
                PlatformOperation::ShortcutCreate,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(fs::read(&foreign_lnk)?, b"not-a-shell-link-file");

        // Reject non-.lnk extension and UNC paths.
        assert_eq!(
            actions.create_shortcut(&ShortcutRequest {
                target: &target,
                link_path: &dir.0.join("not-a-shortcut.txt"),
                arguments: "",
                description: "",
                working_dir: None,
                overwrite: false,
            }),
            Err(PlatformError::new(
                PlatformOperation::ShortcutCreate,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            actions.create_shortcut(&ShortcutRequest {
                target: Path::new(r"\\server\share\evil.exe"),
                link_path: &dir.0.join("unc.lnk"),
                arguments: "",
                description: "",
                working_dir: None,
                overwrite: false,
            }),
            Err(PlatformError::new(
                PlatformOperation::ShortcutCreate,
                PlatformErrorKind::InvalidInput
            ))
        );

        // Reject junction parent and junction target without creating any shortcut inside real dir.
        let real_dir = dir.0.join("real");
        fs::create_dir(&real_dir)?;
        let inside_real = real_dir.join("inside.txt");
        fs::write(&inside_real, b"inside")?;
        let junction = dir.0.join("junc");
        create_junction(&junction, &real_dir)?;

        assert_eq!(
            actions.create_shortcut(&ShortcutRequest {
                target: &target,
                link_path: &junction.join("via-junc.lnk"),
                arguments: "",
                description: "",
                working_dir: None,
                overwrite: false,
            }),
            Err(PlatformError::new(
                PlatformOperation::ShortcutCreate,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert!(!real_dir.join("via-junc.lnk").exists());

        assert_eq!(
            actions.create_shortcut(&ShortcutRequest {
                target: &junction.join("inside.txt"),
                link_path: &dir.0.join("to-junc.lnk"),
                arguments: "",
                description: "",
                working_dir: None,
                overwrite: false,
            }),
            Err(PlatformError::new(
                PlatformOperation::ShortcutCreate,
                PlatformErrorKind::InvalidInput
            ))
        );
        let _ = fs::remove_dir(&junction);
        Ok(())
    }

    #[test]
    fn file_properties_updates_readonly_hidden_timestamp_and_rejects_reparse() -> TestResult {
        let dir = TempDir::new("props")?;
        let file = dir.0.join("属性测试.txt");
        fs::write(&file, b"hello properties")?;
        let actions = WindowsActions;

        // 2024-06-15T12:34:56Z
        let ts_a: i64 = 1_718_454_896;
        actions.change_properties(
            &file,
            &FilePropertiesUpdate {
                read_only: Some(true),
                hidden: Some(true),
                modified_unix_seconds: Some(ts_a),
            },
        )?;
        let meta = fs::symlink_metadata(&file)?;
        assert_ne!(meta.file_attributes() & FILE_ATTRIBUTE_READONLY.0, 0);
        assert_ne!(meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN.0, 0);
        assert_eq!(
            meta.modified()?.duration_since(UNIX_EPOCH)?,
            Duration::from_secs(ts_a as u64)
        );

        // Update timestamp while file is already read-only and toggle flags back off.
        let ts_b: i64 = 1_735_689_600;
        actions.change_properties(
            &file,
            &FilePropertiesUpdate {
                read_only: Some(false),
                hidden: Some(false),
                modified_unix_seconds: Some(ts_b),
            },
        )?;
        let meta = fs::symlink_metadata(&file)?;
        assert_eq!(meta.file_attributes() & FILE_ATTRIBUTE_READONLY.0, 0);
        assert_eq!(meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN.0, 0);
        assert_eq!(
            meta.modified()?.duration_since(UNIX_EPOCH)?,
            Duration::from_secs(ts_b as u64)
        );

        // Empty update and pre-1601 timestamp fail closed.
        assert_eq!(
            actions.change_properties(&file, &FilePropertiesUpdate::default()),
            Err(PlatformError::new(
                PlatformOperation::FileProperties,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            actions.change_properties(
                &file,
                &FilePropertiesUpdate {
                    read_only: None,
                    hidden: None,
                    modified_unix_seconds: Some(-20_000_000_000),
                }
            ),
            Err(PlatformError::new(
                PlatformOperation::FileProperties,
                PlatformErrorKind::InvalidInput
            ))
        );

        // Junction and path through junction are rejected.
        let real_dir = dir.0.join("real");
        fs::create_dir(&real_dir)?;
        let inside = real_dir.join("target.txt");
        fs::write(&inside, b"untouched")?;
        let junction = dir.0.join("junc");
        create_junction(&junction, &real_dir)?;

        let ro_update = FilePropertiesUpdate {
            read_only: Some(true),
            hidden: None,
            modified_unix_seconds: None,
        };
        assert_eq!(
            actions.change_properties(&junction, &ro_update),
            Err(PlatformError::new(
                PlatformOperation::FileProperties,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            actions.change_properties(&junction.join("target.txt"), &ro_update),
            Err(PlatformError::new(
                PlatformOperation::FileProperties,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            fs::symlink_metadata(&inside)?.file_attributes() & FILE_ATTRIBUTE_READONLY.0,
            0
        );
        let _ = fs::remove_dir(&junction);
        Ok(())
    }

    #[test]
    fn clipboard_roundtrips_unicode_text_and_file_drop_list_and_rejects_unsafe_paths() -> TestResult
    {
        clipboard::isolated(
            "windows_tests::clipboard_roundtrips_unicode_text_and_file_drop_list_and_rejects_unsafe_paths",
            true,
            roundtrip,
        )
    }

    #[test]
    fn clipboard_denied_without_station_access() -> TestResult {
        clipboard::isolated(
            "windows_tests::clipboard_denied_without_station_access",
            false,
            clipboard::denied,
        )
    }

    #[test]
    fn clipboard_cannot_take_over_another_threads_lock() -> TestResult {
        clipboard::isolated(
            "windows_tests::clipboard_cannot_take_over_another_threads_lock",
            true,
            clipboard::held,
        )
    }

    fn roundtrip() -> TestResult {
        let actions = WindowsActions;

        let sample = "HAJIMI-Drop 剪贴板测试 🚀\r\nLine 2";
        clipboard::roundtrip(&ClipboardContent::Text(sample.to_owned()), || {
            Ok(read_clipboard_text()?.as_deref() == Some(sample))
        })?;

        let dir = TempDir::new("clip")?;
        let f1 = dir.0.join("文件一.txt");
        let f2 = dir.0.join("sub file 2.pdf");
        fs::write(&f1, b"1")?;
        fs::write(&f2, b"2")?;

        clipboard::roundtrip(
            &ClipboardContent::Files(vec![f1.clone(), f2.clone()]),
            || Ok(read_clipboard_files()? == Some(vec![f1, f2])),
        )?;

        // Reject UNC path and junction in CF_HDROP mode.
        assert_eq!(
            actions.write_clipboard(&ClipboardContent::Files(vec![PathBuf::from(
                r"\\server\share\secret.txt"
            )])),
            Err(PlatformError::new(
                PlatformOperation::ClipboardWrite,
                PlatformErrorKind::InvalidInput
            ))
        );
        let real_dir = dir.0.join("real");
        fs::create_dir(&real_dir)?;
        let junction = dir.0.join("junc");
        create_junction(&junction, &real_dir)?;
        assert_eq!(
            actions.write_clipboard(&ClipboardContent::Files(vec![junction.join("x.txt")])),
            Err(PlatformError::new(
                PlatformOperation::ClipboardWrite,
                PlatformErrorKind::InvalidInput
            ))
        );
        let _ = fs::remove_dir(&junction);
        Ok(())
    }

    #[test]
    fn open_with_quotes_command_line_rejects_shells_and_launches_safe_exe() -> TestResult {
        // Pure CommandLineToArgvW quoting verification.
        let wide_cmd = format_windows_command_line(
            Path::new(r"C:\Program Files\Viewer\app.exe"),
            &[
                "--flag".to_owned(),
                "with space".to_owned(),
                "quote\"here".to_owned(),
                r"trailing\slash\".to_owned(),
                r#"combo\"end\"#.to_owned(),
                "中文参数".to_owned(),
            ],
            Path::new(r"C:\Data\My Docs\报告 1.txt"),
        )?;
        assert_eq!(wide_cmd.last(), Some(&0));
        let rendered = OsString::from_wide(&wide_cmd[..wide_cmd.len() - 1])
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            rendered,
            "\"C:\\Program Files\\Viewer\\app.exe\" \"--flag\" \"with space\" \"quote\\\"here\" \"trailing\\slash\\\\\" \"combo\\\\\\\"end\\\\\" \"中文参数\" \"C:\\Data\\My Docs\\报告 1.txt\""
        );

        // Reject NUL, CR/LF, and BiDi controls in arguments.
        for bad_arg in ["a\0b", "a\nb", "a\rb", "a\u{202E}b"] {
            assert_eq!(
                format_windows_command_line(
                    Path::new(r"C:\app.exe"),
                    &[bad_arg.to_owned()],
                    Path::new(r"C:\doc.txt")
                ),
                Err(PlatformError::new(
                    PlatformOperation::OpenWith,
                    PlatformErrorKind::InvalidInput
                ))
            );
        }

        // Reject shell/script interpreters, UNC paths, relative paths, non-.exe, and junctions.
        let dir = TempDir::new("openwith")?;
        let non_exe = dir.0.join("script.bat");
        fs::write(&non_exe, b"@echo off")?;
        let fake_cmd = dir.0.join("cmd.exe");
        fs::write(&fake_cmd, b"not real")?;
        let fake_ps = dir.0.join("PowerShell.EXE");
        fs::write(&fake_ps, b"not real")?;
        let fake_mshta = dir.0.join("mshta.exe");
        fs::write(&fake_mshta, b"not real")?;

        for bad_exe in [
            Path::new("notepad.exe"),
            Path::new(r"\\server\share\viewer.exe"),
            Path::new(r"C:\Windows\System32\cmd.exe"),
            Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
            &non_exe,
            &fake_cmd,
            &fake_ps,
            &fake_mshta,
            &dir.0,
        ] {
            assert_eq!(
                validate_open_with_executable(bad_exe),
                Err(PlatformError::new(
                    PlatformOperation::OpenWith,
                    PlatformErrorKind::InvalidInput
                )),
                "must reject executable {bad_exe:?}"
            );
        }

        // Reject junction target and junction executable parent.
        let real_dir = dir.0.join("real");
        fs::create_dir(&real_dir)?;
        let real_exe = real_dir.join("tool.exe");
        fs::write(&real_exe, b"stub")?;
        let real_doc = real_dir.join("doc.txt");
        fs::write(&real_doc, b"doc")?;
        let junction = dir.0.join("junc");
        create_junction(&junction, &real_dir)?;
        assert_eq!(
            validate_open_with_executable(&junction.join("tool.exe")),
            Err(PlatformError::new(
                PlatformOperation::OpenWith,
                PlatformErrorKind::InvalidInput
            ))
        );
        let actions = WindowsActions;
        let sort_exe = Path::new(r"C:\Windows\System32\sort.exe");
        if sort_exe.is_file() {
            // Junction target rejected even with a valid executable.
            assert_eq!(
                actions.open_with(sort_exe, &[], &junction.join("doc.txt")),
                Err(PlatformError::new(
                    PlatformOperation::OpenWith,
                    PlatformErrorKind::InvalidInput
                ))
            );
            // Safe end-to-end CreateProcessW test with spaces in both argument and target paths:
            // `sort.exe /O <out_file> <in_file>` writes sorted output and exits immediately.
            let in_file = dir.0.join("in file.txt");
            let out_file = dir.0.join("out file.txt");
            fs::write(&in_file, b"beta\r\nalpha\r\n")?;
            actions.open_with(
                sort_exe,
                &["/O".to_owned(), out_file.to_string_lossy().into_owned()],
                &in_file,
            )?;
            let mut sorted = String::new();
            for _ in 0..100 {
                if let Ok(text) = fs::read_to_string(&out_file) {
                    if text.contains("alpha") && text.contains("beta") {
                        sorted = text;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            assert_eq!(sorted.replace("\r\n", "\n"), "alpha\nbeta\n");
        }
        let _ = fs::remove_dir(&junction);
        Ok(())
    }

    #[test]
    fn print_validation_rejects_executables_scripts_directories_unc_and_junctions() -> TestResult {
        let dir = TempDir::new("print")?;
        let actions = WindowsActions;

        // Create disposable files with dangerous extensions; print_file must reject BEFORE ShellExecuteExW.
        for name in [
            "app.exe",
            "run.BAT",
            "script.cmd",
            "macro.ps1",
            "drop.vbs",
            "code.js",
            "shortcut.lnk",
            "installer.msi",
            "no_extension",
        ] {
            let p = dir.0.join(name);
            fs::write(&p, b"disposable")?;
            assert_eq!(
                validate_print_target(&p),
                Err(PlatformError::new(
                    PlatformOperation::Print,
                    PlatformErrorKind::InvalidInput
                )),
                "validate_print_target must reject {name}"
            );
            assert_eq!(
                actions.print_file(&p),
                Err(PlatformError::new(
                    PlatformOperation::Print,
                    PlatformErrorKind::InvalidInput
                )),
                "print_file must reject {name}"
            );
        }

        // Reject directory, UNC path, and BiDi name.
        assert_eq!(
            actions.print_file(&dir.0),
            Err(PlatformError::new(
                PlatformOperation::Print,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            actions.print_file(Path::new(r"\\server\share\doc.txt")),
            Err(PlatformError::new(
                PlatformOperation::Print,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            actions.print_file(&dir.0.join("report\u{202E}fdp.txt")),
            Err(PlatformError::new(
                PlatformOperation::Print,
                PlatformErrorKind::InvalidInput
            ))
        );

        // Reject junction and file reached through junction.
        let real_dir = dir.0.join("real");
        fs::create_dir(&real_dir)?;
        let ok_doc = real_dir.join("invoice.txt");
        fs::write(&ok_doc, b"invoice text")?;
        let junction = dir.0.join("junc");
        create_junction(&junction, &real_dir)?;

        assert_eq!(
            actions.print_file(&junction),
            Err(PlatformError::new(
                PlatformOperation::Print,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            actions.print_file(&junction.join("invoice.txt")),
            Err(PlatformError::new(
                PlatformOperation::Print,
                PlatformErrorKind::InvalidInput
            ))
        );

        // Safe text file passes validation (do NOT call print_file on it to avoid queuing a real print job).
        let validated = validate_print_target(&ok_doc)?;
        assert_eq!(validated, ok_doc);

        let _ = fs::remove_dir(&junction);
        Ok(())
    }

    #[test]
    fn mock_platform_m2_services_bridge_executes_and_maps_faults_cleanly(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use hajimi_core::{
            discover_targets_fixed_point,
            executor::{Executor, M2Services, Selection},
            fs_ops::{FsPlatform, NoCancellation, NodeKind},
            ledger::{ActionStatus, Ledger},
            model::{
                ActionSpec, ClipboardMode, ConflictPolicy, FilterMode, OnError, Profile, Rule,
                TargetKind,
            },
            planner::{PlanInput, Planner, SourceSnapshot},
            watcher::scheduler::observe_source_with_platform,
        };
        use hajimi_platform::{windows_fs::WindowsFs, SecretStore};
        use std::time::UNIX_EPOCH;

        let dir = TempDir::new("m2-mock-bridge")?;
        let src = dir.0.join("secret.txt");
        fs::write(&src, b"classified-text")?;
        let fs_plat = WindowsFs::new();
        let mut ledger = Ledger::open(dir.0.join("history.sqlite"))?;

        let mut mock = MockPlatform::default();
        mock.set_secret("bridge.key", b"Bridge-Passphrase-2026!")?;

        let make_source =
            |p: &Path,
             profile: &Profile|
             -> Result<hajimi_core::planner::PlanSource, Box<dyn std::error::Error>> {
                let info = fs_plat.inspect(p)?;
                let meta = fs::symlink_metadata(p)?;
                let snap = SourceSnapshot {
                    path: p.to_string_lossy().replace('\\', "/"),
                    size: info.size,
                    mtime_nanos: info.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128,
                    is_dir: info.kind == NodeKind::Directory,
                };
                observe_source_with_platform(
                    snap,
                    &meta,
                    profile,
                    1_700_000_000_000,
                    Some(false),
                    &fs_plat,
                    None,
                )
                .map_err(|m| m.key.into())
            };

        let mut profile = Profile::new("p-bridge", "Bridge");
        profile.rules.push(Rule {
            id: "r1".into(),
            name: "Enc+Clip".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![],
            actions: vec![
                ActionSpec::Encrypt {
                    destination: dir
                        .0
                        .join("secret.hjenc")
                        .to_string_lossy()
                        .replace('\\', "/"),
                    secret_ref: "bridge.key".into(),
                    delete_source: false,
                    conflict_policy: ConflictPolicy::Skip,
                    on_error: OnError::Stop,
                },
                ActionSpec::CopyToClipboard {
                    mode: ClipboardMode::Names,
                    on_error: OnError::Stop,
                },
            ],
            continue_matching: false,
        });
        let mut input = PlanInput {
            sources: vec![make_source(&src, &profile)?],
            profile,
            existing: vec![],
        };
        discover_targets_fixed_point(&mut input, &fs_plat)?;
        let plan = Planner::build_verified(&input, &fs_plat)?;
        let services: &dyn M2Services = &mock;
        let rep = Executor::execute_with_services(
            &fs_plat,
            Some(services),
            &mut ledger,
            &plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![],
            },
            &mut NoCancellation,
        )?;
        assert_eq!(rep.results.len(), 2);
        assert!(rep
            .results
            .iter()
            .all(|r| r.status == ActionStatus::Succeeded));
        assert!(dir.0.join("secret.hjenc").exists());
        assert_eq!(
            mock.recorded_clipboard(),
            vec![ClipboardContent::Text("secret.txt".into())]
        );

        // Fault injection maps to platform.operation_failed without leaking secret_ref.
        mock.set_failure(
            PlatformOperation::SecretRead,
            Some(PlatformErrorKind::PermissionDenied),
        );
        let mut dec_profile = Profile::new("p-dec", "Dec");
        dec_profile.rules.push(Rule {
            id: "r1".into(),
            name: "Dec".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![],
            actions: vec![ActionSpec::Decrypt {
                destination: dir.0.join("plain.txt").to_string_lossy().replace('\\', "/"),
                secret_ref: "bridge.key".into(),
                delete_source: false,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
            continue_matching: false,
        });
        let mut dec_input = PlanInput {
            sources: vec![make_source(&dir.0.join("secret.hjenc"), &dec_profile)?],
            profile: dec_profile,
            existing: vec![],
        };
        discover_targets_fixed_point(&mut dec_input, &fs_plat)?;
        let dec_plan = Planner::build_verified(&dec_input, &fs_plat)?;
        let fault_rep = Executor::execute_with_services(
            &fs_plat,
            Some(&mock as &dyn M2Services),
            &mut ledger,
            &dec_plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![],
            },
            &mut NoCancellation,
        )?;
        assert_eq!(fault_rep.results[0].status, ActionStatus::Failed);
        assert_eq!(
            fault_rep.results[0].message.key,
            "platform.operation_failed"
        );
        let serialized_msg = serde_json::to_string(&fault_rep.results[0].message)?;
        assert!(!serialized_msg.contains("bridge.key"));
        assert!(!serialized_msg.contains("Bridge-Passphrase-2026!"));
        Ok(())
    }

    #[test]
    fn windows_platform_m2_services_end_to_end_with_executor(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use hajimi_core::{
            discover_targets_fixed_point,
            executor::{Executor, M2Services, Selection},
            fs_ops::{FsPlatform, NoCancellation, NodeKind},
            ledger::{ActionStatus, Ledger},
            model::{
                ActionSpec, ConflictPolicy, FilterMode, ListFormat, OnError, Profile, Rule,
                TargetKind,
            },
            planner::{PlanInput, Planner, SourceSnapshot},
            watcher::scheduler::observe_source_with_platform,
        };
        use hajimi_platform::windows_fs::WindowsFs;
        use std::time::UNIX_EPOCH;

        let dir = TempDir::new("m2-win-e2e")?;
        let src = dir.0.join("report.txt");
        fs::write(&src, vec![b'R'; 5000])?;
        let parts_dir = dir.0.join("parts");
        fs::create_dir(&parts_dir)?;

        let fs_plat = WindowsFs::new();
        let win_plat =
            WindowsPlatform::new("HAJIMI-Drop", Path::new(r"C:\HAJIMI-Drop\app.exe"), &[])?;
        let mut ledger = Ledger::open(dir.0.join("history.sqlite"))?;

        let mut profile = Profile::new("p-win", "Win M2");
        profile.rules.push(Rule {
            id: "r1".into(),
            name: "Shortcut+Props+Split+List".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![],
            actions: vec![
                ActionSpec::CreateShortcut {
                    destination: dir
                        .0
                        .join("report.lnk")
                        .to_string_lossy()
                        .replace('\\', "/"),
                    arguments: "--view".into(),
                    description: "E2E shortcut".into(),
                    conflict_policy: ConflictPolicy::Skip,
                    on_error: OnError::Stop,
                },
                ActionSpec::ChangeProperties {
                    read_only: Some(true),
                    hidden: Some(true),
                    modified_unix_seconds: Some(1_700_000_000),
                    on_error: OnError::Stop,
                },
                ActionSpec::Split {
                    destination_dir: parts_dir.to_string_lossy().replace('\\', "/"),
                    chunk_bytes: 4096,
                    delete_source: false,
                    conflict_policy: ConflictPolicy::Skip,
                    on_error: OnError::Stop,
                },
                ActionSpec::CreateList {
                    destination: dir.0.join("list.csv").to_string_lossy().replace('\\', "/"),
                    format: ListFormat::Csv,
                    conflict_policy: ConflictPolicy::Skip,
                    on_error: OnError::Stop,
                },
            ],
            continue_matching: false,
        });

        let info = fs_plat.inspect(&src)?;
        let meta = fs::symlink_metadata(&src)?;
        let snap = SourceSnapshot {
            path: src.to_string_lossy().replace('\\', "/"),
            size: info.size,
            mtime_nanos: info.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128,
            is_dir: info.kind == NodeKind::Directory,
        };
        let observed = observe_source_with_platform(
            snap,
            &meta,
            &profile,
            1_700_000_000_000,
            Some(false),
            &fs_plat,
            None,
        )
        .map_err(|m| m.key)?;
        let mut input = PlanInput {
            profile,
            sources: vec![observed],
            existing: vec![],
        };
        discover_targets_fixed_point(&mut input, &fs_plat)?;
        let plan = Planner::build_verified(&input, &fs_plat)?;
        let rep = Executor::execute_with_services(
            &fs_plat,
            Some(&win_plat as &dyn M2Services),
            &mut ledger,
            &plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![],
            },
            &mut NoCancellation,
        )?;
        assert_eq!(rep.results.len(), 4);
        assert!(rep
            .results
            .iter()
            .all(|r| r.status == ActionStatus::Succeeded));

        // Verify .lnk target, NTFS read-only+hidden attributes, split parts, and CSV list.
        let (lnk_target, lnk_args, lnk_desc) = read_shortcut_target(&dir.0.join("report.lnk"))?;
        assert_eq!(
            lnk_target.to_string_lossy().to_ascii_lowercase(),
            src.to_string_lossy().to_ascii_lowercase()
        );
        assert_eq!(lnk_args, "--view");
        assert_eq!(lnk_desc, "E2E shortcut");
        assert!(fs::metadata(&src)?.permissions().readonly());
        assert!(parts_dir.join("report.part0001").exists());
        assert!(parts_dir.join("report.part0002").exists());
        assert!(parts_dir.join("report.txt.hajimi.parts.json").exists());
        assert!(fs::read_to_string(dir.0.join("list.csv"))?.contains("report.txt"));

        // Clear read-only before TempDir cleanup.
        FilePropertiesProvider::change_properties(
            &win_plat,
            &src,
            &FilePropertiesUpdate {
                read_only: Some(false),
                hidden: Some(false),
                modified_unix_seconds: None,
            },
        )?;
        Ok(())
    }

    #[test]
    fn render_shortcut_bytes_produces_valid_shllink_rejects_percent_and_never_clobbers_temp(
    ) -> TestResult {
        let dir = TempDir::new("shortcut-inmem")?;
        let target = dir.0.join("report.txt");
        fs::write(&target, b"payload")?;
        let work_dir = dir.0.join("wd");
        fs::create_dir(&work_dir)?;

        let actions = WindowsActions;
        let bytes = actions.render_shortcut_bytes(
            &target,
            "--view",
            "In-memory shortcut",
            Some(&work_dir),
        )?;
        assert!(
            bytes.len() >= SHLLINK_HEADER.len(),
            "shortcut payload must include full MS-SHLLINK header"
        );
        assert_eq!(&bytes[..SHLLINK_HEADER.len()], &SHLLINK_HEADER);

        // Writing rendered bytes to a .lnk file round-trips through IShellLinkW cleanly.
        let manual_lnk = dir.0.join("manual.lnk");
        fs::write(&manual_lnk, &bytes)?;
        let (rt_target, rt_args, rt_desc) = read_shortcut_target(&manual_lnk)?;
        assert_eq!(
            rt_target.to_string_lossy().to_ascii_lowercase(),
            target.to_string_lossy().to_ascii_lowercase()
        );
        assert_eq!(rt_args, "--view");
        assert_eq!(rt_desc, "In-memory shortcut");

        // Reject `%TEMP%` (any `%`) in target or working_dir before COM SetPath expansion.
        let percent_target = dir.0.join("%TEMP%");
        fs::write(&percent_target, b"env")?;
        assert_eq!(
            actions.render_shortcut_bytes(&percent_target, "", "", None),
            Err(PlatformError::new(
                PlatformOperation::ShortcutCreate,
                PlatformErrorKind::InvalidInput
            ))
        );
        let percent_dir = dir.0.join("%TEMP%_wd");
        fs::create_dir(&percent_dir)?;
        assert_eq!(
            actions.render_shortcut_bytes(&target, "", "", Some(&percent_dir)),
            Err(PlatformError::new(
                PlatformOperation::ShortcutCreate,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            actions.create_shortcut(&ShortcutRequest {
                target: &percent_target,
                link_path: &dir.0.join("bad-env.lnk"),
                arguments: "",
                description: "",
                working_dir: None,
                overwrite: false,
            }),
            Err(PlatformError::new(
                PlatformOperation::ShortcutCreate,
                PlatformErrorKind::InvalidInput
            ))
        );

        // Pre-create sequential temp files matching the legacy predictable pattern; create_shortcut
        // MUST use randomized exclusive create_new and NEVER overwrite any pre-created temp file.
        let pid = std::process::id();
        let mut sentinel_paths = Vec::new();
        for seq in 1..=16u64 {
            let sentinel = dir.0.join(format!(".hajimi-lnk-{pid}-{seq}.lnk"));
            fs::write(&sentinel, b"DO-NOT-OVERWRITE")?;
            sentinel_paths.push(sentinel);
        }
        let fresh_lnk = dir.0.join("fresh.lnk");
        actions.create_shortcut(&ShortcutRequest {
            target: &target,
            link_path: &fresh_lnk,
            arguments: "--safe",
            description: "safe temp",
            working_dir: Some(&work_dir),
            overwrite: false,
        })?;
        for sentinel in &sentinel_paths {
            assert_eq!(fs::read(sentinel)?, b"DO-NOT-OVERWRITE");
        }
        let (_, fresh_args, _) = read_shortcut_target(&fresh_lnk)?;
        assert_eq!(fresh_args, "--safe");
        Ok(())
    }

    #[test]
    fn open_with_blocks_expanded_lolbins_8_3_aliases_and_uses_exe_parent_cwd() -> TestResult {
        let dir = TempDir::new("lolbins")?;
        for blocked in [
            "forfiles.exe",
            "pcalua.exe",
            "msiexec.exe",
            "wt.exe",
            "python.exe",
            "node.exe",
            "explorer.exe",
            "certutil.exe",
            "schtasks.exe",
            "git-bash.exe",
        ] {
            assert!(
                BLOCKED_OPEN_WITH_EXECUTABLES
                    .iter()
                    .any(|b| b.eq_ignore_ascii_case(blocked)),
                "BLOCKED_OPEN_WITH_EXECUTABLES must contain {blocked}"
            );
            let p = dir.0.join(blocked);
            fs::write(&p, b"stub")?;
            assert_eq!(
                validate_open_with_executable(&p),
                Err(PlatformError::new(
                    PlatformOperation::OpenWith,
                    PlatformErrorKind::InvalidInput
                )),
                "validate_open_with_executable must reject {blocked}"
            );
        }

        // Canonical path verification rejects 8.3 short-name aliases and ancestor reparse swaps.
        assert_eq!(
            verify_canonical_executable_path(
                r"C:\Windows\System32\WindowsPowerShell\v1.0\POWERS~1.EXE",
                r"\\?\C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            ),
            Err(PlatformError::new(
                PlatformOperation::OpenWith,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            verify_canonical_executable_path(
                r"C:\Tools\LINK~1.EXE",
                r"\\?\C:\Tools\long_custom_tool.exe",
            ),
            Err(PlatformError::new(
                PlatformOperation::OpenWith,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            verify_canonical_executable_path(
                r"C:\SafeDir\viewer.exe",
                r"\\?\C:\SwappedTarget\viewer.exe",
            ),
            Err(PlatformError::new(
                PlatformOperation::OpenWith,
                PlatformErrorKind::InvalidInput
            ))
        );

        // Probe real Windows 8.3 short name when enabled on the host volume.
        let long_exe = dir.0.join("powershell_alias_check_long.exe");
        fs::write(&long_exe, b"stub")?;
        if let Some(short_path) = query_short_path(&long_exe) {
            if short_path.to_string_lossy().to_lowercase()
                != long_exe.to_string_lossy().to_lowercase()
            {
                assert_eq!(
                    validate_open_with_executable(&short_path),
                    Err(PlatformError::new(
                        PlatformOperation::OpenWith,
                        PlatformErrorKind::InvalidInput
                    )),
                    "real 8.3 short-name alias {short_path:?} must be rejected"
                );
            }
        }

        // CWD selector always returns exe.parent(), never the untrusted target directory.
        assert_eq!(
            open_with_working_dir(Path::new(r"C:\Program Files\Viewer\viewer.exe")),
            Some(Path::new(r"C:\Program Files\Viewer"))
        );
        Ok(())
    }

    fn query_short_path(path: &Path) -> Option<PathBuf> {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buf = vec![0u16; 512];
        #[allow(unsafe_code)]
        let len = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        Some(PathBuf::from(OsString::from_wide(&buf[..len])))
    }

    #[test]
    fn windows_m2_services_constructs_without_exe_path_limit_and_renders_shortcuts() -> TestResult {
        fn assert_m2<
            T: ActionPlatformServices + SecretStore + hajimi_core::M2Services + Send + Sync,
        >() {
        }
        assert_m2::<WindowsM2Services>();

        let dir = TempDir::new("win-m2-svc")?;
        let target = dir.0.join("doc.txt");
        fs::write(&target, b"hello")?;

        let svc = WindowsM2Services::new();
        let bytes = hajimi_core::M2Services::render_shortcut_bytes(
            &svc,
            &target,
            "--open",
            "M2 services test",
            None,
        )
        .map_err(|m| m.key)?;
        assert!(bytes.starts_with(&SHLLINK_HEADER));
        Ok(())
    }
}
