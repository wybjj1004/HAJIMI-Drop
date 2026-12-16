use hajimi_core::{
    matcher::{BasicMatcher, Candidate},
    Condition, FilterMode, Rule, TargetKind,
};
use std::error::Error;

type TestResult = Result<(), Box<dyn Error>>;

fn candidate(path: &str, is_dir: bool) -> Candidate<'_> {
    Candidate {
        path,
        is_dir,
        size_bytes: 42,
        created: Some(-1),
        modified: Some(0),
        accessed: Some(1),
        read_only: Some(true),
        hidden: Some(false),
    }
}

fn rule(target_kind: TargetKind, filter_mode: FilterMode, conditions: Vec<Condition>) -> Rule {
    Rule {
        id: "r1".into(),
        name: "规则".into(),
        enabled: true,
        target_kind,
        filter_mode,
        conditions,
        actions: vec![],
        continue_matching: false,
    }
}

// Catches Directory being treated as recursive or Both failing one candidate kind.
#[test]
fn target_kind_only_selects_the_current_candidate() -> TestResult {
    for (kind, file, directory) in [
        (TargetKind::File, true, false),
        (TargetKind::Directory, false, true),
        (TargetKind::Both, true, true),
    ] {
        let matcher = BasicMatcher::compile(&rule(kind, FilterMode::All, vec![]))?;
        assert_eq!(
            matcher.matches(&candidate("in/folder/child.txt", false)),
            file
        );
        assert_eq!(matcher.matches(&candidate("in/folder", true)), directory);
    }
    Ok(())
}

// Catches Any incorrectly matching everything and None rejecting an empty set.
#[test]
fn empty_condition_modes_have_explicit_identities() -> TestResult {
    for (mode, expected) in [
        (FilterMode::All, true),
        (FilterMode::Any, false),
        (FilterMode::None, true),
    ] {
        assert_eq!(
            BasicMatcher::compile(&rule(TargetKind::Both, mode, vec![]))?
                .matches(&candidate("missing/on/disk", false)),
            expected
        );
    }
    Ok(())
}

fn check(condition: Condition, path: &str) -> Result<bool, hajimi_core::CoreError> {
    Ok(
        BasicMatcher::compile(&rule(TargetKind::Both, FilterMode::All, vec![condition]))?
            .matches(&candidate(path, false)),
    )
}

// Catches incorrect boolean folding or None being implemented as !All.
#[test]
fn modes_combine_known_conditions() -> TestResult {
    use hajimi_core::Comparison::Equal;
    for (mode, yes_yes, yes_no, no_no) in [
        (FilterMode::All, true, false, false),
        (FilterMode::Any, true, true, false),
        (FilterMode::None, false, false, true),
    ] {
        for (sizes, expected) in [([42, 42], yes_yes), ([42, 0], yes_no), ([0, 1], no_no)] {
            let conditions = sizes
                .into_iter()
                .map(|bytes| Condition::Size {
                    comparison: Equal,
                    bytes,
                })
                .collect();
            assert_eq!(
                BasicMatcher::compile(&rule(TargetKind::Both, mode, conditions))?
                    .matches(&candidate("x", false)),
                expected
            );
        }
    }
    Ok(())
}

// Catches substring globs, separator crossing, implicit dot exclusion and ASCII-only folding.
#[test]
fn name_glob_matches_whole_unicode_leaf_with_explicit_case() -> TestResult {
    for (pattern, path, sensitive, expected) in [
        ("*.TXT", "C:\\folder\\Report.txt", false, true),
        ("*.TXT", "folder/Report.txt", true, false),
        ("*.txt", "folder/Report.txt/", true, true),
        ("report", "report.txt", false, false),
        ("*", ".hidden", false, true),
        ("?文[AB].txt", "É文a.TXT", false, true),
        ("é*.txt", "É文.txt", true, false),
        ("folder/*", "folder/report.txt", false, false),
        ("[!a]*", "Beta", true, true),
        ("{a,b}", "a", false, false),
        ("*", "folder/子.txt", true, true),
    ] {
        assert_eq!(
            check(
                Condition::NameGlob {
                    pattern: pattern.into(),
                    case_sensitive: sensitive
                },
                path
            )?,
            expected,
            "{pattern}: {path}"
        );
    }
    Ok(())
}

// Catches raw prefix routing, host-dependent backslash handling and * crossing a component.
#[test]
fn path_glob_is_lexical_and_component_bounded() -> TestResult {
    for (pattern, path, sensitive, expected) in [
        ("C:/Docs/*.txt", "c:\\docs\\报告.TXT", false, true),
        ("C:\\Docs\\*.txt", "C:/Docs/a.txt", true, true),
        ("C:/Docs/*", "C:/Docs/sub/a.txt", false, false),
        ("C:/Docs/**", "C:/Docs/sub/a.txt", false, true),
        ("C:/Docs/**/a.txt", "C:/Docs/a.txt", false, true),
        ("C:/Docs/**/a.txt", "C:/Docs2/a.txt", false, false),
        ("C:/Docs/*", "C:/Docs2/a.txt", false, false),
        ("docs/*", "Docs/a", true, false),
        ("docs/*", "docs/a/../b", true, false),
        ("docs/*", "docs//a", true, false),
        ("docs/*", "docs/a/", true, false),
        ("資料/é?.txt", "資料/É文.TXT", false, true),
    ] {
        assert_eq!(
            check(
                Condition::PathGlob {
                    pattern: pattern.into(),
                    case_sensitive: sensitive
                },
                path
            )?,
            expected,
            "{pattern}: {path}"
        );
    }
    Ok(())
}

// Catches treating regex as full-match, missing Unicode folding or ignoring explicit sensitivity.
#[test]
fn regex_searches_leaf_and_respects_unicode_case_defaults() -> TestResult {
    for (pattern, path, sensitive, expected) in [
        ("report", "prefix-REPORT.txt", false, true),
        ("^report$", "prefix-report.txt", false, false),
        ("^report$", "REPORT", true, false),
        ("é文", "É文.txt", false, true),
        ("é文", "É文.txt", true, false),
        ("folder", "folder/report.txt", false, false),
        (r"\p{Han}+", "folder/报告.txt", true, true),
        ("(?i)report", "REPORT", true, true),
        ("", "anything", true, true),
    ] {
        assert_eq!(
            check(
                Condition::NameRegex {
                    pattern: pattern.into(),
                    case_sensitive: sensitive
                },
                path
            )?,
            expected
        );
    }
    Ok(())
}

// Catches leading-dot confusion, matching a whole suffix chain or folding only ASCII extensions.
#[test]
fn extensions_use_the_last_dot_and_one_optional_configured_dot() -> TestResult {
    for (values, path, sensitive, expected) in [
        (vec![".TXT"], "a.txt", false, true),
        (vec!["TXT"], "a.txt", true, false),
        (vec!["gz"], "a.tar.gz", true, true),
        (vec!["tar.gz"], "a.tar.gz", false, false),
        (vec![""], "README", false, true),
        (vec!["."], "name.", false, true),
        (vec![""], ".gitignore", false, true),
        (vec!["gitignore"], ".gitignore", false, false),
        (vec!["json"], ".config.json", false, true),
        (vec![".É"], "file.é", false, true),
        (vec![".É"], "file.é", true, false),
        (vec!["pdf", "txt"], "a.TXT", false, true),
        (vec!["..txt"], "a.txt", false, false),
        (vec![], "a.txt", false, false),
    ] {
        assert_eq!(
            check(
                Condition::Extension {
                    values: values.into_iter().map(str::to_owned).collect(),
                    case_sensitive: sensitive
                },
                path
            )?,
            expected,
            "{path}"
        );
    }
    Ok(())
}

// Catches signed casts, overflow/subtraction comparisons and wrong inclusive boundaries.
#[test]
fn size_comparisons_preserve_full_u64_domain() -> TestResult {
    use hajimi_core::Comparison::*;
    for (left, right, expected) in [
        (0, 0, [true, false, false, true, false, true]),
        (0, u64::MAX, [false, true, true, true, false, false]),
        (u64::MAX, 0, [false, true, false, false, true, true]),
        (u64::MAX, u64::MAX, [true, false, false, true, false, true]),
        (
            i64::MAX as u64 + 1,
            i64::MAX as u64,
            [false, true, false, false, true, true],
        ),
    ] {
        for (comparison, want) in [Equal, NotEqual, Less, LessOrEqual, Greater, GreaterOrEqual]
            .into_iter()
            .zip(expected)
        {
            let mut input = candidate("dir", true);
            input.size_bytes = left;
            let matcher = BasicMatcher::compile(&rule(
                TargetKind::Both,
                FilterMode::All,
                vec![Condition::Size {
                    comparison,
                    bytes: right,
                }],
            ))?;
            assert_eq!(
                matcher.matches(&input),
                want,
                "{left} {comparison:?} {right}"
            );
        }
    }
    Ok(())
}

// Catches wrong date field selection, unsigned time casts and extreme-time arithmetic overflow.
#[test]
fn date_fields_and_all_comparisons_preserve_i64_domain() -> TestResult {
    use hajimi_core::{Comparison::*, DateField::*};
    for field in [Created, Modified, Accessed] {
        for (left, right, expected) in [
            (i64::MIN, i64::MIN, [true, false, false, true, false, true]),
            (i64::MIN, i64::MAX, [false, true, true, true, false, false]),
            (i64::MAX, i64::MIN, [false, true, false, false, true, true]),
            (i64::MAX, i64::MAX, [true, false, false, true, false, true]),
            (-1, 0, [false, true, true, true, false, false]),
        ] {
            for (comparison, want) in [Equal, NotEqual, Less, LessOrEqual, Greater, GreaterOrEqual]
                .into_iter()
                .zip(expected)
            {
                let mut input = candidate("x", false);
                match field {
                    Created => input.created = Some(left),
                    Modified => input.modified = Some(left),
                    Accessed => input.accessed = Some(left),
                }
                let matcher = BasicMatcher::compile(&rule(
                    TargetKind::Both,
                    FilterMode::All,
                    vec![Condition::Date {
                        field,
                        comparison,
                        unix_seconds: right,
                    }],
                ))?;
                assert_eq!(
                    matcher.matches(&input),
                    want,
                    "{field:?}: {left} {comparison:?} {right}"
                );
            }
        }
    }
    Ok(())
}

// Catches inferring hidden from a dot name, reversed boolean tests or selecting the wrong attribute.
#[test]
fn attributes_use_only_supplied_values() -> TestResult {
    use hajimi_core::FileAttribute::*;
    for attribute in [ReadOnly, Hidden] {
        for supplied in [false, true] {
            for value in [false, true] {
                let mut input = candidate(".hidden", false);
                match attribute {
                    ReadOnly => input.read_only = Some(supplied),
                    Hidden => input.hidden = Some(supplied),
                }
                assert_eq!(
                    BasicMatcher::compile(&rule(
                        TargetKind::Both,
                        FilterMode::All,
                        vec![Condition::Attribute { attribute, value }]
                    ))?
                    .matches(&input),
                    supplied == value
                );
            }
        }
    }
    Ok(())
}

// Catches missing metadata becoming false then turning None into an unsafe success.
#[test]
fn unknown_metadata_is_not_inverted_and_known_results_still_decide() -> TestResult {
    use hajimi_core::{Comparison::*, DateField::*, FileAttribute::*};
    for unknown in [
        Condition::Date {
            field: Created,
            comparison: NotEqual,
            unix_seconds: 0,
        },
        Condition::Date {
            field: Modified,
            comparison: Equal,
            unix_seconds: 0,
        },
        Condition::Date {
            field: Accessed,
            comparison: Greater,
            unix_seconds: 0,
        },
        Condition::Attribute {
            attribute: ReadOnly,
            value: false,
        },
        Condition::Attribute {
            attribute: Hidden,
            value: true,
        },
    ] {
        let mut input = candidate("x", false);
        input.created = None;
        input.modified = None;
        input.accessed = None;
        input.read_only = None;
        input.hidden = None;
        for mode in [FilterMode::All, FilterMode::Any, FilterMode::None] {
            assert!(
                !BasicMatcher::compile(&rule(TargetKind::Both, mode, vec![unknown.clone()]))?
                    .matches(&input)
            );
            for (bytes, expected) in [(42, mode == FilterMode::Any), (0, false)] {
                for conditions in [
                    vec![
                        unknown.clone(),
                        Condition::Size {
                            comparison: Equal,
                            bytes,
                        },
                    ],
                    vec![
                        Condition::Size {
                            comparison: Equal,
                            bytes,
                        },
                        unknown.clone(),
                    ],
                ] {
                    assert_eq!(
                        BasicMatcher::compile(&rule(TargetKind::Both, mode, conditions))?
                            .matches(&input),
                        expected,
                        "{mode:?}"
                    );
                }
            }
        }
    }
    Ok(())
}

// Catches invalid/unsupported conditions being hidden by target, disabled flag or boolean short circuit.
#[test]
fn compile_validates_every_condition_in_order_before_matching() -> TestResult {
    use hajimi_core::Comparison::Equal;
    for (bad, key, kind) in [
        (
            Condition::NameRegex {
                pattern: "[".into(),
                case_sensitive: false,
            },
            "matcher.regex_invalid",
            "name_regex",
        ),
        (
            Condition::NameGlob {
                pattern: "[".into(),
                case_sensitive: false,
            },
            "matcher.glob_invalid",
            "name_glob",
        ),
        (
            Condition::PathGlob {
                pattern: "abc**def".into(),
                case_sensitive: true,
            },
            "matcher.glob_invalid",
            "path_glob",
        ),
        (
            Condition::HashSha256 {
                value: "not-a-hash".into(),
            },
            "matcher.condition_unsupported",
            "hash_sha256",
        ),
        (
            Condition::TextContains {
                value: "".into(),
                case_sensitive: false,
            },
            "matcher.condition_unsupported",
            "text_contains",
        ),
        (
            Condition::Exif {
                tag: "Date".into(),
                value: "x".into(),
            },
            "matcher.condition_unsupported",
            "exif",
        ),
    ] {
        for mode in [FilterMode::All, FilterMode::Any, FilterMode::None] {
            for bytes in [0, 42] {
                let mut config = rule(
                    TargetKind::Directory,
                    mode,
                    vec![
                        Condition::Size {
                            comparison: Equal,
                            bytes,
                        },
                        bad.clone(),
                    ],
                );
                config.enabled = false;
                let error = BasicMatcher::compile(&config)
                    .err()
                    .ok_or("invalid configuration accepted")?;
                assert_eq!(error.message.key, key);
                assert_eq!(
                    error.message.params,
                    std::collections::BTreeMap::from([
                        ("condition_index".into(), serde_json::json!(1)),
                        ("condition_type".into(), serde_json::json!(kind)),
                    ])
                );
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&error.to_string())?,
                    serde_json::to_value(&error.message)?
                );
            }
        }
    }
    let config = rule(
        TargetKind::Both,
        FilterMode::Any,
        vec![
            Condition::PathGlob {
                pattern: "[".into(),
                case_sensitive: false,
            },
            Condition::NameRegex {
                pattern: "(".into(),
                case_sensitive: false,
            },
        ],
    );
    let error = BasicMatcher::compile(&config)
        .err()
        .ok_or("invalid configuration accepted")?;
    assert_eq!(error.message.key, "matcher.glob_invalid");
    assert_eq!(error.message.params["condition_index"], 0);
    Ok(())
}

// Catches serde defaults not reaching matching (particularly the false case_sensitive default).
#[test]
fn serialized_default_case_insensitivity_reaches_all_string_conditions() -> TestResult {
    for condition in [
        serde_json::json!({"type":"name_glob", "pattern":"É*.TXT"}),
        serde_json::json!({"type":"name_regex", "pattern":"é文"}),
        serde_json::json!({"type":"extension", "values":[".TXT"]}),
        serde_json::json!({"type":"path_glob", "pattern":"DOCS/É*.TXT"}),
    ] {
        assert!(check(serde_json::from_value(condition)?, "docs/É文.txt")?);
    }
    Ok(())
}

// Catches missing locale keys, wrong placeholders or accidental raw regex/glob diagnostic parameters.
#[test]
fn matcher_errors_have_bilingual_keys_and_identical_parameter_sets() -> TestResult {
    let en: serde_json::Value = serde_json::from_str(include_str!("../../../locales/en-US.json"))?;
    let zh: serde_json::Value = serde_json::from_str(include_str!("../../../locales/zh-CN.json"))?;
    for key in ["regex_invalid", "glob_invalid", "condition_unsupported"] {
        for locale in [&en, &zh] {
            let text = locale["matcher"][key]
                .as_str()
                .ok_or("missing locale key")?;
            let placeholders: std::collections::BTreeSet<_> = text
                .split('{')
                .skip(1)
                .filter_map(|part| part.split_once('}').map(|(key, _)| key))
                .collect();
            assert_eq!(
                placeholders,
                std::collections::BTreeSet::from(["condition_index", "condition_type"])
            );
        }
    }
    Ok(())
}

// Characterization: catches consulting children instead of the directory's own leaf and snapshot.
#[test]
fn directory_conditions_match_itself_and_matchers_reuse_fresh_snapshots() -> TestResult {
    let matcher = BasicMatcher::compile(&rule(
        TargetKind::Directory,
        FilterMode::All,
        vec![
            Condition::NameGlob {
                pattern: "*.txt".into(),
                case_sensitive: false,
            },
            Condition::Size {
                comparison: hajimi_core::Comparison::Equal,
                bytes: 42,
            },
        ],
    ))?;
    assert!(!matcher.matches(&candidate("folder", true)));
    assert!(!matcher.matches(&candidate("folder/child.txt", false)));
    assert!(matcher.matches(&candidate("folder.txt", true)));
    let mut changed = candidate("folder.txt", true);
    changed.size_bytes = 43;
    assert!(!matcher.matches(&changed));
    assert!(matcher.matches(&candidate("folder.txt", true)));
    Ok(())
}

// Characterization: catches accepting malformed glob syntax and leaking input/engine diagnostics.
#[test]
fn malformed_patterns_return_stable_messages_without_raw_input() -> TestResult {
    for pattern in ["[", "[]", "a***b", "a**/b", "a/**b"] {
        for condition in [
            Condition::NameGlob {
                pattern: pattern.into(),
                case_sensitive: true,
            },
            Condition::PathGlob {
                pattern: pattern.into(),
                case_sensitive: false,
            },
        ] {
            let error = check(condition, "any")
                .err()
                .ok_or("invalid glob accepted")?;
            assert_eq!(error.message.key, "matcher.glob_invalid");
            assert_eq!(error.message.params.len(), 2);
        }
    }
    for pattern in ["(", "[secret-pattern", r"(?=secret)", r"(a)\1"] {
        let error = check(
            Condition::NameRegex {
                pattern: pattern.into(),
                case_sensitive: false,
            },
            "any",
        )
        .err()
        .ok_or("invalid regex accepted")?;
        assert_eq!(error.message.key, "matcher.regex_invalid");
        assert!(!error.to_string().contains("secret"));
        assert_eq!(error.message.params.len(), 2);
    }
    Ok(())
}

// Characterization: catches implicit normalization/full casefolding and broken literal glob escapes.
#[test]
fn unicode_folding_and_glob_literals_have_documented_limits() -> TestResult {
    for (pattern, path, expected) in [
        ("[*].txt", "*.txt", true),
        ("[?].txt", "?.txt", true),
        ("{a,b}", "{a,b}", true),
        ("é", "e\u{301}", false),
        ("straße", "STRASSE", false),
        ("", "", true),
        ("", "a", false),
    ] {
        assert_eq!(
            check(
                Condition::NameGlob {
                    pattern: pattern.into(),
                    case_sensitive: false
                },
                path
            )?,
            expected
        );
    }
    Ok(())
}

// Catches regressions in classic DropIt ';' multi-wildcards, '/' exclusions, and invalid tokens.
#[test]
fn name_glob_supports_semicolon_multi_wildcards_and_slash_exclusions() -> TestResult {
    for (pattern, path, sensitive, expected) in [
        (
            "*.jpg; *.png; /thumb_*",
            "C:\\Pics\\holiday.JPG",
            false,
            true,
        ),
        ("*.jpg; *.png; /thumb_*", "C:\\Pics\\icon.png", false, true),
        (
            "*.jpg; *.png; /thumb_*",
            "C:\\Pics\\thumb_01.jpg",
            false,
            false,
        ),
        (
            "*.jpg; *.png; /thumb_*",
            "C:\\Pics\\THUMB_01.JPG",
            false,
            false,
        ),
        (
            "*.jpg; *.png; /thumb_*",
            "C:\\Pics\\THUMB_01.jpg",
            true,
            true,
        ),
        (
            "*.jpg; *.png; /thumb_*",
            "C:\\Pics\\notes.pdf",
            false,
            false,
        ),
        ("/*.tmp", "C:\\Work\\report.docx", false, true),
        ("/*.tmp", "C:\\Work\\draft.TMP", false, false),
        ("/*.tmp; /*.bak", "C:\\Work\\draft.bak", false, false),
        ("/*.tmp; /*.bak", "C:\\Work\\draft.txt", false, true),
        (
            "É*.txt; 报告*.pdf; /报告_草稿*",
            "docs/É文.TXT",
            false,
            true,
        ),
        (
            "É*.txt; 报告*.pdf; /报告_草稿*",
            "docs/报告_终稿.pdf",
            false,
            true,
        ),
        (
            "É*.txt; 报告*.pdf; /报告_草稿*",
            "docs/报告_草稿1.pdf",
            false,
            false,
        ),
    ] {
        assert_eq!(
            check(
                Condition::NameGlob {
                    pattern: pattern.into(),
                    case_sensitive: sensitive
                },
                path
            )?,
            expected,
            "{pattern}: {path}"
        );
    }

    for bad in [
        " ",
        ";",
        "*.jpg;",
        ";*.jpg",
        "*.jpg; ; *.png",
        "/",
        "*.jpg; /",
        "*.jpg; /[",
    ] {
        let error = check(
            Condition::NameGlob {
                pattern: bad.into(),
                case_sensitive: false,
            },
            "photo.jpg",
        )
        .err()
        .ok_or("invalid multi-glob accepted")?;
        assert_eq!(error.message.key, "matcher.glob_invalid", "{bad}");
        assert_eq!(error.message.params["condition_type"], "name_glob");
    }

    // PathGlob stays strictly lexical and does not treat leading '/' as exclusion.
    assert!(check(
        Condition::PathGlob {
            pattern: "/var/log/*.log".into(),
            case_sensitive: true,
        },
        "/var/log/app.log",
    )?);
    assert!(!check(
        Condition::PathGlob {
            pattern: "/var/log/*.log".into(),
            case_sensitive: true,
        },
        "/etc/hosts",
    )?);
    Ok(())
}

#[test]
fn overlapping_star_glob_runs_in_linear_time_without_backtracking() -> TestResult {
    let pattern = format!("{}*b", "*a".repeat(18));
    let input = "a".repeat(40);
    let name_matcher = BasicMatcher::compile(&rule(
        TargetKind::File,
        FilterMode::All,
        vec![Condition::NameGlob {
            pattern: pattern.clone(),
            case_sensitive: true,
        }],
    ))?;
    let path_matcher = BasicMatcher::compile(&rule(
        TargetKind::File,
        FilterMode::All,
        vec![Condition::PathGlob {
            pattern,
            case_sensitive: true,
        }],
    ))?;
    let cand = candidate(&input, false);
    let start = std::time::Instant::now();
    assert!(!name_matcher.matches(&cand));
    assert!(!path_matcher.matches(&cand));
    assert!(
        start.elapsed() < std::time::Duration::from_millis(50),
        "linear-time glob took {:?}",
        start.elapsed()
    );
    Ok(())
}
