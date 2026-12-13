use super::{Failure, Result};
use std::{
    ffi::OsString,
    path::{self, Path, PathBuf},
};

pub enum Command {
    Help,
    Check(PathBuf),
    Run {
        config: PathBuf,
        paths: Vec<PathBuf>,
        apply: bool,
    },
    Undo(PathBuf, i64),
    Import(PathBuf, Option<PathBuf>),
}
impl Command {
    pub fn config(&self) -> Option<&Path> {
        match self {
            Self::Check(p) | Self::Run { config: p, .. } | Self::Undo(p, _) => Some(p),
            _ => None,
        }
    }
}
fn usage() -> Failure {
    Failure::invalid("cli.usage")
}
fn absolute(s: OsString) -> Result<PathBuf> {
    let path = PathBuf::from(s);
    if path.is_absolute() {
        Ok(path)
    } else {
        path::absolute(path).map_err(|_| usage())
    }
}
fn flag(s: &OsString) -> bool {
    s.as_encoded_bytes().starts_with(b"-")
}

pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Command> {
    let name = args.next().ok_or_else(usage)?;
    let name = name.to_str().ok_or_else(usage)?;
    let mut config = None;
    let mut output = None;
    let mut apply = None;
    let mut positional = vec![];
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--") => {
                positional.extend(args);
                break;
            }
            Some("--config") if config.is_none() && name != "import-legacy" => {
                config = Some(absolute(
                    args.next().filter(|v| !flag(v)).ok_or_else(usage)?,
                )?);
            }
            Some("--output") if output.is_none() && name == "import-legacy" => {
                output = Some(absolute(
                    args.next().filter(|v| !flag(v)).ok_or_else(usage)?,
                )?);
            }
            Some("--apply" | "--dry-run") if apply.is_none() && name == "run" => {
                apply = Some(arg == "--apply")
            }
            _ if flag(&arg) || arg.is_empty() => return Err(usage()),
            _ => positional.push(arg),
        }
    }
    match name {
        "--help" | "-h" | "help" => Ok(Command::Help),
        "check" if positional.is_empty() => Ok(Command::Check(config.ok_or_else(usage)?)),
        "run" if !positional.is_empty() => Ok(Command::Run {
            config: config.ok_or_else(usage)?,
            paths: positional
                .into_iter()
                .map(absolute)
                .collect::<Result<_>>()?,
            apply: apply.unwrap_or(false),
        }),
        "undo" if positional.len() == 1 => {
            let id = positional[0]
                .to_str()
                .and_then(|s| s.parse().ok())
                .filter(|id| *id > 0)
                .ok_or_else(usage)?;
            Ok(Command::Undo(config.ok_or_else(usage)?, id))
        }
        "import-legacy" if positional.len() == 1 => {
            Ok(Command::Import(absolute(positional.remove(0))?, output))
        }
        _ => Err(usage()),
    }
}
