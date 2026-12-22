use hajimi_core::{
    matcher::FileObservations,
    planner::{NamespaceEntry, PlanInput, PlanSource, Planner, SourceSnapshot, StepStatus},
    ActionSpec, Condition, ConflictPolicy, ContinueWith, OnError, Profile, Rule, TargetKind,
};
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;
fn source(path: &str) -> PlanSource {
    PlanSource {
        snapshot: SourceSnapshot {
            path: path.into(),
            size: 3,
            mtime_nanos: 1_000_000_001,
            is_dir: false,
        },
        ..Default::default()
    }
}
fn rule(actions: Vec<ActionSpec>) -> Rule {
    Rule {
        id: "r".into(),
        name: "r".into(),
        enabled: true,
        target_kind: TargetKind::Both,
        filter_mode: Default::default(),
        conditions: vec![],
        actions,
        continue_matching: false,
    }
}
fn rename(name: &str) -> ActionSpec {
    ActionSpec::Rename {
        template: name.into(),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    }
}
fn copy(path: &str, branch: ContinueWith, policy: ConflictPolicy) -> ActionSpec {
    ActionSpec::Copy {
        destination: path.into(),
        conflict_policy: policy,
        continue_with: branch,
        on_error: OnError::Stop,
    }
}
fn input(rules: Vec<Rule>, sources: Vec<PlanSource>) -> PlanInput {
    let mut profile = Profile::new("p", "p");
    profile.rules = rules;
    PlanInput {
        profile,
        sources,
        existing: vec![],
    }
}
#[test]
fn rename_copy_move_updates_each_current_path() -> TestResult {
    let data = input(
        vec![rule(vec![
            rename("b.txt"),
            copy("/out/c.txt", ContinueWith::Copy, ConflictPolicy::RenameNew),
            ActionSpec::Move {
                destination: "/final/{filename}".into(),
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
        ])],
        vec![source("/in/a.txt")],
    );
    let plan = Planner::build_plan(&data)?;
    let chain = &plan.chains[0];
    assert_eq!(
        chain
            .steps
            .iter()
            .map(|s| s.from.as_str())
            .collect::<Vec<_>>(),
        ["/in/a.txt", "/in/b.txt", "/out/c.txt"]
    );
    assert_eq!(chain.steps[2].to.as_deref(), Some("/final/c.txt"));
    assert_eq!(chain.source, data.sources[0].snapshot);
    assert!(chain.default_selected && plan.requires_revalidation);
    Ok(())
}
#[test]
fn copy_original_vs_created_and_skipped_copy_have_distinct_paths() -> TestResult {
    for (branch, expected) in [
        (ContinueWith::Original, "/in/after.txt"),
        (ContinueWith::Copy, "/out/after.txt"),
    ] {
        let data = input(
            vec![rule(vec![
                copy("/out/c.txt", branch, ConflictPolicy::RenameNew),
                rename("after.txt"),
            ])],
            vec![source("/in/a.txt")],
        );
        assert_eq!(
            Planner::build_plan(&data)?.chains[0].steps[1].to.as_deref(),
            Some(expected)
        );
    }
    let mut data = input(
        vec![rule(vec![
            copy("/out/c.txt", ContinueWith::Copy, ConflictPolicy::Skip),
            rename("after.txt"),
        ])],
        vec![source("/in/a.txt")],
    );
    data.existing.push(NamespaceEntry {
        path: "/out/c.txt".into(),
        is_dir: false,
    });
    let p = Planner::build_plan(&data)?;
    assert_eq!(p.chains[0].steps[0].status, StepStatus::Skipped);
    assert_eq!(p.chains[0].steps[1].to.as_deref(), Some("/in/after.txt"));
    Ok(())
}
#[test]
fn continued_rules_rematch_current_name_and_original_content_observations() -> TestResult {
    let mut first = rule(vec![rename("b.pdf")]);
    first.continue_matching = true;
    let mut stale = rule(vec![rename("WRONG")]);
    stale.conditions = vec![Condition::Extension {
        values: vec!["txt".into()],
        case_sensitive: false,
    }];
    let mut next = rule(vec![rename("{hash}.pdf")]);
    next.conditions = vec![
        Condition::Extension {
            values: vec!["pdf".into()],
            case_sensitive: false,
        },
        Condition::TextContains {
            value: "abc".into(),
            case_sensitive: true,
        },
        Condition::HashSha256 {
            value: "a".repeat(64),
        },
        Condition::Exif {
            tag: "Make".into(),
            value: "Camera".into(),
        },
    ];
    let mut s = source("/in/a.txt");
    s.content = FileObservations {
        sha256: Some("a".repeat(64)),
        text: Some("abc".into()),
        exif: [("Make".into(), "Camera".into())].into(),
        ..Default::default()
    };
    let p = Planner::build_plan(&input(vec![first, stale, next], vec![s]))?;
    assert_eq!(p.chains[0].steps.len(), 2);
    assert_eq!(p.chains[0].steps[1].rule_index, 2);
    assert_eq!(
        p.chains[0].steps[1].to,
        Some(format!("/in/{}.pdf", "a".repeat(64)))
    );
    Ok(())
}
#[test]
fn unknown_content_at_virtual_target_cannot_turn_none_into_a_match() -> TestResult {
    let mut first = rule(vec![rename("b.pdf")]);
    first.continue_matching = true;
    let mut next = rule(vec![rename("WRONG")]);
    next.filter_mode = hajimi_core::FilterMode::None;
    next.conditions = vec![Condition::TextContains {
        value: "missing".into(),
        case_sensitive: true,
    }];
    let p = Planner::build_plan(&input(vec![first, next], vec![source("/in/a.txt")]))?;
    assert_eq!(p.chains[0].steps.len(), 1);
    Ok(())
}
#[test]
fn all_existing_conflict_policies_are_explicit_and_stable() -> TestResult {
    for policy in [
        ConflictPolicy::Skip,
        ConflictPolicy::RenameNew,
        ConflictPolicy::Overwrite,
        ConflictPolicy::TrashExisting,
    ] {
        let mut data = input(
            vec![rule(vec![copy(
                "/out/b.txt",
                ContinueWith::Original,
                policy,
            )])],
            vec![source("/in/a.txt")],
        );
        data.existing = vec![
            NamespaceEntry {
                path: "/out/b.txt".into(),
                is_dir: false,
            },
            NamespaceEntry {
                path: "/out/b (1).txt".into(),
                is_dir: false,
            },
        ];
        let p = Planner::build_plan(&data)?;
        let c = &p.chains[0];
        let s = &c.steps[0];
        assert_eq!(s.conflict.as_ref().map(|x| x.policy), Some(policy));
        match policy {
            ConflictPolicy::Skip => assert_eq!(s.status, StepStatus::Skipped),
            ConflictPolicy::RenameNew => assert_eq!(s.to.as_deref(), Some("/out/b (2).txt")),
            _ => {
                assert!(!c.default_selected);
                assert!(!c.risks.is_empty());
                assert_eq!(s.to.as_deref(), Some("/out/b.txt"));
            }
        }
        assert_eq!(p, Planner::build_plan(&data)?);
    }
    Ok(())
}
#[test]
fn same_plan_collisions_never_discard_an_earlier_action() -> TestResult {
    for policy in [
        ConflictPolicy::RenameNew,
        ConflictPolicy::Overwrite,
        ConflictPolicy::TrashExisting,
        ConflictPolicy::Skip,
    ] {
        let data = input(
            vec![rule(vec![copy(
                "/out/same.txt",
                ContinueWith::Original,
                policy,
            )])],
            vec![source("/in/b.txt"), source("/in/a.txt")],
        );
        let p = Planner::build_plan(&data)?;
        assert_eq!(p.chains[0].source.path, "/in/a.txt");
        assert_eq!(p.chains[0].steps[0].status, StepStatus::Planned);
        match policy {
            ConflictPolicy::RenameNew => assert_eq!(
                p.chains[1].steps[0].to.as_deref(),
                Some("/out/same (1).txt")
            ),
            ConflictPolicy::Skip => assert_eq!(p.chains[1].steps[0].status, StepStatus::Skipped),
            _ => assert!(matches!(
                p.chains[1].steps[0].status,
                StepStatus::Rejected(_)
            )),
        }
    }
    Ok(())
}
#[test]
fn risk_deselects_whole_chain_even_if_risky_step_would_be_omitted() -> TestResult {
    let data = input(
        vec![rule(vec![
            rename("safe.txt"),
            ActionSpec::Delete {
                permanent: true,
                on_error: OnError::Stop,
            },
        ])],
        vec![source("/in/a.txt")],
    );
    let p = Planner::build_plan(&data)?;
    assert!(!p.chains[0].default_selected);
    assert!(p.chains[0]
        .risks
        .iter()
        .any(|m| m.key == "risk.permanent_delete"));
    let p = Planner::build_plan(&input(
        vec![rule(vec![rename("safe.txt")])],
        vec![source("/in/invoice.pdf.exe")],
    ))?;
    assert!(!p.chains[0].default_selected);
    let p = Planner::build_plan(&input(
        vec![rule(vec![rename("invoice.pdf.exe")])],
        vec![source("/in/a.txt")],
    ))?;
    assert!(!p.chains[0].default_selected);
    Ok(())
}
#[test]
fn unknown_action_preflight_is_not_ignore_even_when_unreachable() -> TestResult {
    let unknown: ActionSpec =
        serde_json::from_value(json!({"type":"execute_script","command":"never"}))?;
    let data = input(vec![rule(vec![rename("ok")]), rule(vec![unknown])], vec![]);
    assert_eq!(
        Planner::build_plan(&data).err().map(|e| e.message.key),
        Some("action.unsupported".into())
    );
    Ok(())
}
#[test]
fn unsafe_paths_aliases_directories_and_ancestor_collisions_fail_closed() -> TestResult {
    for target in [
        "/in/a.txt",
        "/in/../out/a.txt",
        "relative/a.txt",
        "/in/a.txt/child",
        "/in",
        "//server/share/a.txt",
    ] {
        let p = Planner::build_plan(&input(
            vec![rule(vec![copy(
                target,
                ContinueWith::Copy,
                ConflictPolicy::Overwrite,
            )])],
            vec![source("/in/a.txt")],
        ))?;
        assert!(
            matches!(p.chains[0].steps[0].status, StepStatus::Rejected(_)),
            "{target}"
        );
        assert!(!p.chains[0].default_selected);
    }
    let mut d = source("/in/dir");
    d.snapshot.is_dir = true;
    let p = Planner::build_plan(&input(vec![rule(vec![rename("dir2")])], vec![d]))?;
    assert!(matches!(
        p.chains[0].steps[0].status,
        StepStatus::Rejected(_)
    ));
    let data = input(vec![], vec![source("C:/In/A.txt"), source("c:/in/a.txt")]);
    assert!(Planner::build_plan(&data).is_err());
    let mut data = input(
        vec![rule(vec![copy(
            "/out/a.txt",
            ContinueWith::Original,
            ConflictPolicy::Overwrite,
        )])],
        vec![source("/in/a.txt")],
    );
    data.existing.push(NamespaceEntry {
        path: "/out".into(),
        is_dir: false,
    });
    assert!(matches!(
        Planner::build_plan(&data)?.chains[0].steps[0].status,
        StepStatus::Rejected(_)
    ));
    Ok(())
}
#[test]
fn generated_archive_does_not_fake_known_content_and_extract_is_explicitly_refused() -> TestResult {
    let actions = vec![
        ActionSpec::Compress {
            destination: "/out/a.zip".into(),
            format: hajimi_core::ArchiveFormat::Zip,
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        },
        rename("after.txt"),
    ];
    let p = Planner::build_plan(&input(vec![rule(actions)], vec![source("/in/a.txt")]))?;
    assert_eq!(p.chains[0].steps[1].from, "/in/a.txt");
    let action = ActionSpec::Extract {
        destination: "/out/extracted".into(),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    };
    let p = Planner::build_plan(&input(
        vec![rule(vec![action, rename("WRONG")])],
        vec![source("/in/a.zip")],
    ))?;
    assert_eq!(p.chains[0].steps.len(), 2);
    assert!(matches!(
        p.chains[0].steps[0].status,
        StepStatus::Rejected(_)
    ));
    assert!(matches!(
        p.chains[0].steps[1].status,
        StepStatus::NotReached(_)
    ));
    Ok(())
}
#[test]
fn explicit_counter_date_and_missing_hash_no_implicit_fallback() -> TestResult {
    let mut s = source("/in/a.txt");
    s.counter = Some(7);
    let p = Planner::build_plan(&input(
        vec![rule(vec![rename("{counter}-{modified:YYYY-MM-DD}.txt")])],
        vec![s],
    ))?;
    assert_eq!(
        p.chains[0].steps[0].to.as_deref(),
        Some("/in/7-1970-01-01.txt")
    );
    let p = Planner::build_plan(&input(
        vec![rule(vec![rename("{hash}.txt")])],
        vec![source("/in/a.txt")],
    ))?;
    assert!(matches!(
        p.chains[0].steps[0].status,
        StepStatus::Rejected(_)
    ));
    Ok(())
}
#[test]
fn planning_is_read_only_even_if_virtual_target_has_other_bytes() -> TestResult {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .ok_or("workspace")?
        .join("target/s1-07-readonly");
    std::fs::create_dir_all(&root)?;
    let original = root.join("a.txt");
    let target = root.join("b.txt");
    std::fs::write(&original, "abc")?;
    std::fs::write(&target, "unrelated")?;
    let before = std::fs::metadata(&original)?.modified()?;
    let mut first = rule(vec![rename("b.txt")]);
    first.continue_matching = true;
    let mut next = rule(vec![rename("WRONG")]);
    next.conditions = vec![Condition::TextContains {
        value: "unrelated".into(),
        case_sensitive: true,
    }];
    let path = original.to_str().ok_or("utf8")?;
    let data = input(vec![first, next], vec![source(path)]);
    let p = Planner::build_plan(&data)?;
    assert_eq!(p.chains[0].steps.len(), 1);
    assert_eq!(std::fs::read(&original)?, b"abc");
    assert_eq!(std::fs::read(&target)?, b"unrelated");
    assert_eq!(std::fs::metadata(&original)?.modified()?, before);
    assert_eq!(p, Planner::build_plan(&data)?);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn untrusted_observations_and_excessive_plan_work_are_rejected() {
    let mut s = source("/in/a.txt");
    s.content.sha256 = Some("not-a-sha256".into());
    assert!(Planner::build_plan(&input(vec![], vec![s])).is_err());
    let mut s = source("/in/a.txt");
    s.content.text = Some("a\0b".into());
    assert!(Planner::build_plan(&input(vec![], vec![s])).is_err());
    let mut s = source("/in/a.txt");
    s.content.text = Some("x".repeat(1_048_577));
    assert!(Planner::build_plan(&input(vec![], vec![s])).is_err());
    let sources = (0..100).map(|i| source(&format!("/in/{i}.txt"))).collect();
    assert!(Planner::build_plan(&input(vec![rule(vec![rename("x"); 1000])], sources)).is_err());
}
#[test]
fn on_error_skip_records_rejection_and_continues_without_updating_current() -> TestResult {
    let mut bad = copy("relative", ContinueWith::Copy, ConflictPolicy::Skip);
    if let ActionSpec::Copy { on_error, .. } = &mut bad {
        *on_error = OnError::Skip;
    }
    let p = Planner::build_plan(&input(
        vec![rule(vec![bad, rename("b.txt")])],
        vec![source("/in/a.txt")],
    ))?;
    assert_eq!(p.chains[0].steps.len(), 2);
    assert!(matches!(
        p.chains[0].steps[0].status,
        StepStatus::Rejected(_)
    ));
    assert_eq!(p.chains[0].steps[1].from, "/in/a.txt");
    assert!(!p.chains[0].default_selected);
    Ok(())
}
#[test]
fn delete_ends_candidate_and_source_order_is_independent_of_enumeration() -> TestResult {
    let r = rule(vec![
        ActionSpec::Delete {
            permanent: false,
            on_error: OnError::Stop,
        },
        rename("WRONG"),
    ]);
    let a = input(
        vec![r.clone()],
        vec![source("/in/z.txt"), source("/in/a.txt")],
    );
    let b = input(vec![r], vec![source("/in/a.txt"), source("/in/z.txt")]);
    let p = Planner::build_plan(&a)?;
    assert_eq!(p, Planner::build_plan(&b)?);
    assert!(p
        .chains
        .iter()
        .all(|c| c.steps.len() == 2 && matches!(c.steps[1].status, StepStatus::NotReached(_))));
    Ok(())
}

#[test]
fn stopped_rule_keeps_unreached_actions_visible_instead_of_dropping_them() -> TestResult {
    let data = input(
        vec![rule(vec![
            copy("relative", ContinueWith::Copy, ConflictPolicy::Skip),
            rename("not-run.txt"),
        ])],
        vec![source("/in/a.txt")],
    );
    let p = Planner::build_plan(&data)?;
    assert_eq!(p.chains[0].steps.len(), 2);
    assert!(matches!(
        p.chains[0].steps[1].status,
        StepStatus::NotReached(_)
    ));
    assert_eq!(p.chains[0].steps[1].action_index, 1);
    Ok(())
}
#[test]
fn emitted_messages_have_exact_bilingual_parameter_contracts() -> TestResult {
    use serde_json::Value;
    let data = input(
        vec![rule(vec![copy(
            "relative",
            ContinueWith::Original,
            ConflictPolicy::Skip,
        )])],
        vec![source("/in/a.pdf.exe")],
    );
    let p = Planner::build_plan(&data)?;
    let mut messages = p.chains[0].risks.clone();
    if let StepStatus::Rejected(m) = &p.chains[0].steps[0].status {
        messages.push(m.clone());
    }
    let result = hajimi_core::import_legacy_dropit_ini("[x]\nRules=*\nAction=Unknown")?;
    messages.extend(result.warnings.into_iter().map(|w| w.message));
    messages.push(
        hajimi_core::import_legacy_dropit_ini("bad")
            .err()
            .ok_or("error")?
            .message,
    );
    let re = regex::Regex::new(r"\{([^{}]+)\}")?;
    for locale in [
        include_str!("../../../locales/en-US.json"),
        include_str!("../../../locales/zh-CN.json"),
    ] {
        let value: Value = serde_json::from_str(locale)?;
        for m in &messages {
            let text = m
                .key
                .split('.')
                .try_fold(&value, |v, k| v.get(k))
                .and_then(Value::as_str)
                .ok_or_else(|| format!("missing {}", m.key))?;
            let placeholders: std::collections::BTreeSet<_> =
                re.captures_iter(text).map(|c| c[1].to_string()).collect();
            assert_eq!(
                placeholders,
                m.params.keys().cloned().collect(),
                "{}",
                m.key
            );
        }
    }
    Ok(())
}

#[test]
fn renamed_new_target_cannot_reuse_non_directory_parent_or_invalid_length() -> TestResult {
    let mut data = input(
        vec![rule(vec![copy(
            "/out/b.txt",
            ContinueWith::Original,
            ConflictPolicy::RenameNew,
        )])],
        vec![source("/in/a.txt")],
    );
    data.existing = vec![
        NamespaceEntry {
            path: "/out/b.txt".into(),
            is_dir: false,
        },
        NamespaceEntry {
            path: "/out/b (1).txt/child".into(),
            is_dir: false,
        },
    ];
    assert_eq!(
        Planner::build_plan(&data)?.chains[0].steps[0].to.as_deref(),
        Some("/out/b (2).txt")
    );
    let target = format!("/out/{}.txt", "a".repeat(4087));
    let mut data = input(
        vec![rule(vec![copy(
            &target,
            ContinueWith::Original,
            ConflictPolicy::RenameNew,
        )])],
        vec![source("/in/a.txt")],
    );
    data.existing.push(NamespaceEntry {
        path: target,
        is_dir: false,
    });
    assert!(matches!(
        Planner::build_plan(&data)?.chains[0].steps[0].status,
        StepStatus::Rejected(_)
    ));
    Ok(())
}
#[test]
fn future_hidden_state_is_unknown_after_rename_and_copy_created() -> TestResult {
    let mut first = rule(vec![rename("new.txt")]);
    first.continue_matching = true;
    let mut next = rule(vec![rename("WRONG")]);
    next.conditions = vec![Condition::Attribute {
        attribute: hajimi_core::FileAttribute::Hidden,
        value: true,
    }];
    let mut s = source("/in/old.txt");
    s.hidden = Some(true);
    let p = Planner::build_plan(&input(vec![first, next], vec![s]))?;
    assert_eq!(p.chains[0].steps.len(), 1);
    Ok(())
}

#[test]
fn optional_prior_chain_cannot_hide_an_existing_target_from_later_chains() -> TestResult {
    let mut first = rule(vec![
        copy(
            "/out/occupied.txt",
            ContinueWith::Copy,
            ConflictPolicy::Overwrite,
        ),
        rename("elsewhere.txt"),
    ]);
    first.conditions = vec![Condition::NameGlob {
        pattern: "a.txt".into(),
        case_sensitive: true,
    }];
    let mut second = rule(vec![copy(
        "/out/occupied.txt",
        ContinueWith::Original,
        ConflictPolicy::Overwrite,
    )]);
    second.conditions = vec![Condition::NameGlob {
        pattern: "b.txt".into(),
        case_sensitive: true,
    }];
    let mut data = input(
        vec![first, second],
        vec![source("/in/a.txt"), source("/in/b.txt")],
    );
    data.existing.push(NamespaceEntry {
        path: "/out/occupied.txt".into(),
        is_dir: false,
    });
    let p = Planner::build_plan(&data)?;
    assert!(!p.chains[0].default_selected);
    assert!(matches!(
        p.chains[1].steps[0].status,
        StepStatus::Rejected(_)
    ));
    assert!(!p.chains[1].default_selected);
    Ok(())
}

#[test]
fn namespace_order_and_conservative_case_identity_do_not_change_collision_results() -> TestResult {
    let mut a = input(
        vec![rule(vec![copy(
            "C:/Out/B.txt",
            ContinueWith::Original,
            ConflictPolicy::RenameNew,
        )])],
        vec![source("C:/In/A.txt")],
    );
    a.existing = vec![
        NamespaceEntry {
            path: "c:/out/b.txt".into(),
            is_dir: false,
        },
        NamespaceEntry {
            path: "C:/OUT/B (1).txt".into(),
            is_dir: false,
        },
        NamespaceEntry {
            path: "C:/Out".into(),
            is_dir: true,
        },
    ];
    let mut b = a.clone();
    b.existing.reverse();
    let p = Planner::build_plan(&a)?;
    assert_eq!(p, Planner::build_plan(&b)?);
    assert_eq!(p.chains[0].steps[0].to.as_deref(), Some("C:/Out/B (2).txt"));
    Ok(())
}
#[test]
fn virtual_copy_metadata_is_not_inherited_as_observed_target_attributes() -> TestResult {
    for branch in [ContinueWith::Original, ContinueWith::Copy] {
        let mut first = rule(vec![copy(
            "/out/new.txt",
            branch,
            ConflictPolicy::RenameNew,
        )]);
        first.continue_matching = true;
        let mut next = rule(vec![rename("selected.txt")]);
        next.conditions = vec![Condition::Attribute {
            attribute: hajimi_core::FileAttribute::ReadOnly,
            value: true,
        }];
        let mut s = source("/in/a.txt");
        s.read_only = Some(true);
        let p = Planner::build_plan(&input(vec![first, next], vec![s]))?;
        assert_eq!(
            p.chains[0].steps.len(),
            if branch == ContinueWith::Original {
                2
            } else {
                1
            }
        );
    }
    Ok(())
}

#[test]
fn deceptive_bidi_rtlo_and_expanded_script_extensions_flag_risk() -> TestResult {
    let cases = [
        "/in/invoice_\u{202E}fdp.exe",
        "/in/report_\u{2066}pdf.txt",
        "/in/payload.pdf.wsf",
        "/in/payload.pdf.wsh",
        "/in/payload.pdf.jse",
        "/in/payload.pdf.vbe",
        "/in/payload.pdf.cpl",
        "/in/payload.pdf.msc",
        "/in/payload.pdf.msp",
        "/in/payload.pdf.mst",
        "/in/payload.pdf.jar",
        "/in/payload.pdf.reg",
        "/in/payload.pdf.scf",
        "/in/payload.pdf.url",
        "/in/payload.pdf.chm",
        "/in/payload.pdf.inf",
    ];
    for path in cases {
        let p = Planner::build_plan(&input(
            vec![rule(vec![ActionSpec::Move {
                destination: "/out/{filename}".into(),
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            }])],
            vec![source(path)],
        ))?;
        assert!(
            p.chains[0]
                .risks
                .iter()
                .any(|r| r.key == "risk.deceptive_executable"),
            "expected risk.deceptive_executable for {path}"
        );
        assert!(!p.chains[0].default_selected, "{path}");
    }
    // Moving an RTLO source through {filename} must sanitize BiDi from step.to while retaining risk.
    let rtlo = Planner::build_plan(&input(
        vec![rule(vec![ActionSpec::Move {
            destination: "/out/{filename}".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }])],
        vec![source("/in/invoice_\u{202E}fdp.exe")],
    ))?;
    assert_eq!(
        rtlo.chains[0].steps[0].to.as_deref(),
        Some("/out/invoice__fdp.exe")
    );
    assert!(!rtlo.chains[0].steps[0].warnings.is_empty());

    // Literal BiDi in a destination template is rejected directly.
    let literal_bidi = Planner::build_plan(&input(
        vec![rule(vec![ActionSpec::Move {
            destination: "/out/report_\u{202E}fdp.exe".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }])],
        vec![source("/in/plain.txt")],
    ))?;
    assert!(matches!(
        literal_bidi.chains[0].steps[0].status,
        StepStatus::Rejected(_)
    ));
    Ok(())
}

#[test]
fn soft_delete_quarantine_is_deterministic_bounded_and_not_deceptive_for_normal_exe() -> TestResult
{
    let delete_rule = rule(vec![ActionSpec::Delete {
        permanent: false,
        on_error: OnError::Stop,
    }]);

    // Normal single-extension .exe soft-delete must NOT falsely trigger risk.deceptive_executable.
    let data = input(vec![delete_rule.clone()], vec![source("/in/tool.exe")]);
    let first = Planner::discover_targets(&data)?;
    let second = Planner::discover_targets(&data)?;
    assert_eq!(first, second);
    assert!(first.chains[0].risks.is_empty());
    assert!(first.chains[0].default_selected);
    let q_path = first.chains[0].steps[0]
        .to
        .as_deref()
        .ok_or("missing soft-delete quarantine target")?;
    let q_leaf = q_path.rsplit('/').next().ok_or("missing leaf")?;
    assert!(q_leaf.starts_with(".hajimi-q-"));
    assert!(q_leaf.encode_utf16().count() <= 255);

    // 240-character filename (and astral Unicode) soft-delete stays strictly <= 255 UTF-16 units.
    let long_ascii = format!("/in/{}.txt", "a".repeat(236));
    let long_emoji = format!("/in/{}.txt", "😀".repeat(120));
    for path in [long_ascii, long_emoji] {
        let p = Planner::discover_targets(&input(vec![delete_rule.clone()], vec![source(&path)]))?;
        assert!(matches!(p.chains[0].steps[0].status, StepStatus::Planned));
        assert!(p.chains[0].risks.is_empty());
        let leaf = p.chains[0].steps[0]
            .to
            .as_deref()
            .and_then(|s| s.rsplit('/').next())
            .ok_or("missing quarantine leaf")?;
        assert!(
            leaf.encode_utf16().count() <= 255,
            "quarantine leaf exceeded 255 UTF-16 units: {}",
            leaf.encode_utf16().count()
        );
    }

    // Genuinely deceptive source still triggers risk.deceptive_executable on soft-delete.
    let deceptive_del = Planner::discover_targets(&input(
        vec![delete_rule],
        vec![source("/in/invoice.pdf.exe")],
    ))?;
    assert!(deceptive_del.chains[0]
        .risks
        .iter()
        .any(|r| r.key == "risk.deceptive_executable"));
    assert!(!deceptive_del.chains[0].default_selected);
    Ok(())
}

// ---------------------------------------------------------------------------
// S4.5-R2 P1-06 regression tests
// ---------------------------------------------------------------------------

struct PlannerTestFs;

impl hajimi_core::fs_ops::FsPlatform for PlannerTestFs {
    fn inspect(
        &self,
        path: &std::path::Path,
    ) -> std::io::Result<hajimi_core::fs_ops::NodeMetadata> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(hajimi_core::fs_ops::NodeMetadata {
            identity: path.to_string_lossy().as_bytes().to_vec(),
            kind: if meta.is_dir() {
                hajimi_core::fs_ops::NodeKind::Directory
            } else if meta.is_file() {
                hajimi_core::fs_ops::NodeKind::File
            } else {
                hajimi_core::fs_ops::NodeKind::Unsupported
            },
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified: meta.modified()?,
            hidden: None,
        })
    }

    fn children(&self, path: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
        std::fs::read_dir(path)?
            .map(|e| e.map(|entry| entry.path()))
            .collect()
    }

    fn open_read(
        &self,
        path: &std::path::Path,
        _: &hajimi_core::fs_ops::NodeMetadata,
    ) -> std::io::Result<hajimi_core::fs_ops::BoundFile> {
        std::fs::File::open(path).map(Into::into)
    }

    fn create_file(
        &self,
        _: &std::path::Path,
    ) -> std::io::Result<(
        hajimi_core::fs_ops::BoundFile,
        hajimi_core::fs_ops::NodeMetadata,
    )> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn create_dir(
        &self,
        _: &std::path::Path,
    ) -> std::io::Result<hajimi_core::fs_ops::NodeMetadata> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn rename_noreplace(
        &self,
        _: &std::path::Path,
        _: &std::path::Path,
        _: &hajimi_core::fs_ops::Manifest,
    ) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn remove_file_checked(
        &self,
        _: &std::path::Path,
        _: &hajimi_core::fs_ops::Entry,
    ) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn remove_source_file_checked(
        &self,
        _: &std::path::Path,
        _: &hajimi_core::fs_ops::Entry,
        _: &std::path::Path,
        _: &hajimi_core::fs_ops::Entry,
    ) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn set_directory_modified(
        &self,
        _: &std::path::Path,
        _: &hajimi_core::fs_ops::NodeMetadata,
        _: std::time::SystemTime,
    ) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn remove_empty_dir_checked(&self, _: &std::path::Path, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

struct PlannerTempDir(std::path::PathBuf);
impl PlannerTempDir {
    fn new(tag: &str) -> std::io::Result<Self> {
        // 修改点(S6-05): 加入原子递增序号避免并发测试同纳秒目录碰撞
        static PLANNER_DIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = PLANNER_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "hajimi_s45_r2_planner_{tag}_{}_{nanos}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}
impl Drop for PlannerTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn build_verified_rejects_equal_size_same_mtime_sha256_tamper() -> TestResult {
    let dir = PlannerTempDir::new("sha-tamper")?;
    let src = dir.0.join("report.txt");
    let dst = dir.0.join("out.txt");
    std::fs::write(&src, b"AAAA")?;
    let meta = std::fs::metadata(&src)?;
    let modified = meta.modified()?;
    let mtime_nanos = modified.duration_since(std::time::UNIX_EPOCH)?.as_nanos() as i128;

    let mut plan_src = source(&src.to_string_lossy().replace('\\', "/"));
    plan_src.snapshot.size = 4;
    plan_src.snapshot.mtime_nanos = mtime_nanos;
    // Observed SHA-256 of "AAAA"
    plan_src.content.sha256 =
        Some("61be55a8e2f6b4e172338bddf184d6dbee29c98853e0a0485ecee7f27b9af0b4".into());

    // Tamper with equal-length bytes and restore identical mtime before build_verified.
    std::fs::write(&src, b"BBBB")?;
    let handle = std::fs::OpenOptions::new().write(true).open(&src)?;
    handle.set_modified(modified)?;
    drop(handle);

    let plan_input = input(
        vec![rule(vec![ActionSpec::Move {
            destination: dst.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }])],
        vec![plan_src],
    );
    let err = Planner::build_verified(&plan_input, &PlannerTestFs)
        .err()
        .ok_or("expected build_verified to reject sha256 tamper")?;
    assert_eq!(err.message.key, "planner.rejected");
    assert_eq!(
        err.message.params.get("reason"),
        Some(&serde_json::json!("source_snapshot_changed"))
    );
    Ok(())
}

#[test]
fn build_verified_checks_rename_new_and_within_plan_final_target_existence() -> TestResult {
    let dir = PlannerTempDir::new("rename-toctou")?;
    let src_a = dir.0.join("a.txt");
    let src_b = dir.0.join("b.txt");
    let out_dir = dir.0.join("out");
    std::fs::create_dir_all(&out_dir)?;
    std::fs::write(&src_a, b"one")?;
    std::fs::write(&src_b, b"two")?;
    let occupied = out_dir.join("target.txt");
    let suffixed = out_dir.join("target (1).txt");
    std::fs::write(&occupied, b"existing")?;
    // Unexpected file created at the RenameNew suffixed target without being in input.existing.
    std::fs::write(&suffixed, b"race")?;

    let mk_src = |p: &std::path::Path| -> Result<PlanSource, Box<dyn std::error::Error>> {
        let meta = std::fs::metadata(p)?;
        let mut s = source(&p.to_string_lossy().replace('\\', "/"));
        s.snapshot.size = meta.len();
        s.snapshot.mtime_nanos = meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos() as i128;
        Ok(s)
    };

    // Case 1: external conflict + RenameNew lands on an already occupied `target (1).txt`
    let mut plan_input = input(
        vec![rule(vec![ActionSpec::Copy {
            destination: occupied.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::RenameNew,
            continue_with: ContinueWith::Original,
            on_error: OnError::Stop,
        }])],
        vec![mk_src(&src_a)?],
    );
    plan_input.existing.push(NamespaceEntry {
        path: occupied.to_string_lossy().replace('\\', "/"),
        is_dir: false,
    });
    let err = Planner::build_verified(&plan_input, &PlannerTestFs)
        .err()
        .ok_or("expected namespace_changed for occupied RenameNew suffix")?;
    assert_eq!(err.message.key, "planner.rejected");
    assert_eq!(
        err.message.params.get("reason"),
        Some(&serde_json::json!("namespace_changed"))
    );

    // Case 2: within_plan conflict + RenameNew lands on an occupied `target (1).txt`
    std::fs::remove_file(&occupied)?;
    let within_plan_input = input(
        vec![rule(vec![ActionSpec::Copy {
            destination: occupied.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::RenameNew,
            continue_with: ContinueWith::Original,
            on_error: OnError::Stop,
        }])],
        vec![mk_src(&src_a)?, mk_src(&src_b)?],
    );
    let err = Planner::build_verified(&within_plan_input, &PlannerTestFs)
        .err()
        .ok_or("expected namespace_changed for within_plan RenameNew suffix")?;
    assert_eq!(err.message.key, "planner.rejected");
    assert_eq!(
        err.message.params.get("reason"),
        Some(&serde_json::json!("namespace_changed"))
    );
    Ok(())
}

#[test]
fn occupied_directory_allows_rename_new_and_skip_but_forbids_overwrite() -> TestResult {
    // 1. Directory target occupied + RenameNew -> yields `dir (1)`
    let mut src_dir = source("/in/archive");
    src_dir.snapshot.is_dir = true;
    let mut rename_input = input(
        vec![rule(vec![ActionSpec::Copy {
            destination: "/out/archive".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            continue_with: ContinueWith::Original,
            on_error: OnError::Stop,
        }])],
        vec![src_dir.clone()],
    );
    rename_input.profile.rules[0].target_kind = hajimi_core::TargetKind::Directory;
    rename_input.existing.push(NamespaceEntry {
        path: "/out/archive".into(),
        is_dir: true,
    });
    let renamed = Planner::discover_targets(&rename_input)?;
    assert_eq!(renamed.chains[0].steps[0].status, StepStatus::Planned);
    assert_eq!(
        renamed.chains[0].steps[0].to.as_deref(),
        Some("/out/archive (1)")
    );

    // 2. Directory target occupied + Skip -> StepStatus::Skipped
    let mut skip_input = input(
        vec![rule(vec![ActionSpec::Copy {
            destination: "/out/archive".into(),
            conflict_policy: ConflictPolicy::Skip,
            continue_with: ContinueWith::Original,
            on_error: OnError::Stop,
        }])],
        vec![src_dir],
    );
    skip_input.profile.rules[0].target_kind = hajimi_core::TargetKind::Directory;
    skip_input.existing.push(NamespaceEntry {
        path: "/out/archive".into(),
        is_dir: true,
    });
    let skipped = Planner::discover_targets(&skip_input)?;
    assert_eq!(skipped.chains[0].steps[0].status, StepStatus::Skipped);

    // 3. File over occupied directory with Overwrite -> Rejected with target_is_directory
    let mut overwrite_input = input(
        vec![rule(vec![ActionSpec::Move {
            destination: "/out/archive".into(),
            conflict_policy: ConflictPolicy::Overwrite,
            on_error: OnError::Stop,
        }])],
        vec![source("/in/file.txt")],
    );
    overwrite_input.existing.push(NamespaceEntry {
        path: "/out/archive".into(),
        is_dir: true,
    });
    let rejected = Planner::discover_targets(&overwrite_input)?;
    assert!(matches!(
        &rejected.chains[0].steps[0].status,
        StepStatus::Rejected(msg)
            if msg.key == "planner.rejected"
                && msg.params.get("reason") == Some(&serde_json::json!("target_is_directory"))
    ));
    Ok(())
}

#[test]
fn discover_targets_fixed_point_resolves_double_collision_a_and_a_1() -> TestResult {
    let dir = PlannerTempDir::new("fixed-point")?;
    let src = dir.0.join("incoming.txt");
    let out = dir.0.join("out");
    std::fs::create_dir_all(&out)?;
    std::fs::write(&src, b"payload")?;
    let a = out.join("a.txt");
    let a1 = out.join("a (1).txt");
    let a2 = out.join("a (2).txt");
    std::fs::write(&a, b"first")?;
    std::fs::write(&a1, b"second")?;

    let meta = std::fs::metadata(&src)?;
    let mut plan_src = source(&src.to_string_lossy().replace('\\', "/"));
    plan_src.snapshot.size = meta.len();
    plan_src.snapshot.mtime_nanos = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos() as i128;

    let mut plan_input = input(
        vec![rule(vec![ActionSpec::Copy {
            destination: a.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::RenameNew,
            continue_with: ContinueWith::Original,
            on_error: OnError::Stop,
        }])],
        vec![plan_src],
    );

    let preview = hajimi_core::discover_targets_fixed_point(&mut plan_input, &PlannerTestFs)?;
    assert_eq!(
        preview.chains[0].steps[0].to.as_deref(),
        Some(a2.to_string_lossy().replace('\\', "/").as_str())
    );
    let verified = Planner::build_verified(&plan_input, &PlannerTestFs)?;
    assert_eq!(
        verified.chains[0].steps[0].to.as_deref(),
        Some(a2.to_string_lossy().replace('\\', "/").as_str())
    );
    Ok(())
}

#[test]
fn plan_output_serializes_tagged_variants_and_stays_in_sync_with_legacy_to() -> TestResult {
    use hajimi_core::PlanOutput;

    for output in [
        PlanOutput::LocalFile("/out/a.txt".into()),
        PlanOutput::LocalMulti(vec!["/out/a.part0001".into(), "/out/a.part0002".into()]),
        PlanOutput::BatchAggregate("/out/list.csv".into()),
        PlanOutput::SideEffectOnly,
        PlanOutput::RemoteTarget("sftp://example.invalid/drop".into()),
    ] {
        let encoded = serde_json::to_value(&output)?;
        assert!(encoded.get("kind").is_some());
        assert_eq!(serde_json::from_value::<PlanOutput>(encoded)?, output);
    }

    let data = input(
        vec![rule(vec![
            ActionSpec::Move {
                destination: "/out/{filename}".into(),
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            ActionSpec::Ignore {
                on_error: OnError::Stop,
            },
        ])],
        vec![source("/in/a.txt")],
    );
    let plan = Planner::build_plan(&data)?;
    let steps = &plan.chains[0].steps;
    assert_eq!(steps[0].to.as_deref(), Some("/out/a.txt"));
    assert_eq!(steps[0].output, PlanOutput::LocalFile("/out/a.txt".into()));
    assert_eq!(steps[1].to, None);
    assert_eq!(steps[1].output, PlanOutput::SideEffectOnly);
    Ok(())
}
