//! Windows CLI. All mutations are performed by the desktop host or the core engine.
mod args;
mod output;
#[cfg(windows)]
mod run;

use args::Command;
use hajimi_core::{import_legacy_dropit_ini, planner::Planner, LocalizedMessage, Profile};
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
            #[cfg(windows)]
            if output
                .as_deref()
                .is_some_and(hajimi_platform::vault_paths::is_reserved_name)
            {
                return Err(Failure::failed("cli.reserved_path"));
            }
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

// 修改点(P1 CLI 安全边界): 读取 --config/导入文件前拒绝 UNC/设备/NT 命名空间路径与重解析点，
// 在 Windows 上经由 WindowsFs 权威校验与句柄读取，防止符号链接/联接点劫持。
fn read(path: &Path) -> Result<String> {
    #[cfg(windows)]
    if hajimi_platform::vault_paths::is_reserved_name(path) {
        return Err(Failure::failed("cli.reserved_path"));
    }
    if hajimi_platform::is_unsafe_external_path(path) {
        return Err(Failure::invalid("cli.read_failed").at(path));
    }
    #[cfg(windows)]
    {
        use hajimi_core::fs_ops::{FsPlatform, NodeKind};
        use std::io::Read;
        let abs =
            std::path::absolute(path).map_err(|_| Failure::invalid("cli.read_failed").at(path))?;
        let platform = hajimi_platform::windows_fs::WindowsFs::new();
        let meta = platform
            .inspect(&abs)
            .map_err(|_| Failure::invalid("cli.read_failed").at(path))?;
        if meta.kind != NodeKind::File {
            return Err(Failure::invalid("cli.read_failed").at(path));
        }
        let mut file = platform
            .open_read(&abs, &meta)
            .map_err(|_| Failure::invalid("cli.read_failed").at(path))?;
        let mut text = String::new();
        file.read_to_string(&mut text)
            .map_err(|_| Failure::invalid("cli.read_failed").at(path))?;
        Ok(text)
    }
    #[cfg(not(windows))]
    {
        fs::read_to_string(path).map_err(|_| Failure::invalid("cli.read_failed").at(path))
    }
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
    Planner::validate_profile(&profile)?;
    Ok(profile)
}
