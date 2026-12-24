use hajimi_core::{CoreError, Template, TemplateContext, TemplateMode};
use serde_json::{json, Value};
use std::error::Error;

type TestResult = Result<(), Box<dyn Error>>;

fn context() -> TemplateContext<'static> {
    TemplateContext {
        filename: "report.final.txt",
        parent: Some("Inbox"),
        counter: Some(42),
        hash: Some("a1b2c3"),
        date: chrono::NaiveDate::from_ymd_opt(2026, 12, 13).and_then(|d| d.and_hms_opt(1, 2, 3)),
        created: chrono::NaiveDate::from_ymd_opt(2000, 2, 29)
            .and_then(|d| d.and_hms_opt(23, 59, 58)),
        modified: chrono::NaiveDate::from_ymd_opt(2024, 1, 2).and_then(|d| d.and_hms_opt(0, 4, 5)),
        id3: None,
        exif: None,
    }
}

fn expand(input: &str, mode: TemplateMode, ctx: &TemplateContext<'_>) -> Result<String, CoreError> {
    Ok(Template::parse(input)?.expand(ctx, mode)?.value)
}

// Catches incorrect last-dot splitting and accidental disk/path interpretation.
#[test]
fn filename_parts_cover_extensionless_multidot_and_dotfiles() -> TestResult {
    for (filename, expected) in [
        ("report.final.txt", "report.final|txt|report.final.txt"),
        ("README", "README||README"),
        (".gitignore", ".gitignore||.gitignore"),
        (".config.json", ".config|json|.config.json"),
        ("照片.最终.JPG", "照片.最终|JPG|照片.最终.JPG"),
    ] {
        // Use safe separators; a pipe in a literal is intentionally invalid as a filename.
        let ctx = TemplateContext {
            filename,
            ..context()
        };
        let result = expand("{name}__{ext}__{filename}", TemplateMode::Rename, &ctx)?;
        assert_eq!(result, expected.replace('|', "__"));
    }
    Ok(())
}

#[test]
fn expands_all_explicit_values_and_dates_deterministically() -> TestResult {
    let template = Template::parse(
        "{parent}/{date:YYYY-MM-DD}/{created:YYYYMMDD}/{modified:HH-mm-ss}/{counter}-{hash}-{filename}",
    )?;
    let first = template.expand(&context(), TemplateMode::Destination)?;
    assert_eq!(
        first.value,
        "Inbox/2026-12-13/20000229/00-04-05/42-a1b2c3-report.final.txt"
    );
    assert!(first.warnings.is_empty());
    assert_eq!(
        first,
        template.expand(&context(), TemplateMode::Destination)?
    );
    Ok(())
}

#[test]
fn dates_accept_only_documented_tokens_and_safe_literals() -> TestResult {
    assert_eq!(
        expand(
            "{date:YYYY.MM.DD HH_mm_ss}",
            TemplateMode::Rename,
            &context()
        )?,
        "2026.12.13 01_02_03"
    );
    for input in [
        "{date:}",
        "{date}",
        "{created}",
        "{modified}",
        "{date:yyyy-MM-dd}",
        "{date:YYYY-M-DD}",
        "{date:%Y-%m-%d}",
        "{date:YYYY/MM/DD}",
        "{date:HH:mm}",
        "{date:YYYY年MM月}",
        "{date:abc}",
        "{date:---}",
    ] {
        let error = Template::parse(input)
            .err()
            .ok_or("expected template error")?;
        assert_eq!(error.message.key, "template.date_format_invalid", "{input}");
        assert!(error.message.params.contains_key("field"));
    }
    Ok(())
}

#[test]
fn braces_escape_without_consuming_windows_separators_or_expanding_values() -> TestResult {
    let ctx = TemplateContext {
        filename: "{counter}.txt",
        ..context()
    };
    assert_eq!(
        expand(
            r"C:\out\{{literal}}\{{{filename}}}",
            TemplateMode::Destination,
            &ctx
        )?,
        r"C:\out\{literal}\{{counter}.txt}"
    );
    assert_eq!(
        expand("{{name}}-{{}}-{{{{", TemplateMode::Rename, &context())?,
        "{name}-{}-{{"
    );
    Ok(())
}

#[test]
fn rejects_unknown_nested_unclosed_and_unmatched_placeholders_with_byte_offsets() -> TestResult {
    for (input, key, position) in [
        ("{unknown}", "template.placeholder_unknown", 0),
        ("{name:fmt}", "template.placeholder_unknown", 0),
        ("{}", "template.placeholder_unknown", 0),
        ("前{name", "template.unclosed_placeholder", 3),
        ("{name{ext}", "template.nested_placeholder", 5),
        ("x}", "template.unexpected_closing_brace", 1),
    ] {
        let error = Template::parse(input)
            .err()
            .ok_or("expected template error")?;
        assert_eq!(error.message.key, key);
        assert_eq!(error.message.params["position"], json!(position));
    }
    Ok(())
}

#[test]
fn missing_metadata_is_on_demand_not_an_implicit_fallback() -> TestResult {
    let empty = TemplateContext::default();
    assert_eq!(
        expand("fixed.txt", TemplateMode::Rename, &empty)?,
        "fixed.txt"
    );
    for (input, field) in [
        ("{filename}", "filename"),
        ("{name}", "filename"),
        ("{ext}", "filename"),
        ("{parent}", "parent"),
        ("{counter}", "counter"),
        ("{hash}", "hash"),
        ("{date:YYYY}", "date"),
        ("{created:YYYY}", "created"),
        ("{modified:YYYY}", "modified"),
    ] {
        let error = Template::parse(input)?
            .expand(&empty, TemplateMode::Rename)
            .err()
            .ok_or("expected template error")?;
        assert_eq!(error.message.key, "template.metadata_missing");
        assert_eq!(error.message.params["field"], field);
    }
    let ctx = TemplateContext {
        counter: Some(0),
        hash: Some(""),
        parent: Some(""),
        ..context()
    };
    assert_eq!(
        expand("{counter}-{hash}-{parent}", TemplateMode::Rename, &ctx)?,
        "0-_-_"
    );
    Ok(())
}

// Removing sanitization must allow these payloads to escape or introduce illegal names.
#[test]
fn sanitizes_each_untrusted_string_as_one_component_with_localized_warnings() -> TestResult {
    for field in ["name", "ext", "filename", "parent", "hash"] {
        let mut ctx = context();
        let payload = "../C:\\bad<dir>|?*\u{0}\n";
        match field {
            "name" => ctx.filename = "../C:\\bad<dir>|?*\u{0}\n.txt",
            "filename" => ctx.filename = payload,
            "ext" => ctx.filename = "report.../C:\\bad<dir>|?*\u{0}\n",
            "parent" => ctx.parent = Some(payload),
            "hash" => ctx.hash = Some(payload),
            _ => unreachable!(),
        }
        let result = Template::parse(&format!("safe/{{{field}}}/file.txt"))?
            .expand(&ctx, TemplateMode::Destination)?;
        let expected = if field == "ext" {
            "safe/_C__bad_dir______/file.txt"
        } else {
            "safe/.._C__bad_dir______/file.txt"
        };
        assert_eq!(result.value, expected, "{field}");
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].key, "template.value_sanitized");
        assert_eq!(result.warnings[0].params["field"], field);
    }
    Ok(())
}

#[test]
fn dot_empty_reserved_and_trailing_dot_values_cannot_be_special_components() -> TestResult {
    for (value, expected) in [
        ("..", "_"),
        (".", "_"),
        ("", "_"),
        ("CON", "_CON"),
        ("nul.txt", "_nul.txt"),
        ("COM1.log", "_COM1.log"),
        ("LPT9", "_LPT9"),
        ("COM¹", "_COM¹"),
        ("CONOUT$", "_CONOUT$"),
        ("name. ", "name"),
        ("合法", "合法"),
    ] {
        let ctx = TemplateContext {
            parent: Some(value),
            ..context()
        };
        assert_eq!(
            expand("{parent}", TemplateMode::Rename, &ctx)?,
            expected,
            "{value}"
        );
    }
    Ok(())
}

#[test]
fn destination_preserves_trusted_absolute_relative_unc_and_directory_paths() -> TestResult {
    for (input, expected) in [
        (
            r"C:\Archive\{parent}\{filename}",
            r"C:\Archive\Inbox\report.final.txt",
        ),
        ("/archive/{filename}", "/archive/report.final.txt"),
        (r"\\server\share\{parent}\", r"\\server\share\Inbox\"),
        ("archive/{parent}/", "archive/Inbox/"),
        ("/", "/"),
        (r"C:\", r"C:\"),
    ] {
        assert_eq!(
            expand(input, TemplateMode::Destination, &context())?,
            expected
        );
    }
    Ok(())
}

#[test]
fn rejects_trusted_traversal_device_paths_drive_relative_and_illegal_components() -> TestResult {
    for input in [
        "../{filename}",
        "out/../{filename}",
        r"out\..\{filename}",
        "out/./file",
        "out/.. /file",
        r"C:relative\file",
        r"\\?\C:\file",
        r"\\.\C:\file",
        r"\\server",
        "out/CON.txt",
        "out/LPT1",
        "out/file.",
        "out/file ",
        "out/file:stream",
        "out/a*b",
        "out/a?b",
        "out/a\u{0}b",
        "out/a|b",
        "out/a<b",
        "out/a>b",
        "out/a\"b",
        "",
    ] {
        let error = Template::parse(input)?
            .expand(&context(), TemplateMode::Destination)
            .err()
            .ok_or("expected template error")?;
        assert_eq!(error.message.key, "template.path_invalid", "{input}");
        assert!(error.message.params["reason"].is_string());
    }
    Ok(())
}

#[test]
fn rename_never_accepts_trusted_path_structure_and_checks_composed_components() -> TestResult {
    for input in [
        "out/{filename}",
        r"out\{filename}",
        "/file",
        r"C:\file",
        "..",
        "{ext}.",
        "CO{name}",
    ] {
        let ctx = TemplateContext {
            filename: "N",
            ..context()
        };
        let error = Template::parse(input)?
            .expand(&ctx, TemplateMode::Rename)
            .err()
            .ok_or("expected template error")?;
        assert_eq!(error.message.key, "template.path_invalid", "{input}");
    }
    let ctx = TemplateContext {
        filename: "../../escape.txt",
        ..context()
    };
    assert_eq!(
        expand("{filename}", TemplateMode::Rename, &ctx)?,
        ".._.._escape.txt"
    );
    let ctx = TemplateContext {
        parent: Some("."),
        ..context()
    };
    assert_eq!(expand(".{parent}", TemplateMode::Rename, &ctx)?, "._");
    Ok(())
}

#[test]
fn interpolated_values_cannot_supply_drive_prefixes_even_with_trusted_colons() -> TestResult {
    for input in [r"{hash}:\out", r"{ext}C:\out"] {
        let ctx = TemplateContext {
            hash: Some("C"),
            filename: "README",
            ..context()
        };
        assert_eq!(
            Template::parse(input)?
                .expand(&ctx, TemplateMode::Destination)
                .err()
                .ok_or("expected template error")?
                .message
                .key,
            "template.path_invalid"
        );
    }
    Ok(())
}

#[test]
fn empty_extension_cannot_erase_a_destination_component_or_change_its_root() -> TestResult {
    let ctx = TemplateContext {
        filename: "README",
        ..context()
    };
    for input in [
        "{ext}/out",
        "out/{ext}/file",
        "out/{ext}",
        r"C:\{ext}\file",
        "{ext}",
    ] {
        let error = Template::parse(input)?
            .expand(&ctx, TemplateMode::Destination)
            .err()
            .ok_or("empty path component accepted")?;
        assert_eq!(error.message.key, "template.path_invalid", "{input}");
    }
    assert_eq!(
        expand("out/{ext}{name}", TemplateMode::Destination, &ctx)?,
        "out/README"
    );
    assert_eq!(
        expand("out/{name}{ext}", TemplateMode::Destination, &ctx)?,
        "out/README"
    );
    Ok(())
}

// 修改点(Phase B4 测试): 验证 {counter:0N} 补零与 {name:lower|upper} / {ext:lower|upper} 修饰符及非法宽度拒绝
#[test]
fn counter_padding_and_case_modifiers_work_and_reject_invalid_specs() -> TestResult {
    let ctx = TemplateContext {
        filename: "Report_FINAL.PDF",
        parent: Some("MyDocs"),
        counter: Some(7),
        ..context()
    };
    assert_eq!(
        expand(
            "{counter:04}-{name:lower}.{ext:lower}",
            TemplateMode::Rename,
            &ctx
        )?,
        "0007-report_final.pdf"
    );
    assert_eq!(
        expand(
            "{parent:upper}/{counter:02}_{filename:upper}",
            TemplateMode::Destination,
            &ctx
        )?,
        "MYDOCS/07_REPORT_FINAL.PDF"
    );
    assert_eq!(
        expand(
            "{counter:02}",
            TemplateMode::Rename,
            &TemplateContext {
                counter: Some(123),
                ..ctx
            }
        )?,
        "123"
    );
    for invalid in [
        "{counter:0}",
        "{counter:00}",
        "{counter:004}",
        "{counter:013}",
        "{counter:4}",
        "{name:trim}",
    ] {
        let err = Template::parse(invalid)
            .err()
            .ok_or("expected unknown placeholder error")?;
        assert_eq!(err.message.key, "template.placeholder_unknown", "{invalid}");
    }
    Ok(())
}

#[test]
fn all_template_messages_have_bilingual_keys_and_exact_structured_params() -> TestResult {
    let en: Value = serde_json::from_str(include_str!("../../../locales/en-US.json"))?;
    let zh: Value = serde_json::from_str(include_str!("../../../locales/zh-CN.json"))?;
    let mut messages = Vec::new();
    for input in ["{unknown}", "{name", "{name{ext}", "}", "{date:no}"] {
        messages.push(
            Template::parse(input)
                .err()
                .ok_or("expected template error")?
                .message,
        );
    }
    messages.push(
        Template::parse("{hash}")?
            .expand(&TemplateContext::default(), TemplateMode::Rename)
            .err()
            .ok_or("missing hash accepted")?
            .message,
    );
    messages.push(
        Template::parse("../file")?
            .expand(&context(), TemplateMode::Destination)
            .err()
            .ok_or("traversal accepted")?
            .message,
    );
    let ctx = TemplateContext {
        hash: Some("../bad"),
        ..context()
    };
    messages.extend(
        Template::parse("{hash}")?
            .expand(&ctx, TemplateMode::Rename)?
            .warnings,
    );
    for message in messages {
        assert!(message.key.starts_with("template."));
        let pointer = format!("/{}", message.key.replace('.', "/"));
        for locale in [&en, &zh] {
            let text = locale
                .pointer(&pointer)
                .and_then(Value::as_str)
                .ok_or("missing locale key")?;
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
        }
        let encoded = CoreError::from(message.clone()).to_string();
        let decoded: hajimi_core::LocalizedMessage = serde_json::from_str(&encoded)?;
        assert_eq!(decoded, message);
    }
    Ok(())
}

#[test]
fn shared_windows_reserved_names_cover_trailing_spaces_clock_zero_and_superscripts() -> TestResult {
    for reserved in [
        "CON .txt",
        "NUL .pdf",
        "CONIN$.txt",
        "CONOUT$.log",
        "CLOCK$",
        "clock$ .txt",
        "COM0",
        "COM¹",
        "COM²",
        "COM³",
        "LPT0",
        "lpt0 .bin",
        "LPT¹",
        "LPT²",
        "LPT³",
    ] {
        assert!(
            hajimi_core::is_windows_reserved_name(reserved),
            "expected reserved: {reserved}"
        );
        let error = Template::parse(&format!("out/{reserved}"))?
            .expand(&context(), TemplateMode::Destination)
            .err()
            .ok_or("reserved name accepted in Destination")?;
        assert_eq!(error.message.key, "template.path_invalid", "{reserved}");
        assert_eq!(
            error.message.params["reason"], "reserved_name",
            "{reserved}"
        );

        let ctx = TemplateContext {
            filename: reserved,
            ..context()
        };
        let sanitized = Template::parse("{filename}")?.expand(&ctx, TemplateMode::Rename)?;
        assert!(
            sanitized.value.starts_with('_'),
            "expected sanitized underscore prefix for {reserved}, got {}",
            sanitized.value
        );
        assert_eq!(sanitized.warnings.len(), 1);
    }
    for safe in ["CONSOLE.txt", "COM10", "LPT10", "normal.pdf", "文档.txt"] {
        assert!(
            !hajimi_core::is_windows_reserved_name(safe),
            "unexpected reserved: {safe}"
        );
    }
    Ok(())
}

#[test]
fn bidi_and_rtlo_control_characters_are_rejected_as_literals_and_sanitized_in_interpolations(
) -> TestResult {
    let bidi_chars = [
        '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
        '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    ];
    for ch in bidi_chars {
        let literal = format!("out/invoice_{ch}fdp.exe");
        let error = Template::parse(&literal)?
            .expand(&context(), TemplateMode::Destination)
            .err()
            .ok_or("BiDi literal accepted")?;
        assert_eq!(error.message.key, "template.path_invalid");
        assert_eq!(error.message.params["reason"], "illegal_character");

        let raw_name = format!("invoice_{ch}fdp.exe");
        let ctx = TemplateContext {
            filename: &raw_name,
            ..context()
        };
        let expanded = Template::parse("{filename}")?.expand(&ctx, TemplateMode::Rename)?;
        assert_eq!(expanded.value, "invoice__fdp.exe");
        assert_eq!(expanded.warnings.len(), 1);
        assert_eq!(expanded.warnings[0].key, "template.value_sanitized");
    }
    Ok(())
}

#[test]
fn id3_and_exif_placeholders_parse_inspect_sanitize_and_reject_unknown_subkeys() -> TestResult {
    use hajimi_core::AudioTagField;
    use std::collections::BTreeMap;

    let id3 = BTreeMap::from([
        (AudioTagField::Title, "Song/1".to_owned()),
        (AudioTagField::Artist, "AC:DC".to_owned()),
        (AudioTagField::Album, "CON".to_owned()),
        (AudioTagField::Year, "2026".to_owned()),
        (AudioTagField::Genre, "Rock\u{202E}exe".to_owned()),
        (AudioTagField::Track, "03".to_owned()),
    ]);
    let exif = BTreeMap::from([
        ("Make".to_owned(), "Canon".to_owned()),
        ("Model".to_owned(), "EOS/R5".to_owned()),
        (
            "DateTimeOriginal".to_owned(),
            "2026:04:15 12:30:00".to_owned(),
        ),
    ]);

    let tpl = Template::parse(
        "C:\\Media\\{id3:artist}\\{id3:album}\\{id3:year}\\{id3:genre}\\{id3:track}-{id3:title}.{ext}",
    )?;
    assert!(tpl.uses_id3());
    assert!(!tpl.uses_exif());
    assert!(!tpl.uses_hash());

    let escaped = Template::parse("{{id3:artist}}_{{exif:make}}_{name}.{ext}")?;
    assert!(!escaped.uses_id3());
    assert!(!escaped.uses_exif());

    let ctx = TemplateContext {
        filename: "track.mp3",
        id3: Some(&id3),
        exif: Some(&exif),
        ..context()
    };
    let out = tpl.expand(&ctx, TemplateMode::Destination)?;
    assert_eq!(
        out.value,
        "C:\\Media\\AC_DC\\_CON\\2026\\Rock_exe\\03-Song_1.mp3"
    );
    assert_eq!(out.warnings.len(), 4);
    assert!(out
        .warnings
        .iter()
        .all(|w| w.key == "template.value_sanitized"));

    let exif_tpl =
        Template::parse("C:\\Photos\\{exif:make}\\{exif:model}\\{exif:date}_{filename}")?;
    assert!(exif_tpl.uses_exif());
    assert!(!exif_tpl.uses_id3());
    let photo_out = exif_tpl.expand(&ctx, TemplateMode::Destination)?;
    assert_eq!(
        photo_out.value,
        "C:\\Photos\\Canon\\EOS_R5\\2026_04_15 12_30_00_track.mp3"
    );
    assert_eq!(photo_out.warnings.len(), 2);

    // Missing metadata fails with template.metadata_missing.
    let err = Template::parse("{id3:artist}")?
        .expand(&context(), TemplateMode::Rename)
        .err()
        .ok_or("missing id3 accepted")?;
    assert_eq!(err.message.key, "template.metadata_missing");
    assert_eq!(err.message.params["field"], json!("id3:artist"));

    let err = Template::parse("{exif:make}")?
        .expand(&context(), TemplateMode::Rename)
        .err()
        .ok_or("missing exif accepted")?;
    assert_eq!(err.message.key, "template.metadata_missing");
    assert_eq!(err.message.params["field"], json!("exif:make"));

    // Invalid subkeys fail with template.placeholder_unknown.
    for invalid in [
        "{id3}",
        "{id3:}",
        "{id3:composer}",
        "{exif}",
        "{exif:}",
        "{exif:iso}",
    ] {
        let err = Template::parse(invalid)
            .err()
            .ok_or("invalid subkey accepted")?;
        assert_eq!(err.message.key, "template.placeholder_unknown", "{invalid}");
    }
    Ok(())
}
