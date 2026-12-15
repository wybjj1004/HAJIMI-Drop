use crate::ledger::{ContentFingerprint, Ledger, LedgerError};
use crate::model::MonitorMode;
use crate::watcher::{normalize_components, IgnoreFilter, WatchFolder, WatchRouter};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Configuration for `WatchEngine` debouncing, stability probing, periodic rescan, and loop suppression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchConfig {
    pub debounce_window: Duration,
    pub stability_window: Duration,
    pub rescan_interval: Duration,
    pub self_move_ttl: Duration,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            debounce_window: Duration::from_millis(300),
            stability_window: Duration::from_millis(200),
            rescan_interval: Duration::from_secs(30),
            self_move_ttl: Duration::from_secs(5),
        }
    }
}

/// Availability probe injected by callers (e.g. adapting `hajimi_platform::FileLockProbe`).
pub trait LockProbe: Send + Sync {
    fn is_available(&self, path: &Path) -> bool;
}

impl<F> LockProbe for F
where
    F: Fn(&Path) -> bool + Send + Sync,
{
    fn is_available(&self, path: &Path) -> bool {
        self(path)
    }
}

/// Best-effort fallback lock probe when no platform `FileLockProbe` is injected.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultLockProbe;

impl LockProbe for DefaultLockProbe {
    fn is_available(&self, path: &Path) -> bool {
        // shortcut: uses std OpenOptions instead of OS exclusive handle probe; inject hajimi_platform::FileLockProbe in production.
        OpenOptions::new().read(true).write(true).open(path).is_ok()
    }
}

/// A debounced, stable, non-ignored, non-suppressed file ready for rule scheduling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyFile {
    pub path: PathBuf,
    pub folder_id: String,
    pub profile_id: String,
    pub mode: MonitorMode,
    pub size: u64,
    pub mtime_nanos: i128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileSignature {
    size: u64,
    mtime_nanos: i128,
}

#[derive(Debug, Clone, Copy)]
struct StabilitySample {
    signature: FileSignature,
    sampled_at: Instant,
}

#[derive(Debug, Clone, Copy)]
struct SelfMoveGuard {
    expires_at: Instant,
    signature: Option<FileSignature>,
}

#[derive(Debug, Clone)]
struct PendingEntry {
    path: PathBuf,
    folder: WatchFolder,
    last_event_at: Instant,
    last_sample: Option<StabilitySample>,
}

/// Directory watch engine with `notify` ingestion, per-path debouncing, stability probing,
/// periodic full rescan, self-move loop suppression, and ledger undo anti-retrigger checks.
pub struct WatchEngine {
    router: WatchRouter,
    ignore_filters: HashMap<String, IgnoreFilter>,
    config: WatchConfig,
    lock_probe: Box<dyn LockProbe>,
    watcher: Option<RecommendedWatcher>,
    event_rx: Option<mpsc::Receiver<notify::Result<notify::Event>>>,
    debounce_queue: HashMap<Vec<String>, PendingEntry>,
    self_move_suppressions: HashMap<Vec<String>, SelfMoveGuard>,
    seen_emitted: HashMap<Vec<String>, FileSignature>,
    last_rescan: Instant,
}

impl WatchEngine {
    /// Transfer observations only after the replacement watcher has started successfully.
    /// Pending routes belong to the old configuration and must not be reused.
    pub fn inherit_suppressions(&mut self, previous: &mut Self) {
        self.self_move_suppressions = std::mem::take(&mut previous.self_move_suppressions);
        self.seen_emitted = std::mem::take(&mut previous.seen_emitted);
    }
    pub fn new(
        router: WatchRouter,
        config: WatchConfig,
        lock_probe: impl LockProbe + 'static,
    ) -> std::io::Result<Self> {
        Self::with_filters(router, config, lock_probe, |folder| {
            IgnoreFilter::from_dir(&folder.path)
        })
    }
    pub fn with_filters(
        router: WatchRouter,
        config: WatchConfig,
        lock_probe: impl LockProbe + 'static,
        mut load: impl FnMut(&WatchFolder) -> std::io::Result<IgnoreFilter>,
    ) -> std::io::Result<Self> {
        let mut ignore_filters = HashMap::new();
        for folder in router.folders() {
            let filter = load(folder)?;
            ignore_filters.insert(folder.id.clone(), filter);
        }

        Ok(Self {
            router,
            ignore_filters,
            config,
            lock_probe: Box::new(lock_probe),
            watcher: None,
            event_rx: None,
            debounce_queue: HashMap::new(),
            self_move_suppressions: HashMap::new(),
            seen_emitted: HashMap::new(),
            last_rescan: Instant::now(),
        })
    }

    pub fn with_default_probe(router: WatchRouter, config: WatchConfig) -> std::io::Result<Self> {
        Self::new(router, config, DefaultLockProbe)
    }

    /// Starts OS filesystem watching via `notify` for all non-paused watch folders.
    pub fn start(&mut self) -> notify::Result<()> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        })?;

        for folder in self.router.folders() {
            if folder.mode == MonitorMode::Paused {
                continue;
            }
            let mode = if folder.recursive {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            watcher.watch(&folder.path, mode)?;
        }

        self.watcher = Some(watcher);
        self.event_rx = Some(rx);
        Ok(())
    }

    /// Stops OS filesystem watching and releases the underlying `notify` watcher.
    pub fn stop(&mut self) {
        self.watcher = None;
        self.event_rx = None;
    }

    pub fn pending_count(&self) -> usize {
        self.debounce_queue.len()
    }

    /// Do not resubmit an explicitly handled input still present in a watch.
    /// Unlike a move, a subsequent change need not wait for the move TTL.
    pub(crate) fn record_submission(&mut self, path: &Path, size: u64, mtime_nanos: i128) {
        if self.router.route(path).is_none() {
            return;
        }
        let key = normalize_components(path);
        let signature = FileSignature { size, mtime_nanos };
        self.debounce_queue.remove(&key);
        self.seen_emitted.insert(key.clone(), signature);
        self.self_move_suppressions.insert(
            key,
            SelfMoveGuard {
                expires_at: Instant::now(),
                signature: Some(signature),
            },
        );
    }

    /// Records a self-triggered move destination so recursive watches do not loop on our own writes.
    pub fn record_self_move(&mut self, target_path: impl AsRef<Path>, now: Instant) {
        let path = target_path.as_ref();
        let key = normalize_components(path);
        let signature = read_file_signature(path);
        self.self_move_suppressions.insert(
            key.clone(),
            SelfMoveGuard {
                expires_at: now + self.config.self_move_ttl,
                signature,
            },
        );
        self.debounce_queue.remove(&key);
        if let Some(sig) = signature {
            self.seen_emitted.insert(key, sig);
        }
    }

    /// Enqueues a raw filesystem path event into the per-normalized-path debounce queue.
    pub fn push_event(&mut self, path: impl Into<PathBuf>, now: Instant) {
        let path = path.into();
        let Some(folder) = self.router.route(&path).cloned() else {
            return;
        };
        if folder.mode == MonitorMode::Paused {
            return;
        }
        if self.is_ignored(&folder, &path) {
            return;
        }
        let key = normalize_components(&path);
        if self.is_self_move_suppressed(&key, &path, now) {
            return;
        }

        self.debounce_queue.insert(
            key,
            PendingEntry {
                path,
                folder,
                last_event_at: now,
                last_sample: None,
            },
        );
    }

    /// Performs a full scan of all non-paused watch folders to catch any missed filesystem events.
    pub fn rescan(&mut self, now: Instant) {
        self.last_rescan = now;
        let folders: Vec<WatchFolder> = self.router.folders().cloned().collect();
        for folder in folders {
            if folder.mode == MonitorMode::Paused {
                continue;
            }
            self.scan_dir(&folder, &folder.path, 0, now);
        }
    }

    /// Drains `notify` events, runs periodic rescan when due, checks stability and anti-retrigger
    /// protection, and returns all files ready for scheduling.
    pub fn poll(
        &mut self,
        now: Instant,
        ledger: Option<&Ledger>,
    ) -> Result<Vec<ReadyFile>, LedgerError> {
        self.drain_notify_events(now);
        self.purge_expired_suppressions(now);

        if now.saturating_duration_since(self.last_rescan) >= self.config.rescan_interval {
            self.rescan(now);
        }

        let keys: Vec<Vec<String>> = self.debounce_queue.keys().cloned().collect();
        let mut ready = Vec::new();

        for key in keys {
            let Some(entry) = self.debounce_queue.get(&key) else {
                continue;
            };
            if now.saturating_duration_since(entry.last_event_at) < self.config.debounce_window {
                continue;
            }
            let entry_path = entry.path.clone();

            if self.is_self_move_suppressed(&key, &entry_path, now) {
                self.debounce_queue.remove(&key);
                continue;
            }

            let Some(sig) = read_file_signature(&entry_path) else {
                // File disappeared or is not a regular file.
                self.debounce_queue.remove(&key);
                self.seen_emitted.remove(&key);
                self.self_move_suppressions.remove(&key);
                continue;
            };

            if !self.lock_probe.is_available(&entry_path) {
                if let Some(pending) = self.debounce_queue.get_mut(&key) {
                    pending.last_sample = None;
                }
                continue;
            }

            let last_sample = self.debounce_queue.get(&key).and_then(|e| e.last_sample);
            let is_stable = if self.config.stability_window.is_zero() {
                true
            } else {
                match last_sample {
                    Some(prev) if prev.signature == sig => {
                        now.saturating_duration_since(prev.sampled_at)
                            >= self.config.stability_window
                    }
                    _ => {
                        if let Some(pending) = self.debounce_queue.get_mut(&key) {
                            pending.last_sample = Some(StabilitySample {
                                signature: sig,
                                sampled_at: now,
                            });
                        }
                        false
                    }
                }
            };

            if !is_stable {
                continue;
            }

            let Some(entry) = self.debounce_queue.remove(&key) else {
                continue;
            };

            if let Some(ledger) = ledger {
                let fingerprint = ContentFingerprint {
                    size: sig.size,
                    mtime_nanos: sig.mtime_nanos,
                    sha256: compute_sha256(&entry.path),
                };
                if ledger.already_handled(&entry.path, &fingerprint)?
                    || ledger.is_anti_retrigger_protected(&entry.path, &fingerprint)?
                {
                    self.seen_emitted.insert(key, sig);
                    continue;
                }
            }

            self.seen_emitted.insert(key, sig);
            ready.push(ReadyFile {
                path: entry.path,
                folder_id: entry.folder.id,
                profile_id: entry.folder.profile_id,
                mode: entry.folder.mode,
                size: sig.size,
                mtime_nanos: sig.mtime_nanos,
            });
        }

        ready.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(ready)
    }

    fn drain_notify_events(&mut self, now: Instant) {
        let mut incoming = Vec::new();
        let mut removed = Vec::new();
        if let Some(rx) = &self.event_rx {
            while let Ok(event_res) = rx.try_recv() {
                if let Ok(event) = event_res {
                    match event.kind {
                        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Any => {
                            incoming.extend(event.paths);
                        }
                        EventKind::Remove(_) => {
                            removed.extend(event.paths);
                        }
                        _ => {}
                    }
                }
            }
        }
        for path in removed {
            let key = normalize_components(&path);
            self.debounce_queue.remove(&key);
            self.seen_emitted.remove(&key);
            self.self_move_suppressions.remove(&key);
        }
        for path in incoming {
            self.push_event(path, now);
        }
    }

    fn purge_expired_suppressions(&mut self, now: Instant) {
        self.self_move_suppressions
            .retain(|_, guard| guard.expires_at > now || guard.signature.is_some());
    }

    fn is_self_move_suppressed(&mut self, key: &[String], path: &Path, now: Instant) -> bool {
        let Some(&guard) = self.self_move_suppressions.get(key) else {
            return false;
        };
        if guard.expires_at > now {
            if guard.signature.is_none() {
                if let Some(sig) = read_file_signature(path) {
                    if let Some(entry) = self.self_move_suppressions.get_mut(key) {
                        entry.signature = Some(sig);
                    }
                    self.seen_emitted.insert(key.to_vec(), sig);
                }
            }
            return true;
        }
        if let Some(expected_sig) = guard.signature {
            if read_file_signature(path) == Some(expected_sig) {
                return true;
            }
        }
        self.self_move_suppressions.remove(key);
        false
    }

    fn is_ignored(&self, folder: &WatchFolder, path: &Path) -> bool {
        let rel = relative_to_root(&folder.path, path);
        self.ignore_filters
            .get(&folder.id)
            .is_some_and(|filter| filter.is_ignored(&rel))
    }

    fn scan_dir(&mut self, folder: &WatchFolder, dir: &Path, depth: usize, now: Instant) {
        if depth > 128 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if folder.recursive && !self.is_ignored(folder, &path) {
                    self.scan_dir(folder, &path, depth + 1, now);
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }

            // Ensure nested watch folders are only scanned by their most specific owner.
            if self.router.route(&path).map(|f| f.id.as_str()) != Some(folder.id.as_str()) {
                continue;
            }
            if self.is_ignored(folder, &path) {
                continue;
            }

            let key = normalize_components(&path);
            if self.is_self_move_suppressed(&key, &path, now)
                || self.debounce_queue.contains_key(&key)
            {
                continue;
            }

            let sig = metadata_to_signature(&meta);
            if self.seen_emitted.get(&key).is_some_and(|prev| *prev == sig) {
                continue;
            }

            self.debounce_queue.insert(
                key,
                PendingEntry {
                    path,
                    folder: folder.clone(),
                    last_event_at: now,
                    last_sample: None,
                },
            );
        }
    }
}

fn relative_to_root(folder_root: &Path, path: &Path) -> PathBuf {
    if let Ok(rel) = path.strip_prefix(folder_root) {
        return rel.to_path_buf();
    }
    let root_parts = normalize_components(folder_root);
    let path_parts = normalize_components(path);
    if path_parts.len() > root_parts.len() && path_parts[..root_parts.len()] == root_parts[..] {
        let mut rel = PathBuf::new();
        for seg in &path_parts[root_parts.len()..] {
            rel.push(seg);
        }
        return rel;
    }
    path.to_path_buf()
}

fn read_file_signature(path: &Path) -> Option<FileSignature> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    Some(metadata_to_signature(&meta))
}

fn metadata_to_signature(meta: &fs::Metadata) -> FileSignature {
    let mtime_nanos = meta
        .modified()
        .map(system_time_to_nanos)
        .unwrap_or_default();
    FileSignature {
        size: meta.len(),
        mtime_nanos,
    }
}

fn system_time_to_nanos(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(err) => -(err.duration().as_nanos() as i128),
    }
}

fn compute_sha256(path: &Path) -> Option<[u8; 32]> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize().into())
}
