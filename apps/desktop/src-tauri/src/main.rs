use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::ServeDir;
use tracing_subscriber::EnvFilter;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon as TrayIconImage, TrayIconBuilder};
use whoosh_core::{WhooshCoreNode, WhooshStore};
use whoosh_hwlink::probe_physical_links;
use whoosh_kvm::probe_local_kvm_layout;
use whoosh_signaling::app::{build_app, AppState};
use wry::WebViewBuilder;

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
    // 16x16 rounded whoosh! #638CEB square RGBA icon
    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16 {
        for x in 0..16 {
            let corner = (x < 2 || x > 13) && (y < 2 || y > 13);
            if corner {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                rgba.extend_from_slice(&[99, 140, 235, 255]);
            }
        }
    }
    TrayIconImage::from_rgba(rgba, 16, 16).ok()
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
            let signaling_listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await;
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

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("whoosh!")
        .with_inner_size(LogicalSize::new(1120.0, 740.0))
        .with_min_inner_size(LogicalSize::new(880.0, 620.0))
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

    let _webview = WebViewBuilder::new()
        .with_url("http://127.0.0.1:14200")
        .with_devtools(cfg!(debug_assertions))
        .build(&window)
        .expect("build native wry WebView");

    let menu_rx = MenuEvent::receiver();

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        while let Ok(menu_event) = menu_rx.try_recv() {
            if menu_event.id == show_id {
                window.set_visible(true);
                window.set_focus();
            } else if menu_event.id == quit_id {
                *control_flow = ControlFlow::Exit;
            }
        }

        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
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
