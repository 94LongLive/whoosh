use std::cell::RefCell;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::ServeDir;
use tracing_subscriber::EnvFilter;
use tray_icon::menu::accelerator::{Accelerator, Code, Modifiers};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon as TrayIconImage, TrayIconBuilder};
use whoosh_core::{bind_dual_stack_tcp_listener, WhooshCoreNode, WhooshStore};
use whoosh_hwlink::probe_physical_links;
use whoosh_kvm::probe_local_kvm_layout;
use whoosh_signaling::app::{build_app, AppState};
use wry::{DragDropEvent, WebViewBuilder};

enum DesktopUserEvent {
    FileDrag {
        phase: &'static str,
        paths: Vec<String>,
        x: i32,
        y: i32,
    },
}

struct DesktopRuntimeState {
    core: Arc<WhooshCoreNode>,
}

fn resolve_dist_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("WHOOSH_DESKTOP_DIST") {
        let p = PathBuf::from(env_dir);
        if p.exists() {
            return p;
        }
    }
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            // macOS .app bundle: Contents/MacOS/../Resources/dist
            let macos_res = exe_dir.join("../Resources/dist");
            if macos_res.exists() {
                return macos_res;
            }
            // Windows / Linux portable bundle: <exe_dir>/dist
            let sibling_dist = exe_dir.join("dist");
            if sibling_dist.exists() {
                return sibling_dist;
            }
        }
    }
    let cwd_dist = PathBuf::from("apps/desktop/dist");
    if cwd_dist.exists() {
        return cwd_dist;
    }
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../dist"))
}

fn wait_for_local_ui_server(addr: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if std::net::TcpStream::connect(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn create_brand_tray_icon() -> Option<TrayIconImage> {
    let rgba = include_bytes!("../icons/tray-32x32.rgba").to_vec();
    TrayIconImage::from_rgba(rgba, 32, 32).ok()
}

fn spawn_backend_threads() {
    std::thread::spawn(|| {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime for whoosh-desktop");

        rt.block_on(async move {
            let db_path = std::env::var("WHOOSH_DESKTOP_DB")
                .ok()
                .map(PathBuf::from)
                .unwrap_or_else(|| whoosh_core::default_inbox_dir().join("whoosh_desktop.db"));

            let store = Arc::new(WhooshStore::open(Some(&db_path)).expect("open desktop SQLite store"));

            // Start embedded signaling/transfer server on :8080 if not already bound externally
            let signaling_listener = bind_dual_stack_tcp_listener(8080);
            let core = match signaling_listener {
                Ok(listener) => {
                    let node = WhooshCoreNode::start(store.clone(), 8080, 0, true)
                        .await
                        .expect("start embedded whoosh-signaling node");
                    node.require_accept_for_trusted
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    let sig_app = build_app(AppState::new(node.clone()));
                    tokio::spawn(async move {
                        tracing::info!("whoosh-desktop embedded signaling & IPC listening on 0.0.0.0:8080");
                        if let Err(err) = axum::serve(listener, sig_app).await {
                            tracing::error!(?err, "embedded signaling server stopped");
                        }
                    });
                    node
                }
                Err(_) => {
                    tracing::info!("port 8080 already active; reusing running whoosh-signaling backend");
                    WhooshCoreNode::start(store.clone(), 14200, 0, false)
                        .await
                        .expect("start local companion core handle")
                }
            };

            let state = Arc::new(DesktopRuntimeState { core });
            let dist_dir = resolve_dist_dir();
            tracing::info!(dist_dir = %dist_dir.display(), "serving whoosh! Desktop UI");

            let app = Router::new()
                .route("/desktop/status", get(status_handler))
                .route("/desktop/open-inbox", post(open_inbox_handler))
                .route("/desktop/pick-folder", get(pick_folder_handler))
                .route("/desktop/pick-files", get(pick_files_handler))
                .route("/desktop/read-clipboard", get(read_clipboard_handler))
                .nest_service("/", ServeDir::new(dist_dir))
                .with_state(state)
                .layer(CorsLayer::new().allow_origin(Any).allow_methods(Any).allow_headers(Any));

            let ui_addr: SocketAddr = "127.0.0.1:14200".parse().unwrap();
            let ui_listener = tokio::net::TcpListener::bind(ui_addr)
                .await
                .expect("bind desktop UI HTTP server on 127.0.0.1:14200");
            tracing::info!(%ui_addr, "whoosh-desktop UI server ready");
            axum::serve(ui_listener, app).await.unwrap();
        });
    });
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("whoosh_desktop=info,whoosh_signaling=info")),
        )
        .init();

    spawn_backend_threads();
    wait_for_local_ui_server("127.0.0.1:14200", Duration::from_secs(3));

    let event_loop = EventLoopBuilder::<DesktopUserEvent>::with_user_event().build();
    let loop_proxy = event_loop.create_proxy();
    let window = WindowBuilder::new()
        .with_title("whoosh!")
        .with_inner_size(LogicalSize::new(1140.0, 760.0))
        .with_min_inner_size(LogicalSize::new(1020.0, 680.0))
        .build(&event_loop)
        .expect("create native OS desktop window");

    let tray_menu = Menu::new();
    let show_item = MenuItem::new("显示 whoosh! 窗口", true, None);
    let quit_item = MenuItem::new("退出 whoosh!", true, None);
    let show_id = show_item.id().clone();
    let quit_id = quit_item.id().clone();
    let _ = tray_menu.append(&show_item);
    let _ = tray_menu.append(&quit_item);

    let _tray_icon = create_brand_tray_icon().and_then(|icon| {
        TrayIconBuilder::new()
            .with_menu(Box::new(tray_menu))
            .with_tooltip("whoosh! Desktop")
            .with_icon(icon)
            .build()
            .ok()
    });

    let file_drag_active = Arc::new(AtomicBool::new(false));
    let webview_cell: Rc<RefCell<Option<Rc<wry::WebView>>>> = Rc::new(RefCell::new(None));
    let webview_for_drag = webview_cell.clone();

    let emit_drag_to_webview = move |phase: &'static str, paths: Vec<String>, x: i32, y: i32| {
        if let Some(wv) = webview_for_drag.borrow().as_ref() {
            let detail = json!({
                "phase": phase,
                "paths": paths,
                "x": x,
                "y": y,
            })
            .to_string();
            let _ = wv.evaluate_script(&format!(
                "window.dispatchEvent(new CustomEvent('whoosh-file-drag', {{ detail: {detail} }}));"
            ));
        } else {
            let _ = loop_proxy.send_event(DesktopUserEvent::FileDrag {
                phase,
                paths,
                x,
                y,
            });
        }
    };

    let _webview = WebViewBuilder::new()
        .with_url("http://127.0.0.1:14200")
        .with_devtools(cfg!(debug_assertions))
        .with_initialization_script(
            "document.addEventListener('contextmenu', function(e) { e.preventDefault(); }, true);",
        )
        .with_drag_drop_handler(move |event| match event {
            DragDropEvent::Enter { paths, position } => {
                if paths.is_empty() {
                    file_drag_active.store(false, Ordering::SeqCst);
                    return false;
                }
                file_drag_active.store(true, Ordering::SeqCst);
                let strs = paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect();
                emit_drag_to_webview("enter", strs, position.0, position.1);
                true
            }
            DragDropEvent::Over { position } => {
                if !file_drag_active.load(Ordering::SeqCst) {
                    return false;
                }
                emit_drag_to_webview("over", Vec::new(), position.0, position.1);
                true
            }
            DragDropEvent::Drop { paths, position } => {
                let was_active = file_drag_active.swap(false, Ordering::SeqCst);
                if paths.is_empty() && !was_active {
                    return false;
                }
                let strs = paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect();
                emit_drag_to_webview("drop", strs, position.0, position.1);
                true
            }
            DragDropEvent::Leave => {
                if !file_drag_active.swap(false, Ordering::SeqCst) {
                    return false;
                }
                emit_drag_to_webview("leave", Vec::new(), 0, 0);
                true
            }
            _ => false,
        })
        .build(&window)
        .expect("build native wry WebView");

    let webview = Rc::new(_webview);
    *webview_cell.borrow_mut() = Some(webview.clone());

    struct AppMenuBindings {
        #[allow(dead_code)]
        menu_bar: Option<Menu>,
        close_win_id: Option<MenuId>,
        quit_app_id: Option<MenuId>,
        settings_id: Option<MenuId>,
        send_files_id: Option<MenuId>,
        qr_pairing_id: Option<MenuId>,
        refresh_id: Option<MenuId>,
        tab_home_id: Option<MenuId>,
        tab_qr_id: Option<MenuId>,
        tab_kvm_id: Option<MenuId>,
        tab_hw_id: Option<MenuId>,
    }

    #[cfg(target_os = "macos")]
    let app_menu_bindings = {
        let menu_bar = Menu::new();

        let settings_item = MenuItem::new(
            "Settings…",
            true,
            Some(Accelerator::new(Modifiers::META, Code::Comma)),
        );
        let quit_app_item = MenuItem::new(
            "Quit whoosh!",
            true,
            Some(Accelerator::new(Modifiers::META, Code::KeyQ)),
        );
        let app_submenu = Submenu::with_items(
            "whoosh!",
            true,
            &[
                &PredefinedMenuItem::about(Some("About whoosh!"), None),
                &PredefinedMenuItem::separator(),
                &settings_item,
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::hide(Some("Hide whoosh!")),
                &PredefinedMenuItem::hide_others(Some("Hide Others")),
                &PredefinedMenuItem::show_all(Some("Show All")),
                &PredefinedMenuItem::separator(),
                &quit_app_item,
            ],
        )
        .expect("build macOS app submenu");

        let send_files_item = MenuItem::new(
            "Send Files…",
            true,
            Some(Accelerator::new(Modifiers::META, Code::KeyO)),
        );
        let qr_pairing_item = MenuItem::new(
            "QR Pairing",
            true,
            Some(Accelerator::new(Modifiers::META, Code::KeyK)),
        );
        let refresh_item = MenuItem::new(
            "Refresh",
            true,
            Some(Accelerator::new(Modifiers::META, Code::KeyR)),
        );
        let close_win_item = MenuItem::new(
            "Close Window",
            true,
            Some(Accelerator::new(Modifiers::META, Code::KeyW)),
        );
        let file_submenu = Submenu::with_items(
            "File",
            true,
            &[
                &send_files_item,
                &qr_pairing_item,
                &refresh_item,
                &PredefinedMenuItem::separator(),
                &close_win_item,
            ],
        )
        .expect("build macOS file submenu");

        let edit_submenu = Submenu::with_items(
            "Edit",
            true,
            &[
                &PredefinedMenuItem::undo(None),
                &PredefinedMenuItem::redo(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::cut(None),
                &PredefinedMenuItem::copy(None),
                &PredefinedMenuItem::paste(None),
                &PredefinedMenuItem::select_all(None),
            ],
        )
        .expect("build macOS edit submenu");

        let tab_home_item = MenuItem::new(
            "Transfer Home",
            true,
            Some(Accelerator::new(Modifiers::META, Code::Digit1)),
        );
        let tab_qr_item = MenuItem::new(
            "QR & WebRTC",
            true,
            Some(Accelerator::new(Modifiers::META, Code::Digit2)),
        );
        let tab_kvm_item = MenuItem::new(
            "KVM Relay",
            true,
            Some(Accelerator::new(Modifiers::META, Code::Digit3)),
        );
        let tab_hw_item = MenuItem::new(
            "Chat",
            true,
            Some(Accelerator::new(Modifiers::META, Code::Digit4)),
        );
        let nav_submenu = Submenu::with_items(
            "Navigate",
            true,
            &[&tab_home_item, &tab_qr_item, &tab_kvm_item, &tab_hw_item],
        )
        .expect("build macOS navigate submenu");

        let window_submenu = Submenu::with_items(
            "Window",
            true,
            &[
                &PredefinedMenuItem::minimize(None),
                &PredefinedMenuItem::maximize(None),
                &PredefinedMenuItem::fullscreen(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::bring_all_to_front(None),
            ],
        )
        .expect("build macOS window submenu");

        let _ = menu_bar.append_items(&[
            &app_submenu,
            &file_submenu,
            &edit_submenu,
            &nav_submenu,
            &window_submenu,
        ]);
        menu_bar.init_for_nsapp();
        window_submenu.set_as_windows_menu_for_nsapp();

        AppMenuBindings {
            menu_bar: Some(menu_bar),
            close_win_id: Some(close_win_item.id().clone()),
            quit_app_id: Some(quit_app_item.id().clone()),
            settings_id: Some(settings_item.id().clone()),
            send_files_id: Some(send_files_item.id().clone()),
            qr_pairing_id: Some(qr_pairing_item.id().clone()),
            refresh_id: Some(refresh_item.id().clone()),
            tab_home_id: Some(tab_home_item.id().clone()),
            tab_qr_id: Some(tab_qr_item.id().clone()),
            tab_kvm_id: Some(tab_kvm_item.id().clone()),
            tab_hw_id: Some(tab_hw_item.id().clone()),
        }
    };

    #[cfg(not(target_os = "macos"))]
    let app_menu_bindings = AppMenuBindings {
        menu_bar: None,
        close_win_id: None,
        quit_app_id: None,
        settings_id: None,
        send_files_id: None,
        qr_pairing_id: None,
        refresh_id: None,
        tab_home_id: None,
        tab_qr_id: None,
        tab_kvm_id: None,
        tab_hw_id: None,
    };

    let menu_rx = MenuEvent::receiver();

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        while let Ok(menu_event) = menu_rx.try_recv() {
            let id = &menu_event.id;
            if *id == show_id {
                window.set_visible(true);
                window.set_focus();
            } else if *id == quit_id || app_menu_bindings.quit_app_id.as_ref() == Some(id) {
                *control_flow = ControlFlow::Exit;
            } else if app_menu_bindings.close_win_id.as_ref() == Some(id) {
                window.set_visible(false);
            } else {
                let action = if app_menu_bindings.settings_id.as_ref() == Some(id) {
                    Some("settings")
                } else if app_menu_bindings.send_files_id.as_ref() == Some(id) {
                    Some("pick-files")
                } else if app_menu_bindings.qr_pairing_id.as_ref() == Some(id) {
                    Some("tab-qr")
                } else if app_menu_bindings.refresh_id.as_ref() == Some(id) {
                    Some("refresh")
                } else if app_menu_bindings.tab_home_id.as_ref() == Some(id) {
                    Some("tab-home")
                } else if app_menu_bindings.tab_qr_id.as_ref() == Some(id) {
                    Some("tab-qr")
                } else if app_menu_bindings.tab_kvm_id.as_ref() == Some(id) {
                    Some("tab-kvm")
                } else if app_menu_bindings.tab_hw_id.as_ref() == Some(id) {
                    Some("tab-chat")
                } else {
                    None
                };
                if let Some(action) = action {
                    window.set_visible(true);
                    window.set_focus();
                    let _ = webview.evaluate_script(&format!(
                        "window.dispatchEvent(new CustomEvent('whoosh-shortcut', {{ detail: '{action}' }}));"
                    ));
                }
            }
        }

        match event {
            Event::UserEvent(DesktopUserEvent::FileDrag {
                phase,
                paths,
                x,
                y,
            }) => {
                let detail = json!({
                    "phase": phase,
                    "paths": paths,
                    "x": x,
                    "y": y,
                })
                .to_string();
                let _ = webview.evaluate_script(&format!(
                    "window.dispatchEvent(new CustomEvent('whoosh-file-drag', {{ detail: {detail} }}));"
                ));
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                #[cfg(target_os = "macos")]
                window.set_visible(false);
                #[cfg(not(target_os = "macos"))]
                {
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::Reopen { .. } => {
                window.set_visible(true);
                window.set_focus();
            }
            _ => {}
        }
    });
}

async fn status_handler(State(state): State<Arc<DesktopRuntimeState>>) -> Json<Value> {
    let prefs = state.core.store.get_prefs().ok();
    let kvm = probe_local_kvm_layout();
    let hw = probe_physical_links(false, true);
    Json(json!({
        "service": "whoosh-desktop",
        "tcp_port": state.core.tcp_port,
        "prefs": prefs,
        "online_peers": state.core.list_online_peers(),
        "kvm": kvm,
        "hw": hw,
    }))
}

async fn open_inbox_handler(State(state): State<Arc<DesktopRuntimeState>>) -> Json<Value> {
    let dir = state
        .core
        .store
        .get_prefs()
        .map(|p| p.save_dir)
        .unwrap_or_else(|_| ".".into());
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(&dir).spawn();
    Json(json!({ "opened": true, "dir": dir }))
}

async fn pick_folder_handler(State(state): State<Arc<DesktopRuntimeState>>) -> Json<Value> {
    let picked = rfd::AsyncFileDialog::new()
        .set_title("选择 whoosh! 默认接收目录")
        .pick_folder()
        .await;
    if let Some(folder) = picked {
        let path_str = folder.path().to_string_lossy().to_string();
        if let Ok(mut prefs) = state.core.store.get_prefs() {
            prefs.save_dir = path_str.clone();
            let _ = state.core.store.save_prefs(&prefs);
        }
        return Json(json!({ "path": path_str }));
    }
    let current = state
        .core
        .store
        .get_prefs()
        .map(|p| p.save_dir)
        .unwrap_or_else(|_| ".".into());
    Json(json!({ "path": current }))
}

async fn pick_files_handler() -> Json<Value> {
    let picked = rfd::AsyncFileDialog::new()
        .set_title("选择要直传的本地文件")
        .pick_files()
        .await;
    let paths: Vec<String> = picked
        .unwrap_or_default()
        .into_iter()
        .map(|f| f.path().to_string_lossy().to_string())
        .collect();
    Json(json!({ "paths": paths }))
}

async fn read_clipboard_handler() -> Json<Value> {
    let text: String;
    #[cfg(target_os = "macos")]
    {
        text = whoosh_kvm::pasteboard::read_general_clipboard_text();
    }
    #[cfg(target_os = "linux")]
    {
        text = std::process::Command::new("xclip")
            .args(["-o", "-selection", "clipboard"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).to_string())
            .unwrap_or_default();
    }
    #[cfg(target_os = "windows")]
    {
        text = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "Get-Clipboard -Raw"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).to_string())
            .unwrap_or_default();
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        text = String::new();
    }
    Json(json!({ "text": text }))
}
