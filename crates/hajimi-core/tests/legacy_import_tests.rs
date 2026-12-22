use hajimi_core::{
    import_legacy_dropit_ini,
    matcher::{BasicMatcher, Candidate},
    ActionSpec, FilterMode, TargetKind,
};
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn candidate(path: &str, is_dir: bool) -> Candidate<'_> {
    Candidate {
        path,
        is_dir,
        size_bytes: 0,
        created: None,
        modified: None,
        accessed: None,
        read_only: None,
        hidden: None,
    }
}
#[test]
fn synthetic_ini_keeps_single_actions_or_patterns_and_directory_mode() -> TestResult {
    let result = import_legacy_dropit_ini(include_str!("fixtures/legacy-dropit-synthetic.ini"))?;
    assert_eq!(result.profile.rules.len(), 8);
    assert!(result.profile.rules.iter().all(|r| !r.enabled));
    assert!(result
        .profile
        .rules
        .iter()
        .all(|r| r.actions.len() == 1 && !r.continue_matching));
    let pictures = &result.profile.rules[0];
    assert_eq!(pictures.filter_mode, FilterMode::Any);
    let matcher = BasicMatcher::compile(pictures)?;
    assert!(matcher.matches(&candidate("/a.jpg", false)));
    assert!(matcher.matches(&candidate("/a.png", false)));
    assert!(!matcher.matches(&candidate("/a.txt", false)));
    assert!(
        matches!(&pictures.actions[0], ActionSpec::Copy { destination, .. } if destination == "C:\\Sorted\\{modified:YYYY-MM-DD}/{filename}")
    );
    let folders = &result.profile.rules[1];
    assert_eq!(folders.target_kind, TargetKind::Directory);
    let matcher = BasicMatcher::compile(folders)?;
    assert!(matcher.matches(&candidate("/MyDocs", true)));
    assert!(!matcher.matches(&candidate("/MyDocs", false)));
    assert!(
        matches!(&result.profile.rules[2].actions[0], ActionSpec::Rename { template, .. } if template == "{name}_done.{ext}")
    );
    assert!(
        !result.profile.rules[3].enabled
            && !result.profile.rules[4].enabled
            && !result.profile.rules[5].enabled
    );
    assert!(result
        .warnings
        .iter()
        .any(|w| w.message.key == "legacy_template.placeholder_unsupported"));
    // Wire schema/order/legacy ambiguity are not proven by a synthetic fixture: review is mandatory.
    assert!(!result.warnings.is_empty());
    Ok(())
}
#[test]
fn dangerous_missing_unknown_fields_never_default_to_authorized_actions() -> TestResult {
    let cases: &[(&str, &[&str])] = &[
        (
            "Rules=*.txt\nAction=Delete",
            &["unsafe_unknown_or_incomplete_action"],
        ),
        (
            "Rules=*.txt\nAction=Open With\nDestination=evil",
            &["unsafe_unknown_or_incomplete_action"],
        ),
        (
            "Rules=*.txt\nAction=999\nDestination=x",
            &["unsafe_unknown_or_incomplete_action"],
        ),
        ("Rules=*.txt", &["unsafe_unknown_or_incomplete_action"]),
        (
            "Action=Copy\nDestination=C:\\x",
            &[
                "unsupported_or_missing_rules",
                "unsafe_unknown_or_incomplete_action",
            ],
        ),
        (
            "Rules=*.txt\nAction=Copy",
            &["unsafe_unknown_or_incomplete_action"],
        ),
        (
            "Rules=*.txt\nAction=Move\nDestination=C:\\x\nOverwrite=True",
            &["unsupported_field", "unsafe_unknown_or_incomplete_action"],
        ),
        (
            "Rules=*.txt\nAction=Copy\nDestination=C:\\x\nFilters=Size>10",
            &["unsupported_field", "unsafe_unknown_or_incomplete_action"],
        ),
    ];
    for (body, expected_reasons) in cases {
        let r = import_legacy_dropit_ini(&format!("[x]\n{body}"))?;
        let rule = &r.profile.rules[0];
        assert!(!rule.enabled, "{body}");
        assert!(
            matches!(rule.actions.as_slice(), [ActionSpec::Unknown(_)]),
            "expected ActionSpec::Unknown for {body}, got {:?}",
            rule.actions
        );
        assert!(rule.actions[0].ensure_supported().is_err(), "{body}");
        let reasons: Vec<&str> = r
            .warnings
            .iter()
            .filter_map(|w| {
                w.message
                    .params
                    .get("reason")
                    .and_then(serde_json::Value::as_str)
            })
            .collect();
        for expected in *expected_reasons {
            assert!(
                reasons.contains(expected),
                "missing expected reason {expected} for {body}; got {reasons:?}"
            );
        }
    }
    Ok(())
}
#[test]
fn special_legacy_rules_are_disabled_not_reinterpreted_as_and_or_plain_globs() -> TestResult {
    for pattern in [
        "#",
        "##",
        "*.jpg/sea*",
        "*.txt;**Docs**",
        "%FileExt%",
        "regex:.*",
        "a**b",
        "***",
        "**a**b**",
        "*.txt;",
        "*.txt||*.png",
    ] {
        let r = import_legacy_dropit_ini(&format!("[x]\nRules={pattern}\nAction=Ignore"))?;
        let rule = &r.profile.rules[0];
        assert!(!rule.enabled, "{pattern}");
        assert!(
            rule.conditions.is_empty(),
            "expected empty conditions for rejected pattern {pattern}, got {:?}",
            rule.conditions
        );
        let reasons: Vec<&str> = r
            .warnings
            .iter()
            .filter_map(|w| {
                w.message
                    .params
                    .get("reason")
                    .and_then(serde_json::Value::as_str)
            })
            .collect();
        assert!(
            reasons.contains(&"unsupported_or_missing_rules")
                || reasons.contains(&"unsupported_rules"),
            "missing rule rejection warning for {pattern}; got {reasons:?}"
        );
    }
    let r = import_legacy_dropit_ini("[x]\nRules=*.txt|*.pdf\nAction=Ignore")?;
    assert_eq!(r.profile.rules[0].filter_mode, FilterMode::Any);
    assert_eq!(r.profile.rules[0].conditions.len(), 2);
    Ok(())
}
#[test]
fn malformed_duplicate_oversized_or_encrypted_inputs_are_structurally_rejected() {
    for text in [
        "garbage".to_owned(),
        "[x\nRules=x".into(),
        "[x]\nAction=Ignore\nAction=Delete".into(),
        "[x]\nRules=x\n[x]\nRules=y".into(),
        "[x]\na\0=b".into(),
        "[x]\n=bad".into(),
        "a".repeat(1_048_577),
        format!("[x]\nRules={}\nAction=Ignore", "x".repeat(8193)),
        (0..1025)
            .map(|i| format!("[x{i}]\nRules=*\nAction=Ignore\n"))
            .collect(),
    ] {
        assert!(import_legacy_dropit_ini(&text).is_err());
    }
}
#[test]
fn conversion_warning_keeps_original_unknown_action_and_duplicate_case_is_rejected() -> TestResult {
    let r = import_legacy_dropit_ini(
        "\u{feff}[x]\r\nRules=*.txt\r\nAction=Execute\r\nDestination=C:\\script.cmd\r\n",
    )?;
    assert!(!r.profile.rules[0].enabled);
    assert!(r.profile.rules[0].actions[0].ensure_supported().is_err());
    assert!(import_legacy_dropit_ini("[x]\nRules=*\nrules=*.exe\nAction=Ignore").is_err());
    assert_eq!(
        r,
        import_legacy_dropit_ini(
            "\u{feff}[x]\r\nRules=*.txt\r\nAction=Execute\r\nDestination=C:\\script.cmd\r\n"
        )?
    );
    Ok(())
}

#[test]
fn observed_numeric_wire_actions_and_profile_metadata_are_not_fake_associations() -> TestResult {
    let ini = "[Target-C40179A9D7DAD484]\nImage=icon.png\nSizeX=128\n[General-C40179A9D7DAD484]\n[move]\nState=Enabled\nRules=*.txt;*.pdf\nAction=$0\nDestination=C:\\Docs\n[ignore]\nState=Disabled\nRules=*\nAction=$2\nDestination=-\n[extract]\nState=Enabled\nRules=*.zip\nAction=$4\nDestination=C:\\Unpack\n[rename]\nState=Enabled\nRules=*.jpg\nAction=$7\nDestination=%FileName%_new.%FileExt%";
    let r = import_legacy_dropit_ini(ini)?;
    assert_eq!(r.profile.rules.len(), 4);
    assert!(r.profile.rules.iter().all(|r| !r.enabled));
    assert!(
        matches!(&r.profile.rules[0].actions[0], ActionSpec::Move { destination, .. } if destination == "C:\\Docs/{filename}")
    );
    assert!(matches!(
        r.profile.rules[1].actions[0],
        ActionSpec::Ignore { .. }
    ));
    assert!(matches!(
        r.profile.rules[2].actions[0],
        ActionSpec::Extract { .. }
    ));
    assert!(matches!(
        r.profile.rules[3].actions[0],
        ActionSpec::Rename { .. }
    ));
    assert!(r.warnings.iter().any(|w| w
        .message
        .params
        .get("reason")
        .and_then(serde_json::Value::as_str)
        == Some("profile_metadata_not_imported")));
    Ok(())
}

#[test]
fn legacy_import_refuses_rc4_crypto_marks_high_risk_and_maps_safe_m2_actions() -> TestResult {
    use hajimi_core::{ClipboardMode, ListFormat, PlaylistFormat};

    // Legacy RC4 Encrypt/Decrypt must be explicitly refused with dedicated security warning.
    for action in ["Encrypt", "Decrypt"] {
        let ini = format!("[Secret]\nRules=*.txt\nAction={action}\nDestination=C:\\Vault");
        let r = import_legacy_dropit_ini(&ini)?;
        assert!(!r.profile.rules[0].enabled);
        assert!(matches!(
            r.profile.rules[0].actions.as_slice(),
            [ActionSpec::Unknown(_)]
        ));
        assert!(r.profile.rules[0].actions[0].ensure_supported().is_err());
        assert!(r.warnings.iter().any(|w| w
            .message
            .params
            .get("reason")
            .and_then(serde_json::Value::as_str)
            == Some("legacy_rc4_crypto_unsupported")));
    }

    // Print and validated local .exe Open With map to M2 actions but remain disabled + high-risk warned.
    let ini = concat!(
        "[PrintPdf]\nState=Enabled\nRules=*.pdf\nAction=Print\nDestination=-\n",
        "[OpenViewer]\nState=Enabled\nRules=*.png\nAction=Open With\nDestination=\"C:\\Program Files\\Viewer\\view.exe\" --fit\n",
        "[ShellRejected]\nState=Enabled\nRules=*.txt\nAction=Open With\nDestination=C:\\Windows\\System32\\cmd.exe\n",
        "[MakeList]\nRules=*.txt\nAction=Create List\nDestination=C:\\Out\\files.csv\n",
        "[MakePlaylist]\nRules=*.mp3\nAction=Create Playlist\nDestination=C:\\Out\\mix.m3u8\n",
        "[MakeGallery]\nRules=*.jpg\nAction=Create Gallery\nDestination=C:\\Out\\photos.html\n",
        "[MakeLink]\nRules=*.doc\nAction=Create Shortcut\nDestination=C:\\Links\n",
        "[CopyClip]\nRules=*.txt\nAction=Copy to Clipboard\nDestination=File Names\n",
        "[JoinParts]\nRules=*.part0001\nAction=Join\nDestination=C:\\Out\\merged.bin\n"
    );
    let r = import_legacy_dropit_ini(ini)?;
    assert_eq!(r.profile.rules.len(), 9);
    assert!(r.profile.rules.iter().all(|rule| !rule.enabled));
    assert!(matches!(
        r.profile.rules[0].actions[0],
        ActionSpec::Print { .. }
    ));
    assert!(matches!(
        &r.profile.rules[1].actions[0],
        ActionSpec::OpenWith { executable, arguments, .. }
            if executable == "C:\\Program Files\\Viewer\\view.exe" && arguments == &["--fit"]
    ));
    // Shell interpreter Open With must still be downgraded to Unknown.
    assert!(matches!(
        r.profile.rules[2].actions[0],
        ActionSpec::Unknown(_)
    ));
    assert!(matches!(
        &r.profile.rules[3].actions[0],
        ActionSpec::CreateList {
            format: ListFormat::Csv,
            ..
        }
    ));
    assert!(matches!(
        &r.profile.rules[4].actions[0],
        ActionSpec::CreatePlaylist {
            format: PlaylistFormat::M3u8,
            ..
        }
    ));
    assert!(matches!(
        &r.profile.rules[5].actions[0],
        ActionSpec::CreateGallery { .. }
    ));
    assert!(matches!(
        &r.profile.rules[6].actions[0],
        ActionSpec::CreateShortcut { destination, .. } if destination == "C:\\Links/{name}.lnk"
    ));
    assert!(matches!(
        &r.profile.rules[7].actions[0],
        ActionSpec::CopyToClipboard {
            mode: ClipboardMode::Names,
            ..
        }
    ));
    assert!(matches!(
        &r.profile.rules[8].actions[0],
        ActionSpec::Join {
            delete_parts: false,
            ..
        }
    ));
    assert_eq!(
        r.warnings
            .iter()
            .filter(|w| w
                .message
                .params
                .get("reason")
                .and_then(serde_json::Value::as_str)
                == Some("high_risk_action_requires_review"))
            .count(),
        2
    );
    Ok(())
}

#[test]
fn legacy_import_rejects_sh_and_all_blocked_open_with_lolbins() -> TestResult {
    let mut ini = String::new();
    for (idx, exe) in hajimi_core::planner::BLOCKED_OPEN_WITH_EXECUTABLES
        .iter()
        .enumerate()
    {
        ini.push_str(&format!(
            "[Blocked{idx}]\nRules=*.txt\nAction=Open With\nDestination=C:\\Tools\\{exe}\n"
        ));
    }
    assert!(hajimi_core::planner::BLOCKED_OPEN_WITH_EXECUTABLES.contains(&"sh.exe"));
    assert!(hajimi_core::planner::BLOCKED_OPEN_WITH_EXECUTABLES.contains(&"certutil.exe"));
    assert!(hajimi_core::planner::BLOCKED_OPEN_WITH_EXECUTABLES.contains(&"python.exe"));
    assert!(hajimi_core::planner::BLOCKED_OPEN_WITH_EXECUTABLES.contains(&"wt.exe"));

    let imported = import_legacy_dropit_ini(&ini)?;
    assert_eq!(
        imported.profile.rules.len(),
        hajimi_core::planner::BLOCKED_OPEN_WITH_EXECUTABLES.len()
    );
    for (idx, rule) in imported.profile.rules.iter().enumerate() {
        assert!(!rule.enabled);
        assert!(
            matches!(rule.actions.as_slice(), [ActionSpec::Unknown(_)]),
            "blocked executable {} must not import as OpenWith",
            hajimi_core::planner::BLOCKED_OPEN_WITH_EXECUTABLES[idx]
        );
    }
    Ok(())
}

// 修改点(S6-05): 补齐 21 动作旧版 DropIt INI 全量迁移/安全降级矩阵测试
#[test]
fn legacy_import_21_action_matrix_covers_all_dropit_actions_safely() -> TestResult {
    let ini = concat!(
        "[A01_Move]\nState=Enabled\nRules=*.pdf\nAction=Move\nDestination=C:\\Out\n",
        "[A02_Copy]\nState=Enabled\nRules=*.pdf\nAction=Copy\nDestination=C:\\Out\n",
        "[A03_Rename]\nState=Enabled\nRules=*.pdf\nAction=Rename\nDestination=%FileName%_%Counter%.%FileExt%\n",
        "[A04_Delete]\nState=Enabled\nRules=*.tmp\nAction=Delete\nDestination=Directly Remove\n",
        "[A05_Ignore]\nState=Enabled\nRules=*.bak\nAction=Ignore\nDestination=-\n",
        "[A06_Compress]\nState=Enabled\nRules=*.log\nAction=Compress\nDestination=C:\\Out\\logs.zip\n",
        "[A07_Extract]\nState=Enabled\nRules=*.zip\nAction=Extract\nDestination=C:\\Out\\extracted\n",
        "[A08_Encrypt]\nState=Enabled\nRules=*.sec\nAction=Encrypt\nDestination=C:\\Out\n",
        "[A09_Decrypt]\nState=Enabled\nRules=*.fcrt\nAction=Decrypt\nDestination=C:\\Out\n",
        "[A10_Split]\nState=Enabled\nRules=*.iso\nAction=Split\nDestination=C:\\Out\\parts\n",
        "[A11_Join]\nState=Enabled\nRules=*.part0001\nAction=Join\nDestination=C:\\Out\\merged.iso\n",
        "[A12_Shortcut]\nState=Enabled\nRules=*.exe\nAction=Create Shortcut\nDestination=C:\\Out\\Links\n",
        "[A13_Clipboard]\nState=Enabled\nRules=*.txt\nAction=Copy to Clipboard\nDestination=File Paths\n",
        "[A14_Props]\nState=Enabled\nRules=*.txt\nAction=Change Properties\nDestination=ReadOnly\n",
        "[A15_Print]\nState=Enabled\nRules=*.pdf\nAction=Print\nDestination=-\n",
        "[A16_OpenWith]\nState=Enabled\nRules=*.png\nAction=Open With\nDestination=\"C:\\Apps\\imgview.exe\" --view\n",
        "[A17_List]\nState=Enabled\nRules=*.txt\nAction=Create List\nDestination=C:\\Out\\list.txt\n",
        "[A18_Playlist]\nState=Enabled\nRules=*.mp3\nAction=Create Playlist\nDestination=C:\\Out\\mix.m3u8\n",
        "[A19_Gallery]\nState=Enabled\nRules=*.jpg\nAction=Create Gallery\nDestination=C:\\Out\\gal.html\n",
        "[A20_Upload]\nState=Enabled\nRules=*.zip\nAction=Upload\nDestination=ftp://legacy.example.com/in\n",
        "[A21_SendMail]\nState=Enabled\nRules=*.pdf\nAction=Send by Mail\nDestination=alice@example.com\n"
    );
    let r = import_legacy_dropit_ini(ini)?;
    assert_eq!(r.profile.rules.len(), 21);
    // 所有导入规则必须默认禁用，等待人工复核
    assert!(r.profile.rules.iter().all(|rule| !rule.enabled));
    assert!(matches!(
        r.profile.rules[0].actions[0],
        ActionSpec::Move { .. }
    ));
    assert!(matches!(
        r.profile.rules[1].actions[0],
        ActionSpec::Copy { .. }
    ));
    assert!(matches!(
        r.profile.rules[2].actions[0],
        ActionSpec::Rename { .. }
    ));
    // 永久删除需保守处理（不自动开启永久删除）
    assert!(matches!(
        r.profile.rules[3].actions[0],
        ActionSpec::Unknown(_)
    ));
    assert!(matches!(
        r.profile.rules[4].actions[0],
        ActionSpec::Ignore { .. }
    ));
    assert!(matches!(
        r.profile.rules[5].actions[0],
        ActionSpec::Compress { .. }
    ));
    assert!(matches!(
        r.profile.rules[6].actions[0],
        ActionSpec::Extract { .. }
    ));
    // 旧版 RC4 加解密拒绝迁移
    assert!(matches!(
        r.profile.rules[7].actions[0],
        ActionSpec::Unknown(_)
    ));
    assert!(matches!(
        r.profile.rules[8].actions[0],
        ActionSpec::Unknown(_)
    ));
    // Split 缺少分卷大小参数安全降级
    assert!(matches!(
        r.profile.rules[9].actions[0],
        ActionSpec::Unknown(_)
    ));
    assert!(matches!(
        r.profile.rules[10].actions[0],
        ActionSpec::Join { .. }
    ));
    assert!(matches!(
        r.profile.rules[11].actions[0],
        ActionSpec::CreateShortcut { .. }
    ));
    assert!(matches!(
        r.profile.rules[12].actions[0],
        ActionSpec::CopyToClipboard { .. }
    ));
    // Change Properties 未完整映射旧版属性语法时安全降级
    assert!(matches!(
        r.profile.rules[13].actions[0],
        ActionSpec::Unknown(_)
    ));
    assert!(matches!(
        r.profile.rules[14].actions[0],
        ActionSpec::Print { .. }
    ));
    assert!(matches!(
        r.profile.rules[15].actions[0],
        ActionSpec::OpenWith { .. }
    ));
    assert!(matches!(
        r.profile.rules[16].actions[0],
        ActionSpec::CreateList { .. }
    ));
    assert!(matches!(
        r.profile.rules[17].actions[0],
        ActionSpec::CreatePlaylist { .. }
    ));
    assert!(matches!(
        r.profile.rules[18].actions[0],
        ActionSpec::CreateGallery { .. }
    ));
    // 旧版 Upload / Send by Mail 必须 fail-closed 降级为 Unknown 并给出专属安全原因
    assert!(matches!(
        r.profile.rules[19].actions[0],
        ActionSpec::Unknown(_)
    ));
    assert!(matches!(
        r.profile.rules[20].actions[0],
        ActionSpec::Unknown(_)
    ));
    let network_downgrades = r
        .warnings
        .iter()
        .filter(|w| {
            w.message
                .params
                .get("reason")
                .and_then(serde_json::Value::as_str)
                == Some("legacy_network_action_requires_manual_setup")
        })
        .count();
    assert_eq!(network_downgrades, 2);
    Ok(())
}
