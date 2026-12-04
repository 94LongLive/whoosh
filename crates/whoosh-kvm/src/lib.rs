use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
            panic_releases: AtomicU64::new(0),
            total_applied: AtomicU64::new(0),
        }
    }

    fn dispatch_os(&self, datagram: KvmDatagram) -> Result<(), String> {
        match datagram.kind {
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
    EnteredRemote { dragging_left: bool },
    ExitedRemoteToLocal,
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
mod macos_hid {
    use std::ffi::c_void;
    use std::net::{SocketAddr, UdpSocket};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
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
    const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;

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
            flags |= K_CG_EVENT_FLAG_MASK_SHIFT;
        }
        if (mods & 2) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_CONTROL;
        }
        if (mods & 4) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_ALTERNATE;
        }
        if (mods & 8) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_COMMAND;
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

    struct ZeroSuppSource(*mut c_void);

    impl ZeroSuppSource {
        unsafe fn new() -> Self {
            let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE);
            if !src.is_null() {
                CGEventSourceSetLocalEventsSuppressionInterval(src, 0.0);
            }
            Self(src)
        }

        unsafe fn new_private() -> Self {
            let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
            if !src.is_null() {
                CGEventSourceSetLocalEventsSuppressionInterval(src, 0.0);
            }
            Self(src)
        }
    }

    impl Drop for ZeroSuppSource {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn post_mouse_button(down_type: u32, up_type: u32, button: u32, modifiers: u16) {
        unsafe {
            let src = ZeroSuppSource::new();
            let cur_ev = CGEventCreate(src.0);
            if cur_ev.is_null() {
                return;
            }
            let pt = clamp_to_main_display(CGEventGetLocation(cur_ev));
            CFRelease(cur_ev);
            if modifiers == 0 || modifiers == 1 {
                let down = CGEventCreateMouseEvent(src.0, down_type, pt, button);
                if !down.is_null() {
                    CGEventPost(K_CG_HID_EVENT_TAP, down);
                    CFRelease(down);
                }
            }
            if modifiers == 0 || modifiers == 2 {
                let up = CGEventCreateMouseEvent(src.0, up_type, pt, button);
                if !up.is_null() {
                    CGEventPost(K_CG_HID_EVENT_TAP, up);
                    CFRelease(up);
                }
            }
        }
    }

    pub fn inject(dg: KvmDatagram, left_down: bool, right_down: bool) {
        unsafe {
            let src = ZeroSuppSource::new();
            match dg.kind {
                1 => {
                    let cur_ev = CGEventCreate(src.0);
                    if cur_ev.is_null() {
                        return;
                    }
                    let mut pt = CGEventGetLocation(cur_ev);
                    CFRelease(cur_ev);
                    pt.x += dg.dx as f64;
                    pt.y += dg.dy as f64;
                    pt = clamp_to_main_display(pt);
                    let (ev_type, btn) = if left_down {
                        (K_CG_EVENT_LEFT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_LEFT)
                    } else if right_down {
                        (K_CG_EVENT_RIGHT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_RIGHT)
                    } else {
                        (K_CG_EVENT_MOUSE_MOVED, K_CG_MOUSE_BUTTON_LEFT)
                    };
                    let move_ev = CGEventCreateMouseEvent(src.0, ev_type, pt, btn);
                    if !move_ev.is_null() {
                        CGEventSetIntegerValueField(move_ev, K_CG_MOUSE_EVENT_DELTA_X, dg.dx as i64);
                        CGEventSetIntegerValueField(move_ev, K_CG_MOUSE_EVENT_DELTA_Y, dg.dy as i64);
                        CGEventPost(K_CG_HID_EVENT_TAP, move_ev);
                        CFRelease(move_ev);
                    }
                }
                2 => {
                    let scroll_ev = CGEventCreateScrollWheelEvent(
                        src.0,
                        K_CG_SCROLL_EVENT_UNIT_PIXEL,
                        1,
                        dg.wheel as i32,
                    );
                    if !scroll_ev.is_null() {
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
                    let ksrc = ZeroSuppSource::new_private();
                    let flags = modifiers_to_cg_flags(dg.modifiers);
                    let down_ev = CGEventCreateKeyboardEvent(
                        ksrc.0,
                        (dg.keycode & 0xFFFF) as u16,
                        true,
                    );
                    if !down_ev.is_null() {
                        CGEventSetFlags(down_ev, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, down_ev);
                        CFRelease(down_ev);
                    }
                    let up_ev = CGEventCreateKeyboardEvent(
                        ksrc.0,
                        (dg.keycode & 0xFFFF) as u16,
                        false,
                    );
                    if !up_ev.is_null() {
                        CGEventSetFlags(up_ev, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, up_ev);
                        CFRelease(up_ev);
                    }
                }
                4 => post_mouse_button(
                    K_CG_EVENT_LEFT_MOUSE_DOWN,
                    K_CG_EVENT_LEFT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_LEFT,
                    dg.modifiers,
                ),
                5 => post_mouse_button(
                    K_CG_EVENT_RIGHT_MOUSE_DOWN,
                    K_CG_EVENT_RIGHT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_RIGHT,
                    dg.modifiers,
                ),
                6 => post_mouse_button(
                    K_CG_EVENT_OTHER_MOUSE_DOWN,
                    K_CG_EVENT_OTHER_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_CENTER,
                    dg.modifiers,
                ),
                7 => {
                    let ksrc = ZeroSuppSource::new_private();
                    let flags = modifiers_to_cg_flags(dg.modifiers);
                    let down_ev = CGEventCreateKeyboardEvent(
                        ksrc.0,
                        (dg.keycode & 0xFFFF) as u16,
                        true,
                    );
                    if !down_ev.is_null() {
                        CGEventSetFlags(down_ev, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, down_ev);
                        CFRelease(down_ev);
                    }
                }
                8 => {
                    let ksrc = ZeroSuppSource::new_private();
                    let flags = modifiers_to_cg_flags(dg.modifiers);
                    let up_ev = CGEventCreateKeyboardEvent(
                        ksrc.0,
                        (dg.keycode & 0xFFFF) as u16,
                        false,
                    );
                    if !up_ev.is_null() {
                        CGEventSetFlags(up_ev, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, up_ev);
                        CFRelease(up_ev);
                    }
                }
                10 => {
                    let ksrc = ZeroSuppSource::new_private();
                    let flags = modifiers_to_cg_flags(dg.modifiers);
                    let mod_ev = CGEventCreateKeyboardEvent(
                        ksrc.0,
                        (dg.keycode & 0xFFFF) as u16,
                        true,
                    );
                    if !mod_ev.is_null() {
                        CGEventSetType(mod_ev, K_CG_EVENT_FLAGS_CHANGED);
                        CGEventSetFlags(mod_ev, flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, mod_ev);
                        CFRelease(mod_ev);
                    }
                }
                9 => {
                    let (ox, oy, w, h) = main_display_bounds();
                    let nx = (dg.dx as f64 / 10000.0).clamp(0.0, 1.0);
                    let ny = (dg.dy as f64 / 10000.0).clamp(0.0, 1.0);
                    let pt = clamp_to_main_display(CGPoint {
                        x: ox + w * nx,
                        y: oy + h * ny,
                    });
                    CGWarpMouseCursorPosition(pt);
                    let move_ev = CGEventCreateMouseEvent(
                        src.0,
                        K_CG_EVENT_MOUSE_MOVED,
                        pt,
                        K_CG_MOUSE_BUTTON_LEFT,
                    );
                    if !move_ev.is_null() {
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
        edge_push_px: f64,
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

        fn enter_remote(&mut self, local_pt: CGPoint, ox: f64, oy: f64, lw: f64, lh: f64, dragging_left: bool) {
            let y_ratio = ((local_pt.y - oy) / lh).clamp(0.0, 1.0);
            let x_ratio = ((local_pt.x - ox) / lw).clamp(0.0, 1.0);
            let (rx, ry, anchor) = match self.placement.as_str() {
                "left" => (
                    (self.remote_w - 4.0).max(1.0),
                    y_ratio * self.remote_h,
                    CGPoint {
                        x: ox + 2.0,
                        y: local_pt.y,
                    },
                ),
                "top" => (
                    x_ratio * self.remote_w,
                    (self.remote_h - 4.0).max(1.0),
                    CGPoint {
                        x: local_pt.x,
                        y: oy + 2.0,
                    },
                ),
                "bottom" => (
                    x_ratio * self.remote_w,
                    3.0,
                    CGPoint {
                        x: local_pt.x,
                        y: oy + lh - 3.0,
                    },
                ),
                _ => (
                    3.0,
                    y_ratio * self.remote_h,
                    CGPoint {
                        x: ox + lw - 3.0,
                        y: local_pt.y,
                    },
                ),
            };
            self.remote_x = rx.clamp(0.0, (self.remote_w - 1.0).max(0.0));
            self.remote_y = ry.clamp(0.0, (self.remote_h - 1.0).max(0.0));
            self.edge_push_px = 0.0;
            self.dwell.dwell_started_at = None;

            if dragging_left {
                unsafe {
                    let src = ZeroSuppSource::new();
                    let esc_down = CGEventCreateKeyboardEvent(src.0, 53, true);
                    if !esc_down.is_null() {
                        CGEventPost(K_CG_HID_EVENT_TAP, esc_down);
                        CFRelease(esc_down);
                    }
                    let esc_up = CGEventCreateKeyboardEvent(src.0, 53, false);
                    if !esc_up.is_null() {
                        CGEventPost(K_CG_HID_EVENT_TAP, esc_up);
                        CFRelease(esc_up);
                    }
                    let up = CGEventCreateMouseEvent(src.0, K_CG_EVENT_LEFT_MOUSE_UP, anchor, K_CG_MOUSE_BUTTON_LEFT);
                    if !up.is_null() {
                        CGEventPost(K_CG_HID_EVENT_TAP, up);
                        CFRelease(up);
                    }
                }
            }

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
                CGDisplayHideCursor(CGMainDisplayID());
            }
            self.remote_active.store(true, Ordering::SeqCst);
            if let Some(ref tx) = self.event_tx {
                let _ = tx.send(KvmControllerEvent::EnteredRemote { dragging_left });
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
            self.dwell.dwell_started_at = None;
            self.edge_push_px = 0.0;
            unsafe {
                CGWarpMouseCursorPosition(return_pt);
                CGAssociateMouseAndMouseCursorPosition(true);
                CGDisplayShowCursor(CGMainDisplayID());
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
                let next_x = state.remote_x + dx as f64;
                let next_y = state.remote_y + dy as f64;
                let back_to_local = match state.placement.as_str() {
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
                state.send_dg(KvmDatagram {
                    kind: 1,
                    dx,
                    dy,
                    wheel: 0,
                    keycode: 0,
                    modifiers: 0,
                });
                std::ptr::null_mut()
            }
            K_CG_EVENT_LEFT_MOUSE_DOWN => {
                state.send_dg(KvmDatagram { kind: 4, dx: 0, dy: 0, wheel: 0, keycode: 0, modifiers: 1 });
                std::ptr::null_mut()
            }
            K_CG_EVENT_LEFT_MOUSE_UP => {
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
                let mods = cg_flags_to_modifiers(unsafe { CGEventGetFlags(event) });
                state.send_dg(KvmDatagram {
                    kind: 7,
                    dx: 0,
                    dy: 0,
                    wheel: 0,
                    keycode: kc,
                    modifiers: mods,
                });
                std::ptr::null_mut()
            }
            K_CG_EVENT_KEY_UP => {
                let kc = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) } as u32;
                let mods = cg_flags_to_modifiers(unsafe { CGEventGetFlags(event) });
                state.send_dg(KvmDatagram {
                    kind: 8,
                    dx: 0,
                    dy: 0,
                    wheel: 0,
                    keycode: kc,
                    modifiers: mods,
                });
                std::ptr::null_mut()
            }
            K_CG_EVENT_FLAGS_CHANGED => {
                let kc = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) } as u32;
                let mods = cg_flags_to_modifiers(unsafe { CGEventGetFlags(event) });
                state.send_dg(KvmDatagram {
                    kind: 10,
                    dx: 0,
                    dy: 0,
                    wheel: 0,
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
            edge_push_px: 0.0,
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
                }
            }

            if remote_active.swap(false, Ordering::SeqCst) {
                CGAssociateMouseAndMouseCursorPosition(true);
                CGDisplayShowCursor(CGMainDisplayID());
            }
            CGEventTapEnable(tap, false);
            CFRunLoopRemoveSource(rl, source, kCFRunLoopDefaultMode);
            CFMachPortInvalidate(tap);
            CFRelease(source);
            CFRelease(tap);
        }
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
    const KEYEVENTF_KEYUP: u32 = 0x0002;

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
                    let vk = (dg.keycode & 0xFFFF) as u16;
                    let inputs = [
                        Input {
                            r#type: INPUT_KEYBOARD,
                            u: InputUnion {
                                ki: KeybdInput {
                                    w_vk: vk,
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
                                    w_vk: vk,
                                    w_scan: 0,
                                    dw_flags: KEYEVENTF_KEYUP,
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
                    let vk = (dg.keycode & 0xFFFF) as u16;
                    let input = Input {
                        r#type: INPUT_KEYBOARD,
                        u: InputUnion {
                            ki: KeybdInput {
                                w_vk: vk,
                                w_scan: 0,
                                dw_flags: 0,
                                time: 0,
                                dw_extra_info: 0,
                            },
                        },
                    };
                    SendInput(1, &input, std::mem::size_of::<Input>() as i32);
                }
                8 => {
                    let vk = (dg.keycode & 0xFFFF) as u16;
                    let input = Input {
                        r#type: INPUT_KEYBOARD,
                        u: InputUnion {
                            ki: KeybdInput {
                                w_vk: vk,
                                w_scan: 0,
                                dw_flags: KEYEVENTF_KEYUP,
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
}
