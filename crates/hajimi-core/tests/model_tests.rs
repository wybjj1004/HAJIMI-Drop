use hajimi_core::{
    ActionSpec, ArchiveFormat, Condition, ConflictPolicy, ContinueWith, CoreError, FilterMode,
    LocalizedMessage, MonitorMode, OnError, Profile, Rule, TargetKind,
};
use serde_json::{json, Value};
use std::error::Error;

type TestResult = Result<(), Box<dyn Error>>;

fn profile_json() -> Value {
    json!({"schema_version": 1, "id": "p1", "name": "整理", "rules": [{
        "id": "r1", "name": "文档", "actions": [{"type": "ignore"}]
    }]})
}

// Catches lost fields, action reordering, or incorrectly defaulted destructive options.
#[test]
fn profile_roundtrip_preserves_all_m1_actions_and_explicit_options() -> TestResult {
    let mut input = profile_json();
    input["rules"][0]["actions"] = json!([
        {"type":"move", "destination":"out/{filename}", "conflict_policy":"skip"},
        {"type":"copy", "destination":"backup/{filename}", "continue_with":"copy", "on_error":"skip"},
        {"type":"rename", "template":"{name}-1.{ext}", "conflict_policy":"overwrite"},
        {"type":"delete", "permanent":true},
        {"type":"ignore"},
        {"type":"compress", "destination":"out.zip", "format":"zip", "conflict_policy":"trash_existing"},
        {"type":"extract", "destination":"unpacked"}
    ]);
    input["rules"][0]["continue_matching"] = json!(true);
    let profile = Profile::from_json(&input.to_string())?;
    assert_eq!(profile.schema_version(), 1);
    assert_eq!(profile.name, "整理");
    assert!(profile.rules[0].continue_matching);
    assert_eq!(profile.rules[0].actions.len(), 7);
    assert!(matches!(
        profile.rules[0].actions[1],
        ActionSpec::Copy {
            continue_with: ContinueWith::Copy,
            on_error: OnError::Skip,
            ..
        }
    ));
    assert!(matches!(
        profile.rules[0].actions[3],
        ActionSpec::Delete {
            permanent: true,
            ..
        }
    ));
    let output = profile.to_json()?;
    assert_eq!(Profile::from_json(&output)?, profile);
    assert_eq!(serde_json::from_str::<Profile>(&output)?, profile);
    Ok(())
}

// Catches missing version accepted as v1 at either JSON or direct serde boundary.
#[test]
fn missing_schema_version_is_rejected() {
    let mut input = profile_json();
    input
        .as_object_mut()
        .map(|map| map.remove("schema_version"));
    let error = Profile::from_json(&input.to_string()).err();
    assert_eq!(
        error.map(|e| e.message.key),
        Some("profile.schema_version_missing".into())
    );
    assert!(serde_json::from_value::<Profile>(input).is_err());
}

// Catches version downgrades, coercions, null, overflow, and incompatible future schemas.
#[test]
fn incompatible_schema_versions_are_rejected() -> TestResult {
    for version in [
        json!(0),
        json!(2),
        json!(-1),
        json!(1.0),
        json!("1"),
        Value::Null,
        json!(4294967296_u64),
        json!(true),
    ] {
        let mut input = profile_json();
        input["schema_version"] = version.clone();
        let error = Profile::from_json(&input.to_string())
            .err()
            .ok_or("version accepted")?;
        assert_eq!(error.message.key, "profile.schema_version_unsupported");
        assert_eq!(error.message.params["expected"], json!(1));
        assert_eq!(error.message.params["actual"], version);
        assert!(serde_json::from_value::<Profile>(input).is_err());
    }
    Ok(())
}

#[test]
fn constructor_only_produces_current_schema() -> TestResult {
    let profile = Profile::new("p1", "配置");
    assert_eq!(serde_json::to_value(&profile)?["schema_version"], json!(1));
    assert_eq!(Profile::from_json(&profile.to_json()?)?, profile);
    Ok(())
}

// Catches unsafe defaults or broadening file-only rules when fields are absent.
#[test]
fn absent_rule_options_are_safe_and_serialized_explicitly() -> TestResult {
    let profile = Profile::from_json(&profile_json().to_string())?;
    let rule: &Rule = &profile.rules[0];
    assert!(rule.enabled);
    assert!(!rule.continue_matching);
    assert_eq!(rule.target_kind, TargetKind::File);
    assert_eq!(rule.filter_mode, FilterMode::All);
    assert!(rule.conditions.is_empty());
    let output = serde_json::to_value(rule)?;
    assert_eq!(output["continue_matching"], json!(false));
    Ok(())
}

#[test]
fn absent_action_options_default_to_non_destructive_policies() -> TestResult {
    for action in [
        json!({"type":"move", "destination":"out"}),
        json!({"type":"copy", "destination":"out"}),
        json!({"type":"rename", "template":"{name}"}),
        json!({"type":"delete"}),
        json!({"type":"ignore"}),
        json!({"type":"compress", "destination":"out.zip", "format":"zip"}),
        json!({"type":"extract", "destination":"out"}),
    ] {
        let spec: ActionSpec = serde_json::from_value(action)?;
        spec.ensure_supported()?;
        let wire = serde_json::to_value(spec)?;
        assert_eq!(wire["on_error"], json!("stop"));
        if wire.get("conflict_policy").is_some() {
            assert_eq!(wire["conflict_policy"], json!("rename_new"));
        }
        if wire["type"] == "copy" {
            assert_eq!(wire["continue_with"], json!("original"));
        }
        if wire["type"] == "delete" {
            assert_eq!(wire["permanent"], json!(false));
        }
    }
    assert_eq!(ConflictPolicy::default(), ConflictPolicy::RenameNew);
    assert_eq!(ContinueWith::default(), ContinueWith::Original);
    assert_eq!(OnError::default(), OnError::Stop);
    Ok(())
}

// Catches silent dropping of future fields and unsupported actions treated as executable Ignore.
#[test]
fn unknown_action_is_losslessly_preserved_but_rejected_for_execution() -> TestResult {
    let raw = json!({"type":"upload_v2", "on_error":"skip", "endpoint":{"host":"example.invalid"},
        "options":[true, null, 7], "permanent":true});
    let action: ActionSpec = serde_json::from_value(raw.clone())?;
    assert!(matches!(action, ActionSpec::Unknown(_)));
    let error = action
        .ensure_supported()
        .err()
        .ok_or("unknown action accepted")?;
    assert_eq!(error.message.key, "action.unsupported");
    assert_eq!(error.message.params["action_type"], json!("upload_v2"));
    assert_eq!(serde_json::to_value(&action)?, raw);
    let mut input = profile_json();
    input["rules"][0]["actions"] = json!([raw]);
    let profile = Profile::from_json(&input.to_string())?;
    assert_eq!(Profile::from_json(&profile.to_json()?)?, profile);
    assert!(profile.rules[0].actions[0].ensure_supported().is_err());
    Ok(())
}

// Catches malformed known actions falling back to opaque unknown, or ignored safety typos.
#[test]
fn malformed_known_actions_never_fall_back_to_unknown() {
    for raw in [
        json!({"type":"move"}),
        json!({"type":"copy", "destination":"out", "continue_with":"typo"}),
        json!({"type":"delete", "permanent":"false"}),
        json!({"type":"delete", "permanant":true}),
        json!({"type":"ignore", "on_error":"oops"}),
        json!({"type":"compress", "destination":"out", "format":"rar"}),
        json!({"destination":"out"}),
        json!({"type":null}),
        json!([]),
        json!("ignore"),
    ] {
        assert!(serde_json::from_value::<ActionSpec>(raw).is_err());
    }
}

#[test]
fn condition_contract_covers_future_matcher_inputs_without_evaluation() -> TestResult {
    let conditions = json!([
        {"type":"name_glob", "pattern":"*.txt"},
        {"type":"name_regex", "pattern":"^report", "case_sensitive":true},
        {"type":"extension", "values":["txt", "md"]},
        {"type":"path_glob", "pattern":"inbox/**"},
        {"type":"size", "comparison":"greater_or_equal", "bytes":1024},
        {"type":"date", "field":"modified", "comparison":"less", "unix_seconds":-1},
        {"type":"attribute", "attribute":"read_only", "value":true},
        {"type":"attribute", "attribute":"hidden", "value":false},
        {"type":"hash_sha256", "value":"abc"},
        {"type":"text_contains", "value":"invoice", "case_sensitive":false},
        {"type":"exif", "tag":"Make", "value":"Camera"}
    ]);
    let decoded: Vec<Condition> = serde_json::from_value(conditions)?;
    assert_eq!(decoded.len(), 11);
    assert_eq!(
        serde_json::from_str::<Vec<Condition>>(&serde_json::to_string(&decoded)?)?,
        decoded
    );
    let mut input = profile_json();
    input["rules"][0]["conditions"] = serde_json::to_value(decoded)?;
    let profile = Profile::from_json(&input.to_string())?;
    assert_eq!(Profile::from_json(&profile.to_json()?)?, profile);
    Ok(())
}

#[test]
fn enum_values_roundtrip_and_unknown_values_fail_closed() -> TestResult {
    for kind in [TargetKind::File, TargetKind::Directory, TargetKind::Both] {
        assert_eq!(
            serde_json::from_value::<TargetKind>(serde_json::to_value(kind)?)?,
            kind
        );
    }
    for mode in [FilterMode::All, FilterMode::Any, FilterMode::None] {
        assert_eq!(
            serde_json::from_value::<FilterMode>(serde_json::to_value(mode)?)?,
            mode
        );
    }
    for mode in [MonitorMode::Auto, MonitorMode::Review, MonitorMode::Paused] {
        assert_eq!(
            serde_json::from_value::<MonitorMode>(serde_json::to_value(mode)?)?,
            mode
        );
    }
    for format in [
        ArchiveFormat::Zip,
        ArchiveFormat::SevenZip,
        ArchiveFormat::TarGz,
    ] {
        assert_eq!(
            serde_json::from_value::<ArchiveFormat>(serde_json::to_value(format)?)?,
            format
        );
    }
    assert!(serde_json::from_value::<TargetKind>(json!("unknown")).is_err());
    assert!(serde_json::from_value::<FilterMode>(json!("unknown")).is_err());
    assert!(serde_json::from_value::<MonitorMode>(json!("unknown")).is_err());
    Ok(())
}

// Catches raw serde prose, source snippets, or field contents leaking into user messages.
#[test]
fn json_boundary_errors_are_structured_without_raw_serde_messages() -> TestResult {
    for input in [
        "{",
        "null",
        "[]",
        "{\"schema_version\":1}",
        "{\"schema_version\":1,\"id\":\"p\",\"name\":\"private-name\",\"rules\":false}",
    ] {
        let error = Profile::from_json(input)
            .err()
            .ok_or("invalid JSON accepted")?;
        assert_eq!(error.message.key, "profile.json_invalid");
        let message: LocalizedMessage = serde_json::from_str(&error.to_string())?;
        assert_eq!(message, error.message);
        assert!(!error.to_string().contains("private-name"));
        assert!(!error.to_string().contains("expected"));
    }
    let raw_error = serde_json::from_str::<Value>("{")
        .err()
        .ok_or("invalid JSON accepted")?;
    let error = CoreError::from(raw_error);
    assert_eq!(error.message.key, "profile.json_invalid");
    Ok(())
}

#[test]
fn invalid_profile_and_rule_fields_are_not_silently_ignored() {
    let mut input = profile_json();
    input["rules"][0]["continue_matchng"] = json!(true);
    assert!(Profile::from_json(&input.to_string()).is_err());
    let mut input = profile_json();
    input["rules"][0]["actions"] = json!([{"type":"delete", "on_error":null}]);
    assert!(Profile::from_json(&input.to_string()).is_err());
    let mut input = profile_json();
    input["unexpected"] = json!(true);
    assert!(Profile::from_json(&input.to_string()).is_err());
}

#[test]
fn localized_message_roundtrip_retains_typed_parameters() -> TestResult {
    let mut message = LocalizedMessage::new("action.unsupported");
    message.params.insert("action_type".into(), json!("future"));
    message.params.insert("count".into(), json!(2));
    assert_eq!(
        serde_json::from_str::<LocalizedMessage>(&serde_json::to_string(&message)?)?,
        message
    );
    Ok(())
}

#[test]
fn both_builtin_locales_cover_emitted_keys_and_parameters() -> TestResult {
    let en: Value = serde_json::from_str(include_str!("../../../locales/en-US.json"))?;
    let zh: Value = serde_json::from_str(include_str!("../../../locales/zh-CN.json"))?;
    for locale in [&en, &zh] {
        for (pointer, placeholders) in [
            ("/profile/schema_version_missing", vec![]),
            (
                "/profile/schema_version_unsupported",
                vec!["{expected}", "{actual}"],
            ),
            (
                "/profile/json_invalid",
                vec!["{category}", "{line}", "{column}"],
            ),
            ("/action/unsupported", vec!["{action_type}"]),
        ] {
            let text = locale
                .pointer(pointer)
                .and_then(Value::as_str)
                .ok_or("missing locale key")?;
            for placeholder in placeholders {
                assert!(text.contains(placeholder));
            }
        }
    }
    Ok(())
}

// Catches duplicate version fields hiding an incompatible schema at the trusted JSON entry.
#[test]
fn duplicate_profile_versions_are_rejected_at_both_boundaries() {
    for input in [
        r#"{"schema_version":2,"schema_version":1,"id":"p","name":"p","rules":[]}"#,
        r#"{"schema_version":1,"schema_version":2,"id":"p","name":"p","rules":[]}"#,
        r#"{"schema_version":1,"schema_version":1,"id":"p","name":"p","rules":[]}"#,
    ] {
        assert!(Profile::from_json(input).is_err());
        assert!(serde_json::from_str::<Profile>(input).is_err());
    }
}

#[test]
fn duplicate_action_fields_cannot_override_safety_options() {
    for raw in [
        r#"{"type":"ignore","type":"delete"}"#,
        r#"{"type":"delete","permanent":false,"permanent":true}"#,
        r#"{"type":"future","options":false,"options":true}"#,
    ] {
        assert!(serde_json::from_str::<ActionSpec>(raw).is_err());
        let input = format!(
            r#"{{"schema_version":1,"id":"p","name":"p","rules":[{{"id":"r","name":"r","actions":[{raw}]}}]}}"#
        );
        assert!(Profile::from_json(&input).is_err());
    }
}

#[test]
fn enabled_rule_validation_checks_templates_and_keeps_disabled_opaque_actions() -> TestResult {
    use hajimi_core::planner::Planner;
    let mut input = profile_json();
    input["rules"][0]["actions"] = json!([{"type":"rename","template":"{oops}"}]);
    let profile = Profile::from_json(&input.to_string())?;
    assert_eq!(
        Planner::validate_profile(&profile)
            .err()
            .map(|e| e.message.key),
        Some("template.placeholder_unknown".into())
    );
    input["rules"][0]["actions"] = json!([{"type":"move","destination":"relative"}]);
    assert!(Planner::validate_profile(&Profile::from_json(&input.to_string())?).is_err());
    input["rules"][0]["enabled"] = json!(false);
    input["rules"][0]["actions"] = json!([{"type":"future","raw":[1,2]}]);
    Planner::validate_profile(&Profile::from_json(&input.to_string())?)?;
    Ok(())
}
