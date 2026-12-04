use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use whoosh_core::real_host_display_name;
use whoosh_protocol::{KvmDatagram, WhooshErrorCode};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenRect {
    pub id: String,
    pub label: String,
    pub role: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub edge_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvmLayoutConfig {
    pub master_enabled: bool,
    pub clipboard_sync: bool,
    pub edge_debounce_ms: u32,
    pub panic_hotkey: String,
    pub screens: Vec<ScreenRect>,
}

/// Validates KVM screen topology so two screens never overlap (`KVM_400`).
pub fn validate_kvm_layout(screens: &[ScreenRect]) -> Result<(), WhooshErrorCode> {
    if screens.is_empty() {
        return Err(WhooshErrorCode::Kvm400ScreenOverlap);
    }
    for s in screens {
        if s.width <= 0 || s.height <= 0 {
            return Err(WhooshErrorCode::Kvm400ScreenOverlap);
        }
    }
    for i in 0..screens.len() {
        for j in (i + 1)..screens.len() {
            let a = &screens[i];
            let b = &screens[j];
            let x_overlap = a.x < b.x + b.width && a.x + a.width > b.x;
            let y_overlap = a.y < b.y + b.height && a.y + a.height > b.y;
            if x_overlap && y_overlap {
                return Err(WhooshErrorCode::Kvm400ScreenOverlap);
            }
        }
    }
    Ok(())
}

/// Returns `(origin_x, origin_y, width, height)` in CoreGraphics logical display points.
pub fn primary_display_logical_bounds() -> (f64, f64, f64, f64) {
    #[cfg(target_os = "macos")]
    {
        macos_hid::main_display_bounds()
    }
    #[cfg(not(target_os = "macos"))]
    {
        (0.0, 0.0, 2560.0, 1440.0)
    }
}

/// Query real attached local display configuration (with clean fallback to primary host display).
pub fn probe_local_kvm_layout() -> KvmLayoutConfig {
    let host = real_host_display_name();
    let mut screens = Vec::new();

    #[cfg(target_os = "macos")]
    {
        let (ox, oy, lw, lh) = primary_display_logical_bounds();
        if lw > 320.0 && lh > 240.0 {
            screens.push(ScreenRect {
                id: "disp-1".into(),
                label: format!("{host} (主显示器)"),
                role: "controller".into(),
                x: ox as i32,
                y: oy as i32,
                width: lw as i32,
                height: lh as i32,
                edge_hint: format!("{} × {} · 本机逻辑分辨率", lw as i32, lh as i32),
            });
        }
    }

    #[cfg(target_os = "macos")]
    if screens.is_empty() {
        if let Ok(out) = std::process::Command::new("system_profiler")
            .args(["SPDisplaysDataType", "-json"])
            .output()
        {
            if out.status.success() {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                    if let Some(gpus) = v.get("SPDisplaysDataType").and_then(|g| g.as_array()) {
                        let mut x_cursor = 0i32;
                        let mut idx = 1usize;
                        for gpu in gpus {
                            if let Some(ndrv) = gpu.get("spdisplays_ndrvs").and_then(|d| d.as_array()) {
                                for disp in ndrv {
                                    let name = disp
                                        .get("_name")
                                        .and_then(|n| n.as_str())
                                        .unwrap_or("Display");
                                    let res = disp
                                        .get("_spdisplays_resolution")
                                        .and_then(|r| r.as_str())
                                        .unwrap_or("2560 x 1440");
                                    let (w, h) = parse_resolution_pair(res);
                                    screens.push(ScreenRect {
                                        id: format!("disp-{idx}"),
                                        label: format!("{host} · {name}"),
                                        role: if idx == 1 {
                                            "controller".into()
                                        } else {
                                            "local_secondary".into()
                                        },
                                        x: x_cursor,
                                        y: 0,
                                        width: w,
                                        height: h,
                                        edge_hint: format!("{w} × {h} · 本机显示器"),
                                    });
                                    x_cursor += w;
                                    idx += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if screens.is_empty() {
        screens.push(ScreenRect {
            id: "disp-1".into(),
            label: format!("{host} (主显示器)"),
            role: "controller".into(),
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            edge_hint: "2560 × 1440 · 等待第二台已信任设备接入".into(),
        });
    }

    KvmLayoutConfig {
        master_enabled: false,
        clipboard_sync: true,
        edge_debounce_ms: 80,
        panic_hotkey: "Ctrl+Alt+Shift+Esc".into(),
        screens,
    }
}

fn parse_resolution_pair(raw: &str) -> (i32, i32) {
    let nums: Vec<i32> = raw
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<i32>().ok())
        .take(2)
        .collect();
    if nums.len() == 2 && nums[0] > 320 && nums[1] > 240 {
        (nums[0], nums[1])
    } else {
        (2560, 1440)
    }
}

/// Anti-accidental 120ms screen-edge cursor crossing state machine + panic release shortcut.
#[derive(Debug, Default)]
pub struct EdgeDwellTracker {
    dwell_started_at: Option<Instant>,
    active_screen_id: Option<String>,
}

impl EdgeDwellTracker {
    pub fn on_edge_hit(&mut self, at_edge: bool, target_screen: &str, debounce_ms: u32) -> bool {
        if !at_edge {
            self.dwell_started_at = None;
            return false;
        }
        let now = Instant::now();
        match self.dwell_started_at {
            None => {
                self.dwell_started_at = Some(now);
                false
            }
            Some(start) => {
                if now.duration_since(start) >= Duration::from_millis(debounce_ms as u64) {
                    self.active_screen_id = Some(target_screen.to_string());
                    self.dwell_started_at = None;
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn panic_release(&mut self) -> KvmDatagram {
        self.dwell_started_at = None;
        self.active_screen_id = None;
        KvmDatagram {
            kind: 0xFF,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        }
    }
}

/// Sink abstraction for applying incoming 13-byte KVM HID datagrams on the controlled host.
pub trait KvmInputSink: Send + Sync {
    fn apply(&self, datagram: KvmDatagram) -> Result<(), String>;
}

/// Thread-safe recording sink used for verification, diagnostics, and telemetry inspection.
#[derive(Debug, Default)]
pub struct RecordingInputSink {
    pub events: Mutex<Vec<KvmDatagram>>,
}

impl RecordingInputSink {
    pub fn snapshot(&self) -> Vec<KvmDatagram> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl KvmInputSink for RecordingInputSink {
    fn apply(&self, datagram: KvmDatagram) -> Result<(), String> {
        let mut g = self
            .events
            .lock()
            .map_err(|_| "recording sink lock poisoned".to_string())?;
        g.push(datagram);
        Ok(())
    }
}

/// Cross-platform OS input dispatcher that records recent datagrams, handles `0xFF` panic release,
/// and optionally injects native HID events (`CoreGraphics` on macOS, `SendInput` on Windows).
#[derive(Debug)]
pub struct OsInputSink {
    pub inject_os: bool,
    pub active_gate: Arc<AtomicBool>,
    pub left_down: AtomicBool,
    pub right_down: AtomicBool,
    pub active_modifiers: AtomicU16,
    pub last_cursor: Mutex<Option<(f64, f64)>>,
    pub panic_releases: AtomicU64,
    pub total_applied: AtomicU64,
}

impl Default for OsInputSink {
    fn default() -> Self {
        Self::new(false)
    }
}

impl OsInputSink {
    pub fn new(inject_os: bool) -> Self {
        Self {
            inject_os,
            active_gate: Arc::new(AtomicBool::new(true)),
            left_down: AtomicBool::new(false),
            right_down: AtomicBool::new(false),
            active_modifiers: AtomicU16::new(0),
            last_cursor: Mutex::new(None),
            panic_releases: AtomicU64::new(0),
            total_applied: AtomicU64::new(0),
        }
    }

    pub fn new_gated(inject_os: bool, active_gate: Arc<AtomicBool>) -> Self {
        Self {
            inject_os,
            active_gate,
            left_down: AtomicBool::new(false),
            right_down: AtomicBool::new(false),
            active_modifiers: AtomicU16::new(0),
            last_cursor: Mutex::new(None),
            panic_releases: AtomicU64::new(0),
            total_applied: AtomicU64::new(0),
        }
    }

    fn dispatch_os(&self, datagram: KvmDatagram) -> Result<(), String> {
        match datagram.kind {
            3 | 7 | 8 | 10 => {
                self.active_modifiers.store(datagram.modifiers, Ordering::Relaxed);
            }
            4 => {
                if datagram.modifiers == 1 {
                    self.left_down.store(true, Ordering::Relaxed);
                } else if datagram.modifiers == 2 || datagram.modifiers == 0 {
                    self.left_down.store(false, Ordering::Relaxed);
                }
            }
            5 => {
                if datagram.modifiers == 1 {
                    self.right_down.store(true, Ordering::Relaxed);
                } else if datagram.modifiers == 2 || datagram.modifiers == 0 {
                    self.right_down.store(false, Ordering::Relaxed);
                }
            }
            9 | 11 => {
                let (ox, oy, w, h) = primary_display_logical_bounds();
                let nx = (datagram.dx as f64 / 10000.0).clamp(0.0, 1.0);
                let ny = (datagram.dy as f64 / 10000.0).clamp(0.0, 1.0);
                let px = (ox + w * nx).clamp(ox, ox + w - 1.0);
                let py = (oy + h * ny).clamp(oy, oy + h - 1.0);
                if let Ok(mut g) = self.last_cursor.lock() {
                    *g = Some((px, py));
                }
            }
            1 => {
                let (ox, oy, w, h) = primary_display_logical_bounds();
                if let Ok(mut g) = self.last_cursor.lock() {
                    if let Some((cx, cy)) = *g {
                        let px = (cx + datagram.dx as f64).clamp(ox, ox + w - 1.0);
                        let py = (cy + datagram.dy as f64).clamp(oy, oy + h - 1.0);
                        *g = Some((px, py));
                    }
                }
            }
            _ => {}
        }

        if !self.inject_os {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            macos_hid::inject(
                datagram,
                self.left_down.load(Ordering::Relaxed),
                self.right_down.load(Ordering::Relaxed),
                self.active_modifiers.load(Ordering::Relaxed),
                &self.last_cursor,
            );
        }
        #[cfg(target_os = "windows")]
        {
            windows_hid::inject(datagram);
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = datagram;
        }
        Ok(())
    }
}

impl KvmInputSink for OsInputSink {
    fn apply(&self, datagram: KvmDatagram) -> Result<(), String> {
        if datagram.kind != 0xFF && !self.active_gate.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.total_applied.fetch_add(1, Ordering::Relaxed);
        if datagram.kind == 0xFF {
            self.left_down.store(false, Ordering::Relaxed);
            self.right_down.store(false, Ordering::Relaxed);
            self.active_modifiers.store(0, Ordering::Relaxed);
            if let Ok(mut g) = self.last_cursor.lock() {
                *g = None;
            }
            self.panic_releases.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        self.dispatch_os(datagram)
    }
}

pub fn check_accessibility_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "ApplicationServices", kind = "framework")]
        extern "C" {
            fn AXIsProcessTrusted() -> bool;
        }
        unsafe { AXIsProcessTrusted() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

pub fn open_accessibility_settings() -> bool {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn()
            .is_ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[derive(Debug, Clone)]
pub struct KvmControllerConfig {
    pub target_udp_addr: SocketAddr,
    pub placement: String,
    pub edge_debounce_ms: u32,
    pub remote_width: i32,
    pub remote_height: i32,
}

#[derive(Debug, Clone)]
pub enum KvmControllerEvent {
    EnteredRemote { dragged_files: Vec<std::path::PathBuf> },
    DragReleasedOnRemote { norm_x: i16, norm_y: i16 },
    RemoteCopyShortcutTriggered,
    ExitedRemoteToLocal,
}

/// Copies files into `target_dir` using non-colliding filenames; skips duplicating if already inside `target_dir`.
pub fn copy_files_into_directory(
    paths: &[std::path::PathBuf],
    target_dir: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    if std::fs::create_dir_all(target_dir).is_err() {
        return Vec::new();
    }
    let canon_target = std::fs::canonicalize(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
    let mut out = Vec::new();
    for src in paths {
        if !src.is_file() {
            continue;
        }
        if let Some(parent) = src.parent() {
            let canon_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
            if canon_parent == canon_target {
                out.push(src.clone());
                continue;
            }
        }
        let Some(fname) = src.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let mut dest = target_dir.join(fname);
        if dest.exists() {
            let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
            let ext = src.extension().and_then(|s| s.to_str()).unwrap_or("");
            for idx in 1..1000u32 {
                let candidate_name = if ext.is_empty() {
                    format!("{stem} ({idx})")
                } else {
                    format!("{stem} ({idx}).{ext}")
                };
                let candidate = target_dir.join(candidate_name);
                if !candidate.exists() {
                    dest = candidate;
                    break;
                }
            }
        }
        if std::fs::copy(src, &dest).is_ok() {
            out.push(dest);
        }
    }
    out
}

/// Focuses the window/surface under the release cursor and places dragged files directly into the
/// resolved target directory (Desktop / Finder folder) or pastes them into an external app window.
pub fn trigger_local_drop_paste_at(
    paths: &[std::path::PathBuf],
    drop_norm: Option<(i16, i16)>,
    sink: &OsInputSink,
) {
    #[cfg(target_os = "macos")]
    {
        if paths.is_empty() {
            return;
        }
        pasteboard::write_files_to_general_clipboard(paths);
        let (ox, oy, w, h) = primary_display_logical_bounds();
        let pt = match drop_norm {
            Some((ndx, ndy)) => {
                let nx = (ndx as f64 / 10000.0).clamp(0.0, 1.0);
                let ny = (ndy as f64 / 10000.0).clamp(0.0, 1.0);
                let resolved = (
                    (ox + w * nx).clamp(ox, ox + w - 1.0),
                    (oy + h * ny).clamp(oy, oy + h - 1.0),
                );
                if let Ok(mut g) = sink.last_cursor.lock() {
                    *g = Some(resolved);
                }
                resolved
            }
            None => sink
                .last_cursor
                .lock()
                .ok()
                .and_then(|g| *g)
                .unwrap_or((ox + w * 0.5, oy + h * 0.5)),
        };

        match pasteboard::resolve_drop_target_at(pt) {
            pasteboard::MacDropTarget::Directory(dir) => {
                copy_files_into_directory(paths, &dir);
            }
            pasteboard::MacDropTarget::ExternalAppPaste { .. } => {
                macos_hid::click_at(Some(pt));
                std::thread::sleep(Duration::from_millis(160));
                macos_hid::post_cmd_v();
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (paths, drop_norm, sink);
        windows_hid::click_and_paste();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (paths, drop_norm, sink);
    }
}

pub struct KvmControllerEngine {
    running: Arc<AtomicBool>,
    remote_active: Arc<AtomicBool>,
    permission_denied: Arc<AtomicBool>,
    mouse_only: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl KvmControllerEngine {
    pub fn start(cfg: KvmControllerConfig, tx_packets: Arc<AtomicU64>) -> Self {
        Self::start_with_events(cfg, tx_packets, None)
    }

    pub fn start_with_events(
        cfg: KvmControllerConfig,
        tx_packets: Arc<AtomicU64>,
        event_tx: Option<std::sync::mpsc::Sender<KvmControllerEvent>>,
    ) -> Self {
        let running = Arc::new(AtomicBool::new(true));
        let remote_active = Arc::new(AtomicBool::new(false));
        let permission_denied = Arc::new(AtomicBool::new(false));
        let mouse_only = Arc::new(AtomicBool::new(false));

        #[cfg(target_os = "macos")]
        let thread = {
            let r = running.clone();
            let ra = remote_active.clone();
            let pd = permission_denied.clone();
            let mo = mouse_only.clone();
            Some(std::thread::spawn(move || {
                macos_hid::run_controller_tap(cfg, r, ra, pd, mo, tx_packets, event_tx);
            }))
        };
        #[cfg(not(target_os = "macos"))]
        let thread = {
            let _ = (cfg, tx_packets, event_tx);
            None
        };

        Self {
            running,
            remote_active,
            permission_denied,
            mouse_only,
            thread,
        }
    }

    pub fn is_remote_active(&self) -> bool {
        self.remote_active.load(Ordering::Relaxed)
    }

    pub fn is_permission_denied(&self) -> bool {
        self.permission_denied.load(Ordering::Relaxed)
    }

    pub fn is_mouse_only(&self) -> bool {
        self.mouse_only.load(Ordering::Relaxed)
    }

    pub fn shutdown(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for KvmControllerEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(target_os = "macos")]
pub mod pasteboard {
    use std::collections::HashSet;
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::path::PathBuf;

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        static NSPasteboardNameDrag: *const c_void;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *mut c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFURLGetTypeID() -> usize;
        fn CFURLGetString(an_url: *const c_void) -> *const c_void;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXUIElementCreateApplication(pid: i32) -> *mut c_void;
        fn AXUIElementCopyAttributeValue(
            element: *const c_void,
            attribute: *const c_void,
            value: *mut *mut c_void,
        ) -> i32;
        fn AXValueGetValue(
            value: *const c_void,
            value_type: u32,
            value_ptr: *mut c_void,
        ) -> bool;
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum MacDropTarget {
        Directory(PathBuf),
        ExternalAppPaste { pid: i32 },
    }

    unsafe fn sel(name: &[u8]) -> *mut c_void {
        sel_registerName(name.as_ptr() as *const c_char)
    }

    unsafe fn cls(name: &[u8]) -> *mut c_void {
        objc_getClass(name.as_ptr() as *const c_char)
    }

    unsafe fn msg0(obj: *mut c_void, s: *mut c_void) -> *mut c_void {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s)
    }

    unsafe fn msg1(obj: *mut c_void, s: *mut c_void, a1: *const c_void) -> *mut c_void {
        let f: extern "C" fn(*mut c_void, *mut c_void, *const c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s, a1)
    }

    unsafe fn msg_usize(obj: *mut c_void, s: *mut c_void) -> usize {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> usize =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s)
    }

    unsafe fn msg_idx(obj: *mut c_void, s: *mut c_void, idx: usize) -> *mut c_void {
        let f: extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s, idx)
    }

    unsafe fn msg_bool(obj: *mut c_void, s: *mut c_void) -> i8 {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> i8 =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s)
    }

    unsafe fn msg1_bool(obj: *mut c_void, s: *mut c_void, a1: *const c_void) -> i8 {
        let f: extern "C" fn(*mut c_void, *mut c_void, *const c_void) -> i8 =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s, a1)
    }

    unsafe fn msg2_bool(
        obj: *mut c_void,
        s: *mut c_void,
        a1: *const c_void,
        a2: *const c_void,
    ) -> i8 {
        let f: extern "C" fn(*mut c_void, *mut c_void, *const c_void, *const c_void) -> i8 =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s, a1, a2)
    }

    unsafe fn msg_isize(obj: *mut c_void, s: *mut c_void) -> isize {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> isize =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s)
    }

    unsafe fn msg_i32(obj: *mut c_void, s: *mut c_void) -> i32 {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> i32 =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s)
    }

    unsafe fn msg1_i32(obj: *mut c_void, s: *mut c_void, a1: i32) -> *mut c_void {
        let f: extern "C" fn(*mut c_void, *mut c_void, i32) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s, a1)
    }

    unsafe fn msg_f64(obj: *mut c_void, s: *mut c_void) -> f64 {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> f64 =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s)
    }

    unsafe fn nsstring(text: &str) -> *mut c_void {
        let Ok(cstr) = CString::new(text) else {
            return std::ptr::null_mut();
        };
        let ns_str_cls = cls(b"NSString\0");
        msg1(
            ns_str_cls,
            sel(b"stringWithUTF8String:\0"),
            cstr.as_ptr() as *const c_void,
        )
    }

    unsafe fn nsstring_to_string(ns: *mut c_void) -> Option<String> {
        if ns.is_null() {
            return None;
        }
        let ptr = msg0(ns, sel(b"UTF8String\0")) as *const c_char;
        if ptr.is_null() {
            return None;
        }
        Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
    }

    unsafe fn resolve_file_url_ns(url_ns: *mut c_void) -> Option<PathBuf> {
        if url_ns.is_null() {
            return None;
        }
        let ns_url_cls = cls(b"NSURL\0");
        let parsed = msg1(ns_url_cls, sel(b"URLWithString:\0"), url_ns);
        if parsed.is_null() {
            return None;
        }
        if msg_bool(parsed, sel(b"isFileURL\0")) == 0 {
            return None;
        }
        let resolved = msg0(parsed, sel(b"filePathURL\0"));
        let target = if !resolved.is_null() { resolved } else { parsed };
        let path_ns = msg0(target, sel(b"path\0"));
        nsstring_to_string(path_ns).map(PathBuf::from)
    }

    unsafe fn read_files_from_pb(pb: *mut c_void) -> Vec<PathBuf> {
        if pb.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();

        let type_file_url = nsstring("public.file-url");
        let items = msg0(pb, sel(b"pasteboardItems\0"));
        if !items.is_null() && !type_file_url.is_null() {
            let count = msg_usize(items, sel(b"count\0"));
            for i in 0..count {
                let item = msg_idx(items, sel(b"objectAtIndex:\0"), i);
                if item.is_null() {
                    continue;
                }
                let url_str = msg1(item, sel(b"stringForType:\0"), type_file_url);
                if let Some(p) = resolve_file_url_ns(url_str) {
                    if p.exists() && seen.insert(p.clone()) {
                        out.push(p);
                    }
                }
            }
        }

        if out.is_empty() {
            let type_filenames = nsstring("NSFilenamesPboardType");
            if !type_filenames.is_null() {
                let list = msg1(pb, sel(b"propertyListForType:\0"), type_filenames);
                if !list.is_null() {
                    let count = msg_usize(list, sel(b"count\0"));
                    for i in 0..count {
                        let s = msg_idx(list, sel(b"objectAtIndex:\0"), i);
                        if let Some(raw) = nsstring_to_string(s) {
                            let p = PathBuf::from(raw);
                            if p.exists() && seen.insert(p.clone()) {
                                out.push(p);
                            }
                        }
                    }
                }
            }
        }

        out
    }

    unsafe fn write_files_to_pb(pb: *mut c_void, paths: &[PathBuf]) -> bool {
        if pb.is_null() || paths.is_empty() {
            return false;
        }
        let arr_cls = cls(b"NSMutableArray\0");
        let arr = msg0(arr_cls, sel(b"array\0"));
        if arr.is_null() {
            return false;
        }
        let ns_url_cls = cls(b"NSURL\0");
        let mut added = 0usize;
        for p in paths {
            let Some(p_str) = p.to_str() else {
                continue;
            };
            let ns_path = nsstring(p_str);
            if ns_path.is_null() {
                continue;
            }
            let file_url = msg1(ns_url_cls, sel(b"fileURLWithPath:\0"), ns_path);
            if !file_url.is_null() {
                msg1(arr, sel(b"addObject:\0"), file_url);
                added += 1;
            }
        }
        if added == 0 {
            return false;
        }
        msg_usize(pb, sel(b"clearContents\0"));
        msg1_bool(pb, sel(b"writeObjects:\0"), arr) != 0
    }

    /// Returns `[pb changeCount]` for `NSPasteboardNameDrag`.
    pub fn drag_pasteboard_change_count() -> isize {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let mut pb = if !NSPasteboardNameDrag.is_null() {
                msg1(pb_cls, sel(b"pasteboardWithName:\0"), NSPasteboardNameDrag)
            } else {
                std::ptr::null_mut()
            };
            if pb.is_null() {
                let fallback = nsstring("Apple CFPasteboard drag");
                if !fallback.is_null() {
                    pb = msg1(pb_cls, sel(b"pasteboardWithName:\0"), fallback);
                }
            }
            let cnt = if !pb.is_null() {
                msg_isize(pb, sel(b"changeCount\0"))
            } else {
                0
            };
            objc_autoreleasePoolPop(pool);
            cnt
        }
    }

    /// Reads file paths from macOS active Finder/Desktop drag pasteboard (`NSPasteboardNameDrag`).
    pub fn read_drag_pasteboard_files() -> Vec<PathBuf> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let mut pb = if !NSPasteboardNameDrag.is_null() {
                msg1(pb_cls, sel(b"pasteboardWithName:\0"), NSPasteboardNameDrag)
            } else {
                std::ptr::null_mut()
            };
            if pb.is_null() {
                let fallback = nsstring("Apple CFPasteboard drag");
                if !fallback.is_null() {
                    pb = msg1(pb_cls, sel(b"pasteboardWithName:\0"), fallback);
                }
            }
            let files = read_files_from_pb(pb);
            objc_autoreleasePoolPop(pool);
            files
        }
    }

    /// Returns `[pb changeCount]` for `generalPasteboard`.
    pub fn general_pasteboard_change_count() -> isize {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"generalPasteboard\0"));
            let cnt = if !pb.is_null() {
                msg_isize(pb, sel(b"changeCount\0"))
            } else {
                0
            };
            objc_autoreleasePoolPop(pool);
            cnt
        }
    }

    unsafe fn read_utf8_text_from_pb(pb: *mut c_void) -> String {
        if pb.is_null() {
            return String::new();
        }
        let utf8_type = nsstring("public.utf8-plain-text");
        if !utf8_type.is_null() {
            let s = msg1(pb, sel(b"stringForType:\0"), utf8_type);
            if let Some(txt) = nsstring_to_string(s) {
                return txt;
            }
        }
        let pboard_str_type = nsstring("NSStringPboardType");
        if !pboard_str_type.is_null() {
            let s = msg1(pb, sel(b"stringForType:\0"), pboard_str_type);
            if let Some(txt) = nsstring_to_string(s) {
                return txt;
            }
        }
        String::new()
    }

    unsafe fn write_utf8_text_to_pb(pb: *mut c_void, text: &str) -> bool {
        if pb.is_null() {
            return false;
        }
        let ns_txt = nsstring(text);
        let utf8_type = nsstring("public.utf8-plain-text");
        if ns_txt.is_null() || utf8_type.is_null() {
            return false;
        }
        msg_usize(pb, sel(b"clearContents\0"));
        msg2_bool(pb, sel(b"setString:forType:\0"), ns_txt, utf8_type) != 0
    }

    /// Reads UTF-8 plain text natively via AppKit `NSPasteboard` (safe without `LANG`).
    pub fn read_general_clipboard_text() -> String {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"generalPasteboard\0"));
            let out = read_utf8_text_from_pb(pb);
            objc_autoreleasePoolPop(pool);
            out
        }
    }

    /// Writes UTF-8 plain text natively via AppKit `NSPasteboard`.
    pub fn write_general_clipboard_text(text: &str) -> bool {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"generalPasteboard\0"));
            let ok = write_utf8_text_to_pb(pb, text);
            objc_autoreleasePoolPop(pool);
            ok
        }
    }

    /// Reads file URLs from macOS `generalPasteboard`.
    pub fn read_general_clipboard_files() -> Vec<PathBuf> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"generalPasteboard\0"));
            let files = read_files_from_pb(pb);
            objc_autoreleasePoolPop(pool);
            files
        }
    }

    /// Reads PNG screenshot image data from macOS `generalPasteboard` into a temp file.
    pub fn read_general_clipboard_png() -> Vec<PathBuf> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"generalPasteboard\0"));
            let mut files = Vec::new();
            if !pb.is_null() {
                let png_type = nsstring("public.png");
                if !png_type.is_null() {
                    let ns_data = msg1(pb, sel(b"dataForType:\0"), png_type);
                    if !ns_data.is_null() {
                        let len = msg_usize(ns_data, sel(b"length\0"));
                        let ptr = msg0(ns_data, sel(b"bytes\0")) as *const u8;
                        if len > 0 && !ptr.is_null() {
                            let bytes = std::slice::from_raw_parts(ptr, len);
                            let dst = std::env::temp_dir().join("whoosh_clipboard_image.png");
                            if std::fs::write(&dst, bytes).is_ok() {
                                files.push(dst);
                            }
                        }
                    }
                }
            }
            objc_autoreleasePoolPop(pool);
            files
        }
    }

    /// Returns the frontmost macOS application's PID via `NSWorkspace.sharedWorkspace`.
    pub fn frontmost_app_pid() -> i32 {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let ws_cls = cls(b"NSWorkspace\0");
            let ws = if !ws_cls.is_null() {
                msg0(ws_cls, sel(b"sharedWorkspace\0"))
            } else {
                std::ptr::null_mut()
            };
            let app = if !ws.is_null() {
                msg0(ws, sel(b"frontmostApplication\0"))
            } else {
                std::ptr::null_mut()
            };
            let pid = if !app.is_null() {
                msg_i32(app, sel(b"processIdentifier\0"))
            } else {
                -1
            };
            objc_autoreleasePoolPop(pool);
            pid
        }
    }

    fn desktop_dir() -> PathBuf {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Desktop"))
            .unwrap_or_else(|| PathBuf::from("/tmp"))
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct AxPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct AxSize {
        width: f64,
        height: f64,
    }

    unsafe fn ax_copy_attr(el: *const c_void, attr_name: &str) -> *mut c_void {
        if el.is_null() {
            return std::ptr::null_mut();
        }
        let attr = nsstring(attr_name);
        if attr.is_null() {
            return std::ptr::null_mut();
        }
        let mut out: *mut c_void = std::ptr::null_mut();
        let err = AXUIElementCopyAttributeValue(el, attr as *const c_void, &mut out);
        if err == 0 {
            out
        } else {
            if !out.is_null() {
                CFRelease(out);
            }
            std::ptr::null_mut()
        }
    }

    unsafe fn ax_window_rect(win: *const c_void) -> Option<(f64, f64, f64, f64)> {
        let pos_val = ax_copy_attr(win, "AXPosition");
        let size_val = ax_copy_attr(win, "AXSize");
        let mut pt = AxPoint { x: 0.0, y: 0.0 };
        let mut sz = AxSize {
            width: 0.0,
            height: 0.0,
        };
        let ok_p = !pos_val.is_null()
            && AXValueGetValue(pos_val, 1, &mut pt as *mut AxPoint as *mut c_void);
        let ok_s = !size_val.is_null()
            && AXValueGetValue(size_val, 2, &mut sz as *mut AxSize as *mut c_void);
        if !pos_val.is_null() {
            CFRelease(pos_val);
        }
        if !size_val.is_null() {
            CFRelease(size_val);
        }
        if ok_p && ok_s {
            Some((pt.x, pt.y, sz.width, sz.height))
        } else {
            None
        }
    }

    unsafe fn ax_find_finder_item_dirs(
        el: *const c_void,
        depth: usize,
        out: &mut Vec<PathBuf>,
    ) {
        if el.is_null() || depth > 8 || out.len() >= 16 {
            return;
        }
        let url_attr = ax_copy_attr(el, "AXURL");
        if !url_attr.is_null() {
            let resolved = if CFGetTypeID(url_attr) == CFURLGetTypeID() {
                let s = CFURLGetString(url_attr) as *mut c_void;
                resolve_file_url_ns(s)
            } else {
                resolve_file_url_ns(url_attr)
            };
            CFRelease(url_attr);
            if let Some(p) = resolved {
                if let Some(parent) = p.parent() {
                    if parent.is_dir() && !out.iter().any(|existing| existing == parent) {
                        out.push(parent.to_path_buf());
                    }
                }
            }
        }
        let ch_arr = ax_copy_attr(el, "AXChildren");
        if ch_arr.is_null() {
            return;
        }
        let count = msg_usize(ch_arr, sel(b"count\0"));
        for i in 0..count.min(24) {
            let child = msg_idx(ch_arr, sel(b"objectAtIndex:\0"), i);
            ax_find_finder_item_dirs(child as *const c_void, depth + 1, out);
            if out.len() >= 16 {
                break;
            }
        }
        CFRelease(ch_arr);
    }

    fn known_title_directory(title: &str) -> Option<PathBuf> {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let candidate = match title.trim() {
            "桌面" | "Desktop" => Some(home.join("Desktop")),
            "下载" | "Downloads" => Some(home.join("Downloads")),
            "文稿" | "Documents" => Some(home.join("Documents")),
            _ => None,
        }?;
        candidate.is_dir().then_some(candidate)
    }

    unsafe fn resolve_finder_window_dir_ax(
        finder_pid: i32,
        target_rect: (f64, f64, f64, f64),
    ) -> Option<PathBuf> {
        let app_el = AXUIElementCreateApplication(finder_pid);
        if app_el.is_null() {
            return None;
        }
        let wins_arr = ax_copy_attr(app_el as *const c_void, "AXWindows");
        let mut out = None;
        if !wins_arr.is_null() {
            let count = msg_usize(wins_arr, sel(b"count\0"));
            let (tx, ty, tw, th) = target_rect;
            let home_dir = std::env::var_os("HOME").map(PathBuf::from);
            for i in 0..count {
                let win = msg_idx(wins_arr, sel(b"objectAtIndex:\0"), i);
                if let Some((wx, wy, ww, wh)) = ax_window_rect(win as *const c_void) {
                    if (wx - tx).abs() <= 6.0
                        && (wy - ty).abs() <= 6.0
                        && (ww - tw).abs() <= 6.0
                        && (wh - th).abs() <= 6.0
                    {
                        let title_attr = ax_copy_attr(win as *const c_void, "AXTitle");
                        let title = nsstring_to_string(title_attr).unwrap_or_default();
                        if !title_attr.is_null() {
                            CFRelease(title_attr);
                        }
                        let mut candidates = Vec::new();
                        ax_find_finder_item_dirs(win as *const c_void, 0, &mut candidates);
                        if !title.is_empty() {
                            if let Some(exact) = candidates.iter().find(|p| {
                                p.file_name()
                                    .and_then(|n| n.to_str())
                                    .map(|n| n == title)
                                    .unwrap_or(false)
                            }) {
                                out = Some(exact.clone());
                                break;
                            }
                        }
                        if let Some(non_home) = candidates.iter().find(|p| {
                            home_dir.as_ref().map(|h| *p != h).unwrap_or(true)
                        }) {
                            out = Some(non_home.clone());
                            break;
                        }
                        out = known_title_directory(&title)
                            .or_else(|| candidates.into_iter().next());
                        break;
                    }
                }
            }
            CFRelease(wins_arr);
        }
        CFRelease(app_el as *const c_void);
        out
    }

    fn is_paste_target_app(bundle_id: &str, owner: &str) -> bool {
        matches!(
            bundle_id,
            "com.tencent.xinWeChat"
                | "com.tencent.qq"
                | "com.tinyspeck.slackmacgap"
                | "com.electron.lark"
                | "com.bytedance.feishu"
                | "ru.keepcoder.Telegram"
                | "com.hnc.Discord"
                | "com.alibaba.DingTalkMac"
                | "com.tencent.WeWorkMac"
                | "com.apple.MobileSMS"
                | "com.apple.mail"
                | "com.apple.Notes"
        ) || matches!(
            owner,
            "微信"
                | "WeChat"
                | "QQ"
                | "飞书"
                | "Feishu"
                | "Lark"
                | "Slack"
                | "Telegram"
                | "Discord"
                | "钉钉"
                | "企业微信"
                | "信息"
                | "Messages"
                | "邮件"
                | "Mail"
                | "备忘录"
                | "Notes"
        )
    }

    fn probe_finder_insertion_dir_or_desktop(pt: (f64, f64)) -> PathBuf {
        super::macos_hid::click_at(Some(pt));
        std::thread::sleep(std::time::Duration::from_millis(120));
        let Ok(mut child) = std::process::Command::new("osascript")
            .args([
                "-e",
                "tell application \"Finder\" to POSIX path of (insertion location as alias)",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return desktop_dir();
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(700);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        if let Ok(out) = child.wait_with_output() {
                            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                            if !s.is_empty() {
                                let p = PathBuf::from(s);
                                if p.is_dir() {
                                    return p;
                                }
                            }
                        }
                    }
                    break;
                }
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
        desktop_dir()
    }

    /// Hit-tests on-screen windows at `pt` to determine whether a dropped file should be copied into
    /// Desktop / a specific Finder folder, or pasted via `Cmd+V` into a third-party app window.
    pub fn resolve_drop_target_at(pt: (f64, f64)) -> MacDropTarget {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            // kCGWindowListOptionOnScreenOnly (1) | kCGWindowListExcludeDesktopElements (16)
            let arr = CGWindowListCopyWindowInfo(0x11, 0);
            let mut hit: Option<(i32, String, (f64, f64, f64, f64))> = None;
            if !arr.is_null() {
                let key_layer = nsstring("kCGWindowLayer");
                let key_alpha = nsstring("kCGWindowAlpha");
                let key_pid = nsstring("kCGWindowOwnerPID");
                let key_owner = nsstring("kCGWindowOwnerName");
                let key_bounds = nsstring("kCGWindowBounds");
                let key_x = nsstring("X");
                let key_y = nsstring("Y");
                let key_w = nsstring("Width");
                let key_h = nsstring("Height");
                let sel_obj_for_key = sel(b"objectForKey:\0");
                let sel_double = sel(b"doubleValue\0");
                let count = msg_usize(arr, sel(b"count\0"));
                for i in 0..count {
                    let dict = msg_idx(arr, sel(b"objectAtIndex:\0"), i);
                    if dict.is_null() {
                        continue;
                    }
                    let layer_num = msg1(dict, sel_obj_for_key, key_layer);
                    let layer = if !layer_num.is_null() {
                        msg_i32(layer_num, sel(b"intValue\0"))
                    } else {
                        -1
                    };
                    if layer != 0 {
                        continue;
                    }
                    let alpha_num = msg1(dict, sel_obj_for_key, key_alpha);
                    let alpha = if !alpha_num.is_null() {
                        msg_f64(alpha_num, sel_double)
                    } else {
                        1.0
                    };
                    if alpha < 0.05 {
                        continue;
                    }
                    let bounds = msg1(dict, sel_obj_for_key, key_bounds);
                    if bounds.is_null() {
                        continue;
                    }
                    let bx_n = msg1(bounds, sel_obj_for_key, key_x);
                    let by_n = msg1(bounds, sel_obj_for_key, key_y);
                    let bw_n = msg1(bounds, sel_obj_for_key, key_w);
                    let bh_n = msg1(bounds, sel_obj_for_key, key_h);
                    if bx_n.is_null() || by_n.is_null() || bw_n.is_null() || bh_n.is_null() {
                        continue;
                    }
                    let bx = msg_f64(bx_n, sel_double);
                    let by = msg_f64(by_n, sel_double);
                    let bw = msg_f64(bw_n, sel_double);
                    let bh = msg_f64(bh_n, sel_double);
                    if bw < 40.0 || bh < 40.0 {
                        continue;
                    }
                    if pt.0 >= bx && pt.0 <= bx + bw && pt.1 >= by && pt.1 <= by + bh {
                        let pid_num = msg1(dict, sel_obj_for_key, key_pid);
                        let pid = if !pid_num.is_null() {
                            msg_i32(pid_num, sel(b"intValue\0"))
                        } else {
                            -1
                        };
                        let owner_ns = msg1(dict, sel_obj_for_key, key_owner);
                        let owner = nsstring_to_string(owner_ns).unwrap_or_default();
                        hit = Some((pid, owner, (bx, by, bw, bh)));
                        break;
                    }
                }
                CFRelease(arr as *const c_void);
            }

            let target = match hit {
                None => MacDropTarget::Directory(desktop_dir()),
                Some((pid, _, _)) if pid == std::process::id() as i32 => {
                    MacDropTarget::Directory(desktop_dir())
                }
                Some((pid, owner, rect)) => {
                    let ra_cls = cls(b"NSRunningApplication\0");
                    let ra = if !ra_cls.is_null() && pid > 0 {
                        msg1_i32(
                            ra_cls,
                            sel(b"runningApplicationWithProcessIdentifier:\0"),
                            pid,
                        )
                    } else {
                        std::ptr::null_mut()
                    };
                    let bundle_id = if !ra.is_null() {
                        nsstring_to_string(msg0(ra, sel(b"bundleIdentifier\0"))).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let is_finder = bundle_id == "com.apple.finder"
                        || owner == "Finder"
                        || owner == "访达";
                    if is_finder {
                        if let Some(dir) = resolve_finder_window_dir_ax(pid, rect) {
                            MacDropTarget::Directory(dir)
                        } else {
                            MacDropTarget::Directory(probe_finder_insertion_dir_or_desktop(pt))
                        }
                    } else if is_paste_target_app(&bundle_id, &owner) {
                        MacDropTarget::ExternalAppPaste { pid }
                    } else {
                        MacDropTarget::Directory(desktop_dir())
                    }
                }
            };
            objc_autoreleasePoolPop(pool);
            target
        }
    }

    pub fn write_text_to_named_pasteboard(name: &str, text: &str) -> bool {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let ns_name = nsstring(name);
            let pb = if !ns_name.is_null() {
                msg1(pb_cls, sel(b"pasteboardWithName:\0"), ns_name)
            } else {
                std::ptr::null_mut()
            };
            let ok = write_utf8_text_to_pb(pb, text);
            objc_autoreleasePoolPop(pool);
            ok
        }
    }

    pub fn read_text_from_named_pasteboard(name: &str) -> String {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let ns_name = nsstring(name);
            let pb = if !ns_name.is_null() {
                msg1(pb_cls, sel(b"pasteboardWithName:\0"), ns_name)
            } else {
                std::ptr::null_mut()
            };
            let out = read_utf8_text_from_pb(pb);
            objc_autoreleasePoolPop(pool);
            out
        }
    }

    pub fn named_pasteboard_change_count(name: &str) -> isize {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let ns_name = nsstring(name);
            let pb = if !ns_name.is_null() {
                msg1(pb_cls, sel(b"pasteboardWithName:\0"), ns_name)
            } else {
                std::ptr::null_mut()
            };
            let cnt = if !pb.is_null() {
                msg_isize(pb, sel(b"changeCount\0"))
            } else {
                0
            };
            objc_autoreleasePoolPop(pool);
            cnt
        }
    }

    /// Writes local file paths as `NSURL` objects onto macOS `generalPasteboard` (`Cmd+V` ready).
    pub fn write_files_to_general_clipboard(paths: &[PathBuf]) -> bool {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"generalPasteboard\0"));
            let ok = write_files_to_pb(pb, paths);
            objc_autoreleasePoolPop(pool);
            ok
        }
    }

    pub fn create_unique_pasteboard_name() -> String {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"pasteboardWithUniqueName\0"));
            let name_ns = if !pb.is_null() {
                msg0(pb, sel(b"name\0"))
            } else {
                std::ptr::null_mut()
            };
            let out = nsstring_to_string(name_ns).unwrap_or_default();
            objc_autoreleasePoolPop(pool);
            out
        }
    }

    pub fn write_files_to_named_pasteboard(name: &str, paths: &[PathBuf]) -> bool {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let ns_name = nsstring(name);
            let pb = if !ns_name.is_null() {
                msg1(pb_cls, sel(b"pasteboardWithName:\0"), ns_name)
            } else {
                std::ptr::null_mut()
            };
            let ok = write_files_to_pb(pb, paths);
            objc_autoreleasePoolPop(pool);
            ok
        }
    }

    pub fn read_files_from_named_pasteboard(name: &str) -> Vec<PathBuf> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let ns_name = nsstring(name);
            let pb = if !ns_name.is_null() {
                msg1(pb_cls, sel(b"pasteboardWithName:\0"), ns_name)
            } else {
                std::ptr::null_mut()
            };
            let out = read_files_from_pb(pb);
            objc_autoreleasePoolPop(pool);
            out
        }
    }

    pub fn release_named_pasteboard(name: &str) {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let ns_name = nsstring(name);
            if !ns_name.is_null() {
                let pb = msg1(pb_cls, sel(b"pasteboardWithName:\0"), ns_name);
                if !pb.is_null() {
                    let f: extern "C" fn(*mut c_void, *mut c_void) =
                        std::mem::transmute(objc_msgSend as *const c_void);
                    f(pb, sel(b"releaseGlobally\0"));
                }
            }
            objc_autoreleasePoolPop(pool);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub mod pasteboard {
    use std::path::PathBuf;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum MacDropTarget {
        Directory(PathBuf),
        ExternalAppPaste { pid: i32 },
    }

    pub fn drag_pasteboard_change_count() -> isize {
        0
    }

    pub fn read_drag_pasteboard_files() -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn general_pasteboard_change_count() -> isize {
        0
    }

    pub fn read_general_clipboard_text() -> String {
        String::new()
    }

    pub fn write_general_clipboard_text(_text: &str) -> bool {
        false
    }

    pub fn frontmost_app_pid() -> i32 {
        -1
    }

    pub fn resolve_drop_target_at(_pt: (f64, f64)) -> MacDropTarget {
        MacDropTarget::ExternalAppPaste { pid: -1 }
    }

    pub fn write_files_to_general_clipboard(_paths: &[PathBuf]) -> bool {
        false
    }

    pub fn read_general_clipboard_files() -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn read_general_clipboard_png() -> Vec<PathBuf> {
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
mod macos_hid {
    use std::ffi::c_void;
    use std::net::{SocketAddr, UdpSocket};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use whoosh_protocol::KvmDatagram;

    use super::{EdgeDwellTracker, KvmControllerConfig, KvmControllerEvent};

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGWarpMouseCursorPosition(new_cursor_position: CGPoint) -> i32;
        fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
        fn CGDisplayHideCursor(display: u32) -> i32;
        fn CGDisplayShowCursor(display: u32) -> i32;
        fn CGEventSourceCreate(state_id: i32) -> *mut c_void;
        fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
        fn CGEventSourceGetKeyboardType(source: *const c_void) -> u32;
        fn CGEventSourceSetKeyboardType(source: *mut c_void, keyboard_type: u32);
        fn CGEventSourceSetLocalEventsSuppressionInterval(source: *mut c_void, seconds: f64);
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *const c_void) -> CGPoint;
        fn CGEventGetFlags(event: *const c_void) -> u64;
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventSetType(event: *mut c_void, ev_type: u32);
        fn CGEventGetIntegerValueField(event: *const c_void, field: u32) -> i64;
        fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
        fn CGEventCreateMouseEvent(
            source: *const c_void,
            mouse_type: u32,
            mouse_cursor_position: CGPoint,
            mouse_button: u32,
        ) -> *mut c_void;
        fn CGEventCreateScrollWheelEvent(
            source: *const c_void,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
        ) -> *mut c_void;
        fn CGEventCreateKeyboardEvent(
            source: *const c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventKeyboardGetUnicodeString(
            event: *const c_void,
            max_string_length: usize,
            actual_string_length: *mut usize,
            unicode_string: *mut u16,
        );
        fn CGEventKeyboardSetUnicodeString(
            event: *mut c_void,
            string_length: usize,
            unicode_string: *const u16,
        );
        fn CGEventPost(tap: u32, event: *mut c_void);
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: u64,
            callback: extern "C" fn(*mut c_void, u32, *mut c_void, *mut c_void) -> *mut c_void,
            user_info: *mut c_void,
        ) -> *mut c_void;
        fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRelease(cf: *const c_void);
        fn CFMachPortCreateRunLoopSource(
            allocator: *const c_void,
            port: *mut c_void,
            order: isize,
        ) -> *mut c_void;
        fn CFMachPortInvalidate(port: *mut c_void);
        fn CFRunLoopGetCurrent() -> *mut c_void;
        fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRunLoopRemoveSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRunLoopRunInMode(
            mode: *const c_void,
            seconds: f64,
            return_after_source_handled: bool,
        ) -> i32;
    }

    const K_CG_HID_EVENT_TAP: u32 = 0;
    const K_CG_SESSION_EVENT_TAP: u32 = 1;
    const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
    const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;
    const K_CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
    const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE: i32 = 0;
    const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;
    const K_CG_EVENT_SOURCE_USER_DATA: u32 = 42;
    const WHOOSH_SYNTHETIC_TAG: i64 = 0x5748_4F53_4831;

    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
    const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
    const K_CG_EVENT_KEY_DOWN: u32 = 10;
    const K_CG_EVENT_KEY_UP: u32 = 11;
    const K_CG_EVENT_FLAGS_CHANGED: u32 = 12;
    const K_CG_EVENT_SCROLL_WHEEL: u32 = 22;
    const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
    const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
    const K_CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;
    const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFFFFFE;

    const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
    const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
    const K_CG_MOUSE_BUTTON_CENTER: u32 = 2;
    const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;

    const K_CG_MOUSE_EVENT_DELTA_X: u32 = 4;
    const K_CG_MOUSE_EVENT_DELTA_Y: u32 = 5;
    const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
    const K_CG_KEYBOARD_EVENT_KEYBOARD_TYPE: u32 = 10;
    const K_CG_SCROLL_WHEEL_EVENT_DELTA_AXIS1: u32 = 11;
    const K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS1: u32 = 96;
    const K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS2: u32 = 97;

    const K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT: u64 = 0x0001_0000;
    const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
    const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 0x0004_0000;
    const K_CG_EVENT_FLAG_MASK_ALTERNATE: u64 = 0x0008_0000;
    const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;

    pub fn main_display_bounds() -> (f64, f64, f64, f64) {
        unsafe {
            let rect = CGDisplayBounds(CGMainDisplayID());
            if rect.size.width > 100.0 && rect.size.height > 100.0 {
                (
                    rect.origin.x,
                    rect.origin.y,
                    rect.size.width,
                    rect.size.height,
                )
            } else {
                (0.0, 0.0, 2560.0, 1440.0)
            }
        }
    }

    fn modifiers_to_cg_flags(mods: u16) -> u64 {
        let mut flags = 0u64;
        if (mods & 1) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_SHIFT | 0x0000_0002;
        }
        if (mods & 2) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_CONTROL | 0x0000_0001;
        }
        if (mods & 4) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_ALTERNATE | 0x0000_0020;
        }
        if (mods & 8) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_COMMAND | 0x0000_0008;
        }
        if (mods & 16) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT;
        }
        flags
    }

    fn cg_flags_to_modifiers(flags: u64) -> u16 {
        let mut mods = 0u16;
        if (flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0 {
            mods |= 1;
        }
        if (flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0 {
            mods |= 2;
        }
        if (flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0 {
            mods |= 4;
        }
        if (flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0 {
            mods |= 8;
        }
        if (flags & K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT) != 0 {
            mods |= 16;
        }
        mods
    }

    fn clamp_to_main_display(mut pt: CGPoint) -> CGPoint {
        let (ox, oy, w, h) = main_display_bounds();
        pt.x = pt.x.clamp(ox, ox + w - 1.0);
        pt.y = pt.y.clamp(oy, oy + h - 1.0);
        pt
    }

    fn persistent_private_source() -> *mut c_void {
        static PRIV_SOURCE: OnceLock<usize> = OnceLock::new();
        let ptr = *PRIV_SOURCE.get_or_init(|| unsafe {
            let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
            if !src.is_null() {
                CGEventSourceSetLocalEventsSuppressionInterval(src, 0.0);
                let hid = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE);
                if !hid.is_null() {
                    let kb_type = CGEventSourceGetKeyboardType(hid);
                    if kb_type != 0 {
                        CGEventSourceSetKeyboardType(src, kb_type);
                    }
                    CFRelease(hid);
                }
            }
            src as usize
        });
        ptr as *mut c_void
    }

    fn is_special_mac_keycode(kc: u16) -> bool {
        matches!(
            kc,
            36 | 48 | 49 | 51 | 53 | 64 | 71 | 76 | 79 | 80 | 90 | 96..=101 | 103 | 105..=107 | 109 | 111 | 113..=126
        )
    }

    fn is_modifier_key_down(kc: u16, mods: u16) -> bool {
        match kc {
            56 | 60 => (mods & 1) != 0,
            59 | 62 => (mods & 2) != 0,
            58 | 61 => (mods & 4) != 0,
            54 | 55 => (mods & 8) != 0,
            57 => (mods & 16) != 0,
            _ => mods != 0,
        }
    }

    fn stamp_synthetic(ev: *mut c_void) {
        if !ev.is_null() {
            unsafe { CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, WHOOSH_SYNTHETIC_TAG) };
        }
    }

    fn apply_keyboard_metadata(src: *mut c_void, ev: *mut c_void, dg: &KvmDatagram, kc: u16, flags: u64) {
        unsafe {
            stamp_synthetic(ev);
            if dg.wheel > 0 {
                if !src.is_null() {
                    CGEventSourceSetKeyboardType(src, dg.wheel as u32);
                }
                CGEventSetIntegerValueField(ev, K_CG_KEYBOARD_EVENT_KEYBOARD_TYPE, dg.wheel as i64);
            }
            if (dg.modifiers & 0b1110) == 0 && dg.dx != 0 && !is_special_mac_keycode(kc) {
                let u = dg.dx as u16;
                if u >= 0x20 && u != 0x7F {
                    CGEventKeyboardSetUnicodeString(ev, 1, &u);
                }
            }
            CGEventSetFlags(ev, flags);
        }
    }

    fn current_or_authoritative_point(
        src: *const c_void,
        last_cursor: &Mutex<Option<(f64, f64)>>,
    ) -> Option<CGPoint> {
        if let Ok(g) = last_cursor.lock() {
            if let Some((x, y)) = *g {
                return Some(clamp_to_main_display(CGPoint { x, y }));
            }
        }
        unsafe {
            let cur_ev = CGEventCreate(src);
            if cur_ev.is_null() {
                return None;
            }
            let pt = clamp_to_main_display(CGEventGetLocation(cur_ev));
            CFRelease(cur_ev);
            if let Ok(mut g) = last_cursor.lock() {
                *g = Some((pt.x, pt.y));
            }
            Some(pt)
        }
    }

    fn post_mouse_button(
        down_type: u32,
        up_type: u32,
        button: u32,
        modifiers: u16,
        active_mods: u16,
        last_cursor: &Mutex<Option<(f64, f64)>>,
    ) {
        unsafe {
            let src = persistent_private_source();
            let Some(pt) = current_or_authoritative_point(src, last_cursor) else {
                return;
            };
            let flags = modifiers_to_cg_flags(active_mods);
            if modifiers == 0 || modifiers == 1 {
                let down = CGEventCreateMouseEvent(src, down_type, pt, button);
                if !down.is_null() {
                    stamp_synthetic(down);
                    if flags != 0 {
                        CGEventSetFlags(down, flags);
                    }
                    CGEventPost(K_CG_HID_EVENT_TAP, down);
                    CFRelease(down);
                }
            }
            if modifiers == 0 || modifiers == 2 {
                let up = CGEventCreateMouseEvent(src, up_type, pt, button);
                if !up.is_null() {
                    stamp_synthetic(up);
                    if flags != 0 {
                        CGEventSetFlags(up, flags);
                    }
                    CGEventPost(K_CG_HID_EVENT_TAP, up);
                    CFRelease(up);
                }
            }
        }
    }

    pub fn click_at(cursor: Option<(f64, f64)>) {
        unsafe {
            let src = persistent_private_source();
            let pt = match cursor {
                Some((x, y)) => clamp_to_main_display(CGPoint { x, y }),
                None => {
                    let cur_ev = CGEventCreate(src);
                    if cur_ev.is_null() {
                        return;
                    }
                    let p = clamp_to_main_display(CGEventGetLocation(cur_ev));
                    CFRelease(cur_ev);
                    p
                }
            };
            CGWarpMouseCursorPosition(pt);
            let down = CGEventCreateMouseEvent(
                src,
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                pt,
                K_CG_MOUSE_BUTTON_LEFT,
            );
            if !down.is_null() {
                stamp_synthetic(down);
                CGEventPost(K_CG_HID_EVENT_TAP, down);
                CFRelease(down);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
            let up = CGEventCreateMouseEvent(
                src,
                K_CG_EVENT_LEFT_MOUSE_UP,
                pt,
                K_CG_MOUSE_BUTTON_LEFT,
            );
            if !up.is_null() {
                stamp_synthetic(up);
                CGEventPost(K_CG_HID_EVENT_TAP, up);
                CFRelease(up);
            }
        }
    }

    pub fn post_cmd_v() {
        unsafe {
            let src = persistent_private_source();
            let cmd_flags = modifiers_to_cg_flags(8);

            let cmd_down = CGEventCreateKeyboardEvent(src, 55, true);
            if !cmd_down.is_null() {
                stamp_synthetic(cmd_down);
                CGEventSetType(cmd_down, K_CG_EVENT_FLAGS_CHANGED);
                CGEventSetFlags(cmd_down, cmd_flags);
                CGEventPost(K_CG_HID_EVENT_TAP, cmd_down);
                CFRelease(cmd_down);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));

            let v_down = CGEventCreateKeyboardEvent(src, 9, true);
            if !v_down.is_null() {
                stamp_synthetic(v_down);
                CGEventSetFlags(v_down, cmd_flags);
                CGEventPost(K_CG_HID_EVENT_TAP, v_down);
                CFRelease(v_down);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));

            let v_up = CGEventCreateKeyboardEvent(src, 9, false);
            if !v_up.is_null() {
                stamp_synthetic(v_up);
                CGEventSetFlags(v_up, cmd_flags);
                CGEventPost(K_CG_HID_EVENT_TAP, v_up);
                CFRelease(v_up);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));

            let cmd_up = CGEventCreateKeyboardEvent(src, 55, false);
            if !cmd_up.is_null() {
                stamp_synthetic(cmd_up);
                CGEventSetType(cmd_up, K_CG_EVENT_FLAGS_CHANGED);
                CGEventSetFlags(cmd_up, 0);
                CGEventPost(K_CG_HID_EVENT_TAP, cmd_up);
                CFRelease(cmd_up);
            }
        }
    }

    pub fn inject(
        dg: KvmDatagram,
        left_down: bool,
        right_down: bool,
        active_mods: u16,
        last_cursor: &Mutex<Option<(f64, f64)>>,
    ) {
        unsafe {
            let src = persistent_private_source();
            let active_flags = modifiers_to_cg_flags(active_mods);
            match dg.kind {
                1 => {
                    let Some(pt) = current_or_authoritative_point(src, last_cursor) else {
                        return;
                    };
                    let (ev_type, btn) = if left_down {
                        (K_CG_EVENT_LEFT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_LEFT)
                    } else if right_down {
                        (K_CG_EVENT_RIGHT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_RIGHT)
                    } else {
                        (K_CG_EVENT_MOUSE_MOVED, K_CG_MOUSE_BUTTON_LEFT)
                    };
                    let move_ev = CGEventCreateMouseEvent(src, ev_type, pt, btn);
                    if !move_ev.is_null() {
                        stamp_synthetic(move_ev);
                        if active_flags != 0 {
                            CGEventSetFlags(move_ev, active_flags);
                        }
                        CGEventSetIntegerValueField(move_ev, K_CG_MOUSE_EVENT_DELTA_X, dg.dx as i64);
                        CGEventSetIntegerValueField(move_ev, K_CG_MOUSE_EVENT_DELTA_Y, dg.dy as i64);
                        CGEventPost(K_CG_HID_EVENT_TAP, move_ev);
                        CFRelease(move_ev);
                    }
                }
                2 => {
                    let scroll_ev = CGEventCreateScrollWheelEvent(
                        src,
                        K_CG_SCROLL_EVENT_UNIT_PIXEL,
                        1,
                        dg.wheel as i32,
                    );
                    if !scroll_ev.is_null() {
                        stamp_synthetic(scroll_ev);
                        if active_flags != 0 {
                            CGEventSetFlags(scroll_ev, active_flags);
                        }
                        if dg.dx != 0 {
                            CGEventSetIntegerValueField(
                                scroll_ev,
                                K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS2,
                                dg.dx as i64,
                            );
                        }
                        CGEventPost(K_CG_HID_EVENT_TAP, scroll_ev);
                        CFRelease(scroll_ev);
                    }
                }
                3 => {
                    let flags = modifiers_to_cg_flags(dg.modifiers);
                    let kc = (dg.keycode & 0xFFFF) as u16;
                    let down_ev = CGEventCreateKeyboardEvent(src, kc, true);
                    if !down_ev.is_null() {
                        apply_keyboard_metadata(src, down_ev, &dg, kc, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, down_ev);
                        CFRelease(down_ev);
                    }
                    let up_ev = CGEventCreateKeyboardEvent(src, kc, false);
                    if !up_ev.is_null() {
                        apply_keyboard_metadata(src, up_ev, &dg, kc, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, up_ev);
                        CFRelease(up_ev);
                    }
                }
                4 => post_mouse_button(
                    K_CG_EVENT_LEFT_MOUSE_DOWN,
                    K_CG_EVENT_LEFT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_LEFT,
                    dg.modifiers,
                    active_mods,
                    last_cursor,
                ),
                5 => post_mouse_button(
                    K_CG_EVENT_RIGHT_MOUSE_DOWN,
                    K_CG_EVENT_RIGHT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_RIGHT,
                    dg.modifiers,
                    active_mods,
                    last_cursor,
                ),
                6 => post_mouse_button(
                    K_CG_EVENT_OTHER_MOUSE_DOWN,
                    K_CG_EVENT_OTHER_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_CENTER,
                    dg.modifiers,
                    active_mods,
                    last_cursor,
                ),
                7 => {
                    let flags = modifiers_to_cg_flags(dg.modifiers);
                    let kc = (dg.keycode & 0xFFFF) as u16;
                    let down_ev = CGEventCreateKeyboardEvent(src, kc, true);
                    if !down_ev.is_null() {
                        apply_keyboard_metadata(src, down_ev, &dg, kc, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, down_ev);
                        CFRelease(down_ev);
                    }
                }
                8 => {
                    let flags = modifiers_to_cg_flags(dg.modifiers);
                    let kc = (dg.keycode & 0xFFFF) as u16;
                    let up_ev = CGEventCreateKeyboardEvent(src, kc, false);
                    if !up_ev.is_null() {
                        apply_keyboard_metadata(src, up_ev, &dg, kc, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, up_ev);
                        CFRelease(up_ev);
                    }
                }
                10 => {
                    let flags = modifiers_to_cg_flags(dg.modifiers);
                    let kc = (dg.keycode & 0xFFFF) as u16;
                    let key_down = is_modifier_key_down(kc, dg.modifiers);
                    let mod_ev = CGEventCreateKeyboardEvent(src, kc, key_down);
                    if !mod_ev.is_null() {
                        stamp_synthetic(mod_ev);
                        CGEventSetType(mod_ev, K_CG_EVENT_FLAGS_CHANGED);
                        if dg.wheel > 0 {
                            CGEventSourceSetKeyboardType(src, dg.wheel as u32);
                            CGEventSetIntegerValueField(
                                mod_ev,
                                K_CG_KEYBOARD_EVENT_KEYBOARD_TYPE,
                                dg.wheel as i64,
                            );
                        }
                        CGEventSetFlags(mod_ev, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, mod_ev);
                        CFRelease(mod_ev);
                    }
                }
                9 | 11 => {
                    let (ox, oy, w, h) = main_display_bounds();
                    let nx = (dg.dx as f64 / 10000.0).clamp(0.0, 1.0);
                    let ny = (dg.dy as f64 / 10000.0).clamp(0.0, 1.0);
                    let pt = clamp_to_main_display(CGPoint {
                        x: ox + w * nx,
                        y: oy + h * ny,
                    });
                    if let Ok(mut g) = last_cursor.lock() {
                        *g = Some((pt.x, pt.y));
                    }
                    CGWarpMouseCursorPosition(pt);
                    let (ev_type, btn) = if left_down {
                        (K_CG_EVENT_LEFT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_LEFT)
                    } else if right_down {
                        (K_CG_EVENT_RIGHT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_RIGHT)
                    } else {
                        (K_CG_EVENT_MOUSE_MOVED, K_CG_MOUSE_BUTTON_LEFT)
                    };
                    let move_ev = CGEventCreateMouseEvent(src, ev_type, pt, btn);
                    if !move_ev.is_null() {
                        stamp_synthetic(move_ev);
                        if active_flags != 0 {
                            CGEventSetFlags(move_ev, active_flags);
                        }
                        if dg.kind == 11 {
                            let raw_dx = ((dg.keycode >> 16) as u16) as i16;
                            let raw_dy = (dg.keycode & 0xFFFF) as u16 as i16;
                            CGEventSetIntegerValueField(
                                move_ev,
                                K_CG_MOUSE_EVENT_DELTA_X,
                                raw_dx as i64,
                            );
                            CGEventSetIntegerValueField(
                                move_ev,
                                K_CG_MOUSE_EVENT_DELTA_Y,
                                raw_dy as i64,
                            );
                        } else if dg.kind == 9 {
                            CGEventSetIntegerValueField(move_ev, K_CG_MOUSE_EVENT_DELTA_X, 1);
                        }
                        CGEventPost(K_CG_HID_EVENT_TAP, move_ev);
                        CFRelease(move_ev);
                    }
                }
                _ => {}
            }
        }
    }

    struct TapState {
        tap: *mut c_void,
        socket: UdpSocket,
        target_addr: SocketAddr,
        placement: String,
        edge_debounce_ms: u32,
        remote_w: f64,
        remote_h: f64,
        remote_x: f64,
        remote_y: f64,
        anchor_pt: CGPoint,
        edge_push_px: f64,
        dragging_file_handoff: bool,
        cursor_hide_count: u32,
        entered_at: Option<std::time::Instant>,
        drag_handoff_started_at: Option<std::time::Instant>,
        last_consumed_drag_pb_count: isize,
        dwell: EdgeDwellTracker,
        remote_active: Arc<AtomicBool>,
        tx_packets: Arc<AtomicU64>,
        event_tx: Option<std::sync::mpsc::Sender<KvmControllerEvent>>,
    }

    fn is_cursor_at_target_edge(placement: &str, pt: CGPoint, ox: f64, oy: f64, lw: f64, lh: f64) -> bool {
        match placement {
            "left" => pt.x <= ox + 2.0,
            "top" => pt.y <= oy + 2.0,
            "bottom" => pt.y >= oy + lh - 2.0,
            _ => pt.x >= ox + lw - 2.0,
        }
    }

    impl TapState {
        fn send_dg(&self, dg: KvmDatagram) {
            let raw = dg.encode();
            if self.socket.send_to(&raw, self.target_addr).is_ok() {
                self.tx_packets.fetch_add(1, Ordering::Relaxed);
            }
        }

        fn hide_local_cursor_once(&mut self) {
            if self.cursor_hide_count == 0 {
                unsafe { CGDisplayHideCursor(CGMainDisplayID()) };
                self.cursor_hide_count = 1;
            }
        }

        fn show_local_cursor_all(&mut self) {
            unsafe {
                while self.cursor_hide_count > 0 {
                    CGDisplayShowCursor(CGMainDisplayID());
                    self.cursor_hide_count -= 1;
                }
                CGDisplayShowCursor(CGMainDisplayID());
            }
        }

        fn finish_drag_handoff_if_active(&mut self) {
            if !self.dragging_file_handoff {
                return;
            }
            self.dragging_file_handoff = false;
            self.drag_handoff_started_at = None;
            let norm_x =
                ((self.remote_x / self.remote_w.max(1.0)).clamp(0.0, 1.0) * 10000.0).round() as i16;
            let norm_y =
                ((self.remote_y / self.remote_h.max(1.0)).clamp(0.0, 1.0) * 10000.0).round() as i16;
            if let Some(ref tx) = self.event_tx {
                let _ = tx.send(KvmControllerEvent::DragReleasedOnRemote { norm_x, norm_y });
            }
        }

        fn enter_remote(&mut self, local_pt: CGPoint, ox: f64, oy: f64, lw: f64, lh: f64, dragging_left: bool) {
            let y_ratio = ((local_pt.y - oy) / lh).clamp(0.0, 1.0);
            let x_ratio = ((local_pt.x - ox) / lw).clamp(0.0, 1.0);
            let (rx, ry, anchor) = match self.placement.as_str() {
                "left" => (
                    (self.remote_w - 14.0).max(1.0),
                    y_ratio * self.remote_h,
                    CGPoint {
                        x: ox + 4.0,
                        y: local_pt.y.clamp(oy + 1.0, oy + lh - 2.0),
                    },
                ),
                "top" => (
                    x_ratio * self.remote_w,
                    (self.remote_h - 14.0).max(1.0),
                    CGPoint {
                        x: local_pt.x.clamp(ox + 1.0, ox + lw - 2.0),
                        y: oy + 4.0,
                    },
                ),
                "bottom" => (
                    x_ratio * self.remote_w,
                    14.0,
                    CGPoint {
                        x: local_pt.x.clamp(ox + 1.0, ox + lw - 2.0),
                        y: oy + lh - 5.0,
                    },
                ),
                _ => (
                    14.0,
                    y_ratio * self.remote_h,
                    CGPoint {
                        x: ox + lw - 5.0,
                        y: local_pt.y.clamp(oy + 1.0, oy + lh - 2.0),
                    },
                ),
            };
            self.remote_x = rx.clamp(0.0, (self.remote_w - 1.0).max(0.0));
            self.remote_y = ry.clamp(0.0, (self.remote_h - 1.0).max(0.0));
            self.anchor_pt = anchor;
            self.edge_push_px = 0.0;
            self.dwell.dwell_started_at = None;

            let dragged_files = if dragging_left {
                let cur_pb_count = super::pasteboard::drag_pasteboard_change_count();
                let files = if cur_pb_count != self.last_consumed_drag_pb_count {
                    let f = super::pasteboard::read_drag_pasteboard_files();
                    if !f.is_empty() {
                        self.last_consumed_drag_pb_count = cur_pb_count;
                    }
                    f
                } else {
                    Vec::new()
                };
                unsafe {
                    let src = persistent_private_source();
                    let esc_down = CGEventCreateKeyboardEvent(src, 53, true);
                    if !esc_down.is_null() {
                        stamp_synthetic(esc_down);
                        CGEventPost(K_CG_HID_EVENT_TAP, esc_down);
                        CFRelease(esc_down);
                    }
                    let esc_up = CGEventCreateKeyboardEvent(src, 53, false);
                    if !esc_up.is_null() {
                        stamp_synthetic(esc_up);
                        CGEventPost(K_CG_HID_EVENT_TAP, esc_up);
                        CFRelease(esc_up);
                    }
                }
                files
            } else {
                Vec::new()
            };
            self.dragging_file_handoff = !dragged_files.is_empty();
            let now = std::time::Instant::now();
            self.entered_at = Some(now);
            self.drag_handoff_started_at = if self.dragging_file_handoff {
                Some(now)
            } else {
                None
            };

            let norm_x = ((self.remote_x / self.remote_w.max(1.0)) * 10000.0).round() as i16;
            let norm_y = ((self.remote_y / self.remote_h.max(1.0)) * 10000.0).round() as i16;
            self.send_dg(KvmDatagram {
                kind: 9,
                dx: norm_x,
                dy: norm_y,
                wheel: 0,
                keycode: 0,
                modifiers: 0,
            });
            unsafe {
                CGAssociateMouseAndMouseCursorPosition(false);
                CGWarpMouseCursorPosition(anchor);
            }
            self.hide_local_cursor_once();
            self.remote_active.store(true, Ordering::SeqCst);
            if let Some(ref tx) = self.event_tx {
                let _ = tx.send(KvmControllerEvent::EnteredRemote { dragged_files });
            }
        }

        fn exit_remote_to_local(&mut self, ox: f64, oy: f64, lw: f64, lh: f64) {
            let x_ratio = (self.remote_x / self.remote_w.max(1.0)).clamp(0.0, 1.0);
            let y_ratio = (self.remote_y / self.remote_h.max(1.0)).clamp(0.0, 1.0);
            let return_pt = match self.placement.as_str() {
                "left" => CGPoint {
                    x: ox + 10.0,
                    y: oy + y_ratio * lh,
                },
                "top" => CGPoint {
                    x: ox + x_ratio * lw,
                    y: oy + 10.0,
                },
                "bottom" => CGPoint {
                    x: ox + x_ratio * lw,
                    y: oy + lh - 10.0,
                },
                _ => CGPoint {
                    x: ox + lw - 10.0,
                    y: oy + y_ratio * lh,
                },
            };
            self.remote_active.store(false, Ordering::SeqCst);
            self.dragging_file_handoff = false;
            self.entered_at = None;
            self.drag_handoff_started_at = None;
            self.dwell.dwell_started_at = None;
            self.edge_push_px = 0.0;
            unsafe {
                CGWarpMouseCursorPosition(return_pt);
                CGAssociateMouseAndMouseCursorPosition(true);
            }
            self.show_local_cursor_all();
            unsafe {
                let src = persistent_private_source();
                let mv = CGEventCreateMouseEvent(
                    src,
                    K_CG_EVENT_MOUSE_MOVED,
                    return_pt,
                    K_CG_MOUSE_BUTTON_LEFT,
                );
                if !mv.is_null() {
                    stamp_synthetic(mv);
                    CGEventPost(K_CG_HID_EVENT_TAP, mv);
                    CFRelease(mv);
                }
            }
            if let Some(ref tx) = self.event_tx {
                let _ = tx.send(KvmControllerEvent::ExitedRemoteToLocal);
            }
        }
    }

    extern "C" fn tap_callback(
        _proxy: *mut c_void,
        ev_type: u32,
        event: *mut c_void,
        user_info: *mut c_void,
    ) -> *mut c_void {
        if user_info.is_null() {
            return event;
        }
        let state = unsafe { &mut *(user_info as *mut TapState) };
        if ev_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT {
            if !state.tap.is_null() {
                unsafe { CGEventTapEnable(state.tap, true) };
            }
            return event;
        }
        if event.is_null() {
            return event;
        }
        if unsafe { CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_USER_DATA) }
            == WHOOSH_SYNTHETIC_TAG
        {
            return event;
        }

        let (ox, oy, lw, lh) = main_display_bounds();
        let active = state.remote_active.load(Ordering::Relaxed);

        if !active {
            let is_move = matches!(
                ev_type,
                K_CG_EVENT_MOUSE_MOVED
                    | K_CG_EVENT_LEFT_MOUSE_DRAGGED
                    | K_CG_EVENT_RIGHT_MOUSE_DRAGGED
                    | K_CG_EVENT_OTHER_MOUSE_DRAGGED
            );
            if is_move {
                let pt = unsafe { CGEventGetLocation(event) };
                let at_edge = is_cursor_at_target_edge(&state.placement, pt, ox, oy, lw, lh);
                if at_edge {
                    let dx = unsafe { CGEventGetIntegerValueField(event, K_CG_MOUSE_EVENT_DELTA_X) };
                    let dy = unsafe { CGEventGetIntegerValueField(event, K_CG_MOUSE_EVENT_DELTA_Y) };
                    let push = match state.placement.as_str() {
                        "left" => if dx < 0 { (-dx) as f64 } else { 0.0 },
                        "top" => if dy < 0 { (-dy) as f64 } else { 0.0 },
                        "bottom" => if dy > 0 { dy as f64 } else { 0.0 },
                        _ => if dx > 0 { dx as f64 } else { 0.0 },
                    };
                    state.edge_push_px += push;
                    let dwell_hit = state.dwell.on_edge_hit(true, "remote", state.edge_debounce_ms);
                    if state.edge_debounce_ms == 0 || dwell_hit || state.edge_push_px >= 8.0 {
                        let dragging_left = ev_type == K_CG_EVENT_LEFT_MOUSE_DRAGGED;
                        state.enter_remote(pt, ox, oy, lw, lh, dragging_left);
                        return std::ptr::null_mut();
                    }
                } else {
                    state.edge_push_px = 0.0;
                    state.dwell.on_edge_hit(false, "remote", state.edge_debounce_ms);
                }
            }
            return event;
        }

        // Remote active mode: check panic hotkey (Ctrl+Alt+Shift+Esc) first
        if ev_type == K_CG_EVENT_KEY_DOWN {
            let kc = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) } as u32;
            let flags = unsafe { CGEventGetFlags(event) };
            let mods = cg_flags_to_modifiers(flags);
            if kc == 53 && (mods & 0b0111) == 0b0111 {
                state.send_dg(KvmDatagram {
                    kind: 0xFF,
                    dx: 0,
                    dy: 0,
                    wheel: 0,
                    keycode: 0,
                    modifiers: 0,
                });
                state.exit_remote_to_local(ox, oy, lw, lh);
                return std::ptr::null_mut();
            }
        }

        match ev_type {
            K_CG_EVENT_MOUSE_MOVED
            | K_CG_EVENT_LEFT_MOUSE_DRAGGED
            | K_CG_EVENT_RIGHT_MOUSE_DRAGGED
            | K_CG_EVENT_OTHER_MOUSE_DRAGGED => {
                let dx = unsafe { CGEventGetIntegerValueField(event, K_CG_MOUSE_EVENT_DELTA_X) }
                    .clamp(i16::MIN as i64, i16::MAX as i64) as i16;
                let dy = unsafe { CGEventGetIntegerValueField(event, K_CG_MOUSE_EVENT_DELTA_Y) }
                    .clamp(i16::MIN as i64, i16::MAX as i64) as i16;
                if dx == 0 && dy == 0 {
                    return std::ptr::null_mut();
                }
                let in_entry_grace = state
                    .entered_at
                    .map(|t| t.elapsed() < std::time::Duration::from_millis(120))
                    .unwrap_or(false);
                if in_entry_grace && (dx.abs() > 250 || dy.abs() > 250) {
                    return std::ptr::null_mut();
                }
                let next_x = state.remote_x + dx as f64;
                let next_y = state.remote_y + dy as f64;
                let back_to_local = !in_entry_grace
                    && match state.placement.as_str() {
                        "left" => next_x > state.remote_w,
                        "top" => next_y > state.remote_h,
                        "bottom" => next_y < 0.0,
                        _ => next_x < 0.0,
                    };
                if back_to_local {
                    state.exit_remote_to_local(ox, oy, lw, lh);
                    return event;
                }
                state.remote_x = next_x.clamp(0.0, (state.remote_w - 1.0).max(0.0));
                state.remote_y = next_y.clamp(0.0, (state.remote_h - 1.0).max(0.0));
                if state.dragging_file_handoff
                    && ev_type == K_CG_EVENT_MOUSE_MOVED
                    && state
                        .drag_handoff_started_at
                        .map(|t| t.elapsed() >= std::time::Duration::from_millis(180))
                        .unwrap_or(true)
                {
                    state.finish_drag_handoff_if_active();
                }
                let norm_x = ((state.remote_x / state.remote_w.max(1.0)).clamp(0.0, 1.0) * 10000.0)
                    .round() as i16;
                let norm_y = ((state.remote_y / state.remote_h.max(1.0)).clamp(0.0, 1.0) * 10000.0)
                    .round() as i16;
                let packed_delta = (((dx as u16) as u32) << 16) | ((dy as u16) as u32);
                state.send_dg(KvmDatagram {
                    kind: 11,
                    dx: norm_x,
                    dy: norm_y,
                    wheel: 0,
                    keycode: packed_delta,
                    modifiers: 0,
                });
                std::ptr::null_mut()
            }
            K_CG_EVENT_LEFT_MOUSE_DOWN => {
                state.send_dg(KvmDatagram { kind: 4, dx: 0, dy: 0, wheel: 0, keycode: 0, modifiers: 1 });
                std::ptr::null_mut()
            }
            K_CG_EVENT_LEFT_MOUSE_UP => {
                if state.dragging_file_handoff {
                    state.finish_drag_handoff_if_active();
                    return std::ptr::null_mut();
                }
                state.send_dg(KvmDatagram { kind: 4, dx: 0, dy: 0, wheel: 0, keycode: 0, modifiers: 2 });
                std::ptr::null_mut()
            }
            K_CG_EVENT_RIGHT_MOUSE_DOWN => {
                state.send_dg(KvmDatagram { kind: 5, dx: 0, dy: 0, wheel: 0, keycode: 0, modifiers: 1 });
                std::ptr::null_mut()
            }
            K_CG_EVENT_RIGHT_MOUSE_UP => {
                state.send_dg(KvmDatagram { kind: 5, dx: 0, dy: 0, wheel: 0, keycode: 0, modifiers: 2 });
                std::ptr::null_mut()
            }
            K_CG_EVENT_OTHER_MOUSE_DOWN => {
                state.send_dg(KvmDatagram { kind: 6, dx: 0, dy: 0, wheel: 0, keycode: 0, modifiers: 1 });
                std::ptr::null_mut()
            }
            K_CG_EVENT_OTHER_MOUSE_UP => {
                state.send_dg(KvmDatagram { kind: 6, dx: 0, dy: 0, wheel: 0, keycode: 0, modifiers: 2 });
                std::ptr::null_mut()
            }
            K_CG_EVENT_SCROLL_WHEEL => {
                let mut wy = unsafe {
                    CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS1)
                };
                if wy == 0 {
                    wy = unsafe {
                        CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_EVENT_DELTA_AXIS1)
                    } * 16;
                }
                let wx = unsafe {
                    CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS2)
                };
                if wy != 0 || wx != 0 {
                    state.send_dg(KvmDatagram {
                        kind: 2,
                        dx: wx.clamp(i16::MIN as i64, i16::MAX as i64) as i16,
                        dy: 0,
                        wheel: wy.clamp(i16::MIN as i64, i16::MAX as i64) as i16,
                        keycode: 0,
                        modifiers: 0,
                    });
                }
                std::ptr::null_mut()
            }
            K_CG_EVENT_KEY_DOWN => {
                let kc = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) } as u32;
                let kb_type = unsafe {
                    CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYBOARD_TYPE)
                }
                .clamp(0, i16::MAX as i64) as i16;
                let mods = cg_flags_to_modifiers(unsafe { CGEventGetFlags(event) });
                let mut unicode_char: i16 = 0;
                if (mods & 0b1110) == 0 && !is_special_mac_keycode(kc as u16) {
                    let mut buf = [0u16; 8];
                    let mut len: usize = 0;
                    unsafe {
                        CGEventKeyboardGetUnicodeString(event, buf.len(), &mut len, buf.as_mut_ptr());
                    }
                    if len >= 1 && buf[0] >= 0x20 && buf[0] != 0x7F {
                        unicode_char = buf[0] as i16;
                    }
                }
                state.send_dg(KvmDatagram {
                    kind: 7,
                    dx: unicode_char,
                    dy: 0,
                    wheel: kb_type,
                    keycode: kc,
                    modifiers: mods,
                });
                std::ptr::null_mut()
            }
            K_CG_EVENT_KEY_UP => {
                let kc = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) } as u32;
                let kb_type = unsafe {
                    CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYBOARD_TYPE)
                }
                .clamp(0, i16::MAX as i64) as i16;
                let mods = cg_flags_to_modifiers(unsafe { CGEventGetFlags(event) });
                let mut unicode_char: i16 = 0;
                if (mods & 0b1110) == 0 && !is_special_mac_keycode(kc as u16) {
                    let mut buf = [0u16; 8];
                    let mut len: usize = 0;
                    unsafe {
                        CGEventKeyboardGetUnicodeString(event, buf.len(), &mut len, buf.as_mut_ptr());
                    }
                    if len >= 1 && buf[0] >= 0x20 && buf[0] != 0x7F {
                        unicode_char = buf[0] as i16;
                    }
                }
                state.send_dg(KvmDatagram {
                    kind: 8,
                    dx: unicode_char,
                    dy: 0,
                    wheel: kb_type,
                    keycode: kc,
                    modifiers: mods,
                });
                if (mods & 8) != 0 && matches!(kc, 7 | 8) {
                    if let Some(ref tx) = state.event_tx {
                        let _ = tx.send(KvmControllerEvent::RemoteCopyShortcutTriggered);
                    }
                }
                std::ptr::null_mut()
            }
            K_CG_EVENT_FLAGS_CHANGED => {
                let kc = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) } as u32;
                let kb_type = unsafe {
                    CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYBOARD_TYPE)
                }
                .clamp(0, i16::MAX as i64) as i16;
                let mods = cg_flags_to_modifiers(unsafe { CGEventGetFlags(event) });
                state.send_dg(KvmDatagram {
                    kind: 10,
                    dx: 0,
                    dy: 0,
                    wheel: kb_type,
                    keycode: kc,
                    modifiers: mods,
                });
                std::ptr::null_mut()
            }
            _ => event,
        }
    }

    pub fn run_controller_tap(
        cfg: KvmControllerConfig,
        running: Arc<AtomicBool>,
        remote_active: Arc<AtomicBool>,
        permission_denied: Arc<AtomicBool>,
        mouse_only: Arc<AtomicBool>,
        tx_packets: Arc<AtomicU64>,
        event_tx: Option<std::sync::mpsc::Sender<KvmControllerEvent>>,
    ) {
        let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
            return;
        };
        let _ = socket.set_nonblocking(true);

        let mut state = Box::new(TapState {
            tap: std::ptr::null_mut(),
            socket,
            target_addr: cfg.target_udp_addr,
            placement: cfg.placement,
            edge_debounce_ms: cfg.edge_debounce_ms,
            remote_w: (cfg.remote_width.max(320)) as f64,
            remote_h: (cfg.remote_height.max(240)) as f64,
            remote_x: 0.0,
            remote_y: 0.0,
            anchor_pt: CGPoint { x: 0.0, y: 0.0 },
            edge_push_px: 0.0,
            dragging_file_handoff: false,
            cursor_hide_count: 0,
            entered_at: None,
            drag_handoff_started_at: None,
            last_consumed_drag_pb_count: super::pasteboard::drag_pasteboard_change_count(),
            dwell: EdgeDwellTracker::default(),
            remote_active: remote_active.clone(),
            tx_packets,
            event_tx,
        });

        let mouse_mask: u64 = (1 << K_CG_EVENT_LEFT_MOUSE_DOWN)
            | (1 << K_CG_EVENT_LEFT_MOUSE_UP)
            | (1 << K_CG_EVENT_RIGHT_MOUSE_DOWN)
            | (1 << K_CG_EVENT_RIGHT_MOUSE_UP)
            | (1 << K_CG_EVENT_MOUSE_MOVED)
            | (1 << K_CG_EVENT_LEFT_MOUSE_DRAGGED)
            | (1 << K_CG_EVENT_RIGHT_MOUSE_DRAGGED)
            | (1 << K_CG_EVENT_SCROLL_WHEEL)
            | (1 << K_CG_EVENT_OTHER_MOUSE_DOWN)
            | (1 << K_CG_EVENT_OTHER_MOUSE_UP)
            | (1 << K_CG_EVENT_OTHER_MOUSE_DRAGGED);

        let full_mask: u64 = mouse_mask
            | (1 << K_CG_EVENT_KEY_DOWN)
            | (1 << K_CG_EVENT_KEY_UP)
            | (1 << K_CG_EVENT_FLAGS_CHANGED);

        let state_ptr = (&mut *state) as *mut TapState as *mut c_void;
        unsafe {
            let mut tap = CGEventTapCreate(
                K_CG_SESSION_EVENT_TAP,
                K_CG_HEAD_INSERT_EVENT_TAP,
                K_CG_EVENT_TAP_OPTION_DEFAULT,
                full_mask,
                tap_callback,
                state_ptr,
            );
            if tap.is_null() {
                // Fall back to mouse-only session tap if Input Monitoring / keyboard tap is restricted
                tap = CGEventTapCreate(
                    K_CG_SESSION_EVENT_TAP,
                    K_CG_HEAD_INSERT_EVENT_TAP,
                    K_CG_EVENT_TAP_OPTION_DEFAULT,
                    mouse_mask,
                    tap_callback,
                    state_ptr,
                );
                if !tap.is_null() {
                    mouse_only.store(true, Ordering::SeqCst);
                }
            }
            if tap.is_null() {
                permission_denied.store(true, Ordering::SeqCst);
                return;
            }
            state.tap = tap;
            let source = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
            if source.is_null() {
                CFMachPortInvalidate(tap);
                CFRelease(tap);
                return;
            }
            let rl = CFRunLoopGetCurrent();
            CFRunLoopAddSource(rl, source, kCFRunLoopDefaultMode);
            CGEventTapEnable(tap, true);

            while running.load(Ordering::Relaxed) {
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, false);
                if !remote_active.load(Ordering::Relaxed) {
                    if let Some(started) = state.dwell.dwell_started_at {
                        if started.elapsed() >= std::time::Duration::from_millis(state.edge_debounce_ms as u64) {
                            let cur_ev = CGEventCreate(std::ptr::null());
                            if !cur_ev.is_null() {
                                let pt = CGEventGetLocation(cur_ev);
                                CFRelease(cur_ev);
                                let (ox, oy, lw, lh) = main_display_bounds();
                                if is_cursor_at_target_edge(&state.placement, pt, ox, oy, lw, lh) {
                                    state.enter_remote(pt, ox, oy, lw, lh, false);
                                } else {
                                    state.dwell.dwell_started_at = None;
                                    state.edge_push_px = 0.0;
                                }
                            }
                        }
                    }
                } else {
                    if state.dragging_file_handoff
                        && state
                            .drag_handoff_started_at
                            .map(|t| t.elapsed() >= std::time::Duration::from_millis(180))
                            .unwrap_or(false)
                    {
                        let down_combined = CGEventSourceButtonState(
                            K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE,
                            K_CG_MOUSE_BUTTON_LEFT,
                        );
                        let down_hid = CGEventSourceButtonState(
                            K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE,
                            K_CG_MOUSE_BUTTON_LEFT,
                        );
                        if !down_combined && !down_hid {
                            state.finish_drag_handoff_if_active();
                        }
                    }
                }
            }

            if remote_active.swap(false, Ordering::SeqCst) {
                CGAssociateMouseAndMouseCursorPosition(true);
            }
            state.show_local_cursor_all();
            CGEventTapEnable(tap, false);
            CFRunLoopRemoveSource(rl, source, kCFRunLoopDefaultMode);
            CFMachPortInvalidate(tap);
            CFRelease(source);
            CFRelease(tap);
        }
    }
}

/// Translates a macOS virtual keycode (`CGKeyCode`) to the corresponding Windows `VK_*` code.
pub fn mac_keycode_to_win_vk(mac_kc: u16) -> u16 {
    match mac_kc {
        0 => 0x41,  // A
        11 => 0x42, // B
        8 => 0x43,  // C
        2 => 0x44,  // D
        14 => 0x45, // E
        3 => 0x46,  // F
        5 => 0x47,  // G
        4 => 0x48,  // H
        34 => 0x49, // I
        38 => 0x4A, // J
        40 => 0x4B, // K
        37 => 0x4C, // L
        46 => 0x4D, // M
        45 => 0x4E, // N
        31 => 0x4F, // O
        35 => 0x50, // P
        12 => 0x51, // Q
        15 => 0x52, // R
        1 => 0x53,  // S
        17 => 0x54, // T
        32 => 0x55, // U
        9 => 0x56,  // V
        13 => 0x57, // W
        7 => 0x58,  // X
        16 => 0x59, // Y
        6 => 0x5A,  // Z
        29 => 0x30, // 0
        18 => 0x31, // 1
        19 => 0x32, // 2
        20 => 0x33, // 3
        21 => 0x34, // 4
        23 => 0x35, // 5
        22 => 0x36, // 6
        26 => 0x37, // 7
        28 => 0x38, // 8
        25 => 0x39, // 9
        24 => 0xBB, // =
        27 => 0xBD, // -
        30 => 0xDD, // ]
        33 => 0xDB, // [
        39 => 0xDE, // '
        41 => 0xBA, // ;
        42 => 0xDC, // \
        43 => 0xBC, // ,
        44 => 0xBF, // /
        47 => 0xBE, // .
        50 => 0xC0, // `
        36 | 76 => 0x0D, // Return / Enter
        48 => 0x09,      // Tab
        49 => 0x20,      // Space
        51 => 0x08,      // Backspace
        53 => 0x1B,      // Escape
        123 => 0x25,     // Left
        124 => 0x27,     // Right
        125 => 0x28,     // Down
        126 => 0x26,     // Up
        115 => 0x24,     // Home
        119 => 0x23,     // End
        116 => 0x21,     // PageUp
        121 => 0x22,     // PageDown
        117 => 0x2E,     // Forward Delete
        56 | 60 => 0x10, // Shift
        59 | 62 => 0x11, // Control
        58 | 61 => 0x12, // Alt/Option
        55 | 54 => 0x5B, // LWin/Command
        57 => 0x14,      // CapsLock
        122 => 0x70,     // F1
        120 => 0x71,     // F2
        99 => 0x72,      // F3
        118 => 0x73,     // F4
        96 => 0x74,      // F5
        97 => 0x75,      // F6
        98 => 0x76,      // F7
        100 => 0x77,     // F8
        101 => 0x78,     // F9
        109 => 0x79,     // F10
        103 => 0x7A,     // F11
        111 => 0x7B,     // F12
        other => other,
    }
}

#[cfg(target_os = "windows")]
mod windows_hid {
    use whoosh_protocol::KvmDatagram;

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct MouseInput {
        dx: i32,
        dy: i32,
        mouse_data: u32,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct KeybdInput {
        w_vk: u16,
        w_scan: u16,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    union InputUnion {
        mi: MouseInput,
        ki: KeybdInput,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct Input {
        r#type: u32,
        u: InputUnion,
    }

    #[link(name = "user32")]
    extern "system" {
        fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
    }

    const INPUT_MOUSE: u32 = 0;
    const INPUT_KEYBOARD: u32 = 1;
    const MOUSEEVENTF_MOVE: u32 = 0x0001;
    const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
    const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
    const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
    const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
    const MOUSEEVENTF_WHEEL: u32 = 0x0800;
    const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const KEYEVENTF_UNICODE: u32 = 0x0004;

    pub fn click_and_paste() {
        send_mouse_btn(MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0);
        std::thread::sleep(std::time::Duration::from_millis(50));
        unsafe {
            let inputs = [
                Input {
                    r#type: INPUT_KEYBOARD,
                    u: InputUnion {
                        ki: KeybdInput {
                            w_vk: 0x11, // VK_CONTROL
                            w_scan: 0,
                            dw_flags: 0,
                            time: 0,
                            dw_extra_info: 0,
                        },
                    },
                },
                Input {
                    r#type: INPUT_KEYBOARD,
                    u: InputUnion {
                        ki: KeybdInput {
                            w_vk: 0x56, // 'V'
                            w_scan: 0,
                            dw_flags: 0,
                            time: 0,
                            dw_extra_info: 0,
                        },
                    },
                },
                Input {
                    r#type: INPUT_KEYBOARD,
                    u: InputUnion {
                        ki: KeybdInput {
                            w_vk: 0x56,
                            w_scan: 0,
                            dw_flags: KEYEVENTF_KEYUP,
                            time: 0,
                            dw_extra_info: 0,
                        },
                    },
                },
                Input {
                    r#type: INPUT_KEYBOARD,
                    u: InputUnion {
                        ki: KeybdInput {
                            w_vk: 0x11,
                            w_scan: 0,
                            dw_flags: KEYEVENTF_KEYUP,
                            time: 0,
                            dw_extra_info: 0,
                        },
                    },
                },
            ];
            SendInput(4, inputs.as_ptr(), std::mem::size_of::<Input>() as i32);
        }
    }

    fn key_event_fields(dg: &KvmDatagram) -> (u16, u16, u32) {
        if (dg.modifiers & 0b1110) == 0 && dg.dx != 0 {
            let u = dg.dx as u16;
            if u >= 0x20 && u != 0x7F {
                return (0, u, KEYEVENTF_UNICODE);
            }
        }
        (super::mac_keycode_to_win_vk((dg.keycode & 0xFFFF) as u16), 0, 0)
    }

    fn send_mouse_btn(down_flag: u32, up_flag: u32, modifiers: u16) {
        unsafe {
            let mut flags = 0u32;
            if modifiers == 0 || modifiers == 1 {
                flags |= down_flag;
            }
            if modifiers == 0 || modifiers == 2 {
                flags |= up_flag;
            }
            if flags != 0 {
                let input = Input {
                    r#type: INPUT_MOUSE,
                    u: InputUnion {
                        mi: MouseInput {
                            dx: 0,
                            dy: 0,
                            mouse_data: 0,
                            dw_flags: flags,
                            time: 0,
                            dw_extra_info: 0,
                        },
                    },
                };
                SendInput(1, &input, std::mem::size_of::<Input>() as i32);
            }
        }
    }

    pub fn inject(dg: KvmDatagram) {
        unsafe {
            match dg.kind {
                1 => {
                    let input = Input {
                        r#type: INPUT_MOUSE,
                        u: InputUnion {
                            mi: MouseInput {
                                dx: dg.dx as i32,
                                dy: dg.dy as i32,
                                mouse_data: 0,
                                dw_flags: MOUSEEVENTF_MOVE,
                                time: 0,
                                dw_extra_info: 0,
                            },
                        },
                    };
                    SendInput(1, &input, std::mem::size_of::<Input>() as i32);
                }
                2 => {
                    let input = Input {
                        r#type: INPUT_MOUSE,
                        u: InputUnion {
                            mi: MouseInput {
                                dx: 0,
                                dy: 0,
                                mouse_data: dg.wheel as i32 as u32,
                                dw_flags: MOUSEEVENTF_WHEEL,
                                time: 0,
                                dw_extra_info: 0,
                            },
                        },
                    };
                    SendInput(1, &input, std::mem::size_of::<Input>() as i32);
                }
                3 => {
                    let (vk, scan, base_flags) = key_event_fields(&dg);
                    let inputs = [
                        Input {
                            r#type: INPUT_KEYBOARD,
                            u: InputUnion {
                                ki: KeybdInput {
                                    w_vk: vk,
                                    w_scan: scan,
                                    dw_flags: base_flags,
                                    time: 0,
                                    dw_extra_info: 0,
                                },
                            },
                        },
                        Input {
                            r#type: INPUT_KEYBOARD,
                            u: InputUnion {
                                ki: KeybdInput {
                                    w_vk: vk,
                                    w_scan: scan,
                                    dw_flags: base_flags | KEYEVENTF_KEYUP,
                                    time: 0,
                                    dw_extra_info: 0,
                                },
                            },
                        },
                    ];
                    SendInput(2, inputs.as_ptr(), std::mem::size_of::<Input>() as i32);
                }
                4 => send_mouse_btn(MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, dg.modifiers),
                5 => send_mouse_btn(MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, dg.modifiers),
                6 => send_mouse_btn(MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, dg.modifiers),
                7 => {
                    let (vk, scan, base_flags) = key_event_fields(&dg);
                    let input = Input {
                        r#type: INPUT_KEYBOARD,
                        u: InputUnion {
                            ki: KeybdInput {
                                w_vk: vk,
                                w_scan: scan,
                                dw_flags: base_flags,
                                time: 0,
                                dw_extra_info: 0,
                            },
                        },
                    };
                    SendInput(1, &input, std::mem::size_of::<Input>() as i32);
                }
                8 => {
                    let (vk, scan, base_flags) = key_event_fields(&dg);
                    let input = Input {
                        r#type: INPUT_KEYBOARD,
                        u: InputUnion {
                            ki: KeybdInput {
                                w_vk: vk,
                                w_scan: scan,
                                dw_flags: base_flags | KEYEVENTF_KEYUP,
                                time: 0,
                                dw_extra_info: 0,
                            },
                        },
                    };
                    SendInput(1, &input, std::mem::size_of::<Input>() as i32);
                }
                9 | 11 => {
                    let nx = ((dg.dx as f64 / 10000.0).clamp(0.0, 1.0) * 65535.0).round() as i32;
                    let ny = ((dg.dy as f64 / 10000.0).clamp(0.0, 1.0) * 65535.0).round() as i32;
                    let input = Input {
                        r#type: INPUT_MOUSE,
                        u: InputUnion {
                            mi: MouseInput {
                                dx: nx,
                                dy: ny,
                                mouse_data: 0,
                                dw_flags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                                time: 0,
                                dw_extra_info: 0,
                            },
                        },
                    };
                    SendInput(1, &input, std::mem::size_of::<Input>() as i32);
                }
                10 => {
                    let vk = super::mac_keycode_to_win_vk((dg.keycode & 0xFFFF) as u16);
                    let active = match vk {
                        0x10 => (dg.modifiers & 1) != 0,
                        0x11 => (dg.modifiers & 2) != 0,
                        0x12 => (dg.modifiers & 4) != 0,
                        0x5B => (dg.modifiers & 8) != 0,
                        _ => false,
                    };
                    let input = Input {
                        r#type: INPUT_KEYBOARD,
                        u: InputUnion {
                            ki: KeybdInput {
                                w_vk: vk,
                                w_scan: 0,
                                dw_flags: if active { 0 } else { KEYEVENTF_KEYUP },
                                time: 0,
                                dw_extra_info: 0,
                            },
                        },
                    };
                    SendInput(1, &input, std::mem::size_of::<Input>() as i32);
                }
                _ => {}
            }
        }
    }
}

/// Low-latency UDP KVM relay receiver listening for 13-byte `KvmDatagram` packets.
pub struct KvmRelayServer {
    local_addr: SocketAddr,
    received: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
}

impl KvmRelayServer {
    pub async fn bind(bind_addr: &str, sink: Arc<dyn KvmInputSink>) -> std::io::Result<Self> {
        let sock = UdpSocket::bind(bind_addr).await?;
        let local_addr = sock.local_addr()?;
        let received = Arc::new(AtomicU64::new(0));
        let running = Arc::new(AtomicBool::new(true));

        let rx_count = received.clone();
        let rx_running = running.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            while rx_running.load(Ordering::Relaxed) {
                match tokio::time::timeout(Duration::from_millis(100), sock.recv_from(&mut buf)).await {
                    Ok(Ok((len, _src))) => {
                        if let Ok(dg) = KvmDatagram::decode(&buf[..len]) {
                            if sink.apply(dg).is_ok() {
                                rx_count.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    Ok(Err(_)) => break,
                    Err(_) => continue,
                }
            }
        });

        Ok(Self {
            local_addr,
            received,
            running,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn received_count(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    pub fn shutdown(&self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

impl Drop for KvmRelayServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Low-latency UDP KVM sender pushing 13-byte HID datagrams to a controlled peer.
pub struct KvmRelayClient {
    socket: UdpSocket,
    target_addr: SocketAddr,
}

impl KvmRelayClient {
    pub async fn connect(target_addr: SocketAddr) -> std::io::Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        Ok(Self {
            socket,
            target_addr,
        })
    }

    pub async fn send_datagram(&self, dg: KvmDatagram) -> std::io::Result<usize> {
        let raw = dg.encode();
        self.socket.send_to(&raw, self.target_addr).await
    }

    pub async fn send_mouse_move(&self, dx: i16, dy: i16) -> std::io::Result<usize> {
        self.send_datagram(KvmDatagram {
            kind: 1,
            dx,
            dy,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .await
    }

    pub async fn send_wheel(&self, wheel: i16) -> std::io::Result<usize> {
        self.send_datagram(KvmDatagram {
            kind: 2,
            dx: 0,
            dy: 0,
            wheel,
            keycode: 0,
            modifiers: 0,
        })
        .await
    }

    pub async fn send_key(&self, keycode: u32, modifiers: u16) -> std::io::Result<usize> {
        self.send_datagram(KvmDatagram {
            kind: 3,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode,
            modifiers,
        })
        .await
    }

    pub async fn send_panic_release(&self) -> std::io::Result<usize> {
        self.send_datagram(KvmDatagram {
            kind: 0xFF,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kvm_overlap_and_edge_dwell() {
        let overlap = vec![
            ScreenRect {
                id: "a".into(),
                label: "A".into(),
                role: "controller".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                edge_hint: "".into(),
            },
            ScreenRect {
                id: "b".into(),
                label: "B".into(),
                role: "controlled".into(),
                x: 1800,
                y: 0,
                width: 1920,
                height: 1080,
                edge_hint: "".into(),
            },
        ];
        assert_eq!(
            validate_kvm_layout(&overlap),
            Err(WhooshErrorCode::Kvm400ScreenOverlap)
        );

        let mut tracker = EdgeDwellTracker::default();
        assert!(!tracker.on_edge_hit(true, "disp-2", 10));
        std::thread::sleep(Duration::from_millis(15));
        assert!(tracker.on_edge_hit(true, "disp-2", 10));
        let panic = tracker.panic_release();
        assert_eq!(panic.kind, 0xFF);
    }

    #[tokio::test]
    async fn kvm_udp_relay_delivers_hid_datagrams_and_panic_release() {
        let sink = Arc::new(RecordingInputSink::default());
        let server = KvmRelayServer::bind("127.0.0.1:0", sink.clone())
            .await
            .unwrap();
        let client = KvmRelayClient::connect(server.local_addr()).await.unwrap();

        client.send_mouse_move(-24, 18).await.unwrap();
        client.send_key(0x0041, 0x0002).await.unwrap();
        client.send_panic_release().await.unwrap();

        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(server.received_count(), 3);
        let events = sink.snapshot();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].kind, 1);
        assert_eq!(events[0].dx, -24);
        assert_eq!(events[0].dy, 18);
        assert_eq!(events[1].kind, 3);
        assert_eq!(events[1].keycode, 0x0041);
        assert_eq!(events[2].kind, 0xFF);

        server.shutdown();
    }

    #[test]
    fn os_input_sink_tracks_applied_and_panic_counts() {
        let sink = OsInputSink::new(false);
        sink.apply(KvmDatagram {
            kind: 1,
            dx: 10,
            dy: -5,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .unwrap();
        sink.apply(KvmDatagram {
            kind: 0xFF,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .unwrap();
        assert_eq!(sink.total_applied.load(Ordering::Relaxed), 2);
        assert_eq!(sink.panic_releases.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn os_input_sink_gated_drops_when_inactive_and_applies_when_active() {
        let gate = Arc::new(AtomicBool::new(false));
        let sink = OsInputSink::new_gated(false, gate.clone());

        sink.apply(KvmDatagram {
            kind: 1,
            dx: 12,
            dy: 8,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .unwrap();
        assert_eq!(sink.total_applied.load(Ordering::Relaxed), 0);

        // Panic release 0xFF passes even when gate is inactive
        sink.apply(KvmDatagram {
            kind: 0xFF,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .unwrap();
        assert_eq!(sink.total_applied.load(Ordering::Relaxed), 1);
        assert_eq!(sink.panic_releases.load(Ordering::Relaxed), 1);

        gate.store(true, Ordering::SeqCst);
        sink.apply(KvmDatagram {
            kind: 4,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 1,
        })
        .unwrap();
        assert_eq!(sink.total_applied.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn os_input_sink_tracks_drag_button_state_and_edge_warp() {
        let sink = OsInputSink::new(false);
        assert!(!sink.left_down.load(Ordering::Relaxed));

        sink.apply(KvmDatagram {
            kind: 4,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 1,
        })
        .unwrap();
        assert!(sink.left_down.load(Ordering::Relaxed));

        // Edge warp (kind 9)
        sink.apply(KvmDatagram {
            kind: 9,
            dx: 5000,
            dy: 5000,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .unwrap();
        assert_eq!(sink.total_applied.load(Ordering::Relaxed), 2);

        // Panic release clears held mouse button state
        sink.apply(KvmDatagram {
            kind: 0xFF,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .unwrap();
        assert!(!sink.left_down.load(Ordering::Relaxed));
    }

    #[test]
    fn primary_display_logical_bounds_returns_positive_dimensions() {
        let (_, _, w, h) = primary_display_logical_bounds();
        assert!(w >= 320.0);
        assert!(h >= 240.0);
    }

    #[test]
    fn os_input_sink_accepts_flags_changed_datagram() {
        let sink = OsInputSink::new(false);
        sink.apply(KvmDatagram {
            kind: 10,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 56, // ShiftLeft
            modifiers: 1,
        })
        .unwrap();
        assert_eq!(sink.total_applied.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn os_input_sink_tracks_authoritative_cursor_on_abs_move() {
        let sink = OsInputSink::new(false);
        let (ox, oy, w, h) = primary_display_logical_bounds();

        sink.apply(KvmDatagram {
            kind: 11,
            dx: 2500,
            dy: 5000,
            wheel: 0,
            keycode: 0x0005_FFFE,
            modifiers: 0,
        })
        .unwrap();

        let pos = sink.last_cursor.lock().unwrap().expect("cursor tracked");
        assert!((pos.0 - (ox + w * 0.25)).abs() <= 1.5);
        assert!((pos.1 - (oy + h * 0.50)).abs() <= 1.5);

        sink.apply(KvmDatagram {
            kind: 0xFF,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .unwrap();
        assert!(sink.last_cursor.lock().unwrap().is_none());
    }

    #[test]
    fn mac_to_win_keycode_mapping_covers_core_keys() {
        assert_eq!(mac_keycode_to_win_vk(0), 0x41); // A
        assert_eq!(mac_keycode_to_win_vk(9), 0x56); // V
        assert_eq!(mac_keycode_to_win_vk(36), 0x0D); // Return
        assert_eq!(mac_keycode_to_win_vk(53), 0x1B); // Escape
        assert_eq!(mac_keycode_to_win_vk(123), 0x25); // Left arrow
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pasteboard_roundtrip_resolves_file_urls_with_unicode_and_spaces() {
        let dir = std::env::temp_dir().join("whoosh_pb_test_中文 空格");
        std::fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("测试 文件 (1).txt");
        let f2 = dir.join("plain.bin");
        std::fs::write(&f1, b"hello").unwrap();
        std::fs::write(&f2, b"world").unwrap();

        let pb_name = pasteboard::create_unique_pasteboard_name();
        assert!(!pb_name.is_empty());
        assert!(pasteboard::write_files_to_named_pasteboard(
            &pb_name,
            &[f1.clone(), f2.clone()]
        ));
        let resolved = pasteboard::read_files_from_named_pasteboard(&pb_name);
        pasteboard::release_named_pasteboard(&pb_name);

        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(resolved.len(), 2);
        assert!(resolved[0].ends_with("测试 文件 (1).txt"));
        assert!(resolved[1].ends_with("plain.bin"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pasteboard_utf8_text_roundtrip_and_change_count() {
        let pb_name = pasteboard::create_unique_pasteboard_name();
        assert!(!pb_name.is_empty());
        let c0 = pasteboard::named_pasteboard_change_count(&pb_name);
        let sample = "跨屏剪贴板测试 🚀 Hello, 世界!";
        assert!(pasteboard::write_text_to_named_pasteboard(&pb_name, sample));
        let c1 = pasteboard::named_pasteboard_change_count(&pb_name);
        let read_back = pasteboard::read_text_from_named_pasteboard(&pb_name);
        pasteboard::release_named_pasteboard(&pb_name);

        assert!(c1 > c0);
        assert_eq!(read_back, sample);
    }

    #[test]
    fn os_input_sink_tracks_active_modifiers_and_resets_on_panic() {
        let sink = OsInputSink::new(false);
        assert_eq!(sink.active_modifiers.load(Ordering::Relaxed), 0);

        sink.apply(KvmDatagram {
            kind: 10,
            dx: 0,
            dy: 0,
            wheel: 40,
            keycode: 55,
            modifiers: 8, // Command
        })
        .unwrap();
        assert_eq!(sink.active_modifiers.load(Ordering::Relaxed), 8);

        sink.apply(KvmDatagram {
            kind: 0xFF,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .unwrap();
        assert_eq!(sink.active_modifiers.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn copy_files_into_directory_avoids_self_duplication_and_handles_collisions() {
        let dir_a = std::env::temp_dir().join(format!("whoosh_copy_a_{}", std::process::id()));
        let dir_b = std::env::temp_dir().join(format!("whoosh_copy_b_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let src = dir_a.join("demo.txt");
        std::fs::write(&src, b"payload-1").unwrap();

        // Copying into the same parent directory keeps the original path without creating demo (1).txt
        let same = copy_files_into_directory(std::slice::from_ref(&src), &dir_a);
        assert_eq!(same, vec![src.clone()]);
        assert!(!dir_a.join("demo (1).txt").exists());

        // Copying into another directory copies, and a second copy creates a numbered non-colliding file
        let first = copy_files_into_directory(std::slice::from_ref(&src), &dir_b);
        assert_eq!(first, vec![dir_b.join("demo.txt")]);
        assert_eq!(std::fs::read(&first[0]).unwrap(), b"payload-1");

        let second = copy_files_into_directory(std::slice::from_ref(&src), &dir_b);
        assert_eq!(second, vec![dir_b.join("demo (1).txt")]);
        assert_eq!(std::fs::read(&second[0]).unwrap(), b"payload-1");

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn resolve_drop_target_returns_valid_target_without_crash() {
        let target = pasteboard::resolve_drop_target_at((-500.0, -500.0));
        match target {
            pasteboard::MacDropTarget::Directory(p) => {
                assert!(p.ends_with("Desktop") || p == std::path::Path::new("/tmp"));
            }
            pasteboard::MacDropTarget::ExternalAppPaste { .. } => {
                panic!("off-screen point should resolve to Directory fallback");
            }
        }
    }
}
