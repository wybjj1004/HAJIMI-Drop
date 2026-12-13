//! Windows CLI. All mutations are performed by the desktop host or the core engine.
mod args;
mod output;
#[cfg(windows)]
mod run;

use args::Command;
use hajimi_core::{
    import_legacy_dropit_ini,
    planner::{PlanInput, Planner},
    ActionSpec, LocalizedMessage, Profile, Template, TemplateContext, TemplateMode,
};
use output::Catalog;
use serde_json::json;
use std::{
    collections::HashSet,
    env, fs,
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

type Result<T> = std::result::Result<T, Failure>;
struct Failure(u8, LocalizedMessage);
impl Failure {
    fn at(mut self, path: &Path) -> Self {
        if let Some(text) = path.to_str() {
            self.1.params.insert("path".into(), text.into());
        } else {
            self.1
                .params
                .insert("path".into(), format!("{path:?}").into());
        }
        self
    }
    fn invalid(key: &str) -> Self {
        Self(2, LocalizedMessage::new(key))
    }
    fn failed(key: &str) -> Self {
        Self(1, LocalizedMessage::new(key))
    }
}
impl From<hajimi_core::CoreError> for Failure {
    fn from(e: hajimi_core::CoreError) -> Self {
        Self(2, e.message)
    }
}
impl From<hajimi_core::ledger::LedgerError> for Failure {
    fn from(e: hajimi_core::ledger::LedgerError) -> Self {
        Self(1, e.message)
    }
}

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1).peekable();
    let lang = if args.next_if(|s| s == "--lang").is_some() {
        args.next()
            .and_then(|s| s.into_string().ok())
            .unwrap_or_default()
    } else {
        "zh-CN".to_owned()
    };
    let command = args::parse(args);
    let ui = Catalog::load(&lang, command.as_ref().ok().and_then(Command::config));
    let result = command.and_then(|command| dispatch(command, &ui));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure(code, message)) => {
            let _ = writeln!(io::stderr(), "{}", ui.message(&message));
            code.into()
        }
    }
}

fn dispatch(cmd: Command, ui: &Catalog) -> Result<()> {
    match cmd {
        Command::Help => println!("{}", ui.lookup("cli.help")),
        Command::Check(config) => {
            let p = load_profile(&config)?;
            println!(
                "{}",
                json!({"message":ui.label("cli.valid"),"profile_id":p.id,"rules":p.rules.len()})
            );
        }
        Command::Import(input, output) => {
            let imported = import_legacy_dropit_ini(&read(&input)?)?;
            for w in imported.warnings {
                eprintln!(
                    "{}",
                    json!({"entry_index":w.entry_index,"message":ui.message(&w.message)})
                );
            }
            let profile = imported.profile.to_json()?;
            if let Some(path) = output {
                fs::File::create_new(&path)
                    .and_then(|mut f| f.write_all(profile.as_bytes()))
                    .map_err(|_| Failure::failed("cli.output_failed").at(&path))?;
            } else {
                println!("{profile}");
            }
        }
        #[cfg(windows)]
        Command::Run {
            config,
            paths,
            apply,
        } => run::organize(ui, &config, load_profile(&config)?, &paths, apply)?,
        #[cfg(windows)]
        Command::Undo(config, id) => run::undo(ui, &config, id)?,
        #[cfg(not(windows))]
        _ => return Err(Failure::failed("cli.windows_required")),
    }
    Ok(())
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|_| Failure::invalid("cli.read_failed").at(path))
}

fn load_profile(config: &Path) -> Result<Profile> {
    let profile = Profile::from_json(read(config)?.trim_start_matches('\u{feff}'))?;
    let valid_id = |s: &str| !s.trim().is_empty() && !s.contains('\0');
    if !valid_id(&profile.id) || profile.name.trim().is_empty() {
        return Err(Failure::invalid("cli.invalid_profile"));
    }
    let mut ids = HashSet::new();
    for rule in &profile.rules {
        if !valid_id(&rule.id)
            || !ids.insert(&rule.id)
            || rule.name.trim().is_empty()
            || rule.actions.is_empty()
        {
            return Err(Failure::invalid("cli.invalid_rule"));
        }
    }
    // The planner validates enabled conditions, action support and profile-wide limits
    // even without a candidate. Disabled imports stay inert until explicitly enabled.
    let input = PlanInput {
        profile,
        sources: vec![],
        existing: vec![],
    };
    Planner::build_plan(&input)?;
    for rule in input.profile.rules.iter().filter(|r| r.enabled) {
        for action in &rule.actions {
            let (text, mode) = match action {
                ActionSpec::Rename { template, .. } => (template, TemplateMode::Rename),
                ActionSpec::Move { destination, .. }
                | ActionSpec::Copy { destination, .. }
                | ActionSpec::Compress { destination, .. }
                | ActionSpec::Extract { destination, .. } => {
                    (destination, TemplateMode::Destination)
                }
                _ => continue,
            };
            // Validate static path structure even for rules that no input will match.
            let sample = TemplateContext {
                filename: "sample.txt",
                parent: Some("folder"),
                date: Some(Default::default()),
                created: Some(Default::default()),
                modified: Some(Default::default()),
                counter: Some(1),
                hash: Some("abcdef"),
            };
            let path = Template::parse(text)?.expand(&sample, mode)?.value;
            if mode == TemplateMode::Destination
                && (!Path::new(&path).is_absolute()
                    || path.replace('\\', "/").contains("//")
                    || path.ends_with(['/', '\\']))
            {
                let mut message = LocalizedMessage::new("template.path_invalid");
                message
                    .params
                    .insert("reason".into(), "absolute_leaf_required".into());
                return Err(Failure(2, message));
            }
        }
    }
    Ok(input.profile)
}
