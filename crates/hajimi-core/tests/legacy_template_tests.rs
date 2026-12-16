use hajimi_core::{
    convert_legacy_template, LocalizedMessage, Template, TemplateContext, TemplateMode,
};
use serde_json::{json, Value};
use std::error::Error;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn common_file_tags_preserve_stem_extension_and_parent_leaf_semantics() -> TestResult {
    for (old, new, value) in [
        ("%FileName%", "{name}", "report.final"),
        ("%FileNameExt%", "{filename}", "report.final.txt"),
        ("%FileExt%", "{ext}", "txt"),
        ("%ParentDirName%", "{parent}", "资料"),
    ] {
        let converted = convert_legacy_template(old);
        assert_eq!(converted.value, new);
        assert!(converted.warnings.is_empty());
        let expanded = Template::parse(&converted.value)?.expand(
            &TemplateContext {
                filename: "report.final.txt",
                parent: Some("资料"),
                ..Default::default()
            },
            TemplateMode::Rename,
        )?;
        assert_eq!(expanded.value, value);
    }
    Ok(())
}

#[test]
fn documented_numeric_dates_map_all_supported_current_created_modified_fields() -> TestResult {
    let date = chrono::NaiveDate::from_ymd_opt(2024, 2, 9)
        .and_then(|d| d.and_hms_opt(15, 4, 7))
        .ok_or("invalid fixture date")?;
    for (prefix, suffix, field) in [
        ("Current", "", "date"),
        ("", "Created", "created"),
        ("", "Modified", "modified"),
    ] {
        for (part, format, expected) in [
            ("Date", "YYYY-MM-DD", "2024-02-09"),
            ("Year", "YYYY", "2024"),
            ("Month", "MM", "02"),
            ("Day", "DD", "09"),
            ("Time", "HH.mm", "15.04"),
            ("Hour", "HH", "15"),
            ("Minute", "mm", "04"),
            ("Second", "ss", "07"),
        ] {
            let converted = convert_legacy_template(&format!("%{prefix}{part}{suffix}%"));
            assert_eq!(converted.value, format!("{{{field}:{format}}}"));
            assert!(converted.warnings.is_empty());
            let result = Template::parse(&converted.value)?.expand(
                &TemplateContext {
                    date: Some(date),
                    created: Some(date),
                    modified: Some(date),
                    ..Default::default()
                },
                TemplateMode::Rename,
            )?;
            assert_eq!(result.value, expected);
        }
    }
    Ok(())
}

#[test]
fn tags_are_ascii_case_insensitive_but_literals_are_unchanged() {
    let result = convert_legacy_template("报告_%fIlEnAmE%.%FILEEXT%_%dAtEmOdIfIeD%");
    assert_eq!(result.value, "报告_{name}.{ext}_{modified:YYYY-MM-DD}");
    assert!(result.warnings.is_empty());
}

#[test]
fn safe_date_separator_replacements_compose_without_changing_numeric_tokens() -> TestResult {
    for (input, expected) in [
        ("%DateModified#r(-,_)%", "{modified:YYYY_MM_DD}"),
        ("%DateCreated#r(-,)%", "{created:YYYYMMDD}"),
        ("%CurrentTime#r(.,-)#r(-,_)%", "{date:HH_mm}"),
        ("%DateModified#r(-, .)%", "{modified:YYYY .MM .DD}"),
        ("%YearCreated#r(-,_)%", "{created:YYYY}"),
    ] {
        let result = convert_legacy_template(input);
        assert_eq!(result.value, expected);
        assert!(result.warnings.is_empty());
        Template::parse(&result.value)?;
    }
    let migrated = convert_legacy_template("%DateModified#r(-,_)%_%TimeModified#r(.,-)%");
    let modified = chrono::NaiveDate::from_ymd_opt(2024, 2, 9)
        .and_then(|d| d.and_hms_opt(15, 4, 7))
        .ok_or("invalid fixture date")?;
    let expanded = Template::parse(&migrated.value)?.expand(
        &TemplateContext {
            modified: Some(modified),
            ..Default::default()
        },
        TemplateMode::Rename,
    )?;
    assert_eq!(expanded.value, "2024_02_09_15-04");
    Ok(())
}

#[test]
fn unsupported_modifiers_preserve_the_entire_token_instead_of_dropping_semantics() {
    for modifier in [
        "+",
        "++",
        "+++",
        "-",
        "--",
        "---",
        "??",
        "? ?",
        ">3,4",
        "<2,3",
        "s>(me)",
        "r(a,b)",
        "lz(7)",
        "unknown",
        "",
        "yyyy-MM-dd",
        "r(-,/)",
        "r(,x)",
        "r(YYYY,MM)",
        "r(-,_)extra",
    ] {
        for tag in ["FileName", "DateModified"] {
            let input = format!("%{tag}#{modifier}%");
            let result = convert_legacy_template(&input);
            assert_eq!(result.value, input);
            assert_eq!(result.warnings.len(), 1);
            assert_eq!(
                result.warnings[0].key,
                "legacy_template.modifier_unsupported"
            );
            assert_eq!(result.warnings[0].params["modifier"], json!(modifier));
        }
    }
    let result = convert_legacy_template("%DateModified#r(-,_)#+++#>1,2%/%FileExt%");
    assert_eq!(result.value, "%DateModified#r(-,_)#+++#>1,2%/{ext}");
    assert_eq!(result.warnings.len(), 2);
    assert_eq!(result.warnings[0].params["modifier"], json!("+++"));
    assert_eq!(result.warnings[1].params["modifier"], json!(">1,2"));
}

#[test]
fn unknown_or_semantically_incompatible_tags_are_not_guessed() {
    for (input, reason) in [
        ("%Mystery%", "unmapped"),
        ("%ParentDir%", "parent_path_unavailable"),
        ("%Counter%", "counter_format_unavailable"),
        ("%File%", "unmapped"),
        ("%SHA1%", "unmapped"),
        ("%DateTaken%", "unmapped"),
        ("%WeekModified%", "unmapped"),
        ("%MonthNameModified%", "unmapped"),
        ("%DateModified:yyyy-MM-dd%", "unmapped"),
        ("% FileName%", "unmapped"),
        ("%FİLENAME%", "unmapped"),
        ("%#+++%", "unmapped"),
    ] {
        let result = convert_legacy_template(input);
        assert_eq!(result.value, input);
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(
            result.warnings[0].key,
            "legacy_template.placeholder_unsupported"
        );
        assert_eq!(result.warnings[0].params["reason"], json!(reason));
    }
}

#[test]
fn literal_braces_never_activate_new_placeholders_even_inside_unknown_tokens() -> TestResult {
    for (input, encoded) in [
        ("{name}_%FileName%", "{{name}}_{name}"),
        ("{{filename}}", "{{{{filename}}}}"),
        ("}未闭合{", "}}未闭合{{"),
        ("%Unknown{hash}%", "%Unknown{{hash}}%"),
        ("%FileName#r(a,{hash})%", "%FileName#r(a,{{hash}})%"),
        ("%bad{", "%bad{{"),
    ] {
        let result = convert_legacy_template(input);
        assert_eq!(result.value, encoded);
        let expanded = Template::parse(&result.value)?.expand(
            &TemplateContext {
                filename: "文档.txt",
                ..Default::default()
            },
            TemplateMode::Rename,
        )?;
        assert_eq!(expanded.value, input.replace("%FileName%", "文档"));
    }
    Ok(())
}

#[test]
fn percent_boundaries_are_preserved_and_diagnosed_without_inventing_escape_rules() -> TestResult {
    for (input, expected, keys) in [
        ("", "", vec![]),
        ("plain Unicode 🐱", "plain Unicode 🐱", vec![]),
        ("%", "%", vec!["legacy_template.unclosed_placeholder"]),
        ("100%", "100%", vec!["legacy_template.unclosed_placeholder"]),
        (
            "%%",
            "%%",
            vec!["legacy_template.percent_escape_unverified"],
        ),
        (
            "%%%",
            "%%%",
            vec![
                "legacy_template.percent_escape_unverified",
                "legacy_template.unclosed_placeholder",
            ],
        ),
        ("%FileName%%FileExt%", "{name}{ext}", vec![]),
        (
            "%%FileName%%",
            "%%FileName%%",
            vec![
                "legacy_template.percent_escape_unverified",
                "legacy_template.percent_escape_unverified",
            ],
        ),
        (
            "%FileName%_%tail",
            "{name}_%tail",
            vec!["legacy_template.unclosed_placeholder"],
        ),
    ] {
        let result = convert_legacy_template(input);
        assert_eq!(result.value, expected);
        assert_eq!(
            result
                .warnings
                .iter()
                .map(|w| w.key.as_str())
                .collect::<Vec<_>>(),
            keys
        );
        Template::parse(&result.value)?;
    }
    Ok(())
}

#[test]
fn diagnostics_keep_input_order_and_utf8_byte_positions() {
    let result = convert_legacy_template("中%Mystery%🐱%FileName#+++%-%");
    assert_eq!(result.warnings.len(), 3);
    assert_eq!(result.warnings[0].params["position"], json!(3));
    assert_eq!(result.warnings[0].params["placeholder"], json!("Mystery"));
    assert_eq!(result.warnings[1].params["position"], json!(16));
    assert_eq!(result.warnings[1].params["placeholder"], json!("FileName"));
    assert_eq!(result.warnings[2].params["position"], json!(31));
}

#[test]
fn migrated_destination_uses_existing_template_context_and_safety_gate() -> TestResult {
    let result = convert_legacy_template(r"C:\归档\%ParentDirName%\%FileName%.%FileExt%");
    assert!(result.warnings.is_empty());
    let template = Template::parse(&result.value)?;
    let expanded = template.expand(
        &TemplateContext {
            filename: "文档.tar.gz",
            parent: Some("资料"),
            ..Default::default()
        },
        TemplateMode::Destination,
    )?;
    assert_eq!(expanded.value, r"C:\归档\资料\文档.tar.gz");
    assert!(template
        .expand(&TemplateContext::default(), TemplateMode::Rename)
        .is_err());
    let date = convert_legacy_template("%DateModified%");
    let error = Template::parse(&date.value)?
        .expand(&TemplateContext::default(), TemplateMode::Rename)
        .err()
        .ok_or("missing metadata must fail")?;
    assert_eq!(error.message.key, "template.metadata_missing");
    let traversal = convert_legacy_template("../%FileName%");
    assert!(Template::parse(&traversal.value)?
        .expand(
            &TemplateContext {
                filename: "x.txt",
                ..Default::default()
            },
            TemplateMode::Destination,
        )
        .is_err());
    Ok(())
}

#[test]
fn generated_unicode_brace_percent_boundaries_always_parse_as_new_templates() -> TestResult {
    let alphabet = ['%', '{', '}', '中', '🐱', '#'];
    for a in alphabet {
        for b in alphabet {
            for c in alphabet {
                for d in alphabet {
                    let result = convert_legacy_template(&format!("{a}{b}{c}{d}"));
                    Template::parse(&result.value)?;
                }
            }
        }
    }
    Ok(())
}

#[test]
fn migrated_name_parts_handle_extensionless_dotfiles_and_multiple_dots() -> TestResult {
    let converted = convert_legacy_template("%FileName%__%FileExt%");
    for (filename, expected) in [
        ("README", "README__"),
        (".gitignore", ".gitignore__"),
        (".config.json", ".config__json"),
        ("archive.tar.gz", "archive.tar__gz"),
    ] {
        let expanded = Template::parse(&converted.value)?.expand(
            &TemplateContext {
                filename,
                ..Default::default()
            },
            TemplateMode::Rename,
        )?;
        assert_eq!(expanded.value, expected);
    }
    Ok(())
}

#[test]
fn all_new_warning_keys_have_matching_bilingual_parameters() -> TestResult {
    let en: Value = serde_json::from_str(include_str!("../../../locales/en-US.json"))?;
    let zh: Value = serde_json::from_str(include_str!("../../../locales/zh-CN.json"))?;
    let result = convert_legacy_template("%Unknown%_%FileName#+++%_%%_%");
    assert_eq!(result.warnings.len(), 4);
    for locale in [&en, &zh] {
        assert_eq!(
            locale["legacy_template"]
                .as_object()
                .ok_or("missing keys")?
                .len(),
            4
        );
        for message in &result.warnings {
            let text = locale
                .pointer(&format!("/{}", message.key.replace('.', "/")))
                .and_then(Value::as_str)
                .ok_or("missing translation")?;
            let mut params = text
                .split('{')
                .skip(1)
                .map(|s| s.split('}').next().unwrap_or_default())
                .collect::<Vec<_>>();
            params.sort_unstable();
            assert_eq!(
                params,
                message
                    .params
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
            );
            let decoded: LocalizedMessage = serde_json::from_str(&serde_json::to_string(message)?)?;
            assert_eq!(&decoded, message);
        }
    }
    Ok(())
}

#[test]
fn chained_date_separator_amplification_downgrades_safely_without_oom() {
    // 1) 9x chained #r(-,----------) exceeds both to.len() <= 4 and modifier cap <= 8.
    let bomb = format!("%DateModified{}%", "#r(-,----------)".repeat(9));
    let start = std::time::Instant::now();
    let result = convert_legacy_template(&bomb);
    assert!(start.elapsed() < std::time::Duration::from_millis(50));
    assert_eq!(result.value, bomb);
    assert!(!result.warnings.is_empty());
    assert!(result.warnings.len() <= 9);
    assert!(result
        .warnings
        .iter()
        .all(|w| w.key == "legacy_template.modifier_unsupported"));

    // 2) Chained valid-length replacements (#r(-,----)) that would exceed 64-byte accumulated format.
    let growth = format!("%DateModified{}%", "#r(-,----)".repeat(4));
    let grown = convert_legacy_template(&growth);
    assert_eq!(grown.value, growth);
    assert!(grown
        .warnings
        .iter()
        .any(|w| w.key == "legacy_template.modifier_unsupported"));

    // 3) >8 valid no-op/small modifiers hits the 8-modifier cap and stops immediately.
    let many_mods = format!("%DateModified{}%", "#r(-,-)".repeat(20));
    let capped = convert_legacy_template(&many_mods);
    assert_eq!(capped.value, many_mods);
    assert_eq!(capped.warnings.len(), 1);
    assert_eq!(
        capped.warnings[0].key,
        "legacy_template.modifier_unsupported"
    );
}
