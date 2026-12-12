use hajimi_core::{
    matcher::{Candidate, Evaluator, LazyFileContext, RuleMatch},
    Condition, FilterMode, Profile, Rule, TargetKind,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
static NEXT: AtomicU64 = AtomicU64::new(0);
const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

struct Fixture(PathBuf);
impl Fixture {
    fn new(bytes: &[u8]) -> Result<Self, std::io::Error> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/s1-06-tests")
            .join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root)?;
        let fixture = Self(root.join("input"));
        fs::write(&fixture.0, bytes)?;
        Ok(fixture)
    }
    fn path(&self) -> Result<&str, Box<dyn std::error::Error>> {
        self.0
            .to_str()
            .ok_or_else(|| "UTF-8 fixture path required".into())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(root) = self.0.parent() {
            let _ = fs::remove_dir_all(root);
        }
    }
}
fn candidate(path: &str) -> Candidate<'_> {
    Candidate {
        path,
        is_dir: false,
        size_bytes: 3,
        created: None,
        modified: None,
        accessed: None,
        read_only: None,
        hidden: None,
    }
}
fn rule(mode: FilterMode, conditions: Vec<Condition>) -> Rule {
    Rule {
        id: "private-rule-id".into(),
        name: "private-rule-name".into(),
        enabled: true,
        target_kind: TargetKind::Both,
        filter_mode: mode,
        conditions,
        actions: vec![],
        continue_matching: false,
    }
}
fn profile(rules: Vec<Rule>) -> Profile {
    let mut result = Profile::new("private-profile", "private-profile");
    result.rules = rules;
    result
}
fn name(pattern: &str) -> Condition {
    Condition::NameGlob {
        pattern: pattern.into(),
        case_sensitive: true,
    }
}
fn text(value: &str) -> Condition {
    Condition::TextContains {
        value: value.into(),
        case_sensitive: true,
    }
}
fn hash() -> Condition {
    Condition::HashSha256 { value: ABC.into() }
}
fn hits(
    profile: &Profile,
    context: &LazyFileContext<'_>,
) -> Result<Vec<RuleMatch>, hajimi_core::CoreError> {
    let evaluator = Evaluator::compile(profile)?;
    let mut evaluation = evaluator.start();
    let mut result = Vec::new();
    while let Some(hit) = evaluation.next_match(context) {
        result.push(hit);
    }
    Ok(result)
}

// Catches sorting by ids/names, continuing by default, or stopping at a non-match.
#[test]
fn source_order_first_hit_stops_and_new_session_restarts() -> TestResult {
    let mut first = rule(FilterMode::All, vec![name("never")]);
    first.id = "z".into();
    let mut second = rule(FilterMode::All, vec![]);
    second.id = "z".into();
    let mut third = second.clone();
    third.id = "a".into();
    let profile = profile(vec![first, second, third]);
    let context = LazyFileContext::new(candidate("input"), 100);
    let evaluator = Evaluator::compile(&profile)?;
    for _ in 0..2 {
        let mut run = evaluator.start();
        assert_eq!(run.next_match(&context).map(|hit| hit.rule_index), Some(1));
        assert!(run.next_match(&context).is_none());
        assert!(run.next_match(&context).is_none());
    }
    Ok(())
}

#[test]
fn explicit_continue_reaches_later_rules_until_next_stopping_hit() -> TestResult {
    let mut continuing = rule(FilterMode::All, vec![]);
    continuing.continue_matching = true;
    let profile = profile(vec![
        continuing.clone(),
        rule(FilterMode::Any, vec![]),
        continuing,
        rule(FilterMode::All, vec![]),
        rule(FilterMode::All, vec![]),
    ]);
    let context = LazyFileContext::new(candidate("input"), 100);
    assert_eq!(
        hits(&profile, &context)?
            .iter()
            .map(|h| h.rule_index)
            .collect::<Vec<_>>(),
        vec![0, 2, 3]
    );
    Ok(())
}

#[test]
fn disabled_invalid_conditions_are_not_compiled_and_indices_remain_original() -> TestResult {
    let mut disabled = rule(
        FilterMode::All,
        vec![Condition::NameRegex {
            pattern: "[private".into(),
            case_sensitive: true,
        }],
    );
    disabled.enabled = false;
    let profile = profile(vec![disabled, rule(FilterMode::All, vec![])]);
    let context = LazyFileContext::new(candidate("input"), 100);
    assert_eq!(hits(&profile, &context)?[0].rule_index, 1);
    Ok(())
}

// Catches validation deferred until after a hit/target check or validating only first condition.
#[test]
fn every_enabled_rule_is_validated_before_matching_with_redacted_indexed_errors() -> TestResult {
    for (invalid, key, kind) in [
        (
            Condition::NameRegex {
                pattern: "[private".into(),
                case_sensitive: true,
            },
            "matcher.regex_invalid",
            "name_regex",
        ),
        (
            Condition::NameGlob {
                pattern: "[private".into(),
                case_sensitive: true,
            },
            "matcher.glob_invalid",
            "name_glob",
        ),
        (
            Condition::HashSha256 {
                value: "private-hash".into(),
            },
            "matcher.hash_invalid",
            "hash_sha256",
        ),
        (
            Condition::Exif {
                tag: "private-tag".into(),
                value: "private-value".into(),
            },
            "matcher.exif_tag_invalid",
            "exif",
        ),
    ] {
        let mut invalid_rule = rule(FilterMode::Any, vec![name("*"), invalid]);
        invalid_rule.target_kind = TargetKind::Directory;
        let profile = profile(vec![rule(FilterMode::All, vec![]), invalid_rule]);
        let error = Evaluator::compile(&profile)
            .err()
            .ok_or("invalid enabled rule was accepted")?;
        assert_eq!(error.message.key, "evaluator.rule_invalid");
        assert_eq!(
            serde_json::to_value(&error.message.params)?,
            json!({
                "rule_index": 1, "condition_index": 1, "condition_type": kind, "error_key": key
            })
        );
        assert!(!error.to_string().contains("private"));
    }
    Ok(())
}

#[test]
fn empty_profiles_disabled_profiles_empty_modes_and_targets_preserve_identities() -> TestResult {
    let context = LazyFileContext::new(candidate("input"), 100);
    assert!(hits(&profile(vec![]), &context)?.is_empty());
    let mut disabled = rule(FilterMode::All, vec![]);
    disabled.enabled = false;
    assert!(hits(&profile(vec![disabled]), &context)?.is_empty());
    for (mode, key, expected) in [
        (FilterMode::All, "evaluator.all_matched", true),
        (FilterMode::Any, "evaluator.any_matched", false),
        (FilterMode::None, "evaluator.none_matched", true),
    ] {
        let profile = profile(vec![rule(mode, vec![])]);
        let result = hits(&profile, &context)?;
        assert_eq!(!result.is_empty(), expected);
        if expected {
            assert_eq!(result[0].reason.key, key);
            assert_eq!(result[0].reason.params["condition_count"], 0);
        }
        for target in [TargetKind::File, TargetKind::Directory, TargetKind::Both] {
            let mut r = rule(mode, vec![]);
            r.target_kind = target;
            let p = self::profile(vec![r]);
            let mut c = candidate("input");
            c.is_dir = true;
            assert_eq!(
                !hits(&p, &LazyFileContext::new(c, 100))?.is_empty(),
                expected && target != TargetKind::File
            );
        }
    }
    Ok(())
}

#[test]
fn reasons_distinguish_all_none_and_only_actual_any_witness() -> TestResult {
    let context = LazyFileContext::new(candidate("input"), 100);
    for (mode, conditions, key, params) in [
        (
            FilterMode::All,
            vec![name("input"), name("*")],
            "evaluator.all_matched",
            json!({"condition_count": 2}),
        ),
        (
            FilterMode::None,
            vec![name("absent"), name("never")],
            "evaluator.none_matched",
            json!({"condition_count": 2}),
        ),
        (
            FilterMode::Any,
            vec![text("private-needle"), name("input"), hash()],
            "evaluator.any_matched",
            json!({"condition_index": 1}),
        ),
    ] {
        let p = profile(vec![rule(mode, conditions)]);
        let result = hits(&p, &context)?;
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].reason.key, key);
        assert_eq!(serde_json::to_value(&result[0].reason.params)?, params);
        let encoded = format!("{:?}", result);
        for secret in ["private", "input", ABC] {
            assert!(!encoded.contains(secret));
        }
    }
    Ok(())
}

#[test]
fn unavailable_metadata_is_never_inverted_into_a_hit() -> TestResult {
    let context = LazyFileContext::new(candidate("target/s1-06-missing"), 100);
    for mode in [FilterMode::All, FilterMode::Any, FilterMode::None] {
        for conditions in [
            vec![hash()],
            vec![text("private")],
            vec![Condition::Exif {
                tag: "Make".into(),
                value: "private".into(),
            }],
        ] {
            assert!(hits(&profile(vec![rule(mode, conditions)]), &context)?.is_empty());
        }
    }
    Ok(())
}

// Caller can finish one rule's multi-action path derivation before matching any later rule.
#[test]
fn continuation_matches_new_current_path_not_a_precomputed_original_queue() -> TestResult {
    let mut first = rule(FilterMode::All, vec![name("original.txt")]);
    first.continue_matching = true;
    let p = profile(vec![
        first,
        rule(FilterMode::All, vec![name("original.txt")]),
        rule(FilterMode::All, vec![name("renamed.pdf")]),
    ]);
    let evaluator = Evaluator::compile(&p)?;
    let mut run = evaluator.start();
    let original = LazyFileContext::new(candidate("original.txt"), 100);
    assert_eq!(run.next_match(&original).map(|hit| hit.rule_index), Some(0));
    let current = LazyFileContext::new(candidate("renamed.pdf"), 100);
    assert_eq!(run.next_match(&current).map(|hit| hit.rule_index), Some(2));
    assert!(run.next_match(&original).is_none());
    Ok(())
}

#[test]
fn stopped_disabled_and_short_circuited_conditions_do_not_read_content() -> TestResult {
    let file = Fixture::new(b"abc")?;
    fs::remove_file(&file.0)?;
    let context = LazyFileContext::new(candidate(file.path()?), 100);
    let mut disabled = rule(
        FilterMode::All,
        vec![
            text("private"),
            hash(),
            Condition::Exif {
                tag: "Make".into(),
                value: "private".into(),
            },
        ],
    );
    disabled.enabled = false;
    let p = profile(vec![
        disabled,
        rule(
            FilterMode::Any,
            vec![
                name("input"),
                hash(),
                text("private"),
                Condition::Exif {
                    tag: "Make".into(),
                    value: "private".into(),
                },
            ],
        ),
        rule(FilterMode::All, vec![hash(), text("private")]),
    ]);
    assert_eq!(hits(&p, &context)?[0].rule_index, 1);
    fs::write(&file.0, b"abc")?;
    assert_eq!(context.sha256(), Some(ABC));
    assert_eq!(context.text(), Some("abc"));
    let mut tiff = b"II\x2a\0\x08\0\0\0\x01\0\x0f\x01\x02\0\x06\0\0\0\x1a\0\0\0\0\0\0\0".to_vec();
    tiff.extend_from_slice(b"Canon\0");
    fs::write(&file.0, tiff)?;
    assert_eq!(context.exif_value("Make").as_deref(), Some("Canon"));
    Ok(())
}

#[test]
fn repeated_rules_share_context_cache_and_new_context_refreshes_content() -> TestResult {
    let file = Fixture::new(b"abc")?;
    let context = LazyFileContext::new(candidate(file.path()?), 100);
    let mut first = rule(FilterMode::All, vec![text("abc"), hash()]);
    first.continue_matching = true;
    let p = profile(vec![
        first,
        rule(FilterMode::All, vec![text("abc"), hash()]),
    ]);
    let evaluator = Evaluator::compile(&p)?;
    let mut run = evaluator.start();
    assert_eq!(run.next_match(&context).map(|hit| hit.rule_index), Some(0));
    fs::write(&file.0, b"changed")?;
    assert_eq!(run.next_match(&context).map(|hit| hit.rule_index), Some(1));
    assert!(hits(&p, &LazyFileContext::new(candidate(file.path()?), 100))?.is_empty());
    Ok(())
}

#[test]
fn text_limit_and_bad_exif_still_fail_closed_in_pipeline() -> TestResult {
    let file = Fixture::new(b"abc")?;
    let context = LazyFileContext::new(candidate(file.path()?), 2);
    for mode in [FilterMode::All, FilterMode::None] {
        assert!(hits(&profile(vec![rule(mode, vec![text("abc")])]), &context)?.is_empty());
        assert!(hits(
            &profile(vec![rule(
                mode,
                vec![Condition::Exif {
                    tag: "Make".into(),
                    value: "Canon".into()
                }]
            )]),
            &context
        )?
        .is_empty());
    }
    Ok(())
}

fn lookup<'a>(locale: &'a Value, key: &str) -> Result<&'a str, Box<dyn std::error::Error>> {
    key.split('.')
        .fold(locale, |value, part| &value[part])
        .as_str()
        .ok_or_else(|| format!("missing localized key: {key}").into())
}
fn placeholders(text: &str) -> Vec<&str> {
    let mut result: Vec<_> = text
        .split('{')
        .skip(1)
        .filter_map(|tail| tail.split('}').next())
        .collect();
    result.sort_unstable();
    result.dedup();
    result
}
#[test]
fn emitted_reason_and_error_keys_have_exact_bilingual_parameters() -> TestResult {
    let en: Value = serde_json::from_str(include_str!("../../../locales/en-US.json"))?;
    let zh: Value = serde_json::from_str(include_str!("../../../locales/zh-CN.json"))?;
    let context = LazyFileContext::new(candidate("input"), 100);
    let mut messages = Vec::new();
    for mode in [FilterMode::All, FilterMode::Any, FilterMode::None] {
        let condition = if mode == FilterMode::None {
            name("absent")
        } else {
            name("input")
        };
        messages.push(
            hits(&profile(vec![rule(mode, vec![condition])]), &context)?
                .remove(0)
                .reason,
        );
    }
    let p = profile(vec![rule(
        FilterMode::All,
        vec![Condition::HashSha256 {
            value: "invalid".into(),
        }],
    )]);
    messages.push(
        Evaluator::compile(&p)
            .err()
            .ok_or("invalid config was accepted")?
            .message,
    );
    for message in messages {
        let keys: Vec<_> = message.params.keys().map(String::as_str).collect();
        assert_eq!(placeholders(lookup(&en, &message.key)?), keys);
        assert_eq!(placeholders(lookup(&zh, &message.key)?), keys);
    }
    Ok(())
}

// Characterization after first GREEN: exercise redaction with real successful metadata IO.
#[test]
fn successful_content_hash_and_exif_reasons_never_include_sensitive_values() -> TestResult {
    let file = Fixture::new(b"abc")?;
    let p = profile(vec![rule(FilterMode::All, vec![text("abc"), hash()])]);
    let result = hits(&p, &LazyFileContext::new(candidate(file.path()?), 100))?;
    assert_eq!(
        serde_json::to_value(&result[0].reason)?,
        json!({
            "key": "evaluator.all_matched", "params": {"condition_count": 2}
        })
    );
    let mut tiff = b"II\x2a\0\x08\0\0\0\x01\0\x0f\x01\x02\0\x06\0\0\0\x1a\0\0\0\0\0\0\0".to_vec();
    tiff.extend_from_slice(b"Canon\0");
    fs::write(&file.0, tiff)?;
    let p = profile(vec![rule(
        FilterMode::Any,
        vec![
            Condition::Exif {
                tag: "Make".into(),
                value: "Canon".into(),
            },
            hash(),
        ],
    )]);
    let result = hits(&p, &LazyFileContext::new(candidate(file.path()?), 100))?;
    assert_eq!(
        serde_json::to_value(&result[0].reason)?,
        json!({
            "key": "evaluator.any_matched", "params": {"condition_index": 0}
        })
    );
    Ok(())
}

// Characterization: compiled config and failed IO caches remain snapshots, not live monitors.
#[test]
fn configuration_and_failed_observations_require_explicit_refresh() -> TestResult {
    let file = Fixture::new(b"abc")?;
    fs::remove_file(&file.0)?;
    let context = LazyFileContext::new(candidate(file.path()?), 100);
    let mut p = profile(vec![rule(FilterMode::All, vec![hash()])]);
    let evaluator = Evaluator::compile(&p)?;
    assert!(evaluator.start().next_match(&context).is_none());
    fs::write(&file.0, b"abc")?;
    p.rules[0].enabled = false;
    assert!(evaluator.start().next_match(&context).is_none());
    let fresh = LazyFileContext::new(candidate(file.path()?), 100);
    assert!(evaluator.start().next_match(&fresh).is_some());
    assert!(Evaluator::compile(&p)?.start().next_match(&fresh).is_none());
    Ok(())
}
