//! Thin Win32 target window. The window procedure only collects native paths and
//! posts them to the host worker; planning and filesystem work stay outside Win32.
#![allow(unsafe_code)]
use crate::{
    atomic_io::write_atomic_replace,
    lifecycle::DesktopHost,
    paths::{is_unsafe_local_path, DataPaths},
};
use hajimi_platform::windows_image::{decode_image_bgra, DecodedImage};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
        Arc, Mutex,
    },
    thread,
};
use tauri::{AppHandle, Manager};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{
            GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
        },
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{
                GetAwarenessFromDpiAwarenessContext, GetDpiForWindow, GetThreadDpiAwarenessContext,
                SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                DPI_AWARENESS_PER_MONITOR_AWARE,
            },
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SHIFT},
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

const HOVER_TIMER_ID: usize = 1;
const HOVER_POLL_MS: u32 = 120;
const EDGE_SNAP_THRESHOLD_LOGICAL: i32 = 12;
const EDGE_PEEK_LOGICAL: i32 = 10;
const MAX_CACHED_ICON_DIM: u32 = 256;
const MAX_PROFILE_IMAGES: usize = 256;
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloatingStyle {
    #[default]
    Glass,
    FluentDark,
    FluentLight,
    Classic,
}

// 修改点(Step 1 悬浮框自由调节尺寸): 将原固定 3 档枚举升级为 36..=160 逻辑像素数值类型，
// 自定义 Deserialize 100% 兼容旧版 "small"|"medium"|"large" 与整数配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct FloatingSize(pub u16);

impl FloatingSize {
    pub const MIN_LOGICAL: u16 = 36;
    pub const MAX_LOGICAL: u16 = 160;
    pub const CAPTION_MIN_LOGICAL: u16 = 64;
    pub const WHEEL_STEP_LOGICAL: i16 = 8;

    pub const SMALL: Self = Self(84);
    pub const MEDIUM: Self = Self(104);
    pub const LARGE: Self = Self(128);

    pub const fn new(px: u16) -> Self {
        Self(if px < Self::MIN_LOGICAL {
            Self::MIN_LOGICAL
        } else if px > Self::MAX_LOGICAL {
            Self::MAX_LOGICAL
        } else {
            px
        })
    }

    pub const fn clamped(self) -> Self {
        Self::new(self.0)
    }

    pub const fn logical_px(self) -> i32 {
        self.clamped().0 as i32
    }

    // 修改点(Step 1): 按逻辑尺寸平滑缩放内边距与圆角，避免小尺寸下内边距挤压图标区域。
    pub const fn inset_logical(self) -> i32 {
        let raw = self.logical_px() / 13;
        if raw < 2 {
            2
        } else if raw > 8 {
            8
        } else {
            raw
        }
    }

    pub const fn corner_diameter_logical(self) -> i32 {
        let raw = (self.logical_px() * 27) / 100;
        if raw < 10 {
            10
        } else if raw > 40 {
            40
        } else {
            raw
        }
    }

    pub const fn shows_caption(self) -> bool {
        self.clamped().0 >= Self::CAPTION_MIN_LOGICAL
    }

    pub const fn stepped_by_wheel(self, delta: i16) -> Self {
        let current = self.logical_px();
        let next = if delta > 0 {
            current + Self::WHEEL_STEP_LOGICAL as i32
        } else if delta < 0 {
            current - Self::WHEEL_STEP_LOGICAL as i32
        } else {
            current
        };
        let clamped = if next < Self::MIN_LOGICAL as i32 {
            Self::MIN_LOGICAL
        } else if next > Self::MAX_LOGICAL as i32 {
            Self::MAX_LOGICAL
        } else {
            next as u16
        };
        Self(clamped)
    }
}

impl Default for FloatingSize {
    fn default() -> Self {
        Self::MEDIUM
    }
}

impl<'de> Deserialize<'de> for FloatingSize {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct FloatingSizeVisitor;

        impl serde::de::Visitor<'_> for FloatingSizeVisitor {
            type Value = FloatingSize;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    "a logical pixel integer (36..=160) or legacy preset small/medium/large",
                )
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                let px = u16::try_from(value).unwrap_or(FloatingSize::MAX_LOGICAL);
                Ok(FloatingSize::new(px))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                if value < 0 {
                    return Err(E::custom("floating size must be positive"));
                }
                self.visit_u64(value as u64)
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match value {
                    "small" => Ok(FloatingSize::SMALL),
                    "medium" => Ok(FloatingSize::MEDIUM),
                    "large" => Ok(FloatingSize::LARGE),
                    _ => Err(E::unknown_variant(value, &["small", "medium", "large"])),
                }
            }
        }

        deserializer.deserialize_any(FloatingSizeVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FloatingSettings {
    pub image: Option<PathBuf>,
    pub opacity: u8,
    pub always_preview: bool,
    pub position: Option<(i32, i32)>,
    pub style: FloatingStyle,
    pub size: FloatingSize,
    pub wheel_switch_profile: bool,
    pub lock_position: bool,
    pub auto_hide_edge: bool,
    pub profile_images: BTreeMap<String, PathBuf>,
}
impl Default for FloatingSettings {
    fn default() -> Self {
        Self {
            image: None,
            opacity: 88,
            always_preview: false,
            position: None,
            style: FloatingStyle::default(),
            size: FloatingSize::default(),
            wheel_switch_profile: true,
            lock_position: false,
            auto_hide_edge: false,
            profile_images: BTreeMap::new(),
        }
    }
}
impl FloatingSettings {
    fn clamp(&mut self) {
        self.opacity = self.opacity.clamp(20, 100);
        // 修改点(Step 1): 确保直接构造的 FloatingSize 也在 36..=160 有效范围内。
        self.size = self.size.clamped();
        if self
            .image
            .as_ref()
            .is_some_and(|p| p.as_os_str().is_empty())
        {
            self.image = None;
        }
        self.profile_images
            .retain(|id, path| !id.trim().is_empty() && !path.as_os_str().is_empty());
    }

    fn same_visuals_and_behavior(&self, other: &Self) -> bool {
        self.image == other.image
            && self.opacity == other.opacity
            && self.always_preview == other.always_preview
            && self.style == other.style
            && self.size == other.size
            && self.wheel_switch_profile == other.wheel_switch_profile
            && self.lock_position == other.lock_position
            && self.auto_hide_edge == other.auto_hide_edge
            && self.profile_images == other.profile_images
    }
}

/// Pure helper: cycle active profile ID on mouse wheel scroll (`delta < 0` next, `delta > 0` prev).
pub fn cycle_profile_id(
    profiles: &[(String, String)],
    active: Option<&str>,
    delta: i16,
) -> Option<String> {
    if profiles.len() < 2 || delta == 0 {
        return None;
    }
    let current_idx = active
        .and_then(|id| profiles.iter().position(|(pid, _)| pid == id))
        .unwrap_or(0);
    let len = profiles.len();
    let next_idx = if delta < 0 {
        (current_idx + 1) % len
    } else {
        (current_idx + len - 1) % len
    };
    Some(profiles[next_idx].0.clone())
}

/// Pure helper: allow dragging when unlocked, or when locked with `Shift` held.
pub const fn can_drag_floating(lock_position: bool, shift_down: bool) -> bool {
    !lock_position || shift_down
}

/// Pure helper: resolve bottom caption to active profile display name or localized fallback.
pub fn floating_caption(active_profile_name: Option<&str>, fallback: &str) -> String {
    match active_profile_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => name.to_owned(),
        None => fallback.to_owned(),
    }
}

/// Pure helper: resolve effective icon path for the active profile, falling back to global image.
pub fn resolve_effective_image<'a>(
    settings: &'a FloatingSettings,
    active_profile_id: Option<&str>,
) -> Option<&'a Path> {
    active_profile_id
        .and_then(|id| settings.profile_images.get(id))
        .map(PathBuf::as_path)
        .or(settings.image.as_deref())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapEdge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Pure helper: check the high bit of Win32 `GetAsyncKeyState` to test real-time key state
/// (independent of thread message queue state, preventing stale `GetKeyState` reads during OLE drops).
pub const fn is_async_key_pressed(state: i16) -> bool {
    ((state as u16) & 0x8000) != 0
}

/// Pure helper: remove `profile_images` entries whose profile IDs no longer exist in the catalog.
pub fn prune_stale_profile_images(
    settings: &mut FloatingSettings,
    valid_profile_ids: &HashSet<String>,
) {
    settings
        .profile_images
        .retain(|id, _| valid_profile_ids.contains(id));
}

/// Pure helper: clamp a square floating target window to a monitor work-area rectangle without overflow.
pub fn clamp_pos_to_work_rect(x: i32, y: i32, size: i32, work: WorkRect) -> (i32, i32) {
    let size = i64::from(size.max(1));
    let left = i64::from(work.left);
    let top = i64::from(work.top);
    let right = i64::from(work.right);
    let bottom = i64::from(work.bottom);
    let max_x = (right - size).max(left);
    let max_y = (bottom - size).max(top);
    let cx = i64::from(x)
        .clamp(left, max_x)
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let cy = i64::from(y)
        .clamp(top, max_y)
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    (cx, cy)
}

/// Pure helper: detect whether a square window at `(x, y)` with `size` sits within `threshold`
/// pixels of a monitor work-area edge, picking the closest edge near corners.
/// Uses 64-bit saturating math so extreme multi-monitor negative coordinates never overflow.
pub fn detect_snap_edge(
    x: i32,
    y: i32,
    size: i32,
    work: WorkRect,
    threshold: i32,
) -> Option<SnapEdge> {
    let x = i64::from(x);
    let y = i64::from(y);
    let size = i64::from(size.max(0));
    let left = i64::from(work.left);
    let top = i64::from(work.top);
    let right = i64::from(work.right);
    let bottom = i64::from(work.bottom);
    let threshold = i64::from(threshold.max(0));
    let x_end = x.saturating_add(size);
    let y_end = y.saturating_add(size);
    let candidates = [
        (SnapEdge::Left, if x <= left { 0 } else { x - left }),
        (
            SnapEdge::Right,
            if x_end >= right { 0 } else { right - x_end },
        ),
        (SnapEdge::Top, if y <= top { 0 } else { y - top }),
        (
            SnapEdge::Bottom,
            if y_end >= bottom { 0 } else { bottom - y_end },
        ),
    ];
    candidates
        .into_iter()
        .filter(|&(_, dist)| dist <= threshold)
        .min_by_key(|&(_, dist)| dist)
        .map(|(edge, _)| edge)
}

/// Pure helper: compute expanded position flush with the snapped work-area edge.
pub fn expanded_edge_pos(x: i32, y: i32, size: i32, work: WorkRect, edge: SnapEdge) -> (i32, i32) {
    let (cx, cy) = clamp_pos_to_work_rect(x, y, size, work);
    let size64 = i64::from(size.max(0));
    let max_x = (i64::from(work.right) - size64)
        .max(i64::from(work.left))
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let max_y = (i64::from(work.bottom) - size64)
        .max(i64::from(work.top))
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    match edge {
        SnapEdge::Left => (work.left, cy),
        SnapEdge::Right => (max_x, cy),
        SnapEdge::Top => (cx, work.top),
        SnapEdge::Bottom => (cx, max_y),
    }
}

/// Pure helper: compute collapsed peek-strip `(x, y, width, height)` inside the work area.
pub fn collapsed_edge_rect(
    expanded_x: i32,
    expanded_y: i32,
    size: i32,
    work: WorkRect,
    edge: SnapEdge,
    peek: i32,
) -> (i32, i32, i32, i32) {
    let size = size.max(1);
    let peek = peek.clamp(4, size.max(4));
    let (ex, ey) = expanded_edge_pos(expanded_x, expanded_y, size, work, edge);
    match edge {
        SnapEdge::Left => (work.left, ey, peek, size),
        SnapEdge::Right => (work.right.saturating_sub(peek), ey, peek, size),
        SnapEdge::Top => (ex, work.top, size, peek),
        SnapEdge::Bottom => (ex, work.bottom.saturating_sub(peek), size, peek),
    }
}

const fn collapsed_opacity(opacity: u8) -> u8 {
    let scaled = (opacity as u16 * 55) / 100;
    if scaled < 20 {
        20
    } else if scaled > 100 {
        100
    } else {
        scaled as u8
    }
}

/// Pure helper: resolve the effective layered opacity for expanded vs edge-collapsed states.
pub const fn effective_floating_opacity(opacity: u8, collapsed: bool) -> u8 {
    let clamped = if opacity < 20 {
        20
    } else if opacity > 100 {
        100
    } else {
        opacity
    };
    if collapsed {
        collapsed_opacity(clamped)
    } else {
        clamped
    }
}

pub fn load_settings(path: &Path) -> io::Result<FloatingSettings> {
    match fs::read(path) {
        Ok(bytes) => {
            let mut settings: FloatingSettings = serde_json::from_slice(&bytes)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            settings.clamp();
            if settings.image.as_deref().is_some_and(is_unsafe_local_path) {
                settings.image = None;
            }
            settings
                .profile_images
                .retain(|_, path| !is_unsafe_local_path(path));
            Ok(settings)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(FloatingSettings::default()),
        Err(err) => Err(err),
    }
}

pub fn save_settings(path: &Path, settings: &FloatingSettings) -> io::Result<()> {
    let _guard = SETTINGS_LOCK
        .lock()
        .map_err(|_| io::Error::other("floating settings lock poisoned"))?;
    save_settings_unlocked(path, settings)
}

fn update_settings(path: &Path, update: impl FnOnce(&mut FloatingSettings)) -> io::Result<()> {
    let _guard = SETTINGS_LOCK
        .lock()
        .map_err(|_| io::Error::other("floating settings lock poisoned"))?;
    let mut settings = load_settings(path)?;
    update(&mut settings);
    save_settings_unlocked(path, &settings)
}

fn save_settings_unlocked(path: &Path, settings: &FloatingSettings) -> io::Result<()> {
    let mut value = settings.clone();
    value.clamp();
    let bytes = serde_json::to_vec(&value).map_err(io::Error::other)?;
    write_atomic_replace(path, &bytes)
}

pub fn physical_size(logical: i32, dpi: u32) -> i32 {
    ((logical as i64 * dpi as i64 + 48) / 96).clamp(1, i32::MAX as i64) as i32
}

pub fn enable_per_monitor_dpi() -> io::Result<()> {
    unsafe {
        if GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())
            != DPI_AWARENESS_PER_MONITOR_AWARE
            && SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0
            && GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())
                != DPI_AWARENESS_PER_MONITOR_AWARE
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

thread_local! {
    static WINDOW: RefCell<Option<Target>> = const { RefCell::new(None) };
    static DROPS: RefCell<Option<Sender<WorkerMessage>>> = const { RefCell::new(None) };
}
enum WorkerMessage {
    Drop(Vec<PathBuf>),
    CtrlDropWatch(Vec<PathBuf>),
    SavePosition((i32, i32)),
    // 修改点(Step 1): 支持悬浮窗 Ctrl+滚轮缩放后异步落盘并同步设置页滑块。
    SaveSize(FloatingSize),
    SwitchProfile(String),
}
struct Target {
    hwnd: HWND,
    app: AppHandle,
    settings: FloatingSettings,
    active_profile_id: Option<String>,
    active_profile_name: Option<String>,
    loaded_image_path: Option<PathBuf>,
    custom_image: Option<Arc<DecodedImage>>,
    hovered: bool,
    dragging: bool,
    menu_open: bool,
    snapped_edge: Option<SnapEdge>,
    edge_collapsed: bool,
    drop_worker: Option<thread::JoinHandle<()>>,
}
pub struct FloatingTarget;
impl FloatingTarget {
    pub fn visible() -> bool {
        let hwnd = WINDOW.with_borrow(|w| w.as_ref().map(|t| t.hwnd));
        hwnd.is_some_and(|hwnd| !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) != 0 })
    }
    pub fn toggle() -> io::Result<()> {
        let hwnd = WINDOW
            .with_borrow(|w| w.as_ref().map(|t| t.hwnd))
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
        // Query Win32 visibility strictly outside any WINDOW RefCell borrow.
        let visible = unsafe { IsWindowVisible(hwnd) != 0 };
        let needs_expand = WINDOW.with_borrow_mut(|w| {
            let target = w
                .as_mut()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
            let needs_expand = visible && target.edge_collapsed;
            if visible {
                target.hovered = false;
                target.dragging = false;
            }
            Ok::<_, io::Error>(needs_expand)
        })?;
        // Release WINDOW borrow before ShowWindow because WM_SHOWWINDOW runs synchronously.
        unsafe {
            if needs_expand {
                expand_from_edge(hwnd);
            }
            if visible {
                KillTimer(hwnd, HOVER_TIMER_ID);
            }
            ShowWindow(hwnd, if visible { SW_HIDE } else { SW_SHOWNOACTIVATE });
            if !visible {
                sync_edge_snap_state(hwnd);
            }
        }
        Ok(())
    }
}

fn notify_main_thread(app: &AppHandle, notes: crate::commands::Notices) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || crate::tray::notify(&handle, notes));
}

fn active_profile_from_host<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> (Option<String>, Option<String>) {
    let Some((profiles, selected)) = app
        .try_state::<DesktopHost>()
        .and_then(|host| host.profile_menu_snapshot())
    else {
        return (None, None);
    };
    let name = selected.as_deref().and_then(|id| {
        profiles
            .iter()
            .find(|(pid, _)| pid == id)
            .map(|(_, name)| name.clone())
    });
    (selected, name)
}

fn apply_active_profile_on_window_thread(active_id: Option<String>, active_name: Option<String>) {
    let hwnd = WINDOW.with_borrow_mut(|slot| {
        let target = slot.as_mut()?;
        if target.active_profile_id == active_id && target.active_profile_name == active_name {
            return None;
        }
        target.active_profile_id = active_id;
        target.active_profile_name = active_name;
        Some(target.hwnd)
    });
    if let Some(hwnd) = hwnd {
        reload_effective_image_on_window_thread(false);
        // SAFETY: called on the floating target owner thread with a live HWND.
        unsafe {
            InvalidateRect(hwnd, null(), 0);
        }
    }
}

/// Refresh the floating target's displayed active profile name and per-profile icon.
pub fn sync_active_profile<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let (id, name) = active_profile_from_host(&handle);
        apply_active_profile_on_window_thread(id, name);
    });
}

/// Restore the floating target from persisted `floating.json` (e.g. if Settings closes unsaved).
pub fn reload_saved_settings<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let settings_file = app.state::<DataPaths>().root.join("floating.json");
    let Ok(saved) = load_settings(&settings_file) else {
        return;
    };
    let _ = app.run_on_main_thread(move || {
        let needs_apply = WINDOW.with_borrow(|slot| {
            slot.as_ref()
                .is_some_and(|t| !t.settings.same_visuals_and_behavior(&saved))
        });
        if needs_apply {
            apply_live_settings_on_window_thread(saved, false);
        }
    });
}

fn reload_effective_image_on_window_thread(force: bool) {
    let plan = WINDOW.with_borrow(|slot| {
        let target = slot.as_ref()?;
        let desired =
            resolve_effective_image(&target.settings, target.active_profile_id.as_deref())
                .map(Path::to_path_buf);
        if !force
            && desired == target.loaded_image_path
            && (desired.is_none() || target.custom_image.is_some())
        {
            return None;
        }
        Some((
            target.settings.clone(),
            target.active_profile_id.clone(),
            desired,
        ))
    });
    let Some((settings, active_profile_id, desired)) = plan else {
        return;
    };
    // Decode image via WIC strictly outside any WINDOW RefCell borrow (COM STA can pump messages).
    let (loaded_path, decoded) = load_effective_image(&settings, active_profile_id.as_deref());
    WINDOW.with_borrow_mut(|slot| {
        if let Some(target) = slot {
            let still_desired =
                resolve_effective_image(&target.settings, target.active_profile_id.as_deref())
                    .map(Path::to_path_buf);
            if still_desired == desired {
                target.loaded_image_path = loaded_path;
                target.custom_image = decoded.map(Arc::new);
            }
        }
    });
}

fn apply_live_settings_on_window_thread(mut value: FloatingSettings, force_image_reload: bool) {
    value.clamp();
    if value.image.as_deref().is_some_and(is_unsafe_local_path) {
        value.image = None;
    }
    value
        .profile_images
        .retain(|_, path| !is_unsafe_local_path(path));
    let action = WINDOW.with_borrow_mut(|slot| {
        let target = slot.as_mut()?;
        let old_size = target.settings.size;
        value.position = target.settings.position;
        target.settings = value;
        Some((
            target.hwnd,
            old_size != target.settings.size,
            target.settings.size,
            target.settings.opacity,
            target.edge_collapsed,
        ))
    });
    if let Some((hwnd, size_changed, size, opacity, collapsed)) = action {
        reload_effective_image_on_window_thread(force_image_reload);
        // SAFETY: runs on the floating target owner thread with its live HWND.
        unsafe {
            let dpi = GetDpiForWindow(hwnd).max(96);
            if size_changed && !collapsed {
                let phys = physical_size(size.logical_px(), dpi);
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    phys,
                    phys,
                    SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
                );
                set_body_region(hwnd, size, dpi);
            }
            sync_edge_snap_state(hwnd);
            let still_collapsed =
                WINDOW.with_borrow(|slot| slot.as_ref().is_some_and(|t| t.edge_collapsed));
            set_opacity(hwnd, effective_floating_opacity(opacity, still_collapsed));
            InvalidateRect(hwnd, null(), 0);
        }
    }
}

#[tauri::command(async)]
pub fn get_floating_settings(
    paths: tauri::State<'_, DataPaths>,
) -> Result<FloatingSettings, String> {
    load_settings(&paths.root.join("floating.json")).map_err(|_| "settings.unavailable".into())
}

#[tauri::command(async)]
pub fn preview_floating_settings(
    app: tauri::AppHandle<impl tauri::Runtime>,
    settings: FloatingSettings,
) -> Result<(), String> {
    app.run_on_main_thread(move || {
        apply_live_settings_on_window_thread(settings, false);
    })
    .map_err(|_| "settings.save_failed".to_owned())
}

#[tauri::command(async)]
pub fn set_floating_settings(
    app: tauri::AppHandle<impl tauri::Runtime>,
    settings: FloatingSettings,
    paths: tauri::State<'_, DataPaths>,
) -> Result<(), String> {
    let mut value = settings;
    value.clamp();
    // Auto-prune stale per-profile image entries belonging to deleted profiles before validation.
    if let Some(valid_ids) = app
        .try_state::<DesktopHost>()
        .and_then(|host| host.profile_ids_snapshot())
    {
        prune_stale_profile_images(&mut value, &valid_ids);
    }
    if value.profile_images.len() > MAX_PROFILE_IMAGES
        || value
            .image
            .as_ref()
            .is_some_and(|path| is_unsafe_local_path(path) || !valid_image(path))
        || value
            .profile_images
            .values()
            .any(|path| is_unsafe_local_path(path) || !valid_image(path))
    {
        return Err("drop.image_unavailable".into());
    }
    let settings_file = paths.root.join("floating.json");
    update_settings(&settings_file, |current| {
        value.position = current.position;
        *current = value.clone();
    })
    .map_err(|_| "settings.save_failed".to_owned())?;
    app.run_on_main_thread(move || {
        apply_live_settings_on_window_thread(value, true);
    })
    .map_err(|_| "settings.save_failed".to_owned())?;
    Ok(())
}

fn downsample_if_needed(image: DecodedImage) -> DecodedImage {
    if image.width <= MAX_CACHED_ICON_DIM && image.height <= MAX_CACHED_ICON_DIM {
        return image;
    }
    let max_side = image.width.max(image.height) as f32;
    let scale = MAX_CACHED_ICON_DIM as f32 / max_side;
    let dst_w = ((image.width as f32 * scale).round() as u32).clamp(1, MAX_CACHED_ICON_DIM);
    let dst_h = ((image.height as f32 * scale).round() as u32).clamp(1, MAX_CACHED_ICON_DIM);
    let mut pixels = vec![0u8; (dst_w * dst_h * 4) as usize];
    for y in 0..dst_h {
        for x in 0..dst_w {
            let [b, g, r, a] = sample_image_bilinear(&image, x, y, dst_w, dst_h);
            let idx = ((y * dst_w + x) * 4) as usize;
            pixels[idx] = b;
            pixels[idx + 1] = g;
            pixels[idx + 2] = r;
            pixels[idx + 3] = a;
        }
    }
    DecodedImage {
        width: dst_w,
        height: dst_h,
        pixels,
    }
}

fn load_custom_image(path: &Path) -> Option<DecodedImage> {
    if is_unsafe_local_path(path) {
        return None;
    }
    decode_image_bgra(path).ok().map(downsample_if_needed)
}

fn load_effective_image(
    settings: &FloatingSettings,
    active_profile_id: Option<&str>,
) -> (Option<PathBuf>, Option<DecodedImage>) {
    if let Some(profile_path) = active_profile_id.and_then(|id| settings.profile_images.get(id)) {
        if let Some(decoded) = load_custom_image(profile_path) {
            return (Some(profile_path.clone()), Some(decoded));
        }
    }
    if let Some(global_path) = settings.image.as_deref() {
        if let Some(decoded) = load_custom_image(global_path) {
            return (Some(global_path.to_path_buf()), Some(decoded));
        }
    }
    (None, None)
}

fn valid_image(path: &Path) -> bool {
    !is_unsafe_local_path(path) && decode_image_bgra(path).is_ok()
}

pub fn install(app: &AppHandle) -> io::Result<()> {
    SHUTTING_DOWN.store(false, Ordering::Release);
    let paths = app.state::<DataPaths>();
    let settings_file = paths.root.join("floating.json");
    let settings = load_settings(&settings_file)?;
    let (tx, rx) = mpsc::channel::<WorkerMessage>();
    DROPS.with(|slot| *slot.borrow_mut() = Some(tx));
    let handle = app.clone();
    let settings_file_for_worker = settings_file.clone();
    let worker = match thread::Builder::new()
        .name("drop-router".into())
        .spawn(move || {
            while let Ok(message) = rx.recv() {
                match message {
                    WorkerMessage::Drop(paths) => {
                        let host = handle.state::<DesktopHost>();
                        host.drop_paths(&handle, paths);
                    }
                    WorkerMessage::CtrlDropWatch(paths) => {
                        let host = handle.state::<DesktopHost>();
                        host.add_ctrl_drop_watches(&handle, paths);
                    }
                    WorkerMessage::SavePosition(position) => {
                        if update_settings(&settings_file_for_worker, |settings| {
                            settings.position = Some(position);
                        })
                        .is_err()
                        {
                            notify_main_thread(
                                &handle,
                                crate::commands::Notices {
                                    failures: 1,
                                    detail: Some("settings.save_failed"),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    // 修改点(Step 1): 持久化 Ctrl+滚轮缩放后的尺寸并广播给打开的设置窗口。
                    WorkerMessage::SaveSize(size) => {
                        if update_settings(&settings_file_for_worker, |settings| {
                            settings.size = size.clamped();
                        })
                        .is_err()
                        {
                            notify_main_thread(
                                &handle,
                                crate::commands::Notices {
                                    failures: 1,
                                    detail: Some("settings.save_failed"),
                                    ..Default::default()
                                },
                            );
                        } else {
                            crate::lifecycle::emit_host_state_changed(&handle, "floating");
                        }
                    }
                    WorkerMessage::SwitchProfile(profile_id) => {
                        let host = handle.state::<DesktopHost>();
                        if host.switch_profile(&profile_id).is_err() {
                            notify_main_thread(
                                &handle,
                                crate::commands::Notices {
                                    failures: 1,
                                    detail: Some("floating.switch_failed"),
                                    ..Default::default()
                                },
                            );
                        } else {
                            crate::lifecycle::emit_host_state_changed(&handle, "profiles");
                        }
                        // Always reconcile floating caption & per-profile icon with committed host state.
                        sync_active_profile(&handle);
                    }
                }
            }
        }) {
        Ok(worker) => worker,
        Err(error) => {
            DROPS.with_borrow_mut(|sender| {
                sender.take();
            });
            return Err(error);
        }
    };
    unsafe {
        let module = GetModuleHandleW(null());
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszClassName: w!("HAJIMI.Drop.Floating"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            DROPS.with_borrow_mut(|sender| {
                sender.take();
            });
            let _ = worker.join();
            return Err(io::Error::last_os_error());
        }
        let (active_profile_id, active_profile_name) = active_profile_from_host(app);
        let initial_logical = settings.size.logical_px();
        WINDOW.with(|slot| {
            *slot.borrow_mut() = Some(Target {
                hwnd: null_mut(),
                app: app.clone(),
                settings,
                active_profile_id,
                active_profile_name,
                loaded_image_path: None,
                custom_image: None,
                hovered: false,
                dragging: false,
                menu_open: false,
                snapped_edge: None,
                edge_collapsed: false,
                drop_worker: Some(worker),
            })
        });
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class.lpszClassName,
            w!("HAJIMI-Drop"),
            WS_POPUP,
            0,
            0,
            initial_logical,
            initial_logical,
            null_mut(),
            null_mut(),
            module,
            null(),
        );
        if hwnd.is_null() {
            shutdown();
            return Err(io::Error::last_os_error());
        }
        WINDOW.with_borrow_mut(|slot| {
            if let Some(target) = slot {
                target.hwnd = hwnd;
            }
        });
        reload_effective_image_on_window_thread(true);
        DragAcceptFiles(hwnd, 1);
        let (opacity, floating_size, position) = WINDOW.with_borrow(|w| {
            w.as_ref().map_or((88, FloatingSize::default(), None), |t| {
                (t.settings.opacity, t.settings.size, t.settings.position)
            })
        });
        let dpi = GetDpiForWindow(hwnd).max(96);
        let size = physical_size(floating_size.logical_px(), dpi);
        let (raw_x, raw_y) = position.unwrap_or_else(|| {
            if let Some(work) = monitor_work_rect_for_point(0, 0) {
                (
                    work.right.saturating_sub(size).saturating_sub(32),
                    work.bottom.saturating_sub(size).saturating_sub(64),
                )
            } else {
                (
                    GetSystemMetrics(SM_CXSCREEN) - size - 32,
                    GetSystemMetrics(SM_CYSCREEN) - size - 64,
                )
            }
        });
        let (x, y) = monitor_work_rect_for_point(raw_x, raw_y).map_or((raw_x, raw_y), |work| {
            clamp_pos_to_work_rect(raw_x, raw_y, size, work)
        });
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            size,
            size,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
        // Re-query DPI & work area on the destination monitor for mixed-DPI multi-monitor setups.
        let final_dpi = GetDpiForWindow(hwnd).max(96);
        let final_size = physical_size(floating_size.logical_px(), final_dpi);
        let (final_x, final_y) = monitor_work_rect(hwnd).map_or((x, y), |work| {
            clamp_pos_to_work_rect(x, y, final_size, work)
        });
        if (final_x, final_y) != (x, y) || final_size != size {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                final_x,
                final_y,
                final_size,
                final_size,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        WINDOW.with_borrow_mut(|slot| {
            if let Some(target) = slot {
                target.settings.position = Some((final_x, final_y));
            }
        });
        if !set_opacity(hwnd, opacity) || !set_body_region(hwnd, floating_size, final_dpi) {
            shutdown();
            return Err(io::Error::other(
                "floating window shape or opacity unavailable",
            ));
        }
        if crate::startup::initial_floating_visible(&paths.root.join(crate::startup::STARTUP_FILE))
        {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            sync_edge_snap_state(hwnd);
            UpdateWindow(hwnd);
        }
        Ok(())
    }
}

pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::Release);
    let target = WINDOW.with_borrow_mut(Option::take);
    let sender = DROPS.with_borrow_mut(Option::take);
    drop(sender);
    if let Some(mut target) = target {
        if !target.hwnd.is_null() {
            unsafe {
                DragAcceptFiles(target.hwnd, 0);
                DestroyWindow(target.hwnd);
            }
        }
        if let Some(worker) = target.drop_worker.take() {
            let _ = worker.join();
        }
        target.custom_image.take();
        #[cfg(feature = "lifecycle-probe")]
        {
            let process = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
            let (gdi, user) = unsafe {
                (
                    windows_sys::Win32::System::Threading::GetGuiResources(
                        process,
                        windows_sys::Win32::System::Threading::GR_GDIOBJECTS,
                    ),
                    windows_sys::Win32::System::Threading::GetGuiResources(
                        process,
                        windows_sys::Win32::System::Threading::GR_USEROBJECTS,
                    ),
                )
            };
            crate::probe::record(
                &target.app,
                &format!("floating_destroyed gdi={gdi} user={user}"),
            );
        }
    }
}

#[cfg(feature = "lifecycle-probe")]
pub struct ProbeGeometry {
    pub hwnd: usize,
    pub dpi: u32,
    pub width: i32,
    pub height: i32,
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    pub gdi: u32,
    pub user: u32,
}

#[cfg(feature = "lifecycle-probe")]
pub fn probe_geometry() -> Option<ProbeGeometry> {
    let hwnd = WINDOW.with_borrow(|slot| slot.as_ref().map(|target| target.hwnd))?;
    // SAFETY: called on owner thread outside WINDOW borrow with live HWND.
    unsafe {
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect);
        let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
        Some(ProbeGeometry {
            hwnd: hwnd as usize,
            dpi: GetDpiForWindow(hwnd),
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
            x: rect.left,
            y: rect.top,
            visible: IsWindowVisible(hwnd) != 0,
            gdi: windows_sys::Win32::System::Threading::GetGuiResources(
                process,
                windows_sys::Win32::System::Threading::GR_GDIOBJECTS,
            ),
            user: windows_sys::Win32::System::Threading::GetGuiResources(
                process,
                windows_sys::Win32::System::Threading::GR_USEROBJECTS,
            ),
        })
    }
}

// Only sample the target's own redirected paint DC during the explicit probe repaint.
#[cfg(feature = "lifecycle-probe")]
thread_local! {
    static PAINT_SAMPLE: std::cell::Cell<Option<(u32, u32)>> = const { std::cell::Cell::new(None) };
}

#[cfg(feature = "lifecycle-probe")]
pub fn probe_body(app: &AppHandle, opacity: u8) -> io::Result<()> {
    let target = probe_geometry().ok_or_else(|| io::Error::other("missing target"))?;
    let hwnd = target.hwnd as HWND;
    let mid = target.width / 2;
    let inset = physical_size(8, target.dpi);
    // SAFETY: on the owner thread, inspect only this probe's HWND and our own region copy.
    unsafe {
        let (mut alpha, mut flags) = (0, 0);
        if GetLayeredWindowAttributes(hwnd, null_mut(), &mut alpha, &mut flags) == 0
            || flags != LWA_ALPHA
            || alpha != (255 * u16::from(opacity) / 100) as u8
            || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_ACCEPTFILES == 0
        {
            return Err(io::Error::other("unexpected opacity or file acceptance"));
        }
        let region = CreateRectRgn(0, 0, 0, 0);
        if region.is_null() {
            return Err(io::Error::other("cannot allocate probe region"));
        }
        let shape_ok = GetWindowRgn(hwnd, region) != 0
            && PtInRegion(region, mid, mid) != 0
            && PtInRegion(region, mid, mid / 2) != 0
            && PtInRegion(region, inset, inset) == 0
            && PtInRegion(region, mid, inset - 1) == 0;
        DeleteObject(region);
        if !shape_ok {
            return Err(io::Error::other("unexpected floating window region"));
        }
        if target.visible {
            PAINT_SAMPLE.set(Some((CLR_INVALID, CLR_INVALID)));
            InvalidateRect(hwnd, null(), 0);
            UpdateWindow(hwnd);
            let (center, beside) = PAINT_SAMPLE
                .take()
                .ok_or_else(|| io::Error::other("missing paint sample"))?;
            let (style, floating_size, hovered, has_image) = WINDOW.with_borrow(|slot| {
                slot.as_ref().map_or(
                    (
                        FloatingStyle::default(),
                        FloatingSize::default(),
                        false,
                        false,
                    ),
                    |t| {
                        (
                            t.settings.style,
                            t.settings.size,
                            t.hovered,
                            t.custom_image.is_some(),
                        )
                    },
                )
            });
            let dpi = target.dpi.max(96);
            let rect = body_rect(floating_size, dpi);
            let expected_beside = sample_pixel(
                style,
                hovered,
                rect.right - rect.left,
                rect.bottom - rect.top,
                physical_size(floating_size.corner_diameter_logical(), dpi) as f32 * 0.5,
                !floating_size.shows_caption(),
                mid - rect.left,
                mid / 2 - rect.top,
            )
            .to_colorref();
            let invalid = |pixel: u32| [CLR_INVALID, 0xff00ff, 0].contains(&pixel);
            if invalid(center) || invalid(beside) || (!has_image && beside != expected_beside) {
                return Err(io::Error::other(format!(
                    "unexpected target paint: {center:x}, {beside:x}"
                )));
            }
            crate::probe::record(
                app,
                &format!("floating_paint center={center:06x} beside={beside:06x} alpha={alpha}"),
            );
        }
    }
    Ok(())
}

#[cfg(feature = "lifecycle-probe")]
pub fn probe_move_position(x: i32, y: i32) -> io::Result<(i32, i32)> {
    let hwnd = WINDOW.with_borrow(|slot| slot.as_ref().map(|target| target.hwnd));
    let hwnd = hwnd.ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
    unsafe {
        if SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        // This is the native completion notification generated by an interactive move.
        SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0);
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((rect.left, rect.top))
    }
}

/// Feed the real HWND's WM_DROPFILES receiver with a private HDROP fixture. This exercises the
/// shell-message decoder and asynchronous routing path, but is not evidence of Explorer input.
#[cfg(feature = "lifecycle-probe")]
pub fn probe_drop(app: &AppHandle, paths: &[PathBuf]) -> io::Result<()> {
    let paths = paths.to_owned();
    let (done, result) = mpsc::sync_channel(1);
    app.run_on_main_thread(move || {
        let _ = done.send(probe_drop_on_window_thread(&paths));
    })
    .map_err(|_| io::Error::other("window thread unavailable"))?;
    match result.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(result) => result,
        Err(_) => Err(io::Error::from(io::ErrorKind::TimedOut)),
    }
}

#[cfg(feature = "lifecycle-probe")]
fn probe_drop_on_window_thread(paths: &[PathBuf]) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
        UI::WindowsAndMessaging::{SendMessageW, WM_DROPFILES},
    };
    let hwnd = WINDOW.with_borrow(|slot| slot.as_ref().map(|target| target.hwnd));
    let hwnd = hwnd.ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
    let mut encoded = Vec::new();
    for path in paths {
        encoded.extend(path.as_os_str().encode_wide());
        encoded.push(0);
    }
    encoded.push(0);
    let header_size = std::mem::size_of::<DROPFILES>();
    let bytes = header_size + encoded.len() * std::mem::size_of::<u16>();
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if memory.is_null() {
            return Err(io::Error::last_os_error());
        }
        let buffer = GlobalLock(memory).cast::<u8>();
        if buffer.is_null() {
            GlobalFree(memory);
            return Err(io::Error::last_os_error());
        }
        let header = DROPFILES {
            pFiles: header_size as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: 0,
            fWide: 1,
        };
        std::ptr::copy_nonoverlapping(
            (&header as *const DROPFILES).cast::<u8>(),
            buffer,
            header_size,
        );
        std::ptr::copy_nonoverlapping(
            encoded.as_ptr().cast::<u8>(),
            buffer.add(header_size),
            bytes - header_size,
        );
        GlobalUnlock(memory);
        // The actual window procedure owns this handle from WM_DROPFILES through DragFinish.
        SendMessageW(hwnd, WM_DROPFILES, memory as WPARAM, 0);
    }
    Ok(())
}

// The region clips both paint and input. Alpha controls the entire body, including any
// magenta pixels a user chose for their BMP. No pixel in the body is a transparency key.
unsafe fn set_opacity(hwnd: HWND, opacity: u8) -> bool {
    SetLayeredWindowAttributes(hwnd, 0, (255 * u16::from(opacity) / 100) as u8, LWA_ALPHA) != 0
}

// 修改点(Step 1): 内边距按逻辑尺寸比例缩放，小尺寸下保留足够绘制面积。
fn body_rect(size: FloatingSize, dpi: u32) -> RECT {
    let inset = physical_size(size.inset_logical(), dpi);
    let end = physical_size(size.logical_px(), dpi) - inset;
    RECT {
        left: inset,
        top: inset,
        right: end,
        bottom: end,
    }
}

unsafe fn rounded_region(size: FloatingSize, dpi: u32) -> HRGN {
    let rect = body_rect(size, dpi);
    let diameter = physical_size(size.corner_diameter_logical(), dpi);
    CreateRoundRectRgn(
        rect.left,
        rect.top,
        rect.right,
        rect.bottom,
        diameter,
        diameter,
    )
}

unsafe fn set_body_region(hwnd: HWND, size: FloatingSize, dpi: u32) -> bool {
    let region = rounded_region(size, dpi.max(96));
    if region.is_null() {
        return false;
    }
    // SetWindowRgn transfers ownership to USER32 only on success.
    if SetWindowRgn(hwnd, region, 1) == 0 {
        DeleteObject(region);
        return false;
    }
    true
}

unsafe fn set_collapsed_region(hwnd: HWND, width: i32, height: i32, dpi: u32) -> bool {
    let diameter = physical_size(8, dpi.max(96)).min(width.min(height));
    let region = CreateRoundRectRgn(0, 0, width, height, diameter, diameter);
    if region.is_null() {
        return false;
    }
    if SetWindowRgn(hwnd, region, 1) == 0 {
        DeleteObject(region);
        return false;
    }
    true
}

unsafe fn monitor_work_rect(hwnd: HWND) -> Option<WorkRect> {
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    monitor_work_rect_from_handle(monitor)
}

unsafe fn monitor_work_rect_for_point(x: i32, y: i32) -> Option<WorkRect> {
    let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
    monitor_work_rect_from_handle(monitor)
}

unsafe fn monitor_work_rect_from_handle(monitor: HMONITOR) -> Option<WorkRect> {
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut info) == 0 {
        return None;
    }
    Some(WorkRect {
        left: info.rcWork.left,
        top: info.rcWork.top,
        right: info.rcWork.right,
        bottom: info.rcWork.bottom,
    })
}

unsafe fn current_expanded_pos(hwnd: HWND) -> (i32, i32) {
    let saved = WINDOW.with_borrow(|slot| slot.as_ref().and_then(|t| t.settings.position));
    if let Some(pos) = saved {
        return pos;
    }
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect) != 0 {
        (rect.left, rect.top)
    } else {
        (0, 0)
    }
}

unsafe fn expand_from_edge(hwnd: HWND) {
    let state = WINDOW.with_borrow_mut(|slot| {
        let target = slot.as_mut()?;
        if !target.edge_collapsed {
            return None;
        }
        target.edge_collapsed = false;
        Some((
            target.settings.size,
            target.settings.opacity,
            target.settings.position,
            target.snapped_edge,
        ))
    });
    let Some((size, opacity, saved_pos, edge)) = state else {
        return;
    };
    let dpi = GetDpiForWindow(hwnd).max(96);
    let phys = physical_size(size.logical_px(), dpi);
    let (raw_x, raw_y) = saved_pos.unwrap_or_else(|| current_expanded_pos(hwnd));
    let (ex, ey) = match (edge, monitor_work_rect(hwnd)) {
        (Some(edge), Some(work)) => expanded_edge_pos(raw_x, raw_y, phys, work, edge),
        _ => (raw_x, raw_y),
    };
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        ex,
        ey,
        phys,
        phys,
        SWP_NOACTIVATE | SWP_NOZORDER,
    );
    set_body_region(hwnd, size, dpi);
    set_opacity(hwnd, opacity);
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn collapse_to_edge(hwnd: HWND, edge: SnapEdge) {
    let state = WINDOW.with_borrow_mut(|slot| {
        let target = slot.as_mut()?;
        if target.edge_collapsed || !target.settings.auto_hide_edge {
            return None;
        }
        target.edge_collapsed = true;
        target.hovered = false;
        Some((
            target.settings.size,
            target.settings.opacity,
            target.settings.position,
        ))
    });
    let Some((size, opacity, saved_pos)) = state else {
        return;
    };
    let Some(work) = monitor_work_rect(hwnd) else {
        WINDOW.with_borrow_mut(|slot| {
            if let Some(t) = slot {
                t.edge_collapsed = false;
            }
        });
        return;
    };
    let dpi = GetDpiForWindow(hwnd).max(96);
    let phys = physical_size(size.logical_px(), dpi);
    let peek = physical_size(EDGE_PEEK_LOGICAL, dpi);
    let (raw_x, raw_y) = saved_pos.unwrap_or_else(|| current_expanded_pos(hwnd));
    let (cx, cy, cw, ch) = collapsed_edge_rect(raw_x, raw_y, phys, work, edge, peek);
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        cx,
        cy,
        cw,
        ch,
        SWP_NOACTIVATE | SWP_NOZORDER,
    );
    set_collapsed_region(hwnd, cw, ch, dpi);
    set_opacity(hwnd, collapsed_opacity(opacity));
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn sync_edge_snap_state(hwnd: HWND) {
    let snapshot = WINDOW.with_borrow(|slot| {
        slot.as_ref().map(|t| {
            (
                t.settings.auto_hide_edge,
                t.settings.size,
                t.edge_collapsed,
                t.hovered,
            )
        })
    });
    let Some((auto_hide, size, collapsed, hovered)) = snapshot else {
        return;
    };
    if !auto_hide {
        if collapsed {
            expand_from_edge(hwnd);
        }
        WINDOW.with_borrow_mut(|slot| {
            if let Some(t) = slot {
                t.snapped_edge = None;
            }
        });
        if !hovered {
            KillTimer(hwnd, HOVER_TIMER_ID);
        }
        return;
    }
    let dpi = GetDpiForWindow(hwnd).max(96);
    let phys = physical_size(size.logical_px(), dpi);
    let threshold = physical_size(EDGE_SNAP_THRESHOLD_LOGICAL, dpi);
    let (ex, ey) = current_expanded_pos(hwnd);
    let detected =
        monitor_work_rect(hwnd).and_then(|work| detect_snap_edge(ex, ey, phys, work, threshold));
    WINDOW.with_borrow_mut(|slot| {
        if let Some(t) = slot {
            t.snapped_edge = detected;
        }
    });
    if detected.is_some() && IsWindowVisible(hwnd) != 0 {
        SetTimer(hwnd, HOVER_TIMER_ID, HOVER_POLL_MS, None);
    } else {
        if collapsed {
            expand_from_edge(hwnd);
        }
        if !hovered {
            KillTimer(hwnd, HOVER_TIMER_ID);
        }
    }
}

fn sample_image_bilinear(image: &DecodedImage, x: u32, y: u32, dst_w: u32, dst_h: u32) -> [u8; 4] {
    if image.width == 1 && image.height == 1 {
        return [
            image.pixels[0],
            image.pixels[1],
            image.pixels[2],
            image.pixels[3],
        ];
    }
    let fx = ((x as f32 + 0.5) * image.width as f32 / dst_w.max(1) as f32 - 0.5)
        .clamp(0.0, (image.width - 1) as f32);
    let fy = ((y as f32 + 0.5) * image.height as f32 / dst_h.max(1) as f32 - 0.5)
        .clamp(0.0, (image.height - 1) as f32);
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(image.width - 1);
    let y1 = (y0 + 1).min(image.height - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let at = |px: u32, py: u32| -> [f32; 4] {
        let idx = ((py * image.width + px) * 4) as usize;
        [
            image.pixels[idx] as f32,
            image.pixels[idx + 1] as f32,
            image.pixels[idx + 2] as f32,
            image.pixels[idx + 3] as f32,
        ]
    };
    let c00 = at(x0, y0);
    let c10 = at(x1, y0);
    let c01 = at(x0, y1);
    let c11 = at(x1, y1);
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let top = c00[ch] + (c10[ch] - c00[ch]) * tx;
        let bottom = c01[ch] + (c11[ch] - c01[ch]) * tx;
        out[ch] = (top + (bottom - top) * ty).round().clamp(0.0, 255.0) as u8;
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

impl Rgb {
    const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    const fn to_bgra(self) -> u32 {
        0xff00_0000 | ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    #[cfg(any(test, feature = "lifecycle-probe"))]
    const fn to_colorref(self) -> u32 {
        ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }

    const fn to_gdi_colorref(self) -> u32 {
        ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }

    fn blend(self, overlay: Self, alpha: f32) -> Self {
        let a = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        Self {
            r: (self.r as f32 * inv + overlay.r as f32 * a).round() as u8,
            g: (self.g as f32 * inv + overlay.g as f32 * a).round() as u8,
            b: (self.b as f32 * inv + overlay.b as f32 * a).round() as u8,
        }
    }
}

#[derive(Clone, Copy)]
struct StylePalette {
    top: Rgb,
    bottom: Rgb,
    sheen: Rgb,
    sheen_strength: f32,
    border: Rgb,
    border_hover: Rgb,
    border_alpha: f32,
    icon: Rgb,
    icon_hover: Rgb,
    tray_base: Rgb,
    text: Rgb,
    glow: Rgb,
}

const fn palette_for(style: FloatingStyle) -> StylePalette {
    match style {
        FloatingStyle::Glass => StylePalette {
            top: Rgb::new(0x3a, 0x54, 0x6b),
            bottom: Rgb::new(0x1f, 0x33, 0x45),
            sheen: Rgb::new(0xe8, 0xf7, 0xff),
            sheen_strength: 0.22,
            border: Rgb::new(0xa6, 0xd8, 0xf5),
            border_hover: Rgb::new(0xd4, 0xf1, 0xff),
            border_alpha: 0.52,
            icon: Rgb::new(0x60, 0xcd, 0xff),
            icon_hover: Rgb::new(0x9a, 0xe2, 0xff),
            tray_base: Rgb::new(0xf2, 0xf9, 0xff),
            text: Rgb::new(0xf4, 0xfa, 0xff),
            glow: Rgb::new(0x60, 0xcd, 0xff),
        },
        FloatingStyle::FluentDark => StylePalette {
            top: Rgb::new(0x2b, 0x2b, 0x2b),
            bottom: Rgb::new(0x20, 0x20, 0x20),
            sheen: Rgb::new(0xff, 0xff, 0xff),
            sheen_strength: 0.08,
            border: Rgb::new(0x55, 0x55, 0x55),
            border_hover: Rgb::new(0x60, 0xcd, 0xff),
            border_alpha: 0.72,
            icon: Rgb::new(0x60, 0xcd, 0xff),
            icon_hover: Rgb::new(0x94, 0xde, 0xff),
            tray_base: Rgb::new(0xe8, 0xe8, 0xe8),
            text: Rgb::new(0xff, 0xff, 0xff),
            glow: Rgb::new(0x60, 0xcd, 0xff),
        },
        FloatingStyle::FluentLight => StylePalette {
            top: Rgb::new(0xfb, 0xfb, 0xfb),
            bottom: Rgb::new(0xeb, 0xeb, 0xeb),
            sheen: Rgb::new(0xff, 0xff, 0xff),
            sheen_strength: 0.28,
            border: Rgb::new(0xc4, 0xc4, 0xc4),
            border_hover: Rgb::new(0x00, 0x5f, 0xb8),
            border_alpha: 0.85,
            icon: Rgb::new(0x00, 0x5f, 0xb8),
            icon_hover: Rgb::new(0x00, 0x72, 0xd6),
            tray_base: Rgb::new(0x2d, 0x4a, 0x6b),
            text: Rgb::new(0x1b, 0x1b, 0x1b),
            glow: Rgb::new(0x00, 0x5f, 0xb8),
        },
        FloatingStyle::Classic => StylePalette {
            top: Rgb::new(0x1a, 0x76, 0x80),
            bottom: Rgb::new(0x12, 0x5d, 0x66),
            sheen: Rgb::new(0xc8, 0xf4, 0xf8),
            sheen_strength: 0.16,
            border: Rgb::new(0x62, 0xc4, 0xcf),
            border_hover: Rgb::new(0x9f, 0xe8, 0xf0),
            border_alpha: 0.62,
            icon: Rgb::new(0xff, 0xff, 0xff),
            icon_hover: Rgb::new(0xff, 0xff, 0xff),
            tray_base: Rgb::new(0xd8, 0xf4, 0xf7),
            text: Rgb::new(0xff, 0xff, 0xff),
            glow: Rgb::new(0x7c, 0xe8, 0xf2),
        },
    }
}

fn sd_round_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let outside = (qx.max(0.0).hypot(qy.max(0.0))) - r;
    let inside = qx.max(qy).min(0.0);
    outside + inside
}

fn sample_backdrop_pixel(
    style: FloatingStyle,
    hovered: bool,
    width: i32,
    height: i32,
    radius: f32,
    x: i32,
    y: i32,
) -> Rgb {
    let palette = palette_for(style);
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    let v = (py / h).clamp(0.0, 1.0);

    let mut color = palette.top.blend(palette.bottom, v);

    // Top specular glass/card sheen.
    if v < 0.44 {
        let t = (1.0 - v / 0.44).clamp(0.0, 1.0);
        let boost = if hovered { 0.07 } else { 0.0 };
        color = color.blend(palette.sheen, t * t * (palette.sheen_strength + boost));
    }

    // Subtle non-activating hover halo behind the centered drop glyph.
    if hovered {
        let gx = px - w * 0.5;
        let gy = py - h * 0.40;
        let gr = w * 0.38;
        let dist = gx.hypot(gy);
        if dist < gr {
            let falloff = 1.0 - dist / gr;
            color = color.blend(palette.glow, falloff * falloff * 0.24);
        }
    }

    // Anti-aliased inner 1px (DPI-scaled) rounded rim stroke matching rounded_region.
    let stroke = (w / 96.0).clamp(1.0, 2.5);
    let d_box = sd_round_box(
        px - w * 0.5,
        py - h * 0.5,
        w * 0.5 - 0.5,
        h * 0.5 - 0.5,
        radius,
    );
    if d_box <= 0.5 && d_box >= -(stroke + 1.0) {
        let inner_edge = (d_box + stroke + 0.5).clamp(0.0, 1.0);
        let outer_edge = (0.5 - d_box).clamp(0.0, 1.0);
        let rim_cov = inner_edge.min(outer_edge);
        let rim_color = if hovered {
            palette.border_hover
        } else {
            palette.border
        };
        let rim_alpha = if hovered {
            (palette.border_alpha + 0.28).min(0.95)
        } else {
            palette.border_alpha
        };
        color = color.blend(rim_color, rim_cov * rim_alpha);
    }

    color
}

// 修改点(Step 1 & Step 3): 小尺寸(<64px)自动光学居中；图形升级为与新「Fluent 蓝青晶体」图标一致的
// 圆角晶体收纳托槽 + 饱满圆润投递箭头 + 柔光高光层次。
#[allow(clippy::too_many_arguments)]
fn sample_pixel(
    style: FloatingStyle,
    hovered: bool,
    width: i32,
    height: i32,
    radius: f32,
    center_glyph: bool,
    x: i32,
    y: i32,
) -> Rgb {
    let palette = palette_for(style);
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;

    let mut color = sample_backdrop_pixel(style, hovered, width, height, radius, x, y);

    // 修改点：与新版 icon.svg 同源的「折页文档 + V 形收纳托槽」SDF 图形，兼容无标题小尺寸居中与 4 种内置样式。
    let scale = w.min(h) * 0.62;
    let px_per_unit = scale / 24.0;
    let cy = if center_glyph { h * 0.50 } else { h * 0.38 };
    let sx = (px - w * 0.50) / px_per_unit + 12.0;
    let sy = (py - cy) / px_per_unit + 12.0;

    // 1. 折页文档主体（右上切角 sx - sy <= 9.5，底部收进 V 形托槽上沿）
    let page_d = (7.5 - sx)
        .max(sx - 17.0)
        .max(4.5 - sy)
        .max(sy - 16.0)
        .max((sx - sy - 9.5) * std::f32::consts::FRAC_1_SQRT_2)
        * px_per_unit;
    let page_cov = (0.5 - page_d).clamp(0.0, 1.0);
    if page_cov > 0.0 {
        let page_base = if hovered {
            palette.tray_base.blend(palette.sheen, 0.25)
        } else {
            palette.tray_base
        };
        let page_v = ((sy - 4.5) / 11.5).clamp(0.0, 1.0);
        let page_col = page_base.blend(palette.bottom, page_v * 0.08);
        color = color.blend(page_col, page_cov * 0.94);

        // 右上折角三角形（sx >= 14.0 && sy <= 7.5）
        let fold_d = (14.0 - sx)
            .max(sy - 7.5)
            .max((sx - sy - 9.5) * std::f32::consts::FRAC_1_SQRT_2)
            * px_per_unit;
        let fold_cov = (0.5 - fold_d).clamp(0.0, 1.0);
        if fold_cov > 0.0 {
            let fold_col = palette.icon.blend(palette.tray_base, 0.35);
            color = color.blend(fold_col, fold_cov * 0.88);
        }
    }

    // 2. 前景 V 形薄荷/主题色收纳托槽（M5 12 l7 4 7-4 v5 l-7 3 -7-3 Z）
    let ax = (sx - 12.0).abs();
    let top_y = 16.0 - ax * (4.0 / 7.0);
    let bot_y = 20.0 - ax * (3.0 / 7.0);
    let tray_d = (ax - 7.0)
        .max((top_y - sy) * 0.868)
        .max((sy - bot_y) * 0.919)
        * px_per_unit;
    let tray_cov = (0.5 - tray_d).clamp(0.0, 1.0);
    if tray_cov > 0.0 {
        let accent = if hovered {
            palette.icon_hover
        } else {
            palette.icon
        };
        let tray_v = ((sy - 12.0) / 8.0).clamp(0.0, 1.0);
        let tray_col = accent.blend(palette.sheen, (1.0 - tray_v) * 0.22);
        color = color.blend(tray_col, tray_cov * 0.96);
    }

    color
}

#[derive(Clone, Copy)]
struct SurfaceSpec {
    size: FloatingSize,
    dpi: u32,
    style: FloatingStyle,
    hovered: bool,
}

fn dib_pixel_count(rect: &RECT) -> Option<(i32, i32, usize)> {
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    if width <= 0 || height <= 0 {
        return None;
    }
    let pixels = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    let bytes = pixels.checked_mul(std::mem::size_of::<u32>())?;
    if bytes > isize::MAX as usize {
        return None;
    }
    Some((width, height, pixels))
}

unsafe fn paint_dib_surface(
    dc: HDC,
    rect: &RECT,
    spec: SurfaceSpec,
    custom_image: Option<&DecodedImage>,
) -> bool {
    let SurfaceSpec {
        size,
        dpi,
        style,
        hovered,
    } = spec;
    let Some((width, height, pixel_count)) = dib_pixel_count(rect) else {
        return false;
    };
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -height; // Top-down 32-bit BGRA DIB.
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;

    let mut bits = null_mut();
    let dib = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if dib.is_null() || bits.is_null() {
        if !dib.is_null() {
            DeleteObject(dib);
        }
        return false;
    }
    let radius = physical_size(size.corner_diameter_logical(), dpi) as f32 * 0.5;
    let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), pixel_count);
    let width_usize = width as usize;
    if let Some(image) = custom_image {
        let (dw, dh) = (width as u32, height as u32);
        for y in 0..height {
            let row = (y as usize) * width_usize;
            for x in 0..width {
                let [sb, sg, sr, sa] = sample_image_bilinear(image, x as u32, y as u32, dw, dh);
                let pixel = if sa == 255 {
                    Rgb::new(sr, sg, sb).to_bgra()
                } else {
                    let bg = sample_backdrop_pixel(style, hovered, width, height, radius, x, y);
                    if sa == 0 {
                        bg.to_bgra()
                    } else {
                        let inv = 255 - u32::from(sa);
                        let r =
                            (u32::from(sr) + (u32::from(bg.r) * inv + 127) / 255).min(255) as u8;
                        let g =
                            (u32::from(sg) + (u32::from(bg.g) * inv + 127) / 255).min(255) as u8;
                        let b =
                            (u32::from(sb) + (u32::from(bg.b) * inv + 127) / 255).min(255) as u8;
                        Rgb::new(r, g, b).to_bgra()
                    }
                };
                pixels[row + x as usize] = pixel;
            }
        }
    } else {
        let center_glyph = !size.shows_caption();
        for y in 0..height {
            let row = (y as usize) * width_usize;
            for x in 0..width {
                pixels[row + x as usize] =
                    sample_pixel(style, hovered, width, height, radius, center_glyph, x, y)
                        .to_bgra();
            }
        }
    }

    let memory = CreateCompatibleDC(dc);
    let mut blitted = false;
    if !memory.is_null() {
        let old = SelectObject(memory, dib);
        if !old.is_null() {
            blitted = BitBlt(
                dc, rect.left, rect.top, width, height, memory, 0, 0, SRCCOPY,
            ) != 0;
            SelectObject(memory, old);
        }
        DeleteDC(memory);
    }
    DeleteObject(dib);
    blitted
}

unsafe fn paint_collapsed_strip(dc: HDC, hwnd: HWND, style: FloatingStyle) {
    let mut client = RECT::default();
    if GetClientRect(hwnd, &mut client) == 0 {
        return;
    }
    let palette = palette_for(style);
    let old_color = SetDCBrushColor(dc, palette.icon.to_gdi_colorref());
    FillRect(dc, &client, GetStockObject(DC_BRUSH));
    SetDCBrushColor(dc, old_color);
}

unsafe fn paint_target(
    dc: HDC,
    rect: RECT,
    spec: SurfaceSpec,
    custom_image: Option<&DecodedImage>,
    caption: impl FnOnce() -> String,
) {
    let SurfaceSpec {
        size, dpi, style, ..
    } = spec;
    if custom_image.is_some() && paint_dib_surface(dc, &rect, spec, custom_image) {
        return;
    }
    let palette = palette_for(style);
    if !paint_dib_surface(dc, &rect, spec, None) {
        let old_color = SetDCBrushColor(dc, palette.bottom.to_gdi_colorref());
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
        SetDCBrushColor(dc, old_color);
    }
    // 修改点(Step 1): 逻辑尺寸 < 64px 时跳过底部配置集文字，避免拥挤裁切；>= 64px 平滑计算字号。
    if !size.shows_caption() {
        return;
    }
    let caption: Vec<_> = caption().encode_utf16().chain([0]).collect();
    let height = rect.bottom - rect.top;
    let pad = physical_size(6, dpi);
    let font_logical = (size.logical_px() / 9).clamp(10, 14);
    let mut text_rect = RECT {
        left: rect.left + pad,
        top: rect.top + (height * 66 / 100),
        right: rect.right - pad,
        bottom: rect.bottom - physical_size(5, dpi),
    };
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, palette.text.to_gdi_colorref());
    let created_font = CreateFontW(
        -physical_size(font_logical, dpi),
        0,
        0,
        0,
        FW_SEMIBOLD as i32,
        0,
        0,
        0,
        u32::from(DEFAULT_CHARSET),
        u32::from(OUT_DEFAULT_PRECIS),
        u32::from(CLIP_DEFAULT_PRECIS),
        u32::from(CLEARTYPE_QUALITY),
        (DEFAULT_PITCH | FF_SWISS) as u32,
        w!("Segoe UI"),
    );
    let font = if created_font.is_null() {
        GetStockObject(DEFAULT_GUI_FONT)
    } else {
        created_font
    };
    let old = SelectObject(dc, font);
    DrawTextW(
        dc,
        caption.as_ptr(),
        -1,
        &mut text_rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    if !old.is_null() {
        SelectObject(dc, old);
    }
    if !created_font.is_null() {
        DeleteObject(created_font);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProfileMenuEntry {
    id: Option<String>,
    label: String,
    checked: bool,
    enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ContextMenuModel {
    switch_profile_label: String,
    profiles: Vec<ProfileMenuEntry>,
    open_settings_label: String,
    toggle_watches_label: String,
    hide_floating_label: String,
    quit_label: String,
}

fn format_profile_label(id: &str, name: &str) -> String {
    if name == id {
        name.to_owned()
    } else {
        format!("{name} ({id})")
    }
}

fn escape_menu_text(text: &str) -> Vec<u16> {
    text.replace('&', "&&").encode_utf16().chain([0]).collect()
}

fn build_context_menu_model(
    locale: &crate::i18n::Locale,
    paused: bool,
    snapshot: Option<crate::commands::profiles::ProfileMenuSnapshot>,
) -> ContextMenuModel {
    let profiles = match snapshot {
        None => vec![ProfileMenuEntry {
            id: None,
            label: locale.text("floating.host_busy").to_owned(),
            checked: false,
            enabled: false,
        }],
        Some((list, _)) if list.is_empty() => vec![ProfileMenuEntry {
            id: None,
            label: locale.text("floating.no_profiles").to_owned(),
            checked: false,
            enabled: false,
        }],
        Some((list, selected)) => list
            .into_iter()
            .map(|(id, name)| {
                let checked = selected.as_deref() == Some(id.as_str());
                let label = format_profile_label(&id, &name);
                ProfileMenuEntry {
                    id: Some(id),
                    label,
                    checked,
                    enabled: true,
                }
            })
            .collect(),
    };
    ContextMenuModel {
        switch_profile_label: locale.text("floating.switch_profile").to_owned(),
        profiles,
        open_settings_label: locale.text("tray.open_settings").to_owned(),
        toggle_watches_label: locale
            .text(if paused {
                "tray.resume_watches"
            } else {
                "tray.pause_watches"
            })
            .to_owned(),
        hide_floating_label: locale.text("tray.hide_floating").to_owned(),
        quit_label: locale.text("tray.quit").to_owned(),
    }
}

const CMD_OPEN_SETTINGS: i32 = 1;
const CMD_TOGGLE_WATCHES: i32 = 2;
const CMD_HIDE_FLOATING: i32 = 3;
const CMD_QUIT: i32 = 4;
const CMD_PROFILE_BASE: i32 = 100;

unsafe fn show_context_menu(hwnd: HWND, position: Option<POINT>) {
    if SHUTTING_DOWN.load(Ordering::Acquire) || IsWindow(hwnd) == 0 {
        return;
    }
    // Clone AppHandle before TrackPopupMenu so WINDOW is never borrowed across re-entrant messages.
    let Some(app) = WINDOW.with_borrow(|slot| slot.as_ref().map(|t| t.app.clone())) else {
        return;
    };
    let locale = app.state::<crate::i18n::Language>().current();
    let paused = app
        .state::<crate::lifecycle::Watches>()
        .paused
        .load(Ordering::Acquire);
    let snapshot = app
        .try_state::<DesktopHost>()
        .and_then(|host| host.profile_menu_snapshot());
    let model = build_context_menu_model(&locale, paused, snapshot);

    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let submenu = CreatePopupMenu();
    if submenu.is_null() {
        DestroyMenu(menu);
        return;
    }

    let mut profile_ids = Vec::new();
    for entry in &model.profiles {
        let wide = escape_menu_text(&entry.label);
        if entry.enabled {
            if let Some(id) = &entry.id {
                let cmd_id = CMD_PROFILE_BASE as usize + profile_ids.len();
                profile_ids.push(id.clone());
                let flags = MF_STRING | if entry.checked { MF_CHECKED } else { 0 };
                AppendMenuW(submenu, flags, cmd_id, wide.as_ptr());
            }
        } else {
            AppendMenuW(submenu, MF_GRAYED, 0, wide.as_ptr());
        }
    }

    let switch_wide = escape_menu_text(&model.switch_profile_label);
    // Attach submenu to menu; once attached, DestroyMenu(menu) releases both.
    if AppendMenuW(menu, MF_POPUP, submenu as usize, switch_wide.as_ptr()) == 0 {
        DestroyMenu(submenu);
        DestroyMenu(menu);
        return;
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, null());

    for (cmd_id, text) in [
        (CMD_OPEN_SETTINGS as usize, &model.open_settings_label),
        (CMD_TOGGLE_WATCHES as usize, &model.toggle_watches_label),
        (CMD_HIDE_FLOATING as usize, &model.hide_floating_label),
    ] {
        let wide = escape_menu_text(text);
        AppendMenuW(menu, MF_STRING, cmd_id, wide.as_ptr());
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let quit_wide = escape_menu_text(&model.quit_label);
    AppendMenuW(menu, MF_STRING, CMD_QUIT as usize, quit_wide.as_ptr());

    let point = position.unwrap_or_else(|| {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect) != 0 {
            POINT {
                x: (rect.left + rect.right) / 2,
                y: (rect.top + rect.bottom) / 2,
            }
        } else {
            let mut pt = POINT::default();
            GetCursorPos(&mut pt);
            pt
        }
    });

    WINDOW.with_borrow_mut(|slot| {
        if let Some(target) = slot {
            target.menu_open = true;
        }
    });
    SetForegroundWindow(hwnd);
    let action = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
        point.x,
        point.y,
        0,
        hwnd,
        null(),
    );
    WINDOW.with_borrow_mut(|slot| {
        if let Some(target) = slot {
            target.menu_open = false;
        }
    });
    if !SHUTTING_DOWN.load(Ordering::Acquire) && IsWindow(hwnd) != 0 {
        PostMessageW(hwnd, WM_NULL, 0, 0);
    }
    DestroyMenu(menu);
    if SHUTTING_DOWN.load(Ordering::Acquire) {
        return;
    }

    match action {
        CMD_OPEN_SETTINGS => {
            if crate::lifecycle::open_settings(&app).is_err() {
                crate::tray::notify(
                    &app,
                    crate::commands::Notices {
                        failures: 1,
                        ..Default::default()
                    },
                );
            }
        }
        CMD_TOGGLE_WATCHES => {
            app.state::<crate::lifecycle::Watches>()
                .toggle
                .store(true, Ordering::Release);
        }
        CMD_HIDE_FLOATING => {
            if FloatingTarget::toggle().is_err() {
                crate::tray::notify(
                    &app,
                    crate::commands::Notices {
                        failures: 1,
                        ..Default::default()
                    },
                );
            }
        }
        CMD_QUIT => app.exit(0),
        cmd if cmd >= CMD_PROFILE_BASE => {
            if let Some(id) = profile_ids.get((cmd - CMD_PROFILE_BASE) as usize) {
                DROPS.with_borrow(|sender| {
                    if let Some(sender) = sender {
                        let _ = sender.send(WorkerMessage::SwitchProfile(id.clone()));
                    }
                });
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        // Leave the whole shaped popup as client area for Explorer. Only an actual left
        // press (unlocked, or Shift+drag when locked) initiates native caption movement.
        WM_LBUTTONDOWN => {
            let locked =
                WINDOW.with_borrow(|slot| slot.as_ref().is_some_and(|t| t.settings.lock_position));
            let shift_down = is_async_key_pressed(GetAsyncKeyState(VK_SHIFT as i32));
            if can_drag_floating(locked, shift_down) {
                WINDOW.with_borrow_mut(|slot| {
                    if let Some(t) = slot {
                        t.dragging = true;
                    }
                });
                expand_from_edge(hwnd);
                let result = DefWindowProcW(
                    hwnd,
                    WM_NCLBUTTONDOWN,
                    HTCAPTION as WPARAM,
                    GetMessagePos() as LPARAM,
                );
                WINDOW.with_borrow_mut(|slot| {
                    if let Some(t) = slot {
                        t.dragging = false;
                    }
                });
                result
            } else {
                0
            }
        }
        WM_ENTERSIZEMOVE => {
            WINDOW.with_borrow_mut(|slot| {
                if let Some(t) = slot {
                    t.dragging = true;
                }
            });
            0
        }
        WM_CANCELMODE | WM_CAPTURECHANGED => {
            WINDOW.with_borrow_mut(|slot| {
                if let Some(t) = slot {
                    t.dragging = false;
                }
            });
            DefWindowProcW(hwnd, msg, w, l)
        }
        WM_LBUTTONDBLCLK => {
            let _ = FloatingTarget::toggle();
            0
        }
        WM_MOUSEWHEEL => {
            const MK_CONTROL_MASK: usize = 0x0008;
            let delta = ((w >> 16) as u16) as i16;
            // 修改点(Step 1): 按住 Ctrl 滚动滚轮可现场自由缩放悬浮框（±8px，钳位 36..=160），
            // 普通滚轮仍保持原有的配置集切换行为。
            if delta != 0 && (w & MK_CONTROL_MASK) != 0 {
                let next_settings = WINDOW.with_borrow(|slot| {
                    let target = slot.as_ref()?;
                    let next_size = target.settings.size.stepped_by_wheel(delta);
                    if next_size == target.settings.size {
                        return None;
                    }
                    let mut updated = target.settings.clone();
                    updated.size = next_size;
                    Some(updated)
                });
                if let Some(updated) = next_settings {
                    let committed_size = updated.size;
                    apply_live_settings_on_window_thread(updated, false);
                    DROPS.with_borrow(|sender| {
                        if let Some(sender) = sender {
                            let _ = sender.send(WorkerMessage::SaveSize(committed_size));
                        }
                    });
                }
                return 0;
            }
            let app = WINDOW.with_borrow(|slot| {
                slot.as_ref()
                    .filter(|t| t.settings.wheel_switch_profile)
                    .map(|t| t.app.clone())
            });
            if delta != 0 {
                if let Some(app) = app {
                    let snapshot = app
                        .try_state::<DesktopHost>()
                        .and_then(|host| host.profile_menu_snapshot());
                    if let Some((profiles, selected)) = snapshot {
                        if let Some(next_id) =
                            cycle_profile_id(&profiles, selected.as_deref(), delta)
                        {
                            let next_name = profiles
                                .iter()
                                .find(|(id, _)| id == &next_id)
                                .map(|(_, name)| name.clone());
                            apply_active_profile_on_window_thread(Some(next_id.clone()), next_name);
                            DROPS.with_borrow(|sender| {
                                if let Some(sender) = sender {
                                    let _ = sender.send(WorkerMessage::SwitchProfile(next_id));
                                }
                            });
                        }
                    }
                }
            }
            0
        }
        WM_RBUTTONUP => {
            let mut pt = POINT::default();
            let pos = (GetCursorPos(&mut pt) != 0).then_some(pt);
            show_context_menu(hwnd, pos);
            // Return 0 without forwarding to DefWindowProcW so WM_CONTEXTMENU is not duplicated.
            0
        }
        WM_CONTEXTMENU => {
            let x = (l as i32) as i16 as i32;
            let y = ((l as i32) >> 16) as i16 as i32;
            let pos = if x == -1 && y == -1 {
                None
            } else {
                Some(POINT { x, y })
            };
            show_context_menu(hwnd, pos);
            0
        }
        WM_MOUSEMOVE => {
            let was_collapsed =
                WINDOW.with_borrow(|slot| slot.as_ref().is_some_and(|t| t.edge_collapsed));
            if was_collapsed {
                expand_from_edge(hwnd);
            }
            let entered = WINDOW.with_borrow_mut(|slot| {
                let target = slot.as_mut()?;
                if target.hovered {
                    return None;
                }
                target.hovered = true;
                Some(())
            });
            if entered.is_some() || was_collapsed {
                SetTimer(hwnd, HOVER_TIMER_ID, HOVER_POLL_MS, None);
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_TIMER if w == HOVER_TIMER_ID => {
            let mut pt = POINT::default();
            let mut rect = RECT::default();
            let visible = IsWindowVisible(hwnd) != 0;
            let still_inside = visible
                && GetCursorPos(&mut pt) != 0
                && GetWindowRect(hwnd, &mut rect) != 0
                && pt.x >= rect.left
                && pt.x < rect.right
                && pt.y >= rect.top
                && pt.y < rect.bottom;
            let edge_state = WINDOW.with_borrow(|slot| {
                slot.as_ref().map(|t| {
                    (
                        t.settings.auto_hide_edge,
                        t.snapped_edge,
                        t.edge_collapsed,
                        t.dragging || t.menu_open,
                    )
                })
            });
            if let Some((true, Some(edge), collapsed, busy)) = edge_state {
                if !visible {
                    KillTimer(hwnd, HOVER_TIMER_ID);
                } else if busy {
                    // Never auto-collapse while the user is dragging or interacting with the menu.
                } else if still_inside && collapsed {
                    expand_from_edge(hwnd);
                    WINDOW.with_borrow_mut(|slot| {
                        if let Some(t) = slot {
                            t.hovered = true;
                        }
                    });
                } else if !still_inside && !collapsed {
                    collapse_to_edge(hwnd, edge);
                }
            } else if !still_inside {
                KillTimer(hwnd, HOVER_TIMER_ID);
                let changed = WINDOW.with_borrow_mut(|slot| {
                    let target = slot.as_mut()?;
                    let was = target.hovered;
                    target.hovered = false;
                    was.then_some(())
                });
                if changed.is_some() {
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_SHOWWINDOW => {
            if w == 0 {
                KillTimer(hwnd, HOVER_TIMER_ID);
                WINDOW.with_borrow_mut(|slot| {
                    if let Some(target) = slot {
                        target.hovered = false;
                        target.dragging = false;
                    }
                });
            }
            DefWindowProcW(hwnd, msg, w, l)
        }
        WM_DPICHANGED => {
            if l == 0 {
                return 0;
            }
            let dpi = (w as u32 & 0xffff).max(96);
            let (floating_size, opacity, was_collapsed) = WINDOW.with_borrow(|slot| {
                slot.as_ref()
                    .map_or((FloatingSize::default(), 88, false), |t| {
                        (t.settings.size, t.settings.opacity, t.edge_collapsed)
                    })
            });
            let size = physical_size(floating_size.logical_px(), dpi);
            // SAFETY: l != 0 verified above; Win32 guarantees WM_DPICHANGED lParam is a valid RECT.
            let rect = &*(l as *const RECT);
            WINDOW.with_borrow_mut(|slot| {
                if let Some(t) = slot {
                    t.edge_collapsed = false;
                    t.settings.position = Some((rect.left, rect.top));
                }
            });
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                rect.left,
                rect.top,
                size,
                size,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            set_body_region(hwnd, floating_size, dpi);
            sync_edge_snap_state(hwnd);
            if was_collapsed {
                let snapped = WINDOW.with_borrow(|slot| {
                    slot.as_ref()
                        .filter(|t| t.settings.auto_hide_edge && !t.dragging && !t.menu_open)
                        .and_then(|t| t.snapped_edge)
                });
                if let Some(edge) = snapped {
                    collapse_to_edge(hwnd, edge);
                }
            }
            let still_collapsed =
                WINDOW.with_borrow(|slot| slot.as_ref().is_some_and(|t| t.edge_collapsed));
            set_opacity(hwnd, effective_floating_opacity(opacity, still_collapsed));
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_EXITSIZEMOVE => {
            let mut rect = RECT::default();
            let collapsed = WINDOW.with_borrow_mut(|slot| {
                if let Some(t) = slot {
                    t.dragging = false;
                    t.edge_collapsed
                } else {
                    false
                }
            });
            if !collapsed && GetWindowRect(hwnd, &mut rect) != 0 {
                let (auto_hide, floating_size) = WINDOW.with_borrow(|slot| {
                    slot.as_ref().map_or((false, FloatingSize::default()), |t| {
                        (t.settings.auto_hide_edge, t.settings.size)
                    })
                });
                let dpi = GetDpiForWindow(hwnd).max(96);
                let phys = physical_size(floating_size.logical_px(), dpi);
                let mut pos = (rect.left, rect.top);
                if auto_hide {
                    if let Some(work) = monitor_work_rect(hwnd) {
                        let threshold = physical_size(EDGE_SNAP_THRESHOLD_LOGICAL, dpi);
                        if let Some(edge) = detect_snap_edge(pos.0, pos.1, phys, work, threshold) {
                            pos = expanded_edge_pos(pos.0, pos.1, phys, work, edge);
                            SetWindowPos(
                                hwnd,
                                HWND_TOPMOST,
                                pos.0,
                                pos.1,
                                phys,
                                phys,
                                SWP_NOACTIVATE | SWP_NOZORDER,
                            );
                        }
                    }
                }
                WINDOW.with_borrow_mut(|slot| {
                    if let Some(t) = slot {
                        t.settings.position = Some(pos);
                    }
                });
                DROPS.with_borrow(|sender| {
                    if let Some(sender) = sender {
                        let _ = sender.send(WorkerMessage::SavePosition(pos));
                    }
                });
                sync_edge_snap_state(hwnd);
            }
            0
        }
        WM_DROPFILES => {
            let drop = w as HDROP;
            let ctrl_down = is_async_key_pressed(GetAsyncKeyState(VK_CONTROL as i32));
            let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
            // Fail the entire batch closed if the native input cannot be decoded completely.
            let count_is_valid = (1..=4096).contains(&count);
            let mut paths = if count_is_valid {
                Vec::with_capacity(count as usize)
            } else {
                Vec::new()
            };
            if count_is_valid {
                for index in 0..count {
                    let len = DragQueryFileW(drop, index, null_mut(), 0);
                    if len == 0 || len > 32_767 {
                        paths.clear();
                        break;
                    }
                    let mut wide = vec![0u16; len as usize + 1];
                    if DragQueryFileW(drop, index, wide.as_mut_ptr(), wide.len() as u32) != len {
                        paths.clear();
                        break;
                    }
                    wide.truncate(len as usize);
                    paths.push(PathBuf::from(OsString::from_wide(&wide)));
                }
            }
            DragFinish(drop);
            let msg = if ctrl_down {
                WorkerMessage::CtrlDropWatch(paths)
            } else {
                WorkerMessage::Drop(paths)
            };
            DROPS.with_borrow(|sender| {
                if let Some(sender) = sender {
                    let _ = sender.send(msg);
                }
            });
            0
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            if dc.is_null() {
                return 0;
            }
            let dpi = GetDpiForWindow(hwnd).max(96);
            // Clone lightweight snapshot out of WINDOW so no RefCell borrow crosses GDI/Language calls.
            let snapshot = WINDOW.with_borrow(|slot| {
                slot.as_ref().map(|t| {
                    (
                        t.settings.size,
                        t.settings.style,
                        t.hovered,
                        t.edge_collapsed,
                        t.custom_image.clone(),
                        t.active_profile_name.clone(),
                        t.app.clone(),
                    )
                })
            });
            if let Some((size, style, hovered, collapsed, custom_image, active_profile_name, app)) =
                snapshot
            {
                let rect = body_rect(size, dpi);
                if collapsed {
                    paint_collapsed_strip(dc, hwnd, style);
                } else {
                    paint_target(
                        dc,
                        rect,
                        SurfaceSpec {
                            size,
                            dpi,
                            style,
                            hovered,
                        },
                        custom_image.as_deref(),
                        || {
                            let locale = app.state::<crate::i18n::Language>().current();
                            floating_caption(
                                active_profile_name.as_deref(),
                                locale.text("drop.target"),
                            )
                        },
                    );
                }
                #[cfg(feature = "lifecycle-probe")]
                if !collapsed && PAINT_SAMPLE.get().is_some() {
                    let mid = (rect.left + rect.right) / 2;
                    PAINT_SAMPLE.set(Some((GetPixel(dc, mid, mid), GetPixel(dc, mid, mid / 2))));
                }
            }
            EndPaint(hwnd, &paint);
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, HOVER_TIMER_ID);
            DragAcceptFiles(hwnd, 0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn floating_body_excludes_the_rim_and_rounded_corners_across_sizes_and_dpis() {
        // 修改点(Step 1): 覆盖 36..=160 自由尺寸（含超小无文字档与大档）在多 DPI 下的圆角区域边界。
        for floating_size in [
            FloatingSize::new(36),
            FloatingSize::new(48),
            FloatingSize::new(64),
            FloatingSize::SMALL,
            FloatingSize::MEDIUM,
            FloatingSize::LARGE,
            FloatingSize::new(160),
        ] {
            for dpi in [96, 120, 144, 192] {
                let size = physical_size(floating_size.logical_px(), dpi);
                let mid = size / 2;
                let inset = physical_size(floating_size.inset_logical(), dpi);
                // SAFETY: this test owns the standalone region and never transfers it to Windows.
                unsafe {
                    let region = rounded_region(floating_size, dpi);
                    assert!(!region.is_null());
                    let inside = |x, y| PtInRegion(region, x, y) != 0;
                    let solid = inside(mid, mid) && inside(mid, mid / 2) && inside(inset, mid);
                    let outside = [inset - 1, size - inset]
                        .into_iter()
                        .all(|edge| !inside(mid, edge) && !inside(edge, mid))
                        && [inset, size - inset - 1]
                            .into_iter()
                            .all(|x| !inside(x, inset) && !inside(x, size - inset - 1));
                    DeleteObject(region);
                    assert!(solid && outside, "size {floating_size:?} DPI {dpi}");
                }
            }
        }
    }

    #[test]
    fn floating_paints_a_solid_body_for_defaults_and_missing_images() -> io::Result<()> {
        // A 1x1, 24-bit BMP in the former transparency key color, then a missing file.
        let path = std::env::current_exe()?.with_extension("s404.bmp");
        let mut bmp = [0u8; 58];
        bmp[..2].copy_from_slice(b"BM");
        for (offset, value) in [
            (2, 58),
            (10, 54),
            (14, 40),
            (18, 1),
            (22, 1),
            (26, 1),
            (28, 24),
            (54, 255),
            (56, 255),
        ] {
            bmp[offset] = value;
        }
        use std::io::Write;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?
            .write_all(&bmp)?;
        let loaded = load_custom_image(&path);
        fs::remove_file(&path)?;
        let missing = load_custom_image(&path);
        assert!(loaded.is_some() && missing.is_none());
        let floating_size = FloatingSize::MEDIUM;
        let canvas_size = physical_size(floating_size.logical_px(), 120);
        let mid = canvas_size / 2;
        let beside_y = mid / 2;
        let inset = physical_size(floating_size.inset_logical(), 120);
        let rect = body_rect(floating_size, 120);
        let expected_beside = sample_pixel(
            FloatingStyle::Glass,
            false,
            rect.right - rect.left,
            rect.bottom - rect.top,
            physical_size(floating_size.corner_diameter_logical(), 120) as f32 * 0.5,
            !floating_size.shows_caption(),
            mid - rect.left,
            beside_y - rect.top,
        )
        .to_colorref();
        // SAFETY: draw only into our in-memory bitmap. No screen DC or window is used.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let canvas = CreateBitmap(canvas_size, canvas_size, 1, 32, null());
            let original = SelectObject(dc, canvas);
            assert!(!original.is_null());
            let region = rounded_region(floating_size, 120);
            let samples = [None, loaded.as_ref(), missing.as_ref()].map(|image| {
                PatBlt(dc, 0, 0, canvas_size, canvas_size, BLACKNESS);
                SelectClipRgn(dc, region);
                paint_target(
                    dc,
                    rect,
                    SurfaceSpec {
                        size: floating_size,
                        dpi: 120,
                        style: FloatingStyle::Glass,
                        hovered: false,
                    },
                    image,
                    || crate::i18n::ZH.text("drop.target").to_owned(),
                );
                SelectClipRgn(dc, null_mut());
                [
                    (mid, mid),
                    (mid, beside_y),
                    (mid, inset - 1),
                    (inset, inset),
                ]
                .map(|(x, y)| GetPixel(dc, x, y))
            });
            SelectObject(dc, original);
            DeleteObject(canvas);
            DeleteObject(region);
            DeleteDC(dc);
            let [default, custom, fallback] = samples;
            assert_eq!(default, fallback);
            assert!(![0, 0xff00ff, CLR_INVALID].contains(&default[0]));
            assert_eq!(default[1..], [expected_beside, 0, 0]);
            assert_eq!(custom, [0xff00ff, 0xff00ff, 0, 0]);
        }
        Ok(())
    }

    // 修改点：有无标题两种布局都必须保留折页和托槽，不能只绘制背景。
    #[test]
    fn folded_page_and_tray_remain_visible() {
        for (size, centered) in [(36, true), (104, false), (160, false)] {
            let style = FloatingStyle::Glass;
            for (x, y) in [(0.40, 0.24), (0.50, 0.57)] {
                let x = (x * size as f32) as i32;
                let y = ((y + if centered { 0.12 } else { 0.0 }) * size as f32) as i32;
                assert_ne!(
                    sample_pixel(style, false, size, size, 6.0, centered, x, y),
                    sample_backdrop_pixel(style, false, size, size, 6.0, x, y)
                );
            }
        }
    }

    #[test]
    fn all_floating_styles_render_distinct_solid_surfaces_across_dpis() {
        let styles = [
            FloatingStyle::Glass,
            FloatingStyle::FluentDark,
            FloatingStyle::FluentLight,
            FloatingStyle::Classic,
        ];
        let floating_size = FloatingSize::MEDIUM;
        for dpi in [96u32, 120, 144, 192] {
            let size = physical_size(floating_size.logical_px(), dpi);
            let mid = size / 2;
            let inset = physical_size(floating_size.inset_logical(), dpi);
            let rect = body_rect(floating_size, dpi);
            let mut style_samples = Vec::new();
            // SAFETY: draw only into our in-memory bitmap. No screen DC or window is used.
            unsafe {
                let dc = CreateCompatibleDC(null_mut());
                let canvas = CreateBitmap(size, size, 1, 32, null());
                let original = SelectObject(dc, canvas);
                assert!(!original.is_null());
                let region = rounded_region(floating_size, dpi);
                for style in styles {
                    PatBlt(dc, 0, 0, size, size, BLACKNESS);
                    SelectClipRgn(dc, region);
                    paint_target(
                        dc,
                        rect,
                        SurfaceSpec {
                            size: floating_size,
                            dpi,
                            style,
                            hovered: false,
                        },
                        None,
                        || crate::i18n::ZH.text("drop.target").to_owned(),
                    );
                    SelectClipRgn(dc, null_mut());
                    let center = GetPixel(dc, mid, mid);
                    let beside = GetPixel(dc, mid, mid / 2);
                    let outside_edge = GetPixel(dc, mid, inset - 1);
                    let outside_corner = GetPixel(dc, inset, inset);
                    assert!(
                        ![0, 0xff00ff, CLR_INVALID].contains(&center),
                        "style {style:?} dpi {dpi} center={center:x}"
                    );
                    assert!(
                        ![0, 0xff00ff, CLR_INVALID].contains(&beside),
                        "style {style:?} dpi {dpi} beside={beside:x}"
                    );
                    assert_eq!(outside_edge, 0, "style {style:?} dpi {dpi}");
                    assert_eq!(outside_corner, 0, "style {style:?} dpi {dpi}");
                    style_samples.push((center, beside));
                }
                // Hovering changes surface pixels without breaking clipping.
                PatBlt(dc, 0, 0, size, size, BLACKNESS);
                SelectClipRgn(dc, region);
                paint_target(
                    dc,
                    rect,
                    SurfaceSpec {
                        size: floating_size,
                        dpi,
                        style: FloatingStyle::Glass,
                        hovered: true,
                    },
                    None,
                    || crate::i18n::ZH.text("drop.target").to_owned(),
                );
                SelectClipRgn(dc, null_mut());
                let hovered_beside = GetPixel(dc, mid, mid / 2);
                assert_ne!(hovered_beside, style_samples[0].1, "dpi {dpi}");
                assert_eq!(GetPixel(dc, inset, inset), 0, "dpi {dpi}");

                SelectObject(dc, original);
                DeleteObject(canvas);
                DeleteObject(region);
                DeleteDC(dc);
            }
            for i in 0..style_samples.len() {
                for j in (i + 1)..style_samples.len() {
                    assert_ne!(
                        style_samples[i], style_samples[j],
                        "styles {:?} and {:?} collided at DPI {dpi}",
                        styles[i], styles[j]
                    );
                }
            }
        }
    }

    #[test]
    fn settings_deserialize_legacy_json_without_new_fields_and_round_trip_all_variants(
    ) -> io::Result<()> {
        let legacy: FloatingSettings = serde_json::from_str(
            r#"{"image":null,"opacity":75,"always_preview":true,"position":[10,20]}"#,
        )
        .map_err(io::Error::other)?;
        assert_eq!(legacy.style, FloatingStyle::Glass);
        assert_eq!(legacy.size, FloatingSize::MEDIUM);
        assert!(legacy.wheel_switch_profile);
        assert!(!legacy.lock_position);
        assert!(!legacy.auto_hide_edge);
        assert!(legacy.profile_images.is_empty());
        assert_eq!(legacy.opacity, 75);
        assert!(legacy.always_preview);
        assert_eq!(legacy.position, Some((10, 20)));

        let legacy_with_style: FloatingSettings = serde_json::from_str(
            r#"{"image":null,"opacity":80,"always_preview":false,"position":null,"style":"classic"}"#,
        )
        .map_err(io::Error::other)?;
        assert_eq!(legacy_with_style.style, FloatingStyle::Classic);
        assert_eq!(legacy_with_style.size, FloatingSize::MEDIUM);
        assert!(legacy_with_style.wheel_switch_profile);

        // 修改点(Step 1): 验证旧版字符串预设 ("small"|"medium"|"large") 与自由整数尺寸双向兼容及边界钳位。
        for (legacy_str, expected) in [
            ("\"small\"", FloatingSize::SMALL),
            ("\"medium\"", FloatingSize::MEDIUM),
            ("\"large\"", FloatingSize::LARGE),
            ("12", FloatingSize::new(FloatingSize::MIN_LOGICAL)),
            ("48", FloatingSize::new(48)),
            ("92", FloatingSize::new(92)),
            ("999", FloatingSize::new(FloatingSize::MAX_LOGICAL)),
        ] {
            let parsed: FloatingSize =
                serde_json::from_str(legacy_str).map_err(io::Error::other)?;
            assert_eq!(parsed, expected);
        }
        assert!(serde_json::from_str::<FloatingSize>("\"xl\"").is_err());
        assert!(serde_json::from_str::<FloatingSize>("-10").is_err());
        assert_eq!(
            FloatingSize::new(40).stepped_by_wheel(-120),
            FloatingSize::new(36)
        );
        assert_eq!(
            FloatingSize::new(48).stepped_by_wheel(120),
            FloatingSize::new(56)
        );
        assert!(!FloatingSize::new(48).shows_caption());
        assert!(FloatingSize::new(64).shows_caption());

        // Unknown fields remain rejected by deny_unknown_fields.
        assert!(serde_json::from_str::<FloatingSettings>(r#"{"bogus":1}"#).is_err());

        for (style, token) in [
            (FloatingStyle::Glass, "\"glass\""),
            (FloatingStyle::FluentDark, "\"fluent_dark\""),
            (FloatingStyle::FluentLight, "\"fluent_light\""),
            (FloatingStyle::Classic, "\"classic\""),
        ] {
            for (size, size_token) in [
                (FloatingSize::new(48), "\"size\":48"),
                (FloatingSize::SMALL, "\"size\":84"),
                (FloatingSize::MEDIUM, "\"size\":104"),
                (FloatingSize::LARGE, "\"size\":128"),
            ] {
                let settings = FloatingSettings {
                    style,
                    size,
                    wheel_switch_profile: false,
                    lock_position: true,
                    auto_hide_edge: true,
                    profile_images: BTreeMap::from([(
                        "photos".into(),
                        PathBuf::from("D:/Icons/photos.png"),
                    )]),
                    ..Default::default()
                };
                let json = serde_json::to_string(&settings).map_err(io::Error::other)?;
                assert!(json.contains(token), "{json}");
                assert!(json.contains(size_token), "{json}");
                let restored: FloatingSettings =
                    serde_json::from_str(&json).map_err(io::Error::other)?;
                assert_eq!(restored, settings);
            }
        }
        Ok(())
    }

    #[test]
    fn context_menu_model_covers_profiles_watch_state_and_builtin_locales() -> io::Result<()> {
        let zh = &crate::i18n::ZH;
        let model = build_context_menu_model(
            zh,
            false,
            Some((
                vec![
                    ("docs".into(), "Documents".into()),
                    ("quick".into(), "quick".into()),
                ],
                Some("docs".into()),
            )),
        );
        assert_eq!(
            model.switch_profile_label,
            zh.text("floating.switch_profile")
        );
        assert_eq!(model.open_settings_label, zh.text("tray.open_settings"));
        assert_eq!(model.toggle_watches_label, zh.text("tray.pause_watches"));
        assert_eq!(model.hide_floating_label, zh.text("tray.hide_floating"));
        assert_eq!(model.quit_label, zh.text("tray.quit"));
        assert_eq!(
            model.profiles,
            vec![
                ProfileMenuEntry {
                    id: Some("docs".into()),
                    label: "Documents (docs)".into(),
                    checked: true,
                    enabled: true,
                },
                ProfileMenuEntry {
                    id: Some("quick".into()),
                    label: "quick".into(),
                    checked: false,
                    enabled: true,
                },
            ]
        );

        let paused_empty = build_context_menu_model(zh, true, Some((vec![], None)));
        assert_eq!(
            paused_empty.toggle_watches_label,
            zh.text("tray.resume_watches")
        );
        assert_eq!(
            paused_empty.profiles,
            vec![ProfileMenuEntry {
                id: None,
                label: zh.text("floating.no_profiles").to_owned(),
                checked: false,
                enabled: false,
            }]
        );

        let busy = build_context_menu_model(zh, false, None);
        assert_eq!(
            busy.profiles,
            vec![ProfileMenuEntry {
                id: None,
                label: zh.text("floating.host_busy").to_owned(),
                checked: false,
                enabled: false,
            }]
        );

        let en_json: serde_json::Value =
            serde_json::from_str(include_str!("../../../../locales/en-US.json"))
                .map_err(io::Error::other)?;
        for key in [
            "floating.switch_profile",
            "floating.no_profiles",
            "floating.host_busy",
            "floating.switch_failed",
            "tray.open_settings",
            "tray.pause_watches",
            "tray.resume_watches",
            "tray.hide_floating",
            "tray.quit",
            "drop.target",
        ] {
            assert_ne!(zh.text(key), key, "missing zh-CN key: {key}");
            let en_val = key
                .split('.')
                .try_fold(&en_json, |node, part| node.get(part))
                .and_then(serde_json::Value::as_str);
            assert!(
                en_val.is_some_and(|s| !s.trim().is_empty()),
                "missing en-US key: {key}"
            );
        }
        assert_eq!(
            String::from_utf16_lossy(&escape_menu_text("A & B")[..6]),
            "A && B"
        );
        Ok(())
    }

    #[test]
    fn settings_round_trip_through_an_atomic_local_file() -> io::Result<()> {
        let dir = std::env::current_exe()?.with_file_name(format!(
            "s404-settings-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("floating.json");
            let value = FloatingSettings {
                image: Some(PathBuf::from("D:/Pictures/drop.png")),
                opacity: 67,
                always_preview: true,
                position: Some((120, 240)),
                style: FloatingStyle::FluentDark,
                size: FloatingSize::LARGE,
                wheel_switch_profile: false,
                lock_position: true,
                auto_hide_edge: true,
                profile_images: BTreeMap::from([("docs".into(), PathBuf::from("D:/Icons/d.ico"))]),
            };
            save_settings(&path, &value)?;
            assert_eq!(load_settings(&path)?, value);
            Ok(())
        })();
        fs::remove_dir_all(dir)?;
        result
    }
    #[test]
    fn concurrent_settings_updates_preserve_independent_fields() -> io::Result<()> {
        let dir = std::env::current_exe()?.with_file_name(format!(
            "s404-settings-race-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir)?;
        let path = dir.join("floating.json");
        save_settings(&path, &FloatingSettings::default())?;
        let position_path = path.clone();
        let position = thread::spawn(move || {
            for index in 0..32 {
                update_settings(&position_path, |settings| {
                    settings.position = Some((index, index));
                })?;
            }
            Ok::<_, io::Error>(())
        });
        let opacity_path = path.clone();
        let opacity = thread::spawn(move || {
            for _ in 0..32 {
                update_settings(&opacity_path, |settings| settings.opacity = 67)?;
            }
            Ok::<_, io::Error>(())
        });
        position
            .join()
            .map_err(|_| io::Error::other("position update panicked"))??;
        opacity
            .join()
            .map_err(|_| io::Error::other("opacity update panicked"))??;
        let settings = load_settings(&path)?;
        assert_eq!(settings.position, Some((31, 31)));
        assert_eq!(settings.opacity, 67);
        fs::remove_dir_all(dir)
    }
    #[test]
    fn persisted_opacity_is_clamped_to_the_visible_range() {
        let mut low = FloatingSettings {
            opacity: 0,
            ..Default::default()
        };
        low.clamp();
        assert_eq!(low.opacity, 20);
        let mut high = FloatingSettings {
            opacity: 255,
            ..Default::default()
        };
        high.clamp();
        assert_eq!(high.opacity, 100);
    }
    #[test]
    fn logical_window_size_scales_with_target_monitor_dpi() {
        assert_eq!(physical_size(96, 96), 96);
        assert_eq!(physical_size(96, 144), 144);
        assert_eq!(physical_size(96, 192), 192);
    }
    #[test]
    fn invalid_image_content_is_rejected_before_persisting_settings() -> io::Result<()> {
        for ext in ["bmp", "png", "jpg", "ico"] {
            let path = std::env::current_exe()?
                .with_file_name(format!("s45-invalid-{}.{ext}", std::process::id()));
            fs::write(&path, b"not a valid image")?;
            let result = !valid_image(&path);
            fs::remove_file(path)?;
            assert!(result, "expected invalid {ext} to be rejected");
        }
        Ok(())
    }

    #[test]
    fn wheel_cycling_wraps_forward_and_backward_and_ignores_single_or_zero_delta() {
        let profiles = vec![
            ("alpha".to_owned(), "Alpha".to_owned()),
            ("beta".to_owned(), "Beta".to_owned()),
            ("gamma".to_owned(), "Gamma".to_owned()),
        ];
        assert_eq!(
            cycle_profile_id(&profiles, Some("alpha"), -120).as_deref(),
            Some("beta")
        );
        assert_eq!(
            cycle_profile_id(&profiles, Some("gamma"), -120).as_deref(),
            Some("alpha")
        );
        assert_eq!(
            cycle_profile_id(&profiles, Some("alpha"), 120).as_deref(),
            Some("gamma")
        );
        assert_eq!(
            cycle_profile_id(&profiles, Some("beta"), 120).as_deref(),
            Some("alpha")
        );
        assert_eq!(cycle_profile_id(&profiles, Some("alpha"), 0), None);
        assert_eq!(cycle_profile_id(&profiles[..1], Some("alpha"), -120), None);
        assert_eq!(cycle_profile_id(&[], None, 120), None);
    }

    #[test]
    fn lock_position_blocks_drag_unless_shift_is_held() {
        assert!(can_drag_floating(false, false));
        assert!(can_drag_floating(false, true));
        assert!(!can_drag_floating(true, false));
        assert!(can_drag_floating(true, true));
    }

    #[test]
    fn caption_and_per_profile_image_resolve_with_clean_fallbacks() {
        assert_eq!(floating_caption(Some("Photos"), "Drop files"), "Photos");
        assert_eq!(floating_caption(Some("   "), "Drop files"), "Drop files");
        assert_eq!(floating_caption(None, "Drop files"), "Drop files");

        let settings = FloatingSettings {
            image: Some(PathBuf::from("C:/Icons/global.png")),
            profile_images: BTreeMap::from([(
                "photos".into(),
                PathBuf::from("C:/Icons/photos.ico"),
            )]),
            ..Default::default()
        };
        assert_eq!(
            resolve_effective_image(&settings, Some("photos")),
            Some(Path::new("C:/Icons/photos.ico"))
        );
        assert_eq!(
            resolve_effective_image(&settings, Some("docs")),
            Some(Path::new("C:/Icons/global.png"))
        );
        assert_eq!(
            resolve_effective_image(&settings, None),
            Some(Path::new("C:/Icons/global.png"))
        );
    }

    #[test]
    fn edge_snap_and_collapse_geometry_work_on_all_edges_and_negative_monitors() {
        let work = WorkRect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let size = 104;
        let threshold = 12;
        let peek = 10;

        // Interior stays unsnapped.
        assert_eq!(detect_snap_edge(-900, 400, size, work, threshold), None);

        // Left edge snap + collapse + expand.
        assert_eq!(
            detect_snap_edge(-1912, 300, size, work, threshold),
            Some(SnapEdge::Left)
        );
        assert_eq!(
            expanded_edge_pos(-1912, 300, size, work, SnapEdge::Left),
            (-1920, 300)
        );
        assert_eq!(
            collapsed_edge_rect(-1912, 300, size, work, SnapEdge::Left, peek),
            (-1920, 300, 10, 104)
        );

        // Right edge snap + collapse.
        assert_eq!(
            detect_snap_edge(-110, 200, size, work, threshold),
            Some(SnapEdge::Right)
        );
        assert_eq!(
            collapsed_edge_rect(-110, 200, size, work, SnapEdge::Right, peek),
            (-10, 200, 10, 104)
        );

        // Top & Bottom edges.
        assert_eq!(
            detect_snap_edge(-800, 8, size, work, threshold),
            Some(SnapEdge::Top)
        );
        assert_eq!(
            collapsed_edge_rect(-800, 8, size, work, SnapEdge::Top, peek),
            (-800, 0, 104, 10)
        );
        assert_eq!(
            detect_snap_edge(-800, 930, size, work, threshold),
            Some(SnapEdge::Bottom)
        );
        assert_eq!(
            collapsed_edge_rect(-800, 930, size, work, SnapEdge::Bottom, peek),
            (-800, 1030, 104, 10)
        );
    }

    #[test]
    fn transparent_decoded_image_composites_over_rounded_style_surface_and_clips_corners() {
        let floating_size = FloatingSize::SMALL;
        let dpi = 96;
        let size = physical_size(floating_size.logical_px(), dpi);
        let mid = size / 2;
        let inset = physical_size(floating_size.inset_logical(), dpi);
        let rect = body_rect(floating_size, dpi);
        // 1x1 fully transparent premultiplied BGRA pixel -> must reveal style backdrop, not black!
        let transparent = DecodedImage {
            width: 1,
            height: 1,
            pixels: vec![0, 0, 0, 0],
        };
        let expected_backdrop = sample_backdrop_pixel(
            FloatingStyle::Classic,
            false,
            rect.right - rect.left,
            rect.bottom - rect.top,
            physical_size(floating_size.corner_diameter_logical(), dpi) as f32 * 0.5,
            mid - rect.left,
            mid - rect.top,
        )
        .to_colorref();

        // SAFETY: in-memory bitmap only.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let canvas = CreateBitmap(size, size, 1, 32, null());
            let original = SelectObject(dc, canvas);
            assert!(!original.is_null());
            let region = rounded_region(floating_size, dpi);
            PatBlt(dc, 0, 0, size, size, BLACKNESS);
            SelectClipRgn(dc, region);
            paint_target(
                dc,
                rect,
                SurfaceSpec {
                    size: floating_size,
                    dpi,
                    style: FloatingStyle::Classic,
                    hovered: false,
                },
                Some(&transparent),
                || "Photos".into(),
            );
            SelectClipRgn(dc, null_mut());
            let center = GetPixel(dc, mid, mid);
            let corner = GetPixel(dc, inset, inset);
            SelectObject(dc, original);
            DeleteObject(canvas);
            DeleteObject(region);
            DeleteDC(dc);
            assert_eq!(center, expected_backdrop);
            assert_eq!(corner, 0);
        }
    }

    #[test]
    fn async_key_helper_checks_high_bit_not_toggle_bit() {
        assert!(!is_async_key_pressed(0));
        // Low bit 0x0001 means "pressed since previous call", NOT currently down.
        assert!(!is_async_key_pressed(1));
        assert!(!is_async_key_pressed(0x7fff));
        // High bit 0x8000 means key is physically held down right now.
        assert!(is_async_key_pressed(i16::MIN)); // 0x8000u16 as i16
        assert!(is_async_key_pressed(-32767)); // 0x8001u16 as i16
        assert!(is_async_key_pressed(-1)); // 0xffffu16 as i16
    }

    #[test]
    fn detect_snap_edge_clamp_opacity_and_dib_math_handle_extremes_and_unplugged_monitor() {
        // Extreme negative / positive coordinates must never overflow or panic.
        let extreme_work = WorkRect {
            left: i32::MIN,
            top: i32::MIN,
            right: i32::MAX,
            bottom: i32::MAX,
        };
        assert_eq!(
            detect_snap_edge(i32::MIN, 0, 104, extreme_work, 12),
            Some(SnapEdge::Left)
        );
        assert_eq!(
            detect_snap_edge(i32::MAX - 10, 0, 104, extreme_work, 12),
            Some(SnapEdge::Right)
        );
        assert_eq!(
            detect_snap_edge(0, i32::MIN, 104, extreme_work, 12),
            Some(SnapEdge::Top)
        );
        assert_eq!(
            detect_snap_edge(0, i32::MAX - 5, 104, extreme_work, 12),
            Some(SnapEdge::Bottom)
        );
        let _ = expanded_edge_pos(i32::MIN, i32::MAX, 104, extreme_work, SnapEdge::Right);
        let _ = collapsed_edge_rect(i32::MIN, i32::MAX, 104, extreme_work, SnapEdge::Bottom, 10);

        // Unplugged secondary monitor coords (-1800, 300) and (3500, 1400) clamp onto primary work rect.
        let primary = WorkRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(clamp_pos_to_work_rect(-1800, 300, 104, primary), (0, 300));
        assert_eq!(
            clamp_pos_to_work_rect(3500, 1400, 104, primary),
            (1816, 936)
        );
        assert_eq!(clamp_pos_to_work_rect(321, 246, 104, primary), (321, 246));

        // Effective opacity preserves collapsed 55% vs expanded across DPI transitions.
        assert_eq!(effective_floating_opacity(88, false), 88);
        assert_eq!(effective_floating_opacity(88, true), 48);
        assert_eq!(effective_floating_opacity(20, true), 20);
        assert_eq!(effective_floating_opacity(255, false), 100);

        // DIB pixel count rejects zero, negative, i32 subtraction overflow, and huge buffers.
        assert_eq!(
            dib_pixel_count(&RECT {
                left: 0,
                top: 0,
                right: 104,
                bottom: 104
            }),
            Some((104, 104, 104 * 104))
        );
        assert_eq!(
            dib_pixel_count(&RECT {
                left: 10,
                top: 0,
                right: 10,
                bottom: 10
            }),
            None
        );
        assert_eq!(
            dib_pixel_count(&RECT {
                left: -10,
                top: 0,
                right: i32::MAX,
                bottom: 10
            }),
            None
        );
        assert_eq!(
            dib_pixel_count(&RECT {
                left: 0,
                top: 0,
                right: i32::MAX,
                bottom: i32::MAX
            }),
            None
        );
    }

    #[test]
    fn prune_stale_profile_images_and_unsafe_paths_are_rejected_or_scrubbed() -> io::Result<()> {
        let mut settings = FloatingSettings {
            profile_images: BTreeMap::from([
                ("active".into(), PathBuf::from("C:/Icons/active.png")),
                ("deleted-old".into(), PathBuf::from("C:/Icons/missing.png")),
            ]),
            ..FloatingSettings::default()
        };
        let valid_ids = HashSet::from(["active".to_owned()]);
        prune_stale_profile_images(&mut settings, &valid_ids);
        assert_eq!(settings.profile_images.len(), 1);
        assert!(settings.profile_images.contains_key("active"));
        assert!(!settings.profile_images.contains_key("deleted-old"));

        for bad in [
            r"\\attacker.example\share\icon.png",
            "//attacker.example/share/icon.png",
            r"\/attacker.example/share/icon.png",
            r"/\attacker.example/share/icon.png",
            r"\\?\C:\icon.png",
            r"\??\C:\icon.png",
        ] {
            assert!(
                !valid_image(Path::new(bad)),
                "expected `{bad}` to be rejected by valid_image"
            );
        }

        // Tampered floating.json containing UNC paths is scrubbed on load.
        let dir = std::env::current_exe()?.with_file_name(format!(
            "s45-scrub-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir)?;
        let file = dir.join("floating.json");
        fs::write(
            &file,
            r#"{"image":"\\\\attacker.example\\share\\a.png","opacity":80,"always_preview":false,"position":null,"profile_images":{"bad":"//attacker.example/share/b.png","ok":"D:/Icons/ok.png"}}"#,
        )?;
        let loaded = load_settings(&file)?;
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(loaded.image, None);
        assert!(!loaded.profile_images.contains_key("bad"));
        assert_eq!(
            loaded.profile_images.get("ok"),
            Some(&PathBuf::from("D:/Icons/ok.png"))
        );
        Ok(())
    }
}
