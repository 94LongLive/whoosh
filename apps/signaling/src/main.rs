use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tracing_subscriber::EnvFilter;
use whoosh_core::{WhooshCoreNode, WhooshStore};
use whoosh_protocol::LAN_TRANSFER_PORT;
use whoosh_signaling::app::{build_app, AppState};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("whoosh_signaling=info")),
        )
        .init();

    let bind_addr: SocketAddr = std::env::var("WHOOSH_BIND_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8080".to_string())
        .parse()
        .expect("valid WHOOSH_BIND_ADDR socket address");

    let db_path = std::env::var("WHOOSH_DB_PATH")
        .ok()
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from("data/whoosh.db")));

    let tcp_port: u16 = std::env::var("WHOOSH_TCP_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(LAN_TRANSFER_PORT);

    let store = Arc::new(WhooshStore::open(db_path.as_deref()).expect("open SQLite whoosh store"));
    let core = WhooshCoreNode::start(store, bind_addr.port(), tcp_port, true)
        .await
        .expect("start whoosh-core P2P runtime");
    core.require_accept_for_trusted
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let state = AppState::new(core);

    let janitor = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            let evicted = janitor.evict_expired_rooms();
            if evicted > 0 {
                tracing::info!(evicted, "evicted expired zero-knowledge rooms");
            }
        }
    });

    tracing::info!(
        %bind_addr,
        tcp_port = state.core.tcp_port,
        "whoosh! live P2P + signaling API listening"
    );
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .expect("bind signaling TCP listener");

    axum::serve(
        listener,
        build_app(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("serve whoosh signaling");
}
