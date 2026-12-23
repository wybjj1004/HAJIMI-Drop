use crate::fs_ops::{FsPlatform, NodeKind};
use crate::ledger::{ContentFingerprint, Ledger, LedgerError};
use crate::model::MonitorMode;
use crate::watcher::ignore::IgnoreReason;
use crate::watcher::{normalize_components, IgnoreFilter, WatchFolder, WatchRouter};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EVENT_CHANNEL_CAPACITY: usize = 8192;
const DEFAULT_MAX_TRACKED_PATHS: usize = 50_000;
const MAX_WATCH_HASH_BYTES: u64 = 512 * 1024 * 1024;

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
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return false;
        }
        if meta.permissions().readonly() {
            OpenOptions::new().read(true).open(path).is_ok()
        } else {
            OpenOptions::new().read(true).write(true).open(path).is_ok()
        }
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

#[derive(Debug, Clone)]
struct SelfMoveGuard {
    path: PathBuf,
    expires_at: Instant,
    signature: Option<FileSignature>,
}

#[derive(Debug, Clone)]
struct SeenEntry {
    path: PathBuf,
    signature: FileSignature,
    seen_at: Instant,
}

#[derive(Debug, Clone)]
struct PendingEntry {
    path: PathBuf,
    folder: WatchFolder,
    last_event_at: Instant,
    last_sample: Option<StabilitySample>,
}

/// Directory watch engine with `notify` ingestion, per-path debouncing, stability probing,
// 修改点(Step 5 历史记录补全): 记录命中用户 .dropitignore 的文件信息（经去重），供调度器写入观测历史。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredFile {
    pub folder_id: String,
    pub profile_id: String,
    pub path: PathBuf,
    pub size: u64,
    pub mtime_nanos: i128,
}

/// periodic full rescan, self-move loop suppression, and ledger undo anti-retrigger checks.
pub struct WatchEngine {
    router: WatchRouter,
    ignore_filters: HashMap<String, IgnoreFilter>,
    config: WatchConfig,
    lock_probe: Box<dyn LockProbe>,
    watcher: Option<RecommendedWatcher>,
    event_rx: Option<mpsc::Receiver<notify::Result<notify::Event>>>,
    need_rescan: Arc<AtomicBool>,
    degraded_folders: Vec<String>,
    debounce_queue: HashMap<Vec<String>, PendingEntry>,
    self_move_suppressions: HashMap<Vec<String>, SelfMoveGuard>,
    seen_emitted: HashMap<Vec<String>, SeenEntry>,
    // 修改点(P1 observed_ignored 有界淘汰): 复用 SeenEntry 记录 seen_at，避免满容整表 clear() 引发突发刷屏。
    observed_ignored: HashMap<Vec<String>, SeenEntry>,
    pending_ignored: Vec<IgnoredFile>,
    last_polled_sha256: HashMap<Vec<String>, (FileSignature, String)>,
    max_tracked_paths: usize,
    last_rescan: Instant,
}

impl WatchEngine {
    /// Transfer observations only after the replacement watcher has started successfully.
    /// Pending routes belong to the old configuration and must not be reused.
    pub fn inherit_suppressions(&mut self, previous: &mut Self) {
        self.self_move_suppressions = std::mem::take(&mut previous.self_move_suppressions);
        self.seen_emitted = std::mem::take(&mut previous.seen_emitted);
        self.observed_ignored = std::mem::take(&mut previous.observed_ignored);
        let now = Instant::now();
        self.purge_expired_suppressions(now);
        self.enforce_tracking_bounds(now);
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
    /// Constructs a `WatchEngine` that reads `.dropitignore` files through `FsPlatform`.
    pub fn new_with_platform(
        router: WatchRouter,
        config: WatchConfig,
        lock_probe: impl LockProbe + 'static,
        platform: &dyn FsPlatform,
    ) -> std::io::Result<Self> {
        Self::with_filters(router, config, lock_probe, |folder| {
            IgnoreFilter::from_dir_with_platform(&folder.path, platform)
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
            need_rescan: Arc::new(AtomicBool::new(false)),
            degraded_folders: Vec::new(),
            debounce_queue: HashMap::new(),
            self_move_suppressions: HashMap::new(),
            seen_emitted: HashMap::new(),
            observed_ignored: HashMap::new(),
            pending_ignored: Vec::new(),
            last_polled_sha256: HashMap::new(),
            max_tracked_paths: DEFAULT_MAX_TRACKED_PATHS,
            last_rescan: Instant::now(),
        })
    }

    /// Overrides the maximum entries retained in `self_move_suppressions` and `seen_emitted`.
    pub fn with_max_tracked_paths(mut self, max_tracked_paths: usize) -> Self {
        self.max_tracked_paths = max_tracked_paths.max(1);
        self
    }

    pub fn with_default_probe(router: WatchRouter, config: WatchConfig) -> std::io::Result<Self> {
        Self::new(router, config, DefaultLockProbe)
    }

    /// Returns folder IDs that failed to attach to the OS watcher during `start()`.
    pub fn degraded_folders(&self) -> &[String] {
        &self.degraded_folders
    }

    /// Returns `(self_move_suppressions.len(), seen_emitted.len())` for diagnostics and bounds checks.
    pub fn tracked_counts(&self) -> (usize, usize) {
        (self.self_move_suppressions.len(), self.seen_emitted.len())
    }

    /// Starts OS filesystem watching via `notify` for all non-paused watch folders.
    /// Individual missing/unavailable folders are recorded in `degraded_folders()` instead
    /// of aborting startup for all remaining valid folders.
    pub fn start(&mut self) -> notify::Result<()> {
        let (tx, rx) = mpsc::sync_channel(EVENT_CHANNEL_CAPACITY);
        let need_rescan = Arc::new(AtomicBool::new(false));
        let need_rescan_cb = Arc::clone(&need_rescan);
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if let Ok(ref event) = res {
                    if event.need_rescan() {
                        need_rescan_cb.store(true, Ordering::Release);
                    }
                }
                if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(res) {
                    need_rescan_cb.store(true, Ordering::Release);
                }
            })?;

        self.degraded_folders.clear();
        for folder in self.router.folders() {
            if folder.mode == MonitorMode::Paused {
                continue;
            }
            let mode = if folder.recursive {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            if watcher.watch(&folder.path, mode).is_err() {
                self.degraded_folders.push(folder.id.clone());
            }
        }

        self.need_rescan = need_rescan;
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
        let now = Instant::now();
        let key = normalize_components(path);
        let signature = FileSignature { size, mtime_nanos };
        self.debounce_queue.remove(&key);
        self.insert_seen(key.clone(), path.to_path_buf(), signature, now);
        self.insert_suppression(
            key,
            SelfMoveGuard {
                path: path.to_path_buf(),
                expires_at: now,
                signature: Some(signature),
            },
            now,
        );
    }

    /// Records a self-triggered move destination so recursive watches do not loop on our own writes.
    pub fn record_self_move(&mut self, target_path: impl AsRef<Path>, now: Instant) {
        let path = target_path.as_ref();
        let key = normalize_components(path);
        let signature = read_file_signature(path);
        self.insert_suppression(
            key.clone(),
            SelfMoveGuard {
                path: path.to_path_buf(),
                expires_at: now + self.config.self_move_ttl,
                signature,
            },
            now,
        );
        self.debounce_queue.remove(&key);
        if let Some(sig) = signature {
            self.insert_seen(key, path.to_path_buf(), sig, now);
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
        if self.check_ignored_file(&folder, &path, None, now) {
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

    /// Clears `seen_emitted` fingerprints for the specified watch folder IDs while preserving
    /// `self_move_suppressions` so changed modes/rules or manual rescans can re-evaluate existing
    /// files without causing self-trigger loops.
    // 修改点(Step 2 目录监控根因修复): 仅清理指定目录的 seen_emitted，保留防自触发抑制。
    pub fn clear_seen_for_folders(&mut self, folder_ids: &HashSet<String>) {
        if folder_ids.is_empty() {
            return;
        }
        let router = &self.router;
        self.seen_emitted.retain(|_, entry| {
            router
                .route(&entry.path)
                .is_none_or(|owner| !folder_ids.contains(&owner.id))
        });
        // 修改点(Step 5 + P1): 同步清理指定目录的 .dropitignore 去重记录与待发缓冲（避免同批重复推入）。
        self.observed_ignored.retain(|_, entry| {
            router
                .route(&entry.path)
                .is_none_or(|owner| !folder_ids.contains(&owner.id))
        });
        self.pending_ignored
            .retain(|item| !folder_ids.contains(&item.folder_id));
    }

    /// Drains newly observed `.dropitignore`-ignored files since the last call.
    // 修改点(Step 5): 取出本轮命中 .dropitignore 的去重文件列表，供调度器写入观测历史。
    pub fn take_ignored(&mut self) -> Vec<IgnoredFile> {
        std::mem::take(&mut self.pending_ignored)
    }

    /// Performs a full scan of all non-paused watch folders to catch any missed filesystem events,
    /// and evicts expired suppression / `seen_emitted` entries for deleted or unrouted paths.
    pub fn rescan(&mut self, now: Instant) {
        self.last_rescan = now;
        let folders: Vec<WatchFolder> = self.router.folders().cloned().collect();
        let mut observed_keys = HashSet::new();
        let mut scanned_folders = HashSet::new();
        for folder in folders {
            if folder.mode == MonitorMode::Paused {
                continue;
            }
            if self.scan_dir(&folder, &folder.path, 0, now, &mut observed_keys) {
                scanned_folders.insert(folder.id);
            }
        }
        let router = &self.router;
        self.seen_emitted.retain(|key, entry| {
            let Some(owner) = router.route(&entry.path) else {
                return false;
            };
            if owner.mode == MonitorMode::Paused {
                return false;
            }
            if scanned_folders.contains(&owner.id) {
                observed_keys.contains(key)
            } else {
                true
            }
        });
        // 修改点(P1 observed_ignored 生命周期): rescan 同步清理已删除/已暂停/已移除目录的忽略去重记录。
        self.observed_ignored.retain(|key, entry| {
            let Some(owner) = router.route(&entry.path) else {
                return false;
            };
            if owner.mode == MonitorMode::Paused {
                return false;
            }
            if scanned_folders.contains(&owner.id) {
                observed_keys.contains(key)
            } else {
                true
            }
        });
        self.self_move_suppressions.retain(|key, guard| {
            if guard.expires_at > now {
                return true;
            }
            let Some(owner) = router.route(&guard.path) else {
                return false;
            };
            if owner.mode == MonitorMode::Paused || guard.signature.is_none() {
                return false;
            }
            if scanned_folders.contains(&owner.id) {
                observed_keys.contains(key)
            } else {
                true
            }
        });
        self.enforce_tracking_bounds(now);
    }

    /// Drains `notify` events, runs periodic rescan when due, checks stability and anti-retrigger
    /// protection, and returns all files ready for scheduling.
    pub fn poll(
        &mut self,
        now: Instant,
        ledger: Option<&Ledger>,
    ) -> Result<Vec<ReadyFile>, LedgerError> {
        self.poll_internal(now, ledger, None)
    }

    /// Same as `poll`, routing file inspection and bounded SHA-256 verification through `FsPlatform`.
    pub fn poll_with_platform(
        &mut self,
        now: Instant,
        ledger: Option<&Ledger>,
        platform: &dyn FsPlatform,
    ) -> Result<Vec<ReadyFile>, LedgerError> {
        self.poll_internal(now, ledger, Some(platform))
    }

    pub(crate) fn take_polled_sha256(
        &mut self,
        path: &Path,
        size: u64,
        mtime_nanos: i128,
    ) -> Option<String> {
        let key = normalize_components(path);
        let sig = FileSignature { size, mtime_nanos };
        match self.last_polled_sha256.remove(&key) {
            Some((cached_sig, hex)) if cached_sig == sig => Some(hex),
            _ => None,
        }
    }

    fn poll_internal(
        &mut self,
        now: Instant,
        ledger: Option<&Ledger>,
        platform: Option<&dyn FsPlatform>,
    ) -> Result<Vec<ReadyFile>, LedgerError> {
        self.drain_notify_events(now);
        self.purge_expired_suppressions(now);

        let forced_rescan = self.need_rescan.swap(false, Ordering::AcqRel);
        if forced_rescan
            || now.saturating_duration_since(self.last_rescan) >= self.config.rescan_interval
        {
            self.rescan(now);
        }

        let keys: Vec<Vec<String>> = self.debounce_queue.keys().cloned().collect();
        let mut stable_candidates: Vec<(Vec<String>, PendingEntry, FileSignature)> = Vec::new();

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

            let Some(link_sig) = read_file_signature(&entry_path) else {
                // File disappeared or is a symlink / non-regular object.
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

            let sig = match inspect_signature(&entry_path, platform, link_sig) {
                SignatureCheck::Ready(sig) => sig,
                SignatureCheck::Busy => {
                    if let Some(pending) = self.debounce_queue.get_mut(&key) {
                        pending.last_sample = None;
                    }
                    continue;
                }
                SignatureCheck::Drop => {
                    self.debounce_queue.remove(&key);
                    self.seen_emitted.remove(&key);
                    self.self_move_suppressions.remove(&key);
                    continue;
                }
            };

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

            if let Some(entry) = self.debounce_queue.get(&key).cloned() {
                stable_candidates.push((key, entry, sig));
            }
        }

        // Perform all ledger checks BEFORE removing entries from debounce_queue or writing
        // seen_emitted, so transient SQLITE_BUSY errors never silently drop the batch.
        struct PollDecision {
            key: Vec<String>,
            path: PathBuf,
            sig: FileSignature,
            ready: Option<(ReadyFile, Option<String>)>,
        }
        let mut decisions = Vec::with_capacity(stable_candidates.len());
        for (key, entry, sig) in stable_candidates {
            let mut cached_sha_hex = None;
            let suppressed = if let Some(ledger) = ledger {
                let sha256 = if ledger.needs_watch_sha256(&entry.path, sig.size, sig.mtime_nanos)? {
                    let digest = compute_sha256_bounded(&entry.path, platform);
                    cached_sha_hex = digest.as_ref().map(format_sha256_hex);
                    digest
                } else {
                    None
                };
                let fingerprint = ContentFingerprint {
                    size: sig.size,
                    mtime_nanos: sig.mtime_nanos,
                    sha256,
                };
                ledger.already_handled(&entry.path, &fingerprint)?
                    || ledger.is_anti_retrigger_protected(&entry.path, &fingerprint)?
            } else {
                false
            };

            let path = entry.path.clone();
            let ready = if suppressed {
                None
            } else {
                Some((
                    ReadyFile {
                        path: entry.path,
                        folder_id: entry.folder.id,
                        profile_id: entry.folder.profile_id,
                        mode: entry.folder.mode,
                        size: sig.size,
                        mtime_nanos: sig.mtime_nanos,
                    },
                    cached_sha_hex,
                ))
            };
            decisions.push(PollDecision {
                key,
                path,
                sig,
                ready,
            });
        }

        // Commit debounce_queue removal and seen_emitted ONLY after all ledger checks succeed.
        self.last_polled_sha256.clear();
        let mut ready = Vec::new();
        for decision in decisions {
            self.debounce_queue.remove(&decision.key);
            self.insert_seen(decision.key.clone(), decision.path, decision.sig, now);
            if let Some((ready_file, sha_hex)) = decision.ready {
                if let Some(hex) = sha_hex {
                    self.last_polled_sha256
                        .insert(decision.key, (decision.sig, hex));
                }
                ready.push(ready_file);
            }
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
                    if event.need_rescan() {
                        self.need_rescan.store(true, Ordering::Release);
                    }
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
            // 修改点(P1 observed_ignored 清理): 文件删除时同步移除忽略去重缓存。
            self.observed_ignored.remove(&key);
            self.self_move_suppressions.remove(&key);
        }
        for path in incoming {
            self.push_event(path, now);
        }
    }

    fn purge_expired_suppressions(&mut self, now: Instant) {
        let router = &self.router;
        self.self_move_suppressions.retain(|_, guard| {
            if guard.expires_at > now {
                return true;
            }
            guard.signature.is_some()
                && router
                    .route(&guard.path)
                    .is_some_and(|folder| folder.mode != MonitorMode::Paused)
        });
    }

    fn insert_suppression(&mut self, key: Vec<String>, guard: SelfMoveGuard, now: Instant) {
        if !self.self_move_suppressions.contains_key(&key)
            && self.self_move_suppressions.len() >= self.max_tracked_paths
        {
            self.evict_suppressions(now);
        }
        self.self_move_suppressions.insert(key, guard);
    }

    fn insert_seen(
        &mut self,
        key: Vec<String>,
        path: PathBuf,
        signature: FileSignature,
        now: Instant,
    ) {
        if !self.seen_emitted.contains_key(&key)
            && self.seen_emitted.len() >= self.max_tracked_paths
        {
            self.evict_seen();
        }
        self.seen_emitted.insert(
            key,
            SeenEntry {
                path,
                signature,
                seen_at: now,
            },
        );
    }

    fn enforce_tracking_bounds(&mut self, now: Instant) {
        if self.self_move_suppressions.len() > self.max_tracked_paths {
            self.evict_suppressions(now);
        }
        if self.seen_emitted.len() > self.max_tracked_paths {
            self.evict_seen();
        }
        if self.observed_ignored.len() > self.max_tracked_paths {
            self.evict_observed_ignored();
        }
    }

    fn evict_suppressions(&mut self, now: Instant) {
        let router = &self.router;
        self.self_move_suppressions.retain(|_, guard| {
            if guard.expires_at > now {
                return true;
            }
            let Some(owner) = router.route(&guard.path) else {
                return false;
            };
            if owner.mode == MonitorMode::Paused {
                return false;
            }
            guard.signature.is_some() && read_file_signature(&guard.path) == guard.signature
        });
        while self.self_move_suppressions.len() >= self.max_tracked_paths {
            let oldest = self
                .self_move_suppressions
                .iter()
                .min_by_key(|(_, g)| g.expires_at)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else {
                break;
            };
            self.self_move_suppressions.remove(&oldest);
        }
    }

    fn evict_seen(&mut self) {
        let router = &self.router;
        self.seen_emitted.retain(|_, entry| {
            let Some(owner) = router.route(&entry.path) else {
                return false;
            };
            owner.mode != MonitorMode::Paused
                && read_file_signature(&entry.path) == Some(entry.signature)
        });
        while self.seen_emitted.len() >= self.max_tracked_paths {
            let oldest = self
                .seen_emitted
                .iter()
                .min_by_key(|(_, e)| e.seen_at)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else {
                break;
            };
            self.seen_emitted.remove(&oldest);
        }
    }

    // 修改点(P1 observed_ignored 有界淘汰): 先剔除失效条目再按最老 seen_at 逐条淘汰，避免整表清空导致大量重复观测记录。
    fn evict_observed_ignored(&mut self) {
        let router = &self.router;
        self.observed_ignored.retain(|_, entry| {
            let Some(owner) = router.route(&entry.path) else {
                return false;
            };
            owner.mode != MonitorMode::Paused
                && read_file_signature(&entry.path) == Some(entry.signature)
        });
        while self.observed_ignored.len() >= self.max_tracked_paths {
            let oldest = self
                .observed_ignored
                .iter()
                .min_by_key(|(_, e)| e.seen_at)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else {
                break;
            };
            self.observed_ignored.remove(&oldest);
        }
    }

    fn is_self_move_suppressed(&mut self, key: &[String], path: &Path, now: Instant) -> bool {
        let Some(guard) = self.self_move_suppressions.get(key).cloned() else {
            return false;
        };
        if guard.expires_at > now {
            if guard.signature.is_none() {
                if let Some(sig) = read_file_signature(path) {
                    if let Some(entry) = self.self_move_suppressions.get_mut(key) {
                        entry.signature = Some(sig);
                    }
                    self.insert_seen(key.to_vec(), path.to_path_buf(), sig, now);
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

    fn ignore_reason(
        &self,
        folder: &WatchFolder,
        path: &Path,
        is_dir: bool,
    ) -> Option<IgnoreReason> {
        let rel = relative_to_root(&folder.path, path);
        self.ignore_filters
            .get(&folder.id)
            .and_then(|filter| filter.ignore_reason_for(&rel, is_dir))
    }

    fn is_ignored_dir(&self, folder: &WatchFolder, path: &Path) -> bool {
        self.ignore_reason(folder, path, true).is_some()
    }

    // 修改点(Step 5 + P1): 检查文件是否被忽略；若命中用户 .dropitignore（排除系统临时 Builtin 噪音），
    // 按 (normalized_path, size, mtime) 有界去重并逐条淘汰最老项后记录到 pending_ignored。
    fn check_ignored_file(
        &mut self,
        folder: &WatchFolder,
        path: &Path,
        pre_sig: Option<FileSignature>,
        now: Instant,
    ) -> bool {
        let Some(reason) = self.ignore_reason(folder, path, false) else {
            return false;
        };
        if reason == IgnoreReason::DropitIgnore {
            let sig = pre_sig.or_else(|| read_file_signature(path));
            if let Some(sig) = sig {
                let key = normalize_components(path);
                let already_recorded = self
                    .observed_ignored
                    .get(&key)
                    .is_some_and(|prev| prev.signature == sig);
                if !already_recorded {
                    if !self.observed_ignored.contains_key(&key)
                        && self.observed_ignored.len() >= self.max_tracked_paths
                    {
                        self.evict_observed_ignored();
                    }
                    self.observed_ignored.insert(
                        key,
                        SeenEntry {
                            path: path.to_path_buf(),
                            signature: sig,
                            seen_at: now,
                        },
                    );
                    if self.pending_ignored.len() < self.max_tracked_paths {
                        self.pending_ignored.push(IgnoredFile {
                            folder_id: folder.id.clone(),
                            profile_id: folder.profile_id.clone(),
                            path: path.to_path_buf(),
                            size: sig.size,
                            mtime_nanos: sig.mtime_nanos,
                        });
                    }
                }
            }
        }
        true
    }

    fn scan_dir(
        &mut self,
        folder: &WatchFolder,
        dir: &Path,
        depth: usize,
        now: Instant,
        observed_keys: &mut HashSet<Vec<String>>,
    ) -> bool {
        if depth > 128 {
            return true;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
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
                if folder.recursive
                    && !self.is_ignored_dir(folder, &path)
                    && !self.router.is_nested_watch_root(&path, &folder.id)
                {
                    let _ = self.scan_dir(folder, &path, depth + 1, now, observed_keys);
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
            let key = normalize_components(&path);
            observed_keys.insert(key.clone());
            let sig = metadata_to_signature(&meta);
            if self.check_ignored_file(folder, &path, Some(sig), now) {
                continue;
            }
            if self.is_self_move_suppressed(&key, &path, now)
                || self.debounce_queue.contains_key(&key)
            {
                continue;
            }

            if self
                .seen_emitted
                .get(&key)
                .is_some_and(|prev| prev.signature == sig)
            {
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
        true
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

enum SignatureCheck {
    Ready(FileSignature),
    Busy,
    Drop,
}

fn inspect_signature(
    path: &Path,
    platform: Option<&dyn FsPlatform>,
    fallback: FileSignature,
) -> SignatureCheck {
    let Some(platform) = platform else {
        return SignatureCheck::Ready(fallback);
    };
    match platform.inspect(path) {
        Ok(meta) if meta.kind == NodeKind::File => SignatureCheck::Ready(FileSignature {
            size: meta.size,
            mtime_nanos: system_time_to_nanos(meta.modified),
        }),
        Ok(_) => SignatureCheck::Drop,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::Unsupported
            ) =>
        {
            SignatureCheck::Drop
        }
        Err(_) => SignatureCheck::Busy,
    }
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

fn format_sha256_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn compute_sha256_bounded(path: &Path, platform: Option<&dyn FsPlatform>) -> Option<[u8; 32]> {
    if let Some(platform) = platform {
        let meta = platform.inspect(path).ok()?;
        if meta.kind != NodeKind::File || meta.size > MAX_WATCH_HASH_BYTES {
            return None;
        }
        let mut file = platform.open_read(path, &meta).ok()?;
        let mut hasher = Sha256::new();
        let mut remaining = meta.size;
        let mut buf = [0u8; 65536];
        while remaining > 0 {
            let count = remaining.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..count]).ok()?;
            hasher.update(&buf[..count]);
            remaining -= count as u64;
        }
        if file.read(&mut buf[..1]).ok()? != 0 {
            return None;
        }
        if platform.inspect(path).ok().as_ref() != Some(&meta) {
            return None;
        }
        return Some(hasher.finalize().into());
    }
    let link_meta = fs::symlink_metadata(path).ok()?;
    if link_meta.file_type().is_symlink()
        || !link_meta.is_file()
        || link_meta.len() > MAX_WATCH_HASH_BYTES
    {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let before = file.metadata().ok()?;
    if !before.is_file() || before.len() > MAX_WATCH_HASH_BYTES {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut remaining = before.len();
    let mut buf = [0u8; 65536];
    while remaining > 0 {
        let count = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..count]).ok()?;
        hasher.update(&buf[..count]);
        remaining -= count as u64;
    }
    if file.read(&mut buf[..1]).ok()? != 0 {
        return None;
    }
    let after = file.metadata().ok()?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return None;
    }
    Some(hasher.finalize().into())
}
