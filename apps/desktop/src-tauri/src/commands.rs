//! The pipe only selects an already trusted profile. All authority stays on the host.
use crate::paths::{entry, DataPaths};
use hajimi_core::{
    fs_ops::{FsPlatform, NoCancellation, NodeKind},
    ledger::Ledger,
    planner::{PlanSource, SourceSnapshot},
    watcher::{
        normalize_components, scheduler::observe_source, ScheduleContext, SchedulerError,
        SchedulerEvent, WatchConfig, WatchEngine, WatchFolder, WatchRouter, WatchScheduler,
    },
    Profile,
};
use hajimi_ipc::{Outcome, Rejection, Request, Response};
use hajimi_platform::{windows::WindowsPlatform, windows_fs::WindowsFs, FileLockProbe};
use std::{
    collections::{HashMap, HashSet},
    env, fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Watches {
    schema_version: u32,
    folders: Vec<WatchFolder>,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn local_file(path: &Path) -> io::Result<bool> {
    if entry(path)?.is_none() {
        return Ok(false);
    }
    if WindowsFs::new().inspect(path)?.kind != NodeKind::File {
        return Err(invalid());
    }
    Ok(true)
}
fn read_config(path: &Path) -> io::Result<Option<String>> {
    if !local_file(path)? {
        return Ok(None);
    }
    let text = fs::read_to_string(path)?;
    Ok(Some(text.trim_start_matches('\u{feff}').to_owned()))
}

fn load_profile(paths: &DataPaths) -> io::Result<Option<Profile>> {
    let Some(text) = read_config(&paths.profile)? else {
        return Ok(None);
    };
    let profile = Profile::from_json(&text).map_err(io::Error::other)?;
    let mut ids = HashSet::new();
    let valid = |s: &str| !s.trim().is_empty() && !s.contains('\0');
    if !valid(&profile.id)
        || !valid(&profile.name)
        || profile.rules.iter().any(|rule| {
            !valid(&rule.id)
                || !valid(&rule.name)
                || !ids.insert(&rule.id)
                || rule.actions.is_empty()
        })
    {
        return Err(invalid());
    }
    Ok(Some(profile))
}

struct Config {
    profiles: HashMap<String, Profile>,
    engine: WatchEngine,
    scheduler: WatchScheduler,
    watching: bool,
}
impl Config {
    fn load(paths: &DataPaths, paused: bool) -> io::Result<Self> {
        let exe = env::current_exe()?;
        let profile = load_profile(paths)?;
        let folders = match read_config(&paths.root.join("watches.json"))? {
            Some(text) => {
                let watches: Watches = serde_json::from_str(&text)?;
                if watches.schema_version != 1 {
                    return Err(invalid());
                }
                watches.folders
            }
            None => Vec::new(),
        };
        let mut ids = HashSet::new();
        let mut roots = HashSet::new();
        let protected = [
            paths.root.clone(),
            exe.clone(),
            exe.with_file_name("portable.flag"),
            exe.with_file_name("data"),
        ];
        let mut scheduler = WatchScheduler::new(WatchRouter::new(folders.clone()));
        scheduler.protect_paths(&protected);
        for folder in &folders {
            if folder.id.trim().is_empty()
                || !ids.insert(&folder.id)
                || !roots.insert(normalize_components(&folder.path))
                || profile.as_ref().is_none_or(|p| p.id != folder.profile_id)
                || scheduler.is_protected(&folder.path)
                || WindowsFs::new().inspect(&folder.path)?.kind != NodeKind::Directory
            {
                return Err(invalid());
            }
        }
        let watching = !folders.is_empty();
        let probe = WindowsPlatform::new("HAJIMI-Drop", &exe, &[]).map_err(io::Error::other)?;
        let mut engine = WatchEngine::new(
            WatchRouter::new(folders),
            WatchConfig::default(),
            move |p: &Path| probe.is_available(p).unwrap_or(false),
        )?;
        if watching && !paused {
            engine.start().map_err(io::Error::other)?;
        }
        Ok(Self {
            profiles: profile.into_iter().map(|p| (p.id.clone(), p)).collect(),
            engine,
            scheduler,
            watching,
        })
    }
}

#[derive(Default)]
pub struct Notices {
    pub reviews: usize,
    pub failures: usize,
}
impl Notices {
    fn consume(&mut self, result: Result<Vec<SchedulerEvent>, SchedulerError>) -> Outcome {
        let (events, error) = match result {
            Ok(events) => (events, None),
            Err(err) => {
                self.failures += err.failures.len().max(1);
                if err.failures.is_empty() {
                    eprintln!("{}", err.message.key);
                }
                for failure in &err.failures {
                    eprintln!("{:?}: {}", failure.kind, failure.message.key);
                }
                (err.events, Some(err.message.key))
            }
        };
        let mut outcome = Outcome::Skipped;
        for event in events {
            match event {
                SchedulerEvent::ReviewQueued { .. } => {
                    self.reviews += 1;
                    outcome = Outcome::NeedsReview;
                }
                SchedulerEvent::AutoExecuted {
                    run_id,
                    failed_count: 0,
                    ..
                } => outcome = Outcome::Applied { run_id },
                SchedulerEvent::AutoExecuted { .. } => {
                    self.failures += 1;
                    outcome = Outcome::Failed;
                }
            }
        }
        match error.as_deref() {
            Some("watch.execution_uncertain") => Outcome::Uncertain,
            Some(_) if outcome != Outcome::NeedsReview => Outcome::Failed,
            _ => outcome,
        }
    }
}

pub struct Host {
    paths: DataPaths,
    config: Config,
    ledger: Ledger,
    paused: bool,
}
impl Host {
    pub fn open(paths: DataPaths) -> io::Result<Self> {
        WindowsFs::new().inspect(&paths.root)?;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            local_file(&paths.root.join(format!("history.sqlite{suffix}")))?;
        }
        let ledger = Ledger::open(&paths.history).map_err(io::Error::other)?;
        let config = Config::load(&paths, false)?;
        Ok(Self {
            paths,
            config,
            ledger,
            paused: false,
        })
    }
    pub fn request(&mut self, request: Request, notes: &mut Notices) -> Response {
        let denied = Response::Rejected {
            reason: Rejection::Denied,
        };
        match request {
            Request::Ping {} => Response::Pong {},
            Request::GetStatus {} => self
                .ledger
                .pending_review_count()
                .map(|pending_review| Response::Status { pending_review })
                .unwrap_or(denied),
            Request::ReloadConfig {} => {
                let Ok(mut config) = Config::load(&self.paths, self.paused) else {
                    return denied;
                };
                config.engine.inherit_suppressions(&mut self.config.engine);
                self.config = config;
                Response::Reloaded {}
            }
            Request::RunPaths {
                config,
                profile_id,
                paths,
            } => {
                if config.to_path().as_deref() != Ok(self.paths.profile.as_path())
                    || !self.config.profiles.contains_key(&profile_id)
                    || load_profile(&self.paths).ok().flatten().as_ref()
                        != self.config.profiles.get(&profile_id)
                {
                    return Response::Rejected {
                        reason: Rejection::ProfileMismatch,
                    };
                }
                let Ok(inputs) = paths
                    .iter()
                    .map(|p| p.to_path())
                    .collect::<Result<Vec<_>, _>>()
                else {
                    return denied;
                };
                Response::RunPaths {
                    outcomes: self.apply(&profile_id, &inputs, notes),
                }
            }
        }
    }
    // One result per input, even when paths cannot enter the core String model.
    fn apply(&mut self, id: &str, inputs: &[PathBuf], notes: &mut Notices) -> Vec<Outcome> {
        let now = now_ms();
        let fs = WindowsFs::new();
        let config = &mut self.config;
        let profile = &config.profiles[id];
        let mut roots = HashMap::new();
        let mut blocked = HashSet::new();
        for (index, input) in inputs.iter().enumerate() {
            if config.scheduler.is_protected(input) || input.to_str().is_none() {
                blocked.insert(index);
                continue;
            }
            let key = normalize_components(input);
            if let Some(other) = roots.insert(key, index) {
                blocked.extend([other, index]);
            }
        }
        for (path, &index) in &roots {
            for depth in 1..path.len() {
                if let Some(&parent) = roots.get(&path[..depth]) {
                    blocked.extend([parent, index]);
                }
            }
        }
        // Inspect before the first mutation so a missing input cannot become a prior output.
        let snapshots = inputs
            .iter()
            .enumerate()
            .map(|(index, p)| {
                if blocked.contains(&index) {
                    return None;
                }
                let node = fs.inspect(p).ok()?;
                Some(SourceSnapshot {
                    path: p.to_str()?.replace('\\', "/"),
                    size: node.size,
                    mtime_nanos: node.modified.duration_since(UNIX_EPOCH).ok()?.as_nanos() as i128,
                    is_dir: node.kind == NodeKind::Directory,
                })
            })
            .collect::<Vec<_>>();
        let mut uncertain = false;
        snapshots
            .into_iter()
            .enumerate()
            .map(|(index, snapshot)| {
                if uncertain {
                    return Outcome::Skipped;
                }
                let Some(source) = snapshot.and_then(|s| observe(s, profile, now, index)) else {
                    return Outcome::Failed;
                };
                let result = config.scheduler.schedule_explicit(
                    now,
                    id,
                    source,
                    ScheduleContext {
                        profiles: &config.profiles,
                        platform: &fs,
                        ledger: &mut self.ledger,
                        control: &mut NoCancellation,
                    },
                    &mut config.engine,
                );
                let outcome = notes.consume(result);
                uncertain = outcome == Outcome::Uncertain;
                outcome
            })
            .collect()
    }
    pub fn paused(&self) -> bool {
        self.paused
    }
    pub fn tick(&mut self, paused: bool, notes: &mut Notices) {
        let c = &mut self.config;
        if paused != self.paused {
            if paused {
                c.engine.stop();
            } else if c.watching {
                if c.engine.start().is_err() {
                    notes.failures += 1;
                    return;
                }
                c.engine.rescan(Instant::now());
            }
            self.paused = paused;
        }
        if paused || !c.watching {
            return;
        }
        notes.consume(c.scheduler.poll_and_schedule(
            &mut c.engine,
            Instant::now(),
            now_ms(),
            ScheduleContext {
                profiles: &c.profiles,
                platform: &WindowsFs::new(),
                ledger: &mut self.ledger,
                control: &mut NoCancellation,
            },
        ));
    }
}
fn observe(
    snapshot: SourceSnapshot,
    profile: &Profile,
    now: i64,
    index: usize,
) -> Option<PlanSource> {
    let meta = fs::symlink_metadata(&snapshot.path).ok()?;
    let hidden = meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0;
    let mut source = observe_source(snapshot, &meta, profile, now, Some(hidden)).ok()?;
    source.counter = Some(index as u64 + 1);
    Some(source)
}
#[cfg(test)]
mod tests;
