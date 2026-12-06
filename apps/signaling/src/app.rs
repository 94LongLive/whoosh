use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{ConnectInfo, DefaultBodyLimit, State, WebSocketUpgrade};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use dashmap::DashMap;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::broadcast;
use tower_http::cors::{Any, CorsLayer};
use whoosh_core::lan_p2p::PendingTofuEntry;
use whoosh_core::{
    format_host_port, format_speed_label, generate_room_id, is_valid_room_id, normalize_ip_addr,
    now_millis, parse_host_port, parse_ip_literal, resolve_non_colliding_path, sanitize_filename,
    LanStreamStartOutcome, PeerDevice, PendingTofuOfferView, TransferRecord, WhooshCoreNode,
    WhooshProbePeerInfo,
};
use whoosh_hwlink::{
    close_adb_forward_tunnel, close_adb_reverse_tunnel, list_usbmuxd_usb_devices,
    open_adb_forward_tunnel, open_adb_reverse_tunnel, probe_physical_links,
    validate_usb_tunnel_activation,
};
use whoosh_kvm::{
    check_accessibility_permission, open_accessibility_settings, primary_display_logical_bounds,
    probe_local_kvm_layout, validate_kvm_layout, KvmControllerConfig, KvmControllerEngine,
    KvmControllerEvent, KvmLayoutConfig, KvmRelayClient, KvmRelayServer, OsInputSink, ScreenRect,
};
use whoosh_protocol::{
    decrypt_signal_payload, encrypt_signal_payload, ApiResponse, KvmDatagram, LanBeaconPacket,
    TransferOfferFileItem, TransferStatus, TransportKind, TrustLevel, WhooshErrorCode,
    WsSignalingPacket, LAN_TRANSFER_PORT, MAX_SIGNAL_FRAME_BYTES, ROOM_TTL_SECS,
};

static NEXT_WS_CONN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub enum RoomRelayFrame {
    Text(String),
    Binary(Vec<u8>),
}

#[derive(Debug)]
pub struct RoomSlot {
    pub peer_count: usize,
    pub locked: bool,
    pub last_active: Instant,
    pub relay_tx: broadcast::Sender<(u64, RoomRelayFrame)>,
}

pub struct WebStreamSession {
    pub target_peer_id: String,
    pub target_peer_name: String,
    pub tx: tokio::sync::mpsc::UnboundedSender<Message>,
    pub files: Vec<(u32, String, u64)>,
    pub active_item_id: u32,
    pub sent_bytes: u64,
    pub started_at: Instant,
    pub hasher: blake3::Hasher,
}

pub struct AppState {
    pub core: Arc<WhooshCoreNode>,
    pub rooms: DashMap<String, RoomSlot>,
    pub create_rate_limits: DashMap<String, VecDeque<Instant>>,
    pub web_net_config: DashMap<String, Value>,
    pub hw_usb_active: DashMap<String, bool>,
    pub usb_watcher_running: AtomicBool,
    pub usb_bridge_proxies: DashMap<String, String>,
    pub usb_task_aborts: DashMap<String, Vec<tokio::task::AbortHandle>>,
    pub usb_peer_by_key: DashMap<String, String>,
    pub web_ws_peers: DashMap<String, tokio::sync::mpsc::UnboundedSender<Message>>,
    pub web_accept_waiters: DashMap<String, tokio::sync::oneshot::Sender<bool>>,
    pub web_stream_sessions: DashMap<String, WebStreamSession>,
    pub cached_public_ip: tokio::sync::Mutex<Option<(std::net::Ipv4Addr, String, Instant)>>,
    pub kvm_input_sink: Arc<OsInputSink>,
    pub kvm_relay_server: tokio::sync::Mutex<Option<KvmRelayServer>>,
    pub kvm_relay_client: tokio::sync::Mutex<Option<(String, SocketAddr, KvmRelayClient)>>,
    pub kvm_controller_engine: tokio::sync::Mutex<Option<(String, KvmControllerEngine)>>,
    pub kvm_tx_packets: Arc<AtomicU64>,
}

impl AppState {
    pub fn new(core: Arc<WhooshCoreNode>) -> Arc<Self> {
        let web_net_config = DashMap::new();
        web_net_config.insert(
            "current".to_string(),
            json!({
                "signal_wss_url": format!("ws://127.0.0.1:{}/v1/ws", core.http_port),
                "stun_url": "stun:stun.cloudflare.com:3478",
                "custom_turn_url": "",
                "turn_username": ""
            }),
        );
        let hw_usb_active = DashMap::new();
        hw_usb_active.insert("usb".to_string(), false);
        hw_usb_active.insert("ble".to_string(), true);

        // Initialize real local KVM layout using CoreGraphics logical display bounds
        let mut layout = core
            .store
            .get_kv_json::<KvmLayoutConfig>("kvm_layout")
            .ok()
            .flatten()
            .unwrap_or_else(probe_local_kvm_layout);
        let (_, _, lw, lh) = primary_display_logical_bounds();
        let (lw_i, lh_i) = (lw as i32, lh as i32);
        if lw_i > 320 && lh_i > 240 {
            if let Some(primary) = layout.screens.first_mut() {
                primary.width = lw_i;
                primary.height = lh_i;
            }
            if let Ok(mut guard) = core.kvm_local_screen.lock() {
                *guard = (lw_i, lh_i);
            }
        } else if let Some(primary) = layout.screens.first() {
            if let Ok(mut guard) = core.kvm_local_screen.lock() {
                *guard = (primary.width, primary.height);
            }
        }
        layout.master_enabled = false;
        let _ = core.store.put_kv_json("kvm_layout", &layout);

        let kvm_input_sink = Arc::new(OsInputSink::new_gated(
            !cfg!(test),
            core.kvm_active_gate.clone(),
        ));

        {
            let drop_sink = kvm_input_sink.clone();
            if let Ok(mut cb_guard) = core.kvm_drop_trigger_fn.lock() {
                *cb_guard = Some(Arc::new(
                    move |paths: &[std::path::PathBuf], drop_norm: Option<(i16, i16)>| {
                        if cfg!(test) || paths.is_empty() {
                            return;
                        }
                        let owned_paths = paths.to_vec();
                        let sink = drop_sink.clone();
                        std::thread::spawn(move || {
                            whoosh_kvm::trigger_local_drop_paste_at(&owned_paths, drop_norm, &sink);
                        });
                    },
                ));
            }
        }

        Arc::new(Self {
            core,
            rooms: DashMap::new(),
            create_rate_limits: DashMap::new(),
            web_net_config,
            hw_usb_active,
            usb_watcher_running: AtomicBool::new(false),
            usb_bridge_proxies: DashMap::new(),
            usb_task_aborts: DashMap::new(),
            usb_peer_by_key: DashMap::new(),
            web_ws_peers: DashMap::new(),
            web_accept_waiters: DashMap::new(),
            web_stream_sessions: DashMap::new(),
            cached_public_ip: tokio::sync::Mutex::new(None),
            kvm_input_sink,
            kvm_relay_server: tokio::sync::Mutex::new(None),
            kvm_relay_client: tokio::sync::Mutex::new(None),
            kvm_controller_engine: tokio::sync::Mutex::new(None),
            kvm_tx_packets: Arc::new(AtomicU64::new(0)),
        })
    }

    pub async fn sync_kvm_controller_engine(&self) {
        if cfg!(test) {
            return;
        }
        let session = self.core.kvm_session.lock().ok().and_then(|g| g.clone());
        let mut guard = self.kvm_controller_engine.lock().await;
        match session {
            Some(sess)
                if sess.role == "controller"
                    && sess.status == "active"
                    && sess.peer_udp_port > 0 =>
            {
                let already_running = guard
                    .as_ref()
                    .map(|(sid, _)| sid == &sess.session_id)
                    .unwrap_or(false);
                if already_running {
                    return;
                }
                if let Some((_, mut old)) = guard.take() {
                    old.shutdown();
                }
                if let Some(target_udp_addr) = parse_host_port(&sess.peer_ip, sess.peer_udp_port)
                {
                    let (rw, rh) = self
                        .core
                        .kvm_peer_probes
                        .get(&sess.peer_id)
                        .map(|p| (p.screen_width, p.screen_height))
                        .unwrap_or_else(|| {
                            sess.screens
                                .iter()
                                .find(|s| s.get("role").and_then(|v| v.as_str()) == Some("controlled"))
                                .map(|s| {
                                    (
                                        s.get("width").and_then(|v| v.as_i64()).unwrap_or(1920) as i32,
                                        s.get("height").and_then(|v| v.as_i64()).unwrap_or(1080) as i32,
                                    )
                                })
                                .unwrap_or((1920, 1080))
                        });
                    let (event_tx, event_rx) = std::sync::mpsc::channel::<KvmControllerEvent>();
                    let engine = KvmControllerEngine::start_with_events(
                        KvmControllerConfig {
                            target_udp_addr,
                            placement: sess.placement.clone(),
                            edge_debounce_ms: sess.edge_debounce_ms,
                            remote_width: rw,
                            remote_height: rh,
                        },
                        self.kvm_tx_packets.clone(),
                        Some(event_tx),
                    );
                    let bridge_core = self.core.clone();
                    let bridge_peer_id = sess.peer_id.clone();
                    let bridge_peer_name = sess.peer_name.clone();
                    let bridge_clipboard = sess.clipboard_sync;
                    let rt_handle = tokio::runtime::Handle::current();
                    tokio::task::spawn_blocking(move || {
                        while let Ok(ev) = event_rx.recv() {
                            let core = bridge_core.clone();
                            let peer_id = bridge_peer_id.clone();
                            let peer_name = bridge_peer_name.clone();
                            rt_handle.spawn(async move {
                                match ev {
                                    KvmControllerEvent::EnteredRemote { dragged_files } => {
                                        if !dragged_files.is_empty() {
                                            match core
                                                .send_kvm_drag_files_to_peer(&peer_id, dragged_files)
                                                .await
                                            {
                                                Ok(recs) if !recs.is_empty() => {
                                                    core.push_system_alert(format!(
                                                        "已跨屏拖出 {} 个文件至 {}",
                                                        recs.len(),
                                                        peer_name
                                                    ));
                                                }
                                                _ => {}
                                            }
                                        } else if bridge_clipboard {
                                            core.push_kvm_clipboard_to_peer(&peer_id).await;
                                        }
                                    }
                                    KvmControllerEvent::DragReleasedOnRemote { norm_x, norm_y } => {
                                        core.send_kvm_drag_drop_commit(&peer_id, norm_x, norm_y)
                                            .await;
                                    }
                                    KvmControllerEvent::RemoteCopyShortcutTriggered => {
                                        if bridge_clipboard {
                                            tokio::time::sleep(Duration::from_millis(120)).await;
                                            core.pull_kvm_clipboard_from_peer(&peer_id).await;
                                        }
                                    }
                                    KvmControllerEvent::ExitedRemoteToLocal => {
                                        if bridge_clipboard {
                                            core.pull_kvm_clipboard_from_peer(&peer_id).await;
                                        }
                                    }
                                }
                            });
                        }
                    });
                    *guard = Some((sess.session_id, engine));
                }
            }
            _ => {
                if let Some((_, mut old)) = guard.take() {
                    old.shutdown();
                }
            }
        }
    }

    pub async fn set_kvm_service_enabled(&self, enabled: bool) -> Result<u16, String> {
        if enabled {
            let mut srv_guard = self.kvm_relay_server.lock().await;
            let port = if let Some(ref srv) = *srv_guard {
                srv.local_addr().port()
            } else {
                let srv = KvmRelayServer::bind("0.0.0.0:0", self.kvm_input_sink.clone())
                    .await
                    .map_err(|e| format!("绑定跨屏 UDP 中继端口失败: {e}"))?;
                let p = srv.local_addr().port();
                *srv_guard = Some(srv);
                p
            };
            self.core.kvm_udp_port.store(port, Ordering::Relaxed);
            self.core.kvm_service_enabled.store(true, Ordering::Relaxed);
            let mut layout = self
                .core
                .store
                .get_kv_json::<KvmLayoutConfig>("kvm_layout")
                .ok()
                .flatten()
                .unwrap_or_else(probe_local_kvm_layout);
            layout.master_enabled = true;
            let _ = self.core.store.put_kv_json("kvm_layout", &layout);
            Ok(port)
        } else {
            let _ = self
                .core
                .stop_kvm_session(Some("本地已关闭跨屏服务".into()))
                .await;
            {
                let mut cli_guard = self.kvm_relay_client.lock().await;
                *cli_guard = None;
            }
            {
                let mut eng_guard = self.kvm_controller_engine.lock().await;
                if let Some((_, mut eng)) = eng_guard.take() {
                    eng.shutdown();
                }
            }
            {
                let mut srv_guard = self.kvm_relay_server.lock().await;
                if let Some(srv) = srv_guard.take() {
                    srv.shutdown();
                }
            }
            self.core.kvm_udp_port.store(0, Ordering::Relaxed);
            self.core.kvm_service_enabled.store(false, Ordering::Relaxed);
            let mut layout = self
                .core
                .store
                .get_kv_json::<KvmLayoutConfig>("kvm_layout")
                .ok()
                .flatten()
                .unwrap_or_else(probe_local_kvm_layout);
            layout.master_enabled = false;
            let _ = self.core.store.put_kv_json("kvm_layout", &layout);
            Ok(0)
        }
    }

    pub async fn send_kvm_datagram_for_active_session(
        &self,
        dg: KvmDatagram,
    ) -> Result<(), String> {
        let (session_id, role, status, peer_ip, peer_udp_port) = {
            let guard = self
                .core
                .kvm_session
                .lock()
                .map_err(|_| "会话状态锁异常".to_string())?;
            let sess = guard
                .as_ref()
                .ok_or_else(|| "当前无活动跨屏会话".to_string())?;
            (
                sess.session_id.clone(),
                sess.role.clone(),
                sess.status.clone(),
                sess.peer_ip.clone(),
                sess.peer_udp_port,
            )
        };
        if role != "controller" || status != "active" || peer_udp_port == 0 {
            return Err("跨屏会话尚未就绪".to_string());
        }
        let target_addr: SocketAddr = format!("{peer_ip}:{peer_udp_port}")
            .parse()
            .map_err(|_| "被控端 UDP 地址无效".to_string())?;

        let mut cli_guard = self.kvm_relay_client.lock().await;
        let need_reconnect = match cli_guard.as_ref() {
            Some((cached_sid, cached_addr, _)) => {
                cached_sid != &session_id || *cached_addr != target_addr
            }
            None => true,
        };
        if need_reconnect {
            let client = KvmRelayClient::connect(target_addr)
                .await
                .map_err(|e| format!("创建跨屏 UDP 发送通道失败: {e}"))?;
            *cli_guard = Some((session_id, target_addr, client));
        }
        if let Some((_, _, ref client)) = *cli_guard {
            client
                .send_datagram(dg)
                .await
                .map_err(|e| format!("发送跨屏键鼠数据包失败: {e}"))?;
            self.kvm_tx_packets.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn build_kvm_state_json(&self) -> Value {
        let mut layout = self
            .core
            .store
            .get_kv_json::<KvmLayoutConfig>("kvm_layout")
            .ok()
            .flatten()
            .unwrap_or_else(probe_local_kvm_layout);
        let service_enabled = self.core.kvm_service_enabled.load(Ordering::Relaxed);
        layout.master_enabled = service_enabled;
        let (sw, sh) = self
            .core
            .kvm_local_screen
            .lock()
            .map(|g| *g)
            .unwrap_or((2560, 1440));
        let session = self.core.kvm_session.lock().ok().and_then(|g| g.clone());
        let pending_incoming = self
            .core
            .kvm_pending_incoming
            .lock()
            .ok()
            .and_then(|g| g.clone());
        let controller_engine_state = match self.kvm_controller_engine.try_lock() {
            Ok(guard) => match guard.as_ref() {
                Some((_, eng)) => {
                    if eng.is_permission_denied() {
                        "permission_denied"
                    } else if eng.is_remote_active() {
                        "remote_active"
                    } else if eng.is_mouse_only() {
                        "running_mouse_only"
                    } else {
                        "running"
                    }
                }
                None => "idle",
            },
            Err(_) => "idle",
        };
        json!({
            "layout": layout,
            "service_enabled": service_enabled,
            "udp_port": self.core.kvm_udp_port.load(Ordering::Relaxed),
            "local_screen": { "width": sw, "height": sh },
            "accessibility_granted": check_accessibility_permission(),
            "controller_engine_state": controller_engine_state,
            "eligible_peers": self.core.list_cached_kvm_peers(),
            "trusted_peers": self.core.list_kvm_trusted_peers(),
            "session": session,
            "pending_incoming": pending_incoming,
            "tx_packets": self.kvm_tx_packets.load(Ordering::Relaxed),
            "rx_packets": self.kvm_input_sink.total_applied.load(Ordering::Relaxed),
        })
    }

    pub fn evict_expired_rooms(&self) -> usize {
        let now = Instant::now();
        let ttl = Duration::from_secs(ROOM_TTL_SECS);
        let keys: Vec<String> = self
            .rooms
            .iter()
            .filter(|e| now.duration_since(e.value().last_active) > ttl)
            .map(|e| e.key().clone())
            .collect();
        let count = keys.len();
        for k in keys {
            self.rooms.remove(&k);
        }
        count
    }

    pub fn check_rate_limit(&self, client_key: &str) -> Result<(), WhooshErrorCode> {
        let now = Instant::now();
        let window = Duration::from_secs(60);
        let mut entry = self
            .create_rate_limits
            .entry(client_key.to_string())
            .or_default();
        while let Some(front) = entry.front() {
            if now.duration_since(*front) > window {
                entry.pop_front();
            } else {
                break;
            }
        }
        if entry.len() >= 20 {
            return Err(WhooshErrorCode::Sig429RateLimited);
        }
        entry.push_back(now);
        Ok(())
    }
}

pub fn build_app(state: Arc<AppState>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::OPTIONS])
        .allow_headers(Any)
        .allow_private_network(true);

    let v1 = Router::new()
        .route("/health", get(health_handler))
        .route("/ws", get(ws_handler))
        .route("/room.create", post(room_create_handler))
        .route("/room/join", post(room_join_handler))
        .route("/signal.relay", post(signal_relay_handler))
        .route("/ipc/discovery.list_peers", get(list_peers_handler))
        .route("/ipc/discovery.announce", post(announce_peer_handler))
        .route("/ipc/offers.pending", get(pending_offers_handler))
        .route(
            "/ipc/cmd_get_transfer_history",
            get(desk_transfer_history_handler),
        )
        .route("/ipc/history.list", get(mobile_history_handler))
        .route("/ipc/history.clear", post(clear_history_handler))
        .route("/ipc/history.delete", post(delete_history_handler))
        .route("/ipc/cmd_delete_history", post(delete_history_handler))
        .route("/ipc/hw.list_links", get(hw_list_links_handler))
        .route("/ipc/hw.open_usb_tunnel", post(hw_open_usb_handler))
        .route("/ipc/kvm.list", get(kvm_get_handler))
        .route("/ipc/kvm.display_layout", post(kvm_layout_handler))
        .route("/ipc/kvm.service", post(kvm_service_handler))
        .route("/ipc/kvm.probe_peers", post(kvm_probe_peers_handler))
        .route("/ipc/kvm.session.request", post(kvm_session_request_handler))
        .route("/ipc/kvm.session.respond", post(kvm_session_respond_handler))
        .route("/ipc/kvm.session.stop", post(kvm_session_stop_handler))
        .route("/ipc/kvm.trust.update", post(kvm_trust_update_handler))
        .route("/ipc/kvm.send_input", post(kvm_send_input_handler))
        .route("/ipc/kvm.open_accessibility", post(kvm_open_accessibility_handler))
        .route("/kvm/ws", get(kvm_ws_handler))
        .route("/ipc/cmd_scan_or_join_room", post(scan_or_join_handler))
        .route("/ipc/cmd_update_desktop_prefs", post(update_prefs_handler))
        .route("/ipc/trust.revoke_peer", post(revoke_peer_handler))
        .route("/ipc/trust.delete_peer", post(delete_peer_handler))
        .route("/ipc/trust.save_trusted_peer", post(save_trusted_peer_handler))
        .route("/ipc/trust.set_remark", post(set_remark_handler))
        .route("/ipc/trust.request_pair", post(request_pair_handler))
        .route("/ipc/trust.confirm_local_pair", post(confirm_local_pair_handler))
        .route("/ipc/chat.state", get(chat_state_handler))
        .route("/ipc/chat.update_profile", post(chat_update_profile_handler))
        .route("/ipc/chat.create_direct", post(chat_create_direct_handler))
        .route("/ipc/chat.create_group", post(chat_create_group_handler))
        .route("/ipc/chat.send", post(chat_send_handler))
        .route(
            "/ipc/chat.send_file",
            post(chat_send_file_handler).layer(DefaultBodyLimit::disable()),
        )
        .route("/ipc/chat.reveal_burn", post(chat_reveal_burn_handler))
        .route("/ipc/chat.mark_read", post(chat_mark_read_handler))
        .route("/ipc/chat.delete_conversation", post(chat_delete_conversation_handler))
        .route("/ipc/chat.delete_message", post(chat_delete_message_handler))
        .route(
            "/ipc/cmd_respond_incoming_offer",
            post(respond_offer_handler),
        )
        .route(
            "/ipc/transfer.respond_offer",
            post(respond_offer_handler),
        )
        .route(
            "/ipc/transfer.offer",
            post(transfer_offer_handler).layer(DefaultBodyLimit::disable()),
        )
        .route("/ipc/transfer.stream.start", post(transfer_stream_start_handler))
        .route(
            "/ipc/transfer.stream.chunk",
            post(transfer_stream_chunk_handler).layer(DefaultBodyLimit::disable()),
        )
        .route("/ipc/transfer.stream.finish", post(transfer_stream_finish_handler))
        .route("/ipc/transfer.stream.abort", post(transfer_stream_abort_handler))
        .route("/ipc/transfer.send_paths", post(transfer_send_paths_handler))
        .route("/ipc/transfer.answer", post(transfer_answer_handler))
        .route(
            "/ipc/webrtc.save_received",
            post(webrtc_save_received_handler).layer(DefaultBodyLimit::disable()),
        )
        .route("/ipc/native.reveal_path", post(native_reveal_path_handler))
        .route("/ipc/native.open_path", post(native_open_path_handler))
        .route("/ipc/native.stat_paths", post(native_stat_paths_handler))
        .route("/ipc/native.read_path_chunk", post(native_read_path_chunk_handler))
        .route(
            "/ipc/mobile/floating_island.configure",
            post(floating_island_handler),
        )
        .route(
            "/ipc/mobile/clipboard.send_current",
            post(clipboard_send_handler),
        )
        .route("/ipc/clipboard.dismiss", post(clipboard_dismiss_handler))
        .route(
            "/ipc/mobile/live_activity.upsert",
            post(live_activity_handler),
        )
        .route(
            "/ipc/mobile/share_extension.stream_handoff",
            post(share_handoff_handler),
        )
        .route(
            "/local/whoosh.web.net_config.v1",
            put(web_net_config_handler).post(web_net_config_handler),
        )
        .route("/network/addresses", get(network_addresses_handler))
        .route(
            "/network/public_ip",
            get(network_public_ip_handler).post(network_set_public_ip_handler),
        )
        .route("/network/qr_bundle", post(network_qr_bundle_handler))
        .route("/web/hello", get(web_hello_handler))
        .route("/web/ws", get(web_ws_handler))
        .route("/__whoosh_stream/status", get(stream_status_handler));

    Router::new()
        .nest("/v1", v1)
        .route("/health", get(health_handler))
        .with_state(state)
        .layer(cors)
}

fn parse_optional_json(bytes: &Bytes) -> Value {
    if bytes.is_empty() {
        return json!({});
    }
    serde_json::from_slice::<Value>(bytes).unwrap_or_else(|_| json!({}))
}

fn api_error(err: WhooshErrorCode, message: impl Into<String>) -> Response {
    let status = StatusCode::from_u16(err.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
    let body = Json(ApiResponse::err(err, message, Value::Null));
    (status, body).into_response()
}

async fn health_handler(State(state): State<Arc<AppState>>) -> Json<ApiResponse<Value>> {
    let identity = state.core.store.get_identity().ok();
    let prefs = state.core.store.get_prefs().ok();
    Json(ApiResponse::ok(json!({
        "status": "ok",
        "service": "whoosh-signaling",
        "peer_id": identity.as_ref().map(|i| i.peer_id.clone()),
        "fingerprint": identity.as_ref().map(|i| i.fingerprint.clone()),
        "device_name": prefs.as_ref().map(|p| p.device_name.clone()),
        "tcp_port": state.core.tcp_port,
        "http_port": state.core.http_port,
        "active_rooms": state.rooms.len(),
        "online_peers": state.core.live_peers.len(),
        "zero_knowledge_mode": true,
        "official_turn_relay": false
    })))
}

async fn room_create_handler(
    State(state): State<Arc<AppState>>,
    connect_info: Option<ConnectInfo<SocketAddr>>,
    bytes: Bytes,
) -> Response {
    let body = parse_optional_json(&bytes);
    let client_ip = body
        .get("client_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| connect_info.map(|c| c.0.ip().to_string()))
        .unwrap_or_else(|| "127.0.0.1".to_string());

    if let Err(err) = state.check_rate_limit(&client_ip) {
        return api_error(err, "创建房间过于频繁，请稍后重试（每分钟上限 20 次）");
    }

    let room_id = generate_room_id();
    let (tx, _) = broadcast::channel(512);
    state.rooms.insert(
        room_id.clone(),
        RoomSlot {
            peer_count: 1,
            locked: false,
            last_active: Instant::now(),
            relay_tx: tx,
        },
    );
    let prefs = state.core.store.get_prefs().ok();
    let skin = prefs
        .map(|p| p.active_skin)
        .unwrap_or_else(|| "Periwinkle & Sakura".into());
    let tx_cnt = state
        .core
        .store
        .list_transfers()
        .map(|v| v.len())
        .unwrap_or(0);

    Json(ApiResponse::ok(json!({
        "room_id": room_id,
        "ttl_secs": ROOM_TTL_SECS,
        "locked": false,
        "peer_count": 1,
        "web_session_badge": "零知识直连 · 密钥仅存于 #hash",
        "active_skin_label": skin,
        "queue_pill_label": format!("传输队列 · {tx_cnt} 项"),
        "room_ttl_countdown": format!("有效期 {ROOM_TTL_SECS}s · 满 2 人自动锁房"),
        "pairing_url_mask": format!("?r={room_id}#key=(仅端侧本地生成)"),
        "peer_connection_title": "正在等待另一台设备扫码接入",
        "peer_connection_sub": "Web 端不经过任何官方文件中转服务器，默认纯直连"
    })))
    .into_response()
}

async fn room_join_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let Some(room_id) = body.get("room_id").and_then(|v| v.as_str()) else {
        return Json(ApiResponse::ok(json!({
            "connected": false,
            "room_id": null,
            "message": "请提供有效 room_id 以加入零知识房间"
        })))
        .into_response();
    };

    if !is_valid_room_id(room_id) {
        return api_error(
            WhooshErrorCode::Sig400InvalidRoomFormat,
            "房间号格式不合法（需 16-64 位 URL-safe 字符）",
        );
    }

    let Some(mut slot) = state.rooms.get_mut(room_id) else {
        return api_error(
            WhooshErrorCode::Sig404RoomNotFound,
            "安全房间不存在或已超过 300s 失效",
        );
    };

    let force_join_probe = body
        .get("enforce_lock")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if slot.locked && force_join_probe {
        return api_error(
            WhooshErrorCode::Sig409RoomFull,
            "房间人数已满（2/2），禁止第三方探测接入",
        );
    }

    if !slot.locked {
        slot.peer_count = (slot.peer_count + 1).min(2);
        if slot.peer_count >= 2 {
            slot.locked = true;
        }
    }
    slot.last_active = Instant::now();

    Json(ApiResponse::ok(json!({
        "room_id": room_id,
        "peer_count": slot.peer_count,
        "locked": slot.locked,
        "ice_timeout_ms": 8000,
        "peer_connection_title": "已锁定双端握手 · WebRTC 就绪",
        "peer_connection_sub": "密钥仅本地留存，支持实时拖放互传"
    })))
    .into_response()
}

async fn signal_relay_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    if bytes.len() > MAX_SIGNAL_FRAME_BYTES {
        return api_error(
            WhooshErrorCode::Sig413FrameTooLarge,
            "信令负载超过 32 KB 上限，拒绝中继",
        );
    }
    let body = parse_optional_json(&bytes);
    let room_id = body.get("room_id").and_then(|v| v.as_str()).unwrap_or("");

    let mut delivered = false;
    if !room_id.is_empty() {
        if let Some(mut slot) = state.rooms.get_mut(room_id) {
            slot.last_active = Instant::now();
            delivered = slot.relay_tx.send((0, RoomRelayFrame::Text(body.to_string()))).is_ok();
        }
    }

    Json(ApiResponse::ok(json!({
        "relayed": delivered,
        "room_id": room_id,
        "ice_fail_reason": "8000ms 内未探测到可用直连路径：对称型 NAT 或跨隔离网段拦截了 UDP 端口。"
    })))
    .into_response()
}

async fn announce_peer_handler(
    State(state): State<Arc<AppState>>,
    connect_info: Option<ConnectInfo<SocketAddr>>,
    bytes: Bytes,
) -> Response {
    let body = parse_optional_json(&bytes);
    let peer_id = body.get("peer_id").and_then(|v| v.as_str()).unwrap_or("");
    let display_name = body
        .get("display_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if peer_id.is_empty() || display_name.is_empty() {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "缺少设备标识");
    }
    let ip = body
        .get("ip_addr")
        .and_then(|v| v.as_str())
        .and_then(|s| parse_ip_literal(s).map(|ip| ip.to_string()).or_else(|| {
            let t = s.trim();
            if t.is_empty() { None } else { Some(t.to_string()) }
        }))
        .or_else(|| connect_info.map(|c| normalize_ip_addr(c.0.ip()).to_string()))
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let tcp_port = body.get("tcp_port").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
    let http_port = body.get("http_port").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
    let device_type = body
        .get("device_type")
        .and_then(|v| v.as_str())
        .unwrap_or("mobile")
        .to_string();
    let fingerprint = body
        .get("fingerprint")
        .and_then(|v| v.as_str())
        .unwrap_or("sha256:local")
        .to_string();
    let room_id = body.get("room_id").and_then(|v| v.as_str()).unwrap_or("").trim();
    let qr_proof = body.get("qr_proof").and_then(|v| v.as_str()).unwrap_or("").trim();
    let qr_verified = !room_id.is_empty()
        && !qr_proof.is_empty()
        && state
            .core
            .qr_room_keys
            .get(room_id)
            .and_then(|secret| decrypt_signal_payload(secret.value(), qr_proof).ok())
            .map(|pt| pt == peer_id.as_bytes())
            .unwrap_or(false);

    let pkt = LanBeaconPacket {
        proto: "whoosh-lan-v1".into(),
        peer_id: peer_id.to_string(),
        display_name: display_name.to_string(),
        device_type,
        fingerprint: fingerprint.clone(),
        tcp_port,
        http_port,
        dnd_enabled: false,
        sent_at_ms: now_millis(),
    };
    if qr_verified {
        state.core.record_direct_peer(pkt, ip);
    } else {
        state.core.record_beacon(pkt, ip);
    }

    Json(ApiResponse::ok(json!({
        "announced": true,
        "qr_verified": qr_verified,
        "online_peers": state.core.list_online_peers()
    })))
    .into_response()
}

async fn pending_offers_handler(State(state): State<Arc<AppState>>) -> Response {
    let offers = state.core.list_pending_offers();
    Json(ApiResponse::ok(json!({
        "pending_offers": offers
    })))
    .into_response()
}

async fn list_peers_handler(State(state): State<Arc<AppState>>) -> Response {
    let online = state.core.list_online_peers();
    let mut trusted_peers = state.core.store.list_trusted_peers().unwrap_or_default();
    for offline_known in state.core.list_offline_known_peers() {
        if !trusted_peers.iter().any(|tp| tp.peer_id == offline_known.peer_id) {
            trusted_peers.push(offline_known);
        }
    }
    let pending = state.core.list_pending_offers();
    let outgoing_pairs = state.core.list_outgoing_pairs();
    let prefs = state.core.store.get_prefs().ok();
    let identity = state.core.store.get_identity().ok();
    let transfers = state.core.store.list_transfers().unwrap_or_default();
    let active_tx = state.core.active_transfer.iter().next().map(|e| e.value().clone());
    let first_tx = active_tx.as_ref().or_else(|| transfers.first());

    let skin = prefs
        .as_ref()
        .map(|p| p.active_skin.clone())
        .unwrap_or_else(|| "Periwinkle & Sakura".into());
    let dev_name = prefs
        .as_ref()
        .map(|p| p.device_name.clone())
        .unwrap_or_else(|| "Whoosh Host".into());
    let default_target = prefs
        .as_ref()
        .map(|p| p.default_target_device.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| online.first().map(|p| p.display_name.clone()))
        .unwrap_or_else(|| "未设定".into());
    let peak = state.core.measured_peak_speed_label();

    let lan_discoverable = prefs.as_ref().map(|p| p.lan_discoverable).unwrap_or(true);
    let local_network_badge = if lan_discoverable {
        format!("本机：{dev_name} · UDP:45888 / TCP:{}", state.core.tcp_port)
    } else {
        format!("本机：{dev_name} · 仅邀请可见（已关闭局域网发现）")
    };

    Json(ApiResponse::ok(json!({
        "self_identity": identity,
        "self_tcp_port": state.core.tcp_port,
        "peers": online,
        "trusted_peers": trusted_peers,
        "pending_tofu": pending.first().cloned(),
        "pending_offers": pending,
        "outgoing_pairs": outgoing_pairs,
        "encrypt_file_transfer": prefs.as_ref().map(|p| p.encrypt_file_transfer).unwrap_or(true),
        "lan_discoverable": lan_discoverable,
        "peer_view_mode": prefs
            .as_ref()
            .map(|p| p.peer_view_mode.clone())
            .unwrap_or_else(|| "grid".into()),
        "notify_on_incoming_file": prefs
            .as_ref()
            .map(|p| p.notify_on_incoming_file)
            .unwrap_or(true),
        "auto_focus_on_incoming_file": prefs
            .as_ref()
            .map(|p| p.auto_focus_on_incoming_file)
            .unwrap_or(true),
        "incoming_clipboards": state.core.list_incoming_clipboards(),
        "system_alerts": state.core.list_system_alerts(),
        "active_skin_label": skin,
        "greeting_title": "Hey, Whoosh",
        "local_network_badge": local_network_badge,
        "online_peer_count": online.len().to_string(),
        "peak_speed": peak,
        "clipboard_target_hint": if default_target == "未设定" {
            "选取设备即可一键发送当前剪贴板".to_string()
        } else {
            format!("直接投送剪贴板文本至 {default_target}")
        },
        "clipboard_summary": "读取本机真实剪贴板内容并按分块直传",
        "default_target_label": format!("默认快速目标：{default_target}"),
        "island_sync_status": "本地传输节点与系统通道就绪",
        "live_transfer_target": active_tx
            .as_ref()
            .map(|t| {
                if t.direction == "send" {
                    format!("正在发送至 {} · {}%", t.peer_name, t.progress_pct)
                } else {
                    format!("正在接收来自 {} · {}%", t.peer_name, t.progress_pct)
                }
            })
            .unwrap_or_default(),
        "live_transfer_file_summary": first_tx
            .map(|t| format!("{} · {}", t.file_name, t.speed_label))
            .unwrap_or_default(),
        "desk_greeting": format!("Hey, {dev_name}"),
        "desk_lan_status": if online.is_empty() {
            "局域网广播监听中，等待附近 whoosh! 设备上线".to_string()
        } else {
            format!("已发现 {} 台局域网设备，拖拽或点击即可直传", online.len())
        }
    })))
    .into_response()
}

async fn desk_transfer_history_handler(State(state): State<Arc<AppState>>) -> Response {
    let transfers = match state.core.store.list_transfers() {
        Ok(list) => list,
        Err(e) => return api_error(e, "读取传输流水失败"),
    };
    let mut active_transfers: Vec<TransferRecord> = state
        .core
        .active_transfer
        .iter()
        .map(|e| e.value().clone())
        .collect();
    active_transfers.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
    let active_rx = active_transfers
        .iter()
        .find(|t| t.direction == "receive")
        .cloned();
    let active_tx = active_transfers
        .iter()
        .find(|t| t.direction == "send")
        .cloned();
    let active = active_rx
        .clone()
        .or_else(|| active_tx.clone())
        .or_else(|| transfers.first().cloned());

    let prefs = state.core.store.get_prefs().ok();
    Json(ApiResponse::ok(json!({
        "items": transfers,
        "transfers": transfers,
        "active_transfers": active_transfers,
        "active_receive": active_rx,
        "active_send": active_tx,
        "encrypt_file_transfer": prefs.map(|p| p.encrypt_file_transfer).unwrap_or(true),
        "system_alerts": state.core.list_system_alerts(),
        "desk_live_speed": active
            .as_ref()
            .map(|t| t.speed_label.clone())
            .unwrap_or_else(|| state.core.measured_peak_speed_label()),
        "desk_active_file": active
            .as_ref()
            .map(|t| t.file_name.clone())
            .unwrap_or_else(|| "当前无活跃传输任务".into())
    })))
    .into_response()
}

async fn mobile_history_handler(State(state): State<Arc<AppState>>) -> Response {
    let transfers = match state.core.store.list_transfers() {
        Ok(list) => list,
        Err(e) => return api_error(e, "读取移动历史记录失败"),
    };
    let peers = state.core.store.list_trusted_peers().unwrap_or_default();
    let prefs = state.core.store.get_prefs().ok();
    let trusted_cnt = peers
        .iter()
        .filter(|p| p.trust_level == TrustLevel::TrustedPermanent)
        .count();
    let first_name = transfers
        .first()
        .map(|t| t.file_name.clone())
        .unwrap_or_else(|| "暂无历史记录".into());
    let skin = prefs
        .as_ref()
        .map(|p| p.active_skin.clone())
        .unwrap_or_else(|| "Periwinkle & Sakura".into());
    let default_target = prefs
        .as_ref()
        .map(|p| p.default_target_device.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "未设定".into());

    Json(ApiResponse::ok(json!({
        "items": transfers,
        "peers": peers,
        "trusted_peer_count": format!("已信任设备 · {trusted_cnt} 台"),
        "history_item_name": first_name,
        "default_target_device": default_target,
        "active_skin_label": skin
    })))
    .into_response()
}

async fn clear_history_handler(State(state): State<Arc<AppState>>) -> Response {
    match state.core.store.clear_transfers() {
        Ok(()) => Json(ApiResponse::ok(json!({ "cleared": true }))).into_response(),
        Err(e) => api_error(e, "清空历史记录失败"),
    }
}

async fn delete_history_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let mut ids: Vec<String> = body
        .get("transfer_ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if let Some(single) = body.get("transfer_id").and_then(|v| v.as_str()) {
        if !single.is_empty() && !ids.iter().any(|x| x == single) {
            ids.push(single.to_string());
        }
    }
    let delete_local_files = body
        .get("delete_local_files")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    match state.core.store.delete_transfers(&ids, delete_local_files) {
        Ok(deleted) => Json(ApiResponse::ok(json!({
            "deleted": deleted,
            "items": state.core.store.list_transfers().unwrap_or_default(),
        })))
        .into_response(),
        Err(e) => api_error(e, "删除传输记录失败"),
    }
}

async fn hw_list_links_handler(State(state): State<Arc<AppState>>) -> Response {
    let usb_active = state.hw_usb_active.get("usb").map(|v| *v).unwrap_or(false);
    let ble_enabled = state.hw_usb_active.get("ble").map(|v| *v).unwrap_or(true);
    let report = probe_physical_links(usb_active, ble_enabled);
    let prefs = state.core.store.get_prefs().ok();
    let skin = prefs
        .map(|p| p.active_skin)
        .unwrap_or_else(|| "Periwinkle & Sakura".into());

    Json(ApiResponse::ok(json!({
        "usbmuxd_socket_present": report.usbmuxd_socket_present,
        "bluetooth_powered_on": report.bluetooth_powered_on,
        "links": report.links,
        "usb_tunnel_active": usb_active,
        "active_skin_label": skin
    })))
    .into_response()
}

async fn handshake_control_stream<R, W>(
    state: Arc<AppState>,
    device_key: String,
    read_half: R,
    mut write_half: W,
    pull_target: SocketAddr,
    transport_kind: &str,
    qr_auth: Option<(String, String)>,
) -> Option<String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let Ok(own_id) = state.core.store.get_identity() else {
        return None;
    };
    let own_name = state
        .core
        .store
        .get_prefs()
        .map(|p| p.device_name)
        .unwrap_or_else(|_| "Whoosh Desktop".into());
    let web_port = std::env::var("WHOOSH_WEB_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(5179);
    let (default_lan_ip, _) = detect_network_candidates(web_port);

    let mut hello = json!({
        "packet_kind": "usb_hello",
        "transport": transport_kind,
        "peer_id": own_id.peer_id,
        "display_name": own_name,
        "device_type": "desktop",
        "fingerprint": own_id.fingerprint,
        "tcp_port": state.core.tcp_port,
        "http_port": state.core.http_port,
        "lan_ip": default_lan_ip,
    });
    if let Some((rid, proof)) = qr_auth {
        hello["room_id"] = Value::String(rid);
        hello["qr_proof"] = Value::String(proof);
    }
    let mut hello_line = serde_json::to_string(&hello).ok()?;
    hello_line.push('\n');
    if write_half.write_all(hello_line.as_bytes()).await.is_err()
        || write_half.flush().await.is_err()
    {
        return None;
    }

    let mut reader = BufReader::new(read_half);
    let mut ack_line = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut ack_line)).await;
    if !matches!(read_res, Ok(Ok(n)) if n > 0) {
        return None;
    }
    let ack: Value = serde_json::from_str(&ack_line).ok()?;
    let peer_id = ack.get("peer_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if peer_id.is_empty() || peer_id == own_id.peer_id {
        return None;
    }
    let display_name = ack
        .get("display_name")
        .and_then(|v| v.as_str())
        .unwrap_or("Whoosh Mobile")
        .to_string();
    let fingerprint = ack
        .get("fingerprint")
        .and_then(|v| v.as_str())
        .unwrap_or("sha256:mobile")
        .to_string();
    let device_type = ack
        .get("device_type")
        .and_then(|v| v.as_str())
        .unwrap_or("mobile")
        .to_string();

    let beacon_pkt = LanBeaconPacket {
        proto: "whoosh-lan-v1".into(),
        peer_id: peer_id.clone(),
        display_name,
        device_type,
        fingerprint,
        tcp_port: pull_target.port(),
        http_port: 0,
        dnd_enabled: false,
        sent_at_ms: now_millis(),
    };
    if transport_kind == "usb_direct" {
        state.core.record_usb_peer(beacon_pkt, "127.0.0.1".to_string());
        state
            .usb_peer_by_key
            .insert(device_key.clone(), peer_id.clone());
    } else {
        state
            .core
            .record_direct_peer(beacon_pkt, normalize_ip_addr(pull_target.ip()).to_string());
    }

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let tx_w = tx.clone();
    let tx_pong = tx.clone();
    let tx_r = tx.clone();
    state.core.usb_tx_channels.insert(peer_id.clone(), tx);

    let state_w = state.clone();
    let pid_w = peer_id.clone();
    let dk_w = device_key.clone();
    let h_w = tokio::spawn(async move {
        let mut ping_interval = tokio::time::interval(Duration::from_secs(5));
        ping_interval.tick().await;
        loop {
            tokio::select! {
                maybe_msg = rx.recv() => {
                    let Some(msg) = maybe_msg else { break; };
                    if write_half.write_all(msg.as_bytes()).await.is_err()
                        || write_half.flush().await.is_err()
                    {
                        break;
                    }
                    if msg.contains("\"usb_bye\"") {
                        let _ = write_half.shutdown().await;
                        break;
                    }
                }
                _ = ping_interval.tick() => {
                    if write_half.write_all(b"{\"packet_kind\":\"usb_ping\"}\n").await.is_err()
                        || write_half.flush().await.is_err()
                    {
                        break;
                    }
                }
            }
        }
        let was_current = state_w
            .core
            .usb_tx_channels
            .remove_if(&pid_w, |_, cur| cur.same_channel(&tx_w))
            .is_some();
        if was_current {
            state_w.usb_bridge_proxies.remove(&dk_w);
            if state_w
                .core
                .live_peers
                .get(&pid_w)
                .map(|e| e.device.transport == whoosh_protocol::TransportKind::UsbDirect)
                .unwrap_or(false)
            {
                state_w.core.live_peers.remove(&pid_w);
            }
        }
    })
    .abort_handle();

    let state_r = state.clone();
    let pid_r = peer_id.clone();
    let dk_r = device_key.clone();
    let peer_ip_str = pull_target.ip().to_string();
    let is_usb_transport = transport_kind == "usb_direct";
    let h_r = tokio::spawn(async move {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&line) {
                        let kind = val.get("packet_kind").and_then(|v| v.as_str()).unwrap_or("");
                        if kind == "usb_ping" {
                            if let Some(mut entry) = state_r.core.live_peers.get_mut(&pid_r) {
                                entry.last_seen = std::time::Instant::now();
                            }
                            let _ = tx_pong.send("{\"packet_kind\":\"usb_pong\"}\n".to_string());
                        } else if kind == "usb_pong" {
                            if let Some(mut entry) = state_r.core.live_peers.get_mut(&pid_r) {
                                entry.last_seen = std::time::Instant::now();
                            }
                        } else if kind == "usb_bye" {
                            break;
                        } else if matches!(kind, "chat_msg" | "chat_group_invite" | "chat_read_ack" | "chat_seen_ack") {
                            state_r
                                .core
                                .handle_incoming_chat_packet(val, peer_ip_str.clone());
                        } else if kind == "clipboard_push" {
                            state_r
                                .core
                                .handle_incoming_clipboard_packet(val, peer_ip_str.clone());
                        } else if kind == "usb_pull_request" {
                            let pull_id = val
                                .get("pull_id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            if !pull_id.is_empty() {
                                let state_p = state_r.clone();
                                let dial_target = if is_usb_transport {
                                    pull_target
                                } else {
                                    state_r
                                        .core
                                        .live_peers
                                        .get(&pid_r)
                                        .and_then(|e| {
                                            let ip = e.device.ip_addr.trim();
                                            let port = e.device.tcp_port;
                                            if ip.is_empty() || port == 0 {
                                                None
                                            } else if ip.contains(':') {
                                                format!("[{ip}]:{port}").parse::<SocketAddr>().ok()
                                            } else {
                                                format!("{ip}:{port}").parse::<SocketAddr>().ok()
                                            }
                                        })
                                        .unwrap_or(pull_target)
                                };
                                tokio::spawn(async move {
                                    let Ok(Ok(mut stream)) = tokio::time::timeout(
                                        Duration::from_secs(3),
                                        tokio::net::TcpStream::connect(dial_target),
                                    )
                                    .await
                                    else {
                                        return;
                                    };
                                    let ready_line = format!(
                                        "{{\"packet_kind\":\"usb_pull_ready\",\"pull_id\":\"{pull_id}\"}}\n"
                                    );
                                    if stream.write_all(ready_line.as_bytes()).await.is_err()
                                        || stream.flush().await.is_err()
                                    {
                                        return;
                                    }
                                    let _ = state_p
                                        .core
                                        .handle_incoming_stream(stream, dial_target)
                                        .await;
                                });
                            }
                        }
                    }
                }
            }
        }
        let was_current = state_r
            .core
            .usb_tx_channels
            .remove_if(&pid_r, |_, cur| cur.same_channel(&tx_r))
            .is_some();
        if was_current {
            state_r.usb_bridge_proxies.remove(&dk_r);
            if state_r
                .core
                .live_peers
                .get(&pid_r)
                .map(|e| e.device.transport == whoosh_protocol::TransportKind::UsbDirect)
                .unwrap_or(false)
            {
                state_r.core.live_peers.remove(&pid_r);
            } else if whoosh_core::WhooshCoreNode::probe_whoosh_peer_addr(
                pull_target,
                Duration::from_millis(800),
            )
            .await
            .is_none()
            {
                state_r.core.live_peers.remove(&pid_r);
            }
            if let Some((_, handles)) = state_r.usb_task_aborts.remove(&dk_r) {
                for h in handles {
                    h.abort();
                }
            }
        }
    })
    .abort_handle();

    state
        .usb_task_aborts
        .entry(device_key)
        .or_default()
        .extend([h_w, h_r]);

    Some(peer_id)
}

#[cfg(unix)]
async fn bridge_ios_usbmux_device(state: Arc<AppState>, device_id: u32, serial: String) -> Option<String> {
    let dev_key = format!("ios:{device_id}:{serial}");
    if state.usb_bridge_proxies.contains_key(&dev_key) {
        return None;
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
    let proxy_port = listener.local_addr().ok()?.port();

    // Verify we can reach Whoosh mobile's port 45889 over USB first via native UnixStream
    let ctrl_unix = tokio::task::spawn_blocking(move || {
        whoosh_hwlink::connect_usbmuxd_tcp(device_id, LAN_TRANSFER_PORT)
    })
    .await
    .ok()?
    .ok()?;
    let _ = ctrl_unix.set_nonblocking(true);
    let ctrl_stream = tokio::net::UnixStream::from_std(ctrl_unix).ok()?;
    let (read_half, write_half) = tokio::io::split(ctrl_stream);

    state.usb_bridge_proxies.insert(dev_key.clone(), "active".into());
    let state_accept = state.clone();
    let dk_accept = dev_key.clone();
    let h_accept = tokio::spawn(async move {
        while state_accept.hw_usb_active.get("usb").map(|v| *v).unwrap_or(false)
            && state_accept.usb_bridge_proxies.contains_key(&dk_accept)
        {
            match tokio::time::timeout(Duration::from_secs(2), listener.accept()).await {
                Ok(Ok((mut client_stream, _))) => {
                    tokio::spawn(async move {
                        let Ok(Ok(u_stream)) = tokio::task::spawn_blocking(move || {
                            whoosh_hwlink::connect_usbmuxd_tcp(device_id, LAN_TRANSFER_PORT)
                        })
                        .await
                        else {
                            return;
                        };
                        let _ = u_stream.set_nonblocking(true);
                        if let Ok(mut target_stream) = tokio::net::UnixStream::from_std(u_stream) {
                            let _ = tokio::io::copy_bidirectional(&mut client_stream, &mut target_stream).await;
                        }
                    });
                }
                Ok(Err(_)) => break,
                Err(_) => continue,
            }
        }
    })
    .abort_handle();
    state
        .usb_task_aborts
        .entry(dev_key.clone())
        .or_default()
        .push(h_accept);

    let pull_target = SocketAddr::from(([127, 0, 0, 1], proxy_port));
    let peer_id = handshake_control_stream(
        state.clone(),
        dev_key.clone(),
        read_half,
        write_half,
        pull_target,
        "usb_direct",
        None,
    )
    .await;
    if peer_id.is_none() {
        state.usb_bridge_proxies.remove(&dev_key);
        if let Some((_, handles)) = state.usb_task_aborts.remove(&dev_key) {
            for h in handles {
                h.abort();
            }
        }
    }
    peer_id
}

async fn run_usb_bridge_pass(state: &Arc<AppState>) -> usize {
    let mut newly_connected = 0usize;

    #[cfg(unix)]
    {
        let ios_devs = tokio::task::spawn_blocking(list_usbmuxd_usb_devices)
            .await
            .unwrap_or_default();
        for dev in ios_devs {
            if bridge_ios_usbmux_device(state.clone(), dev.device_id, dev.serial_number)
                .await
                .is_some()
            {
                newly_connected += 1;
            }
        }
    }

    let report = probe_physical_links(true, true);
    for link in report.links.iter().filter(|l| l.link_id.starts_with("adb-")) {
        let serial = link.link_id.trim_start_matches("adb-").to_string();
        let _ = open_adb_reverse_tunnel(&serial, state.core.http_port, state.core.http_port);
        let _ = open_adb_reverse_tunnel(&serial, state.core.tcp_port, state.core.tcp_port);

        let dev_key = format!("adb:{serial}");
        if state.usb_bridge_proxies.contains_key(&dev_key) {
            continue;
        }
        let local_port = 53318u16;
        if open_adb_forward_tunnel(&serial, local_port, LAN_TRANSFER_PORT).is_ok() {
            if let Ok(Ok(stream)) = tokio::time::timeout(
                Duration::from_secs(2),
                tokio::net::TcpStream::connect(("127.0.0.1", local_port)),
            )
            .await
            {
                state.usb_bridge_proxies.insert(dev_key.clone(), serial.clone());
                let (r, w) = tokio::io::split(stream);
                let pull_target = SocketAddr::from(([127, 0, 0, 1], local_port));
                if handshake_control_stream(
                    state.clone(),
                    dev_key.clone(),
                    r,
                    w,
                    pull_target,
                    "usb_direct",
                    None,
                )
                .await
                .is_some()
                {
                    newly_connected += 1;
                } else {
                    state.usb_bridge_proxies.remove(&dev_key);
                }
            }
        }
    }

    newly_connected
}

async fn hw_open_usb_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let enable_usb = body
        .get("enable_usb")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let strict = body.get("strict").and_then(|v| v.as_bool()).unwrap_or(false);
    if let Some(ble) = body.get("enable_ble").and_then(|v| v.as_bool()) {
        state.hw_usb_active.insert("ble".into(), ble);
    }
    let ble_enabled = state.hw_usb_active.get("ble").map(|v| *v).unwrap_or(true);
    let report = probe_physical_links(enable_usb, ble_enabled);

    if strict && enable_usb {
        if let Err(err) = validate_usb_tunnel_activation(&report) {
            return api_error(err, "未检测到已连接的物理 USB 设备 (usbmuxd/ADB)");
        }
    }

    state.hw_usb_active.insert("usb".into(), enable_usb);

    if enable_usb {
        run_usb_bridge_pass(&state).await;
        if !state.usb_watcher_running.swap(true, Ordering::SeqCst) {
            let st = state.clone();
            tokio::spawn(async move {
                while st.hw_usb_active.get("usb").map(|v| *v).unwrap_or(false) {
                    run_usb_bridge_pass(&st).await;
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                st.usb_watcher_running.store(false, Ordering::SeqCst);
            });
        }
    } else {
        // Notify physical USB peers over active USB channels before closing TCP proxies & streams
        let mut usb_peer_ids: Vec<String> = state
            .core
            .live_peers
            .iter()
            .filter(|e| e.value().device.transport == whoosh_protocol::TransportKind::UsbDirect)
            .map(|e| e.key().clone())
            .collect();
        for entry in state.usb_peer_by_key.iter() {
            if (entry.key().starts_with("ios:") || entry.key().starts_with("adb:"))
                && !usb_peer_ids.contains(entry.value())
            {
                usb_peer_ids.push(entry.value().clone());
            }
        }
        for pid in &usb_peer_ids {
            if let Some(entry) = state.core.usb_tx_channels.get(pid) {
                let _ = entry.value().send("{\"packet_kind\":\"usb_bye\"}\n".to_string());
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;

        let usb_proxy_keys: Vec<String> = state
            .usb_bridge_proxies
            .iter()
            .filter(|e| e.key().starts_with("ios:") || e.key().starts_with("adb:"))
            .map(|e| e.key().clone())
            .collect();
        for k in &usb_proxy_keys {
            state.usb_peer_by_key.remove(k);
            if let Some((_, serial)) = state.usb_bridge_proxies.remove(k) {
                if k.starts_with("adb:") {
                    let _ = close_adb_reverse_tunnel(&serial, state.core.http_port);
                    let _ = close_adb_reverse_tunnel(&serial, state.core.tcp_port);
                }
            }
            if let Some((_, handles)) = state.usb_task_aborts.remove(k) {
                for h in handles {
                    h.abort();
                }
            }
        }
        let _ = close_adb_forward_tunnel(53318);
        for pid in usb_peer_ids {
            state.core.usb_tx_channels.remove(&pid);
            state.core.live_peers.remove(&pid);
        }
    }

    let usb_peer_count = state.core.usb_tx_channels.len();
    let updated_report = probe_physical_links(enable_usb, ble_enabled);

    Json(ApiResponse::ok(json!({
        "usb_tunnel_active": enable_usb,
        "usb_connected_peers": usb_peer_count,
        "links": updated_report.links,
        "transport": "usb_direct"
    })))
    .into_response()
}

async fn kvm_get_handler(State(state): State<Arc<AppState>>) -> Response {
    state.sync_kvm_controller_engine().await;
    if state.core.kvm_service_enabled.load(Ordering::Relaxed) {
        let should_probe = state
            .core
            .kvm_last_probe_at
            .lock()
            .ok()
            .map(|g| g.map(|t| t.elapsed() > Duration::from_secs(4)).unwrap_or(true))
            .unwrap_or(false);
        if should_probe {
            let core = state.core.clone();
            tokio::spawn(async move {
                let _ = core.probe_kvm_peers().await;
            });
        }
    }
    Json(ApiResponse::ok(state.build_kvm_state_json())).into_response()
}

#[derive(Deserialize)]
struct PartialKvmPatch {
    master_enabled: Option<bool>,
    clipboard_sync: Option<bool>,
    edge_debounce_ms: Option<u32>,
    screens: Option<Vec<ScreenRect>>,
}

async fn kvm_layout_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let mut current: KvmLayoutConfig = state
        .core
        .store
        .get_kv_json::<KvmLayoutConfig>("kvm_layout")
        .ok()
        .flatten()
        .unwrap_or_else(probe_local_kvm_layout);

    if !bytes.is_empty() {
        if let Ok(patch) = serde_json::from_slice::<PartialKvmPatch>(&bytes) {
            if let Some(m) = patch.master_enabled {
                if let Err(err) = state.set_kvm_service_enabled(m).await {
                    return api_error(WhooshErrorCode::Dsk500IoFailure, err);
                }
                current.master_enabled = m;
            }
            if let Some(c) = patch.clipboard_sync {
                current.clipboard_sync = c;
            }
            if let Some(d) = patch.edge_debounce_ms {
                current.edge_debounce_ms = d;
            }
            if let Some(s) = patch.screens {
                current.screens = s;
            }
        }
    }
    if let Err(e) = validate_kvm_layout(&current.screens) {
        return api_error(e, "显示器布局存在几何重叠或无效尺寸 (KVM_400)");
    }
    if let Err(e) = state.core.store.put_kv_json("kvm_layout", &current) {
        return api_error(e, "持久化 KVM 布局失败");
    }

    Json(ApiResponse::ok(json!({
        "layout": current,
        "saved": true
    })))
    .into_response()
}

async fn kvm_service_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(!state.core.kvm_service_enabled.load(Ordering::Relaxed));

    if let Err(err) = state.set_kvm_service_enabled(enabled).await {
        return api_error(WhooshErrorCode::Dsk500IoFailure, err);
    }
    if enabled {
        let _ = state.core.probe_kvm_peers().await;
    }
    Json(ApiResponse::ok(state.build_kvm_state_json())).into_response()
}

async fn kvm_probe_peers_handler(State(state): State<Arc<AppState>>) -> Response {
    let eligible_peers = state.core.probe_kvm_peers().await;
    Json(ApiResponse::ok(json!({
        "eligible_peers": eligible_peers
    })))
    .into_response()
}

async fn kvm_session_request_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let target_peer_id = body
        .get("target_peer_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if target_peer_id.is_empty() {
        return api_error(WhooshErrorCode::Hw404DeviceNotFound, "请选择目标跨屏设备");
    }
    let placement = body
        .get("placement")
        .and_then(|v| v.as_str())
        .unwrap_or("right")
        .to_string();
    if !matches!(placement.as_str(), "left" | "right" | "top" | "bottom") {
        return api_error(WhooshErrorCode::Kvm400ScreenOverlap, "无效的屏幕方位参数");
    }
    let clipboard_sync = body
        .get("clipboard_sync")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let edge_debounce_ms = body
        .get("edge_debounce_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(120) as u32;

    let screens_rects: Vec<ScreenRect> = body
        .get("screens")
        .and_then(|v| serde_json::from_value::<Vec<ScreenRect>>(v.clone()).ok())
        .unwrap_or_default();

    let final_rects = if screens_rects.is_empty() {
        let (lw, lh) = state
            .core
            .kvm_local_screen
            .lock()
            .map(|g| *g)
            .unwrap_or((2560, 1440));
        let (rw, rh) = state
            .core
            .kvm_peer_probes
            .get(target_peer_id)
            .map(|p| (p.screen_width, p.screen_height))
            .unwrap_or((1920, 1080));
        let (rx, ry) = match placement.as_str() {
            "left" => (-rw, 0),
            "top" => (0, -rh),
            "bottom" => (0, lh),
            _ => (lw, 0),
        };
        vec![
            ScreenRect {
                id: "local".into(),
                label: "本机 (主控)".into(),
                role: "controller".into(),
                x: 0,
                y: 0,
                width: lw,
                height: lh,
                edge_hint: placement.clone(),
            },
            ScreenRect {
                id: target_peer_id.to_string(),
                label: "目标设备 (被控)".into(),
                role: "controlled".into(),
                x: rx,
                y: ry,
                width: rw,
                height: rh,
                edge_hint: placement.clone(),
            },
        ]
    } else {
        screens_rects
    };

    if let Err(e) = validate_kvm_layout(&final_rects) {
        return api_error(e, "显示器编排存在重叠或无效分辨率 (KVM_400)");
    }

    let screens_json: Vec<Value> = final_rects
        .iter()
        .filter_map(|s| serde_json::to_value(s).ok())
        .collect();

    state.kvm_tx_packets.store(0, Ordering::Relaxed);
    match state
        .core
        .send_kvm_arrange_offer(
            target_peer_id,
            placement,
            screens_json,
            clipboard_sync,
            edge_debounce_ms,
        )
        .await
    {
        Ok(session) => {
            if session.status == "active" {
                state.sync_kvm_controller_engine().await;
            }
            Json(ApiResponse::ok(json!({ "session": session }))).into_response()
        }
        Err((code, msg)) => api_error(code, msg),
    }
}

async fn kvm_session_respond_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let session_id = body
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let accepted = body
        .get("accepted")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let trust_peer = body
        .get("trust_peer")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    if accepted {
        if let Err(err) = state.set_kvm_service_enabled(true).await {
            return api_error(WhooshErrorCode::Dsk500IoFailure, err);
        }
    }

    match state
        .core
        .respond_kvm_arrange_offer(session_id, accepted, reason)
        .await
    {
        Ok(session) => {
            if accepted && trust_peer {
                if let Some(ref sess) = session {
                    state.core.set_kvm_peer_trusted(&sess.peer_id, true);
                }
            }
            Json(ApiResponse::ok(json!({
                "accepted": accepted,
                "trusted_peers": state.core.list_kvm_trusted_peers(),
                "session": session
            })))
            .into_response()
        }
        Err((code, msg)) => api_error(code, msg),
    }
}

async fn kvm_trust_update_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let peer_id = body
        .get("peer_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if peer_id.is_empty() {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "缺少 peer_id 参数");
    }
    let trusted = body
        .get("trusted")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let trusted_peers = state.core.set_kvm_peer_trusted(peer_id, trusted);
    Json(ApiResponse::ok(json!({
        "peer_id": peer_id,
        "trusted": trusted,
        "trusted_peers": trusted_peers
    })))
    .into_response()
}

async fn kvm_session_stop_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    // Best-effort panic release datagram if controller is stopping an active session
    let _ = state
        .send_kvm_datagram_for_active_session(KvmDatagram {
            kind: 0xFF,
            dx: 0,
            dy: 0,
            wheel: 0,
            keycode: 0,
            modifiers: 0,
        })
        .await;
    {
        let mut cli_guard = state.kvm_relay_client.lock().await;
        *cli_guard = None;
    }
    {
        let mut eng_guard = state.kvm_controller_engine.lock().await;
        if let Some((_, mut eng)) = eng_guard.take() {
            eng.shutdown();
        }
    }
    let _ = state.core.stop_kvm_session(reason).await;
    Json(ApiResponse::ok(json!({ "stopped": true }))).into_response()
}

async fn kvm_open_accessibility_handler() -> Response {
    let opened = open_accessibility_settings();
    Json(ApiResponse::ok(json!({ "opened": opened }))).into_response()
}

#[derive(Deserialize)]
struct KvmInputPayload {
    kind: u8,
    #[serde(default)]
    dx: i16,
    #[serde(default)]
    dy: i16,
    #[serde(default)]
    wheel: i16,
    #[serde(default)]
    keycode: u32,
    #[serde(default)]
    modifiers: u16,
}

async fn kvm_send_input_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let Ok(payload) = serde_json::from_slice::<KvmInputPayload>(&bytes) else {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "输入数据包格式无效");
    };
    let dg = KvmDatagram {
        kind: payload.kind,
        dx: payload.dx,
        dy: payload.dy,
        wheel: payload.wheel,
        keycode: payload.keycode,
        modifiers: payload.modifiers,
    };
    match state.send_kvm_datagram_for_active_session(dg).await {
        Ok(()) => Json(ApiResponse::ok(json!({ "sent": true }))).into_response(),
        Err(msg) => api_error(WhooshErrorCode::Kvm403PermissionRequired, msg),
    }
}

async fn kvm_ws_handler(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> Response {
    ws.on_upgrade(move |socket| handle_kvm_ws_socket(socket, state))
}

async fn handle_kvm_ws_socket(socket: WebSocket, state: Arc<AppState>) {
    let (_sender, mut receiver) = socket.split();
    while let Some(Ok(msg)) = receiver.next().await {
        match msg {
            Message::Text(txt) => {
                if let Ok(payload) = serde_json::from_str::<KvmInputPayload>(&txt) {
                    let dg = KvmDatagram {
                        kind: payload.kind,
                        dx: payload.dx,
                        dy: payload.dy,
                        wheel: payload.wheel,
                        keycode: payload.keycode,
                        modifiers: payload.modifiers,
                    };
                    let _ = state.send_kvm_datagram_for_active_session(dg).await;
                }
            }
            Message::Binary(bin) => {
                if let Ok(dg) = KvmDatagram::decode(&bin) {
                    let _ = state.send_kvm_datagram_for_active_session(dg).await;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct QrEndpointBundle {
    #[serde(default)]
    v: u8,
    #[serde(default)]
    p: String,
    #[serde(default)]
    n: String,
    #[serde(default)]
    fp: String,
    #[serde(default)]
    dt: String,
    #[serde(default)]
    t: u16,
    #[serde(default)]
    h: u16,
    #[serde(default)]
    w: u16,
    #[serde(default)]
    ips: Vec<String>,
}

fn generate_random_signal_key() -> String {
    let raw = *uuid::Uuid::new_v4().as_bytes();
    URL_SAFE_NO_PAD.encode(raw)
}

fn parse_query_kv(input: &str, out: &mut std::collections::HashMap<String, String>) {
    for pair in input.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode_str(k), percent_decode_str(v));
    }
}

fn parse_direct_peer_url(
    raw: &str,
) -> Option<(
    String,
    String,
    u16,
    std::collections::HashMap<String, String>,
    String,
)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let (before_hash, fragment) = without_scheme
        .split_once('#')
        .unwrap_or((without_scheme, ""));
    let (authority_and_path, query) = before_hash.split_once('?').unwrap_or((before_hash, ""));
    let authority = authority_and_path.split('/').next().unwrap_or("");
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        if let Some((ip_part, rest)) = after_bracket.split_once(']') {
            let parsed_port = rest
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(0);
            (ip_part.to_string(), parsed_port)
        } else {
            (authority.to_string(), 0)
        }
    } else if authority.matches(':').count() == 1 {
        let (h, p) = authority.split_once(':').unwrap();
        let parsed_port = p.parse::<u16>().unwrap_or(0);
        (h.to_string(), parsed_port)
    } else {
        (authority.to_string(), 0)
    };
    let mut params = std::collections::HashMap::new();
    parse_query_kv(query, &mut params);
    let mut frag_params = std::collections::HashMap::new();
    parse_query_kv(fragment, &mut frag_params);
    let secret_key = frag_params
        .get("key")
        .cloned()
        .or_else(|| params.get("key").cloned())
        .unwrap_or_default();
    let room_id = params.get("r").cloned().unwrap_or_default();
    Some((room_id, host, port, params, secret_key))
}

fn prioritize_candidate_ips(
    ips: &[String],
    local_lan: Option<std::net::Ipv4Addr>,
) -> Vec<String> {
    let mut scored: Vec<(u8, usize, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let local_octets = local_lan.map(|ip| ip.octets());
    for (idx, raw) in ips.iter().enumerate() {
        let trimmed = raw.trim();
        let Some(parsed) = parse_ip_literal(trimmed) else {
            continue;
        };
        let canonical = parsed.to_string();
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let score = match parsed {
            std::net::IpAddr::V4(v4) => {
                if v4.is_loopback() {
                    3
                } else if v4.is_private() {
                    if let Some(lo) = local_octets {
                        let vo = v4.octets();
                        if lo[0] == vo[0] && lo[1] == vo[1] && lo[2] == vo[2] {
                            0
                        } else {
                            1
                        }
                    } else {
                        1
                    }
                } else {
                    2
                }
            }
            std::net::IpAddr::V6(v6) => {
                if v6.is_loopback() {
                    3
                } else if (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
                {
                    1
                } else {
                    2
                }
            }
        };
        scored.push((score, idx, canonical));
    }
    scored.sort_by_key(|(s, idx, _)| (*s, *idx));
    scored.into_iter().map(|(_, _, ip)| ip).collect()
}

async fn fetch_remote_whoosh_health(host: &str, http_port: u16) -> Option<WhooshProbePeerInfo> {
    let target_addr = parse_host_port(host, http_port)?;
    let Ok(Ok(mut stream)) = tokio::time::timeout(
        Duration::from_millis(850),
        tokio::net::TcpStream::connect(target_addr),
    )
    .await
    else {
        return None;
    };
    let host_hdr = format_host_port(host, http_port);
    let req = format!("GET /v1/health HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\n\r\n");
    if tokio::time::timeout(Duration::from_millis(500), stream.write_all(req.as_bytes()))
        .await
        .is_err()
    {
        return None;
    }
    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    let _ = tokio::time::timeout(Duration::from_millis(850), async {
        while raw.len() < 4096 {
            match stream.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
        }
    })
    .await;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .or_else(|| text.split_once("\n\n"))?;
    let status = head.lines().next().unwrap_or("");
    if !status.contains(" 200 ") && !status.ends_with(" 200") {
        return None;
    }
    let val: Value = serde_json::from_str(body.trim()).ok()?;
    if val.get("success").and_then(|s| s.as_bool()) != Some(true) {
        return None;
    }
    let data = val.get("data").unwrap_or(&Value::Null);
    let service = data.get("service").and_then(|v| v.as_str()).unwrap_or("");
    let device_type = if let Some(dt) = data.get("device_type").and_then(|v| v.as_str()) {
        dt.trim().to_string()
    } else if service == "whoosh-signaling" {
        "desktop".to_string()
    } else {
        "mobile".to_string()
    };
    Some(WhooshProbePeerInfo {
        peer_id: data
            .get("peer_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        display_name: data
            .get("device_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        device_type,
        fingerprint: data
            .get("fingerprint")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        tcp_port: data
            .get("tcp_port")
            .and_then(|v| v.as_u64())
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(0),
        http_port: data
            .get("http_port")
            .and_then(|v| v.as_u64())
            .and_then(|v| u16::try_from(v).ok())
            .filter(|p| *p > 0)
            .unwrap_or(http_port),
    })
}

async fn verify_http_health_endpoint(host: &str, http_port: u16) -> bool {
    fetch_remote_whoosh_health(host, http_port).await.is_some()
}

fn merge_probe_peer_info(
    primary: Option<WhooshProbePeerInfo>,
    secondary: Option<WhooshProbePeerInfo>,
) -> Option<WhooshProbePeerInfo> {
    match (primary, secondary) {
        (Some(mut a), Some(b)) => {
            if a.peer_id.is_empty() {
                a.peer_id = b.peer_id;
            }
            if a.display_name.is_empty() {
                a.display_name = b.display_name;
            }
            if a.device_type.is_empty() {
                a.device_type = b.device_type;
            }
            if a.fingerprint.is_empty() {
                a.fingerprint = b.fingerprint;
            }
            if a.tcp_port == 0 {
                a.tcp_port = b.tcp_port;
            }
            if a.http_port == 0 {
                a.http_port = b.http_port;
            }
            Some(a)
        }
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

async fn probe_manual_ip_peer(host: &str, url_port: u16) -> Option<WhooshProbePeerInfo> {
    let timeout_dur = Duration::from_millis(950);
    if url_port > 0 {
        let tcp_fut = async {
            let addr = parse_host_port(host, url_port)?;
            WhooshCoreNode::probe_whoosh_peer_info(addr, timeout_dur).await
        };
        let http_fut = fetch_remote_whoosh_health(host, url_port);
        let (tcp_res, http_res) = tokio::join!(tcp_fut, http_fut);
        return merge_probe_peer_info(http_res, tcp_res);
    }

    let default_tcp_fut = async {
        let addr = parse_host_port(host, 45889)?;
        WhooshCoreNode::probe_whoosh_peer_info(addr, timeout_dur).await
    };
    let default_http_fut = fetch_remote_whoosh_health(host, 8080);
    let (tcp_res, http_res) = tokio::join!(default_tcp_fut, default_http_fut);
    merge_probe_peer_info(http_res, tcp_res)
}

async fn announce_self_to_remote_http(
    state: &Arc<AppState>,
    host: &str,
    http_port: u16,
    room_id: &str,
    qr_proof: Option<&str>,
) {
    let Some(target_addr) = parse_host_port(host, http_port) else {
        return;
    };
    let Ok(own_id) = state.core.store.get_identity() else {
        return;
    };
    let own_name = state
        .core
        .store
        .get_prefs()
        .map(|p| p.device_name)
        .unwrap_or_else(|_| "Whoosh Desktop".into());
    let web_port = std::env::var("WHOOSH_WEB_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(5179);
    let (default_lan_ip, _) = detect_network_candidates(web_port);
    let mut payload = json!({
        "peer_id": own_id.peer_id,
        "display_name": own_name,
        "device_type": "desktop",
        "fingerprint": own_id.fingerprint,
        "tcp_port": state.core.tcp_port,
        "http_port": state.core.http_port,
        "ip_addr": default_lan_ip,
    });
    if !room_id.is_empty() {
        payload["room_id"] = Value::String(room_id.to_string());
    }
    if let Some(proof) = qr_proof {
        payload["qr_proof"] = Value::String(proof.to_string());
    }
    let body = payload.to_string();
    let host_hdr = format_host_port(host, http_port);
    let req = format!(
        "POST /v1/ipc/discovery.announce HTTP/1.1\r\nHost: {host_hdr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    if let Ok(Ok(mut stream)) = tokio::time::timeout(
        Duration::from_millis(900),
        tokio::net::TcpStream::connect(target_addr),
    )
    .await
    {
        let _ = tokio::time::timeout(Duration::from_millis(600), stream.write_all(req.as_bytes())).await;
    }
}

async fn scan_or_join_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let url = body.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
    let probe_only = body
        .get("probe_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let parsed_url = parse_direct_peer_url(url);

    let room_id = parsed_url
        .as_ref()
        .map(|(r, _, _, _, _)| r.clone())
        .filter(|s| is_valid_room_id(s))
        .unwrap_or_else(generate_room_id);

    let (tx, _) = broadcast::channel(512);
    state.rooms.entry(room_id.clone()).or_insert(RoomSlot {
        peer_count: 1,
        locked: false,
        last_active: Instant::now(),
        relay_tx: tx,
    });

    if let Some((_, _, _, ref params, ref secret_key)) = parsed_url {
        if let Some(ep) = params.get("ep").filter(|s| !s.is_empty()) {
            if secret_key.is_empty() {
                return api_error(
                    WhooshErrorCode::Sig400InvalidRoomFormat,
                    "配对链接缺少解密密钥 (#key=)，无法解析地址列表",
                );
            }
            let Ok(pt) = decrypt_signal_payload(secret_key, ep) else {
                return api_error(
                    WhooshErrorCode::Sig400InvalidRoomFormat,
                    "无法解密配对链接，请确认链接完整或重新生成二维码",
                );
            };
            let Ok(bundle) = serde_json::from_slice::<QrEndpointBundle>(&pt) else {
                return api_error(
                    WhooshErrorCode::Sig400InvalidRoomFormat,
                    "加密配对数据格式无效",
                );
            };
            if let Ok(self_id) = state.core.store.get_identity() {
                if !bundle.p.is_empty() && bundle.p == self_id.peer_id {
                    return api_error(
                        WhooshErrorCode::Sig400InvalidRoomFormat,
                        "不能接入本机生成的配对链接",
                    );
                }
            }
            let local_lan = probe_default_route_ipv4();
            let ordered_ips = prioritize_candidate_ips(&bundle.ips, local_lan);
            if ordered_ips.is_empty() {
                return api_error(
                    WhooshErrorCode::Sig400InvalidRoomFormat,
                    "加密载荷中不包含任何可用网络地址",
                );
            }
            let total_candidates = ordered_ips.len();
            if bundle.w > 0 && (bundle.dt == "web" || (bundle.t == 0 && bundle.h == 0)) {
                for (attempt_idx, ip) in ordered_ips.iter().enumerate() {
                    if verify_http_health_endpoint(ip, bundle.w).await {
                        return Json(ApiResponse::ok(json!({
                            "room_id": room_id,
                            "secret_key": secret_key,
                            "web_ws_url": format!("ws://{}/v1/ws", format_host_port(ip, bundle.w)),
                            "connected": true,
                            "encrypted": true,
                            "probed_attempts": attempt_idx + 1,
                            "total_candidates": total_candidates,
                        })))
                        .into_response();
                    }
                }
            }
            if bundle.t > 0 || bundle.h > 0 {
                for (attempt_idx, ip) in ordered_ips.iter().enumerate() {
                    let peer_id = if bundle.p.is_empty() {
                        format!("peer_{ip}")
                    } else {
                        bundle.p.clone()
                    };
                    let display_name = if bundle.n.is_empty() {
                        "whoosh! 对端设备".to_string()
                    } else {
                        bundle.n.clone()
                    };
                    let fingerprint = if bundle.fp.is_empty() {
                        "sha256:direct".to_string()
                    } else {
                        bundle.fp.clone()
                    };
                    let device_type = if bundle.dt.is_empty() {
                        "mobile".to_string()
                    } else {
                        bundle.dt.clone()
                    };

                    let qr_proof = state
                        .core
                        .store
                        .get_identity()
                        .ok()
                        .and_then(|id| encrypt_signal_payload(secret_key, id.peer_id.as_bytes()).ok());

                    if bundle.t > 0 {
                        let Some(target_addr) = parse_host_port(ip, bundle.t) else {
                            continue;
                        };
                        let Ok(Ok(stream)) = tokio::time::timeout(
                            Duration::from_millis(850),
                            tokio::net::TcpStream::connect(target_addr),
                        )
                        .await
                        else {
                            continue;
                        };
                        let rev_key = format!("revlan:{}", format_host_port(ip, bundle.t));
                        let already_connected = state.usb_bridge_proxies.contains_key(&rev_key);
                        if !already_connected {
                            state.usb_bridge_proxies.insert(rev_key.clone(), ip.clone());
                            let (r, w) = tokio::io::split(stream);
                            let verified_peer = tokio::time::timeout(
                                Duration::from_millis(1200),
                                handshake_control_stream(
                                    state.clone(),
                                    rev_key.clone(),
                                    r,
                                    w,
                                    target_addr,
                                    "lan_quic",
                                    qr_proof.clone().map(|p| (room_id.clone(), p)),
                                ),
                            )
                            .await
                            .ok()
                            .flatten();
                            let Some(hs_peer_id) = verified_peer else {
                                state.usb_bridge_proxies.remove(&rev_key);
                                continue;
                            };
                            if !bundle.p.is_empty() && hs_peer_id != bundle.p {
                                // Still record peer metadata below for bundle peer_id if needed
                            }
                        } else if bundle.h > 0 {
                            announce_self_to_remote_http(&state, ip, bundle.h, &room_id, qr_proof.as_deref()).await;
                        }

                        state.core.record_direct_peer(
                            LanBeaconPacket {
                                proto: "whoosh-lan-v1".into(),
                                peer_id: peer_id.clone(),
                                display_name: display_name.clone(),
                                device_type,
                                fingerprint: fingerprint.clone(),
                                tcp_port: bundle.t,
                                http_port: bundle.h,
                                dnd_enabled: false,
                                sent_at_ms: now_millis(),
                            },
                            ip.clone(),
                        );
                        let already_trusted = matches!(
                            state.core.store.get_peer_trust(&peer_id).ok().flatten(),
                            Some(TrustLevel::TrustedPermanent)
                        );

                        return Json(ApiResponse::ok(json!({
                            "room_id": room_id,
                            "connected": true,
                            "encrypted": true,
                            "probed_attempts": attempt_idx + 1,
                            "total_candidates": total_candidates,
                            "direct_peer": {
                                "peer_id": peer_id,
                                "display_name": display_name,
                                "ip_addr": ip,
                                "tcp_port": bundle.t,
                                "already_trusted": already_trusted,
                            }
                        })))
                        .into_response();
                    }

                    if bundle.h > 0 && verify_http_health_endpoint(ip, bundle.h).await {
                        announce_self_to_remote_http(&state, ip, bundle.h, &room_id, qr_proof.as_deref()).await;
                        state.core.record_direct_peer(
                            LanBeaconPacket {
                                proto: "whoosh-lan-v1".into(),
                                peer_id: peer_id.clone(),
                                display_name: display_name.clone(),
                                device_type,
                                fingerprint: fingerprint.clone(),
                                tcp_port: bundle.t,
                                http_port: bundle.h,
                                dnd_enabled: false,
                                sent_at_ms: now_millis(),
                            },
                            ip.clone(),
                        );
                        let already_trusted = matches!(
                            state.core.store.get_peer_trust(&peer_id).ok().flatten(),
                            Some(TrustLevel::TrustedPermanent)
                        );
                        return Json(ApiResponse::ok(json!({
                            "room_id": room_id,
                            "connected": true,
                            "encrypted": true,
                            "probed_attempts": attempt_idx + 1,
                            "total_candidates": total_candidates,
                            "direct_peer": {
                                "peer_id": peer_id,
                                "display_name": display_name,
                                "ip_addr": ip,
                                "tcp_port": bundle.t,
                                "already_trusted": already_trusted,
                            }
                        })))
                        .into_response();
                    }
                }
            }

            return api_error(
                WhooshErrorCode::Trn408IceTimeout,
                format!("已自动解密并逐个测试全部 {total_candidates} 个候选地址，均无法建立连接"),
            );
        }
    }

    if let Some((_, host, url_port, params, _)) = &parsed_url {
        if !params.contains_key("ep") && !params.contains_key("peer") {
            let Some(norm_ip) = parse_ip_literal(host) else {
                return api_error(
                    WhooshErrorCode::Sig400InvalidRoomFormat,
                    "请输入有效的加密配对链接或设备 IP 地址",
                );
            };
            let canonical_host = norm_ip.to_string();
            let Some(probe) = probe_manual_ip_peer(&canonical_host, *url_port).await else {
                return api_error(
                    WhooshErrorCode::Trn408IceTimeout,
                    format!("未能探测到 {canonical_host} 上的 Whoosh! 设备，请确认对方已打开 App 且在同一局域网"),
                );
            };
            if let Ok(self_id) = state.core.store.get_identity() {
                if !probe.peer_id.is_empty() && probe.peer_id == self_id.peer_id {
                    return api_error(
                        WhooshErrorCode::Sig400InvalidRoomFormat,
                        "不能连接本机设备",
                    );
                }
            }
            let resolved_peer_id = if probe.peer_id.is_empty() {
                format!("peer_{canonical_host}")
            } else {
                probe.peer_id.clone()
            };
            let display_name = if probe.display_name.is_empty() {
                format!("whoosh! ({canonical_host})")
            } else {
                probe.display_name.clone()
            };
            let device_type = if probe.device_type.is_empty() {
                if probe.http_port > 0 {
                    "desktop".to_string()
                } else {
                    "mobile".to_string()
                }
            } else {
                probe.device_type.clone()
            };
            let fingerprint = if probe.fingerprint.is_empty() {
                "sha256:direct".to_string()
            } else {
                probe.fingerprint.clone()
            };
            let remark = state
                .core
                .store
                .get_peer_remarks()
                .get(&resolved_peer_id)
                .cloned()
                .unwrap_or_default();
            let already_trusted = matches!(
                state.core.store.get_peer_trust(&resolved_peer_id).ok().flatten(),
                Some(TrustLevel::TrustedPermanent)
            );
            let direct_peer = json!({
                "peer_id": resolved_peer_id,
                "display_name": display_name,
                "device_type": device_type,
                "fingerprint": fingerprint,
                "ip_addr": canonical_host,
                "tcp_port": probe.tcp_port,
                "http_port": probe.http_port,
                "remark": remark,
                "already_trusted": already_trusted,
            });
            if probe_only {
                return Json(ApiResponse::ok(json!({
                    "room_id": room_id,
                    "connected": false,
                    "probe_only": true,
                    "manual_ip": true,
                    "direct_peer": direct_peer,
                })))
                .into_response();
            }

            if probe.http_port > 0 {
                announce_self_to_remote_http(
                    &state,
                    &canonical_host,
                    probe.http_port,
                    &room_id,
                    None,
                )
                .await;
            }
            state.core.record_direct_peer(
                LanBeaconPacket {
                    proto: "whoosh-lan-v1".into(),
                    peer_id: resolved_peer_id,
                    display_name,
                    device_type,
                    fingerprint,
                    tcp_port: probe.tcp_port,
                    http_port: probe.http_port,
                    dnd_enabled: false,
                    sent_at_ms: now_millis(),
                },
                canonical_host.clone(),
            );
            if probe.tcp_port > 0 {
                if let Some(target_addr) = parse_host_port(&canonical_host, probe.tcp_port) {
                    let rev_key = format!(
                        "revlan:{}",
                        format_host_port(&canonical_host, probe.tcp_port)
                    );
                    if !state.usb_bridge_proxies.contains_key(&rev_key) {
                        let st = state.clone();
                        let host_owned = canonical_host.clone();
                        tokio::spawn(async move {
                            let Ok(Ok(stream)) = tokio::time::timeout(
                                Duration::from_millis(1200),
                                tokio::net::TcpStream::connect(target_addr),
                            )
                            .await
                            else {
                                return;
                            };
                            st.usb_bridge_proxies.insert(rev_key.clone(), host_owned);
                            let (r, w) = tokio::io::split(stream);
                            if handshake_control_stream(
                                st.clone(),
                                rev_key.clone(),
                                r,
                                w,
                                target_addr,
                                "lan_quic",
                                None,
                            )
                            .await
                            .is_none()
                            {
                                st.usb_bridge_proxies.remove(&rev_key);
                            }
                        });
                    }
                }
            }
            return Json(ApiResponse::ok(json!({
                "room_id": room_id,
                "connected": true,
                "probe_only": false,
                "manual_ip": true,
                "direct_peer": direct_peer,
            })))
            .into_response();
        }
    } else {
        return api_error(
            WhooshErrorCode::Sig400InvalidRoomFormat,
            "请输入有效的加密配对链接或设备 IP 地址",
        );
    }

    let mut direct_peer_json: Value = Value::Null;
    if let Some((_, host, url_port, params, _)) = parsed_url {
        let peer_id = params.get("peer").cloned().unwrap_or_default();
        let tcp_port = params
            .get("tcp")
            .and_then(|v| v.parse::<u16>().ok())
            .filter(|p| *p > 0)
            .unwrap_or(url_port);
        if !peer_id.is_empty() && !host.is_empty() && tcp_port > 0 {
            let display_name = params
                .get("name")
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("whoosh! ({host})"));
            let fingerprint = params
                .get("fp")
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| "sha256:direct".to_string());
            let device_type = params
                .get("dt")
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| "mobile".to_string());

            state.core.record_direct_peer(
                LanBeaconPacket {
                    proto: "whoosh-lan-v1".into(),
                    peer_id: peer_id.clone(),
                    display_name: display_name.clone(),
                    device_type,
                    fingerprint,
                    tcp_port,
                    http_port: 0,
                    dnd_enabled: false,
                    sent_at_ms: now_millis(),
                },
                host.clone(),
            );
            let already_trusted = matches!(
                state.core.store.get_peer_trust(&peer_id).ok().flatten(),
                Some(TrustLevel::TrustedPermanent)
            );
            direct_peer_json = json!({
                "peer_id": peer_id,
                "display_name": display_name,
                "ip_addr": host,
                "tcp_port": tcp_port,
                "already_trusted": already_trusted,
            });
        }
        if !host.is_empty() && tcp_port > 0 {
            if let Some(target_addr) = parse_host_port(&host, tcp_port) {
                let rev_key = format!("revlan:{}", format_host_port(&host, tcp_port));
                if !state.usb_bridge_proxies.contains_key(&rev_key) {
                    let st = state.clone();
                    tokio::spawn(async move {
                        let Ok(Ok(stream)) = tokio::time::timeout(
                            Duration::from_millis(1200),
                            tokio::net::TcpStream::connect(target_addr),
                        )
                        .await
                        else {
                            return;
                        };
                        st.usb_bridge_proxies.insert(rev_key.clone(), host);
                        let (r, w) = tokio::io::split(stream);
                        if handshake_control_stream(
                            st.clone(),
                            rev_key.clone(),
                            r,
                            w,
                            target_addr,
                            "lan_quic",
                            None,
                        )
                        .await
                        .is_none()
                        {
                            st.usb_bridge_proxies.remove(&rev_key);
                        }
                    });
                }
            }
        }
    }

    Json(ApiResponse::ok(json!({
        "room_id": room_id,
        "connected": true,
        "direct_peer": direct_peer_json
    })))
    .into_response()
}

async fn update_prefs_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let mut prefs = match state.core.store.get_prefs() {
        Ok(p) => p,
        Err(e) => return api_error(e, "读取偏好配置失败"),
    };
    if let Some(name) = body.get("device_name").and_then(|v| v.as_str()) {
        prefs.device_name = name.to_string();
    }
    if let Some(dir) = body.get("save_dir").and_then(|v| v.as_str()) {
        prefs.save_dir = dir.to_string();
    }
    if let Some(auto) = body.get("auto_start").and_then(|v| v.as_bool()) {
        prefs.auto_start = auto;
    }
    if let Some(dnd) = body.get("dnd_enabled").and_then(|v| v.as_bool()) {
        prefs.dnd_enabled = dnd;
    }
    if let Some(skin) = body.get("active_skin").and_then(|v| v.as_str()) {
        prefs.active_skin = skin.to_string();
    }
    if let Some(island) = body
        .get("floating_island_enabled")
        .and_then(|v| v.as_bool())
    {
        prefs.floating_island_enabled = island;
    }
    if let Some(target) = body.get("default_target_device").and_then(|v| v.as_str()) {
        prefs.default_target_device = target.to_string();
    }
    if let Some(enc) = body
        .get("encrypt_file_transfer")
        .and_then(|v| v.as_bool())
    {
        prefs.encrypt_file_transfer = enc;
    }
    if let Some(vm) = body.get("peer_view_mode").and_then(|v| v.as_str()) {
        prefs.peer_view_mode = if vm == "list" {
            "list".to_string()
        } else {
            "grid".to_string()
        };
    }
    let lan_changed = body.get("lan_discoverable").and_then(|v| v.as_bool());
    if let Some(lan) = lan_changed {
        prefs.lan_discoverable = lan;
    }
    if let Some(notify) = body.get("notify_on_incoming_file").and_then(|v| v.as_bool()) {
        prefs.notify_on_incoming_file = notify;
    }
    if let Some(auto_focus) = body.get("auto_focus_on_incoming_file").and_then(|v| v.as_bool()) {
        prefs.auto_focus_on_incoming_file = auto_focus;
    }

    if let Err(e) = state.core.store.save_prefs(&prefs) {
        return api_error(e, "保存配置失败");
    }
    if let Some(lan) = lan_changed {
        state.core.apply_lan_discoverable(lan);
    }

    Json(ApiResponse::ok(json!({
        "prefs": prefs,
        "saved": true
    })))
    .into_response()
}

async fn revoke_peer_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let peer_id = body.get("peer_id").and_then(|v| v.as_str()).unwrap_or("");
    if !peer_id.is_empty() {
        let _ = state
            .core
            .store
            .set_peer_trust(peer_id, TrustLevel::Revoked, "已吊销永久信任");
    }
    let peers = state.core.store.list_trusted_peers().unwrap_or_default();
    let trusted_cnt = peers
        .iter()
        .filter(|p| p.trust_level == TrustLevel::TrustedPermanent)
        .count();
    Json(ApiResponse::ok(json!({
        "revoked_peer": peer_id,
        "trusted_peer_count": format!("已信任设备 · {trusted_cnt} 台"),
        "peers": peers
    })))
    .into_response()
}

async fn delete_peer_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let peer_id = body
        .get("peer_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if peer_id.is_empty() {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "缺少设备 ID");
    }
    match state.core.delete_peer_record(peer_id) {
        Ok(deleted) => Json(ApiResponse::ok(json!({
            "deleted": deleted,
            "peer_id": peer_id,
            "peers": state.core.list_online_peers(),
            "trusted_peers": state.core.store.list_trusted_peers().unwrap_or_default(),
        })))
        .into_response(),
        Err(e) => api_error(e, "删除设备记录失败"),
    }
}

async fn save_trusted_peer_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let peer_id = body
        .get("peer_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if peer_id.is_empty() {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "缺少设备 ID");
    }
    let display_name = body
        .get("display_name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("WebRTC 已连接设备")
        .trim()
        .to_string();
    let device_type = body
        .get("device_type")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("desktop")
        .trim()
        .to_string();
    let fingerprint = body
        .get("fingerprint")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("sha256:webrtc")
        .trim()
        .to_string();
    let transport = match body
        .get("transport")
        .and_then(|v| v.as_str())
        .unwrap_or("webrtc")
    {
        "usb_direct" => whoosh_protocol::TransportKind::UsbDirect,
        "lan_quic" => whoosh_protocol::TransportKind::LanQuic,
        _ => whoosh_protocol::TransportKind::WebRtcP2p,
    };
    let peer = whoosh_core::PeerDevice {
        peer_id: peer_id.to_string(),
        display_name,
        device_type,
        fingerprint,
        transport,
        trust_level: TrustLevel::TrustedPermanent,
        network_hint: "已信任 · 跨网直连".to_string(),
        online: true,
        ip_addr: String::new(),
        tcp_port: 0,
        http_port: 0,
        accent_hex: "#D0F0DC".to_string(),
        badge_hex: "#10B981".to_string(),
        remark: state
            .core
            .store
            .get_peer_remarks()
            .get(peer_id)
            .cloned()
            .unwrap_or_default(),
        error_message: String::new(),
    };
    if let Err(e) = state.core.store.upsert_trusted_peer(&peer) {
        return api_error(e, "保存信任设备失败");
    }
    Json(ApiResponse::ok(json!({
        "saved": true,
        "peer": peer,
        "trusted_peers": state.core.store.list_trusted_peers().unwrap_or_default(),
    })))
    .into_response()
}

async fn set_remark_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let peer_id = body.get("peer_id").and_then(|v| v.as_str()).unwrap_or("");
    let remark = body.get("remark").and_then(|v| v.as_str()).unwrap_or("");
    if peer_id.is_empty() {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "缺少设备 ID");
    }
    match state.core.store.set_peer_remark(peer_id, remark) {
        Ok(remarks) => Json(ApiResponse::ok(json!({
            "peer_id": peer_id,
            "remark": remark.trim(),
            "remarks": remarks,
            "peers": state.core.list_online_peers(),
            "trusted_peers": state.core.store.list_trusted_peers().unwrap_or_default(),
        })))
        .into_response(),
        Err(e) => api_error(e, "保存设备备注失败"),
    }
}

async fn chat_state_handler(State(state): State<Arc<AppState>>) -> Response {
    Json(ApiResponse::ok(state.core.get_chat_state())).into_response()
}

async fn chat_update_profile_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let mut profile = state.core.store.get_chat_profile();
    if let Some(n) = body.get("nickname").and_then(|v| v.as_str()) {
        if !n.trim().is_empty() {
            profile.nickname = n.trim().to_string();
        }
    }
    if let Some(a) = body.get("avatar").and_then(|v| v.as_str()) {
        if !a.trim().is_empty() {
            profile.avatar = a.trim().to_string();
        }
    }
    if let Some(c) = body.get("avatar_color").and_then(|v| v.as_str()) {
        if !c.trim().is_empty() {
            profile.avatar_color = c.trim().to_string();
        }
    }
    match state.core.store.save_chat_profile(&profile) {
        Ok(()) => Json(ApiResponse::ok(json!({ "profile": profile }))).into_response(),
        Err(e) => api_error(e, "保存聊天资料失败"),
    }
}

async fn chat_create_direct_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let peer_id = body.get("peer_id").and_then(|v| v.as_str()).unwrap_or("");
    match state.core.create_or_open_direct_chat(peer_id) {
        Ok(conv) => Json(ApiResponse::ok(json!({ "conversation": conv }))).into_response(),
        Err(e) => api_error(e, "无法为该设备创建加密会话"),
    }
}

async fn chat_create_group_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let title = body.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let member_ids: Vec<String> = body
        .get("member_peer_ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    match state.core.create_group_chat(title, member_ids) {
        Ok(conv) => Json(ApiResponse::ok(json!({ "conversation": conv }))).into_response(),
        Err(e) => api_error(e, "创建加密聊天组失败"),
    }
}

async fn chat_send_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let chat_id = body.get("chat_id").and_then(|v| v.as_str()).unwrap_or("");
    let text = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let burn_after_read = body
        .get("burn_after_read")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let burn_seconds = body
        .get("burn_seconds")
        .and_then(|v| v.as_u64())
        .unwrap_or(10) as u32;
    match state
        .core
        .send_chat_message(chat_id, text, burn_after_read, burn_seconds)
        .await
    {
        Ok(msg) => Json(ApiResponse::ok(json!({ "message": msg }))).into_response(),
        Err(WhooshErrorCode::Trn408IceTimeout) => {
            api_error(WhooshErrorCode::Trn408IceTimeout, "消息发送超时，已标记为发送失败")
        }
        Err(e) => api_error(e, "对方当前未在线或连接已关闭，已标记为发送失败"),
    }
}

async fn chat_send_file_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let chat_id = body.get("chat_id").and_then(|v| v.as_str()).unwrap_or("");
    let file_name = body
        .get("file_name")
        .and_then(|v| v.as_str())
        .unwrap_or("attachment.bin");
    let mime_type = body
        .get("mime_type")
        .and_then(|v| v.as_str())
        .unwrap_or("application/octet-stream");
    let b64 = body
        .get("bytes_base64")
        .or_else(|| body.get("content_base64"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let burn_after_read = body
        .get("burn_after_read")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let burn_seconds = body
        .get("burn_seconds")
        .and_then(|v| v.as_u64())
        .unwrap_or(10) as u32;

    let Ok(raw) = STANDARD.decode(b64) else {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "文件内容编码无效");
    };
    match state
        .core
        .send_chat_file(chat_id, file_name, mime_type, raw, burn_after_read, burn_seconds)
        .await
    {
        Ok(msg) => Json(ApiResponse::ok(json!({ "message": msg }))).into_response(),
        Err(WhooshErrorCode::Sec409EncryptionMismatch) => api_error(
            WhooshErrorCode::Sec409EncryptionMismatch,
            "文件加密状态不一致：发送方与接收方需同时开启（或同时关闭）文件发送加密，请检查双方设置",
        ),
        Err(e) => api_error(e, "对方当前未在线或连接已断开，文件发送失败"),
    }
}

async fn chat_reveal_burn_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let msg_id = body.get("msg_id").and_then(|v| v.as_str()).unwrap_or("");
    match state.core.reveal_burn_message(msg_id) {
        Some(msg) => Json(ApiResponse::ok(json!({ "message": msg }))).into_response(),
        None => api_error(WhooshErrorCode::Hw404DeviceNotFound, "消息已销毁或不存在"),
    }
}

async fn chat_mark_read_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let chat_id = body.get("chat_id").and_then(|v| v.as_str()).unwrap_or("");
    let mark_all = body.get("all").and_then(|v| v.as_bool()).unwrap_or(false) || chat_id == "*";
    if mark_all {
        let _ = state.core.store.reset_all_chat_unread();
    } else if !chat_id.is_empty() {
        let _ = state.core.store.reset_chat_unread(chat_id);
        state.core.mark_chat_seen_and_ack(chat_id);
    }
    Json(ApiResponse::ok(json!({ "ok": true }))).into_response()
}

async fn chat_delete_conversation_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Response {
    let body = parse_optional_json(&bytes);
    let chat_id = body.get("chat_id").and_then(|v| v.as_str()).unwrap_or("");
    if !chat_id.is_empty() {
        let _ = state.core.store.delete_chat_conversation(chat_id);
    }
    Json(ApiResponse::ok(json!({ "deleted": !chat_id.is_empty() }))).into_response()
}

async fn chat_delete_message_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Response {
    let body = parse_optional_json(&bytes);
    let msg_id = body.get("msg_id").and_then(|v| v.as_str()).unwrap_or("");
    if !msg_id.is_empty() {
        let _ = state.core.store.delete_chat_message(msg_id);
    }
    Json(ApiResponse::ok(json!({ "deleted": !msg_id.is_empty() }))).into_response()
}

async fn request_pair_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let target_peer = body
        .get("peer_id")
        .or_else(|| body.get("target_peer_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if target_peer.is_empty() {
        return api_error(WhooshErrorCode::Hw404DeviceNotFound, "缺少目标设备 ID");
    }
    match state.core.start_pair_verification(target_peer) {
        Ok(pair) => Json(ApiResponse::ok(json!({ "pair": pair }))).into_response(),
        Err(err) => api_error(err, "目标设备当前不在线或无法发起核对"),
    }
}

async fn confirm_local_pair_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let target_peer = body
        .get("peer_id")
        .or_else(|| body.get("target_peer_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let ok = !target_peer.is_empty() && state.core.confirm_local_pair(target_peer);
    Json(ApiResponse::ok(json!({ "confirmed": ok, "peer_id": target_peer }))).into_response()
}

async fn respond_offer_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let accept = body.get("accept").and_then(|v| v.as_bool()).unwrap_or(true);
    let trust = body
        .get("trust_permanently")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let offer_id = body.get("offer_id").and_then(|v| v.as_str()).unwrap_or("");

    let resolved = if !offer_id.is_empty() {
        state.core.respond_to_offer(offer_id, accept, trust)
    } else {
        let first_key = state
            .core
            .pending_offers
            .iter()
            .next()
            .map(|e| e.key().clone());
        if let Some(first_key) = first_key {
            state.core.respond_to_offer(&first_key, accept, trust)
        } else {
            false
        }
    };

    Json(ApiResponse::ok(json!({
        "accepted": accept,
        "trusted_permanently": accept && trust,
        "resolved_offer": resolved
    })))
    .into_response()
}

async fn transfer_offer_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let target_peer = body
        .get("target_peer")
        .or_else(|| body.get("target_peer_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let file_path_str = body.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
    let file_name = body
        .get("file_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let b64_bytes = body
        .get("bytes_base64")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let mut batch_files: Vec<(String, Vec<u8>)> = Vec::new();
    if let Some(arr) = body.get("files").and_then(|v| v.as_array()) {
        for item in arr {
            let Some(fname) = item.get("file_name").and_then(|v| v.as_str()) else {
                continue;
            };
            let b64 = item
                .get("bytes_base64")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if b64.is_empty() {
                batch_files.push((fname.to_string(), Vec::new()));
            } else {
                let Ok(raw) = STANDARD.decode(b64) else {
                    return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "base64 数据无效");
                };
                batch_files.push((fname.to_string(), raw));
            }
        }
    }

    // Smoke test or missing target returns gracefully without fabricating transfer history
    if target_peer.is_empty()
        || (file_path_str.is_empty()
            && b64_bytes.is_empty()
            && file_name.is_empty()
            && batch_files.is_empty())
    {
        return Json(ApiResponse::ok(json!({
            "status": "idle",
            "transfer": null,
            "live_transfer_target": "",
            "live_transfer_file_summary": ""
        })))
        .into_response();
    }

    if let Some(ws_tx) = state.web_ws_peers.get(target_peer).map(|r| r.value().clone()) {
        if !batch_files.is_empty() {
            return match send_files_over_web_ws(&state, target_peer, &ws_tx, batch_files).await {
                Ok(recs) => {
                    let first = recs.first().cloned();
                    Json(ApiResponse::ok(json!({
                        "transfers": recs,
                        "transfer": first,
                    })))
                    .into_response()
                }
                Err(err) => api_error(err, "Web 直传批量发送失败"),
            };
        } else if !file_path_str.is_empty() {
            let path = Path::new(file_path_str);
            let fname = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("transfer.bin")
                .to_string();
            let raw = match tokio::fs::read(path).await {
                Ok(b) => b,
                Err(_) => return api_error(WhooshErrorCode::Dsk500IoFailure, "读取本地文件失败"),
            };
            return match send_files_over_web_ws(&state, target_peer, &ws_tx, vec![(fname, raw)]).await {
                Ok(recs) => Json(ApiResponse::ok(json!({
                    "transfer": recs.first(),
                    "transfers": recs,
                })))
                .into_response(),
                Err(err) => api_error(err, "Web 直传发送失败"),
            };
        } else {
            let raw = if !b64_bytes.is_empty() {
                let Ok(decoded) = STANDARD.decode(b64_bytes) else {
                    return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "base64 数据无效");
                };
                decoded
            } else {
                Vec::new()
            };
            let fname = if file_name.is_empty() {
                "transfer.bin".to_string()
            } else {
                file_name.to_string()
            };
            return match send_files_over_web_ws(&state, target_peer, &ws_tx, vec![(fname, raw)]).await {
                Ok(recs) => Json(ApiResponse::ok(json!({
                    "transfer": recs.first(),
                    "transfers": recs,
                })))
                .into_response(),
                Err(err) => api_error(err, "Web 直传发送失败"),
            };
        }
    }

    let online_peers = state.core.list_online_peers();
    let matched = online_peers
        .iter()
        .find(|p| p.peer_id == target_peer || p.display_name == target_peer)
        .cloned();

    let Some(peer) = matched else {
        return api_error(
            WhooshErrorCode::Hw404DeviceNotFound,
            format!("目标设备 {target_peer} 当前不在线或未接入同一局域网"),
        );
    };

    let Some(target_addr) = parse_host_port(&peer.ip_addr, peer.tcp_port) else {
        return api_error(
            WhooshErrorCode::Trn408IceTimeout,
            format!("目标设备 {} 地址无效或端口未就绪", peer.display_name),
        );
    };

    if !batch_files.is_empty() {
        return match state
            .core
            .send_batch_bytes_to_addr(target_addr, &peer.peer_id, &peer.display_name, batch_files)
            .await
        {
            Ok(recs) => {
                let first = recs.first().cloned();
                Json(ApiResponse::ok(json!({
                    "transfers": recs,
                    "transfer": first,
                    "live_transfer_target": format!("已发往 {} ({} 项)", peer.display_name, recs.len()),
                    "live_transfer_file_summary": first.as_ref().map(|r| format!("{} · {}", r.file_name, r.speed_label)).unwrap_or_default()
                })))
                .into_response()
            }
            Err(WhooshErrorCode::Sec409EncryptionMismatch) => api_error(
                WhooshErrorCode::Sec409EncryptionMismatch,
                "文件加密状态不一致：发送方与接收方需同时开启（或同时关闭）文件发送加密，请检查双方设置",
            ),
            Err(err) => api_error(err, "P2P 批量直传发送失败"),
        };
    }

    let result = if !file_path_str.is_empty() {
        state
            .core
            .send_file_to_addr(target_addr, &peer.peer_id, &peer.display_name, Path::new(file_path_str))
            .await
    } else {
        let raw = if !b64_bytes.is_empty() {
            let Ok(decoded) = STANDARD.decode(b64_bytes) else {
                return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "base64 数据无效");
            };
            decoded
        } else {
            Vec::new()
        };
        let fname = if file_name.is_empty() {
            "transfer.bin"
        } else {
            file_name
        };
        state
            .core
            .send_bytes_to_addr(target_addr, &peer.peer_id, &peer.display_name, fname, &raw)
            .await
    };

    match result {
        Ok(rec) => Json(ApiResponse::ok(json!({
            "transfer": rec,
            "live_transfer_target": format!("已发往 {} · {}%", rec.peer_name, rec.progress_pct),
            "live_transfer_file_summary": format!("{} · {}", rec.file_name, rec.speed_label)
        })))
        .into_response(),
        Err(WhooshErrorCode::Sec409EncryptionMismatch) => api_error(
            WhooshErrorCode::Sec409EncryptionMismatch,
            "文件加密状态不一致：发送方与接收方需同时开启（或同时关闭）文件发送加密，请检查双方设置",
        ),
        Err(err) => api_error(err, "P2P 直传发送失败"),
    }
}

async fn transfer_stream_start_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Response {
    let body = parse_optional_json(&bytes);
    let target_peer = body
        .get("target_peer_id")
        .or_else(|| body.get("target_peer"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let chat_attachment = body
        .get("chat_attachment")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let files_meta: Vec<(String, u64)> = body
        .get("files")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let fname = item.get("file_name").and_then(|v| v.as_str())?.to_string();
                    let sz = item.get("size_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
                    Some((fname, sz))
                })
                .collect()
        })
        .unwrap_or_default();

    if target_peer.is_empty() || files_meta.is_empty() {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "缺少传输目标或文件信息");
    }

    if let Some(ws_tx) = state.web_ws_peers.get(target_peer).map(|r| r.value().clone()) {
        let offer_id = format!("web_tx_{}", uuid::Uuid::new_v4().simple());
        let local_name = state
            .core
            .store
            .get_prefs()
            .map(|p| p.device_name)
            .unwrap_or_else(|_| "Whoosh Desktop".into());
        let peer_name = state
            .core
            .live_peers
            .get(target_peer)
            .map(|p| p.device.display_name.clone())
            .unwrap_or_else(|| "Whoosh Web".into());
        let files_json: Vec<Value> = files_meta
            .iter()
            .map(|(n, s)| json!({ "name": n, "size": s }))
            .collect();
        let (acc_tx, acc_rx) = tokio::sync::oneshot::channel::<bool>();
        state.web_accept_waiters.insert(offer_id.clone(), acc_tx);
        if ws_tx
            .send(Message::Text(
                json!({
                    "type": "file_offer",
                    "offerId": offer_id,
                    "senderName": local_name,
                    "files": files_json,
                })
                .to_string(),
            ))
            .is_err()
        {
            state.web_accept_waiters.remove(&offer_id);
            return api_error(WhooshErrorCode::Hw404DeviceNotFound, "Web 直连通道已断开");
        }
        let accepted = tokio::time::timeout(Duration::from_secs(60), acc_rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false);
        state.web_accept_waiters.remove(&offer_id);
        if !accepted {
            let rejected: Vec<TransferRecord> = files_meta
                .iter()
                .enumerate()
                .map(|(i, (fname, sz))| TransferRecord {
                    transfer_id: format!("{offer_id}_{}", i + 1),
                    peer_id: target_peer.to_string(),
                    peer_name: peer_name.clone(),
                    direction: "send".into(),
                    file_name: fname.clone(),
                    file_size_bytes: *sz,
                    status: TransferStatus::Rejected,
                    progress_pct: 0,
                    speed_mbps: 0.0,
                    speed_label: "对端拒收".into(),
                    saved_path: None,
                    blake3_hex: None,
                    created_at_ms: now_millis(),
                    received_bytes: 0,
                })
                .collect();
            return Json(ApiResponse::ok(json!({
                "accepted": false,
                "transfers": rejected,
            })))
            .into_response();
        }
        let numbered: Vec<(u32, String, u64)> = files_meta
            .iter()
            .enumerate()
            .map(|(i, (n, s))| ((i + 1) as u32, n.clone(), *s))
            .collect();
        state.web_stream_sessions.insert(
            offer_id.clone(),
            WebStreamSession {
                target_peer_id: target_peer.to_string(),
                target_peer_name: peer_name,
                tx: ws_tx,
                files: numbered,
                active_item_id: 0,
                sent_bytes: 0,
                started_at: Instant::now(),
                hasher: blake3::Hasher::new(),
            },
        );
        return Json(ApiResponse::ok(json!({
            "accepted": true,
            "offer_id": offer_id,
            "resume_offsets": json!({}),
        })))
        .into_response();
    }

    match state
        .core
        .start_lan_stream_offer(target_peer, files_meta, chat_attachment)
        .await
    {
        Ok(LanStreamStartOutcome::Accepted {
            offer_id,
            resume_offsets,
        }) => Json(ApiResponse::ok(json!({
            "accepted": true,
            "offer_id": offer_id,
            "resume_offsets": resume_offsets,
        })))
        .into_response(),
        Ok(LanStreamStartOutcome::Rejected(transfers)) => Json(ApiResponse::ok(json!({
            "accepted": false,
            "transfers": transfers,
        })))
        .into_response(),
        Err(WhooshErrorCode::Sec409EncryptionMismatch) => api_error(
            WhooshErrorCode::Sec409EncryptionMismatch,
            "文件加密状态不一致：发送方与接收方需同时开启（或同时关闭）文件发送加密，请检查双方设置",
        ),
        Err(WhooshErrorCode::Hw404DeviceNotFound) => api_error(
            WhooshErrorCode::Hw404DeviceNotFound,
            format!("目标设备 {target_peer} 当前不在线或未接入同一局域网"),
        ),
        Err(err) => api_error(err, "发起流式传输请求失败"),
    }
}

async fn transfer_stream_chunk_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let offer_id = headers
        .get("x-offer-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let item_id = headers
        .get("x-item-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);
    if offer_id.is_empty() {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "缺少 x-offer-id 请求头");
    }
    if let Some(mut sess) = state.web_stream_sessions.get_mut(offer_id) {
        if sess.active_item_id != item_id {
            if sess.active_item_id > 0 {
                if let Some((_, prev_name, _)) = sess
                    .files
                    .iter()
                    .find(|(id, _, _)| *id == sess.active_item_id)
                    .cloned()
                {
                    let _ = sess.tx.send(Message::Text(
                        json!({ "type": "file_eof", "name": prev_name }).to_string(),
                    ));
                }
            }
            if let Some((_, cur_name, cur_size)) =
                sess.files.iter().find(|(id, _, _)| *id == item_id).cloned()
            {
                let _ = sess.tx.send(Message::Text(
                    json!({ "type": "file_meta", "name": cur_name, "size": cur_size }).to_string(),
                ));
            }
            sess.active_item_id = item_id;
            sess.hasher = blake3::Hasher::new();
        }
        sess.hasher.update(&bytes);
        sess.sent_bytes += bytes.len() as u64;
        if sess.tx.send(Message::Binary(bytes.to_vec())).is_err() {
            return api_error(WhooshErrorCode::Hw404DeviceNotFound, "Web 直连通道已断开");
        }
        return Json(ApiResponse::ok(json!({
            "offer_id": offer_id,
            "total_sent": sess.sent_bytes,
        })))
        .into_response();
    }
    match state
        .core
        .write_lan_stream_chunk(offer_id, item_id, &bytes)
        .await
    {
        Ok(total_sent) => Json(ApiResponse::ok(json!({
            "offer_id": offer_id,
            "total_sent": total_sent,
        })))
        .into_response(),
        Err(err) => api_error(err, "分片写入传输流失败"),
    }
}

async fn transfer_stream_finish_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Response {
    let body = parse_optional_json(&bytes);
    let offer_id = body.get("offer_id").and_then(|v| v.as_str()).unwrap_or("");
    if offer_id.is_empty() {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "缺少 offer_id");
    }
    if let Some((_, sess)) = state.web_stream_sessions.remove(offer_id) {
        if sess.active_item_id > 0 {
            if let Some((_, prev_name, _)) = sess
                .files
                .iter()
                .find(|(id, _, _)| *id == sess.active_item_id)
            {
                let _ = sess.tx.send(Message::Text(
                    json!({ "type": "file_eof", "name": prev_name }).to_string(),
                ));
            }
        }
        for (fid, fname, fsize) in &sess.files {
            if *fid > sess.active_item_id {
                let _ = sess.tx.send(Message::Text(
                    json!({ "type": "file_meta", "name": fname, "size": fsize }).to_string(),
                ));
                let _ = sess.tx.send(Message::Text(
                    json!({ "type": "file_eof", "name": fname }).to_string(),
                ));
            }
        }
        let secs = sess.started_at.elapsed().as_secs_f64().max(0.001);
        let mbps = (sess.sent_bytes as f64 / (1024.0 * 1024.0)) / secs;
        let mut transfers = Vec::with_capacity(sess.files.len());
        for (fid, fname, fsize) in sess.files {
            let rec = TransferRecord {
                transfer_id: format!("{offer_id}_{fid}"),
                peer_id: sess.target_peer_id.clone(),
                peer_name: sess.target_peer_name.clone(),
                direction: "send".into(),
                file_name: fname,
                file_size_bytes: fsize,
                status: TransferStatus::Completed,
                progress_pct: 100,
                speed_mbps: mbps,
                speed_label: format_speed_label(mbps),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: now_millis(),
                received_bytes: fsize,
            };
            let _ = state.core.store.add_transfer(&rec);
            transfers.push(rec);
        }
        let first = transfers.first().cloned();
        return Json(ApiResponse::ok(json!({
            "transfers": transfers,
            "transfer": first,
        })))
        .into_response();
    }
    match state.core.finish_lan_stream_offer(offer_id).await {
        Ok(transfers) => {
            let first = transfers.first().cloned();
            Json(ApiResponse::ok(json!({
                "transfers": transfers,
                "transfer": first,
            })))
            .into_response()
        }
        Err(err) => api_error(err, "完成流式文件传输失败"),
    }
}

async fn transfer_stream_abort_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Response {
    let body = parse_optional_json(&bytes);
    let offer_id = body.get("offer_id").and_then(|v| v.as_str()).unwrap_or("");
    if !offer_id.is_empty() {
        if let Some((_, sess)) = state.web_stream_sessions.remove(offer_id) {
            let _ = sess.tx.send(Message::Text(
                json!({ "type": "file_cancel", "offerId": offer_id }).to_string(),
            ));
        }
        state.web_accept_waiters.remove(offer_id);
    } else {
        for entry in state.web_stream_sessions.iter() {
            let _ = entry.value().tx.send(Message::Text(
                json!({ "type": "file_cancel", "offerId": entry.key() }).to_string(),
            ));
        }
        state.web_stream_sessions.clear();
        state.web_accept_waiters.clear();
    }
    state
        .core
        .abort_lan_stream_offer(if offer_id.is_empty() { "*" } else { offer_id });
    Json(ApiResponse::ok(json!({ "aborted": true }))).into_response()
}

async fn transfer_send_paths_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Response {
    let body = parse_optional_json(&bytes);
    let target_peer = body
        .get("target_peer_id")
        .or_else(|| body.get("target_peer"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let paths: Vec<std::path::PathBuf> = body
        .get("paths")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .collect()
        })
        .unwrap_or_default();

    if target_peer.is_empty() || paths.is_empty() {
        return api_error(
            WhooshErrorCode::Sig400InvalidRoomFormat,
            "缺少目标设备或有效文件路径",
        );
    }

    if let Some(ws_tx) = state.web_ws_peers.get(target_peer).map(|r| r.value().clone()) {
        let mut files = Vec::new();
        for p in &paths {
            let Ok(bytes) = tokio::fs::read(p).await else {
                return api_error(WhooshErrorCode::Dsk500IoFailure, "读取本地文件失败");
            };
            let fname = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("transfer.bin")
                .to_string();
            files.push((fname, bytes));
        }
        return match send_files_over_web_ws(&state, target_peer, &ws_tx, files).await {
            Ok(transfers) => {
                let accepted = !transfers.is_empty()
                    && !transfers
                        .iter()
                        .all(|t| t.status == TransferStatus::Rejected);
                Json(ApiResponse::ok(json!({
                    "accepted": accepted,
                    "transfers": transfers,
                    "transfer": transfers.first(),
                })))
                .into_response()
            }
            Err(err) => api_error(err, "Web 直传发送文件失败"),
        };
    }

    match state.core.send_paths_to_peer(target_peer, paths).await {
        Ok(transfers) => {
            let accepted = !transfers.is_empty()
                && !transfers
                    .iter()
                    .all(|t| t.status == TransferStatus::Rejected);
            Json(ApiResponse::ok(json!({
                "accepted": accepted,
                "transfers": transfers,
                "transfer": transfers.first(),
            })))
            .into_response()
        }
        Err(WhooshErrorCode::Sec409EncryptionMismatch) => api_error(
            WhooshErrorCode::Sec409EncryptionMismatch,
            "文件加密状态不一致：发送方与接收方需同时开启（或同时关闭）文件发送加密，请检查双方设置",
        ),
        Err(WhooshErrorCode::Hw404DeviceNotFound) => api_error(
            WhooshErrorCode::Hw404DeviceNotFound,
            format!("目标设备 {target_peer} 当前不在线或未接入同一网络"),
        ),
        Err(err) => api_error(err, "发送文件失败"),
    }
}

async fn native_stat_paths_handler(bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let paths = body
        .get("paths")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut items = Vec::with_capacity(paths.len());
    for v in paths {
        let Some(p_str) = v.as_str() else {
            continue;
        };
        let p = Path::new(p_str);
        if let Ok(meta) = tokio::fs::metadata(p).await {
            if meta.is_file() {
                let name = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file.bin")
                    .to_string();
                items.push(json!({
                    "path": p_str,
                    "name": name,
                    "size": meta.len(),
                    "is_dir": false,
                }));
            }
        }
    }
    Json(ApiResponse::ok(json!({ "files": items }))).into_response()
}

async fn native_read_path_chunk_handler(bytes: Bytes) -> Response {
    use tokio::io::AsyncSeekExt;
    let body = parse_optional_json(&bytes);
    let path_str = body.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let offset = body.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
    let length = (body
        .get("length")
        .and_then(|v| v.as_u64())
        .unwrap_or(262_144) as usize)
        .min(4 * 1024 * 1024);
    if path_str.is_empty() {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "缺少文件路径");
    }
    let Ok(mut file) = tokio::fs::File::open(path_str).await else {
        return api_error(WhooshErrorCode::Hw404DeviceNotFound, "无法读取本地文件");
    };
    if offset > 0 && file.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
        return api_error(WhooshErrorCode::Dsk500IoFailure, "文件偏移定位失败");
    }
    let mut buf = vec![0u8; length];
    let mut read_total = 0usize;
    while read_total < length {
        match file.read(&mut buf[read_total..]).await {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(_) => return api_error(WhooshErrorCode::Dsk500IoFailure, "读取本地文件分片失败"),
        }
    }
    buf.truncate(read_total);
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
        buf,
    )
        .into_response()
}

async fn transfer_answer_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    respond_offer_handler(State(state), bytes).await
}

async fn webrtc_save_received_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let file_name = body
        .get("file_name")
        .and_then(|v| v.as_str())
        .unwrap_or("received.bin");
    let peer_name = body
        .get("peer_name")
        .and_then(|v| v.as_str())
        .unwrap_or("Web Peer");
    let b64 = body
        .get("bytes_base64")
        .or_else(|| body.get("content_base64"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let speed_mbps = body
        .get("speed_mbps")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);

    let Ok(raw) = STANDARD.decode(b64) else {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "base64 数据无效");
    };
    let prefs = match state.core.store.get_prefs() {
        Ok(p) => p,
        Err(e) => return api_error(e, "读取接收目录配置失败"),
    };
    let inbox = Path::new(&prefs.save_dir);
    let _ = std::fs::create_dir_all(inbox);
    let final_path = resolve_non_colliding_path(inbox, file_name);
    if std::fs::write(&final_path, &raw).is_err() {
        return api_error(WhooshErrorCode::Dsk500IoFailure, "写入 WebRTC 接收文件失败");
    }
    let digest = blake3::hash(&raw).to_hex().to_string();
    let rec = TransferRecord {
        transfer_id: format!("webrtc_{}", uuid::Uuid::new_v4().simple()),
        peer_id: "webrtc_peer".into(),
        peer_name: peer_name.to_string(),
        direction: "receive".into(),
        file_name: final_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(file_name)
            .to_string(),
        file_size_bytes: raw.len() as u64,
        status: TransferStatus::Completed,
        progress_pct: 100,
        speed_mbps,
        speed_label: format_speed_label(speed_mbps),
        saved_path: Some(final_path.to_string_lossy().to_string()),
        blake3_hex: Some(digest),
        created_at_ms: now_millis(),
        received_bytes: raw.len() as u64,
    };
    let _ = state.core.store.add_transfer(&rec);
    Json(ApiResponse::ok(json!({
        "saved": true,
        "saved_path": rec.saved_path,
        "transfer": rec
    })))
    .into_response()
}

async fn native_reveal_path_handler(bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let path = body.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let target = Path::new(path);
    if path.is_empty() || !target.exists() {
        return api_error(WhooshErrorCode::Hw404DeviceNotFound, "本地文件或目录不存在");
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        if target.is_dir() {
            cmd.arg(path);
        } else {
            cmd.args(["-R", path]);
        }
        let _ = cmd.spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let dir_target = if target.is_dir() {
            target
        } else {
            target.parent().unwrap_or(target)
        };
        let _ = std::process::Command::new("xdg-open").arg(dir_target).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let canonical = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        let raw = canonical.to_string_lossy().replace('/', "\\");
        let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string();
        if target.is_dir() {
            let _ = std::process::Command::new("explorer.exe").arg(&clean).spawn();
        } else {
            let _ = std::process::Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{clean}\""))
                .spawn();
        }
    }
    Json(ApiResponse::ok(json!({ "revealed": true, "path": path }))).into_response()
}

async fn native_open_path_handler(bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let path = body.get("path").and_then(|v| v.as_str()).unwrap_or("");
    if path.is_empty() || !Path::new(path).exists() {
        return api_error(WhooshErrorCode::Hw404DeviceNotFound, "本地文件不存在或已被移除");
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", path])
        .spawn();
    Json(ApiResponse::ok(json!({ "opened": true, "path": path }))).into_response()
}

async fn floating_island_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if let Ok(mut prefs) = state.core.store.get_prefs() {
        prefs.floating_island_enabled = enabled;
        let _ = state.core.store.save_prefs(&prefs);
    }
    Json(ApiResponse::ok(json!({
        "enabled": enabled,
        "island_target_status": if enabled {
            "悬浮窗热区已启用"
        } else {
            "悬浮窗服务已关闭"
        }
    })))
    .into_response()
}

async fn clipboard_send_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let target = body
        .get("target_peer")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let text = body.get("text").and_then(|v| v.as_str()).unwrap_or("");

    if target.is_empty() || text.trim().is_empty() {
        return Json(ApiResponse::ok(json!({
            "sent": false,
            "message": "剪贴板为空或未指定目标设备"
        })))
        .into_response();
    }

    match state.core.send_clipboard_text_to_peer(target, text).await {
        Ok(peer_name) => Json(ApiResponse::ok(json!({
            "sent": true,
            "target_peer": peer_name,
            "clipboard_summary": format!("已发往 {peer_name}：{} 字节", text.len())
        })))
        .into_response(),
        Err((code, msg)) => api_error(code, msg),
    }
}

async fn clipboard_dismiss_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let clip_id = body.get("clip_id").and_then(|v| v.as_str());
    state.core.dismiss_incoming_clipboard(clip_id);
    Json(ApiResponse::ok(json!({ "dismissed": true }))).into_response()
}

async fn live_activity_handler(bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let pct = body
        .get("progress_pct")
        .and_then(|v| v.as_str())
        .unwrap_or("0%");
    let target = body
        .get("target_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let file_name = body
        .get("file_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    Json(ApiResponse::ok(json!({
        "active": !target.is_empty(),
        "la_target_name": target,
        "la_progress_pct": pct,
        "la_file_name": file_name
    })))
    .into_response()
}

async fn share_handoff_handler(bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let title = body
        .get("items_title")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let size = body
        .get("items_size")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    Json(ApiResponse::ok(json!({
        "handoff_id": format!("sh_{}", uuid::Uuid::new_v4().simple()),
        "share_items_title": title,
        "share_items_size": size,
        "memory_cap_mb": 120
    })))
    .into_response()
}

async fn web_net_config_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let mut cfg = state
        .web_net_config
        .get("current")
        .map(|v| v.clone())
        .unwrap_or_else(|| json!({}));
    if let (Some(dst), Some(src)) = (cfg.as_object_mut(), body.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    state.web_net_config.insert("current".into(), cfg.clone());
    Json(ApiResponse::ok(json!({
        "config": cfg,
        "saved": true
    })))
    .into_response()
}

async fn stream_status_handler(State(state): State<Arc<AppState>>) -> Response {
    let active = state
        .core
        .active_transfer
        .iter()
        .next()
        .map(|e| e.value().clone());
    let latest = active.or_else(|| state.core.store.list_transfers().ok().and_then(|v| v.into_iter().next()));

    Json(ApiResponse::ok(json!({
        "active": latest.as_ref().map(|t| t.status == TransferStatus::Transferring).unwrap_or(false),
        "engine": "service_worker_readable_stream",
        "incoming_file_name": latest.as_ref().map(|t| t.file_name.clone()).unwrap_or_default(),
        "received_snippet_text": "",
        "speed_label": latest.as_ref().map(|t| t.speed_label.clone()).unwrap_or_else(|| format_speed_label(0.0)),
        "progress_pct": latest.as_ref().map(|t| t.progress_pct).unwrap_or(0)
    })))
    .into_response()
}

fn probe_default_route_ipv4() -> Option<std::net::Ipv4Addr> {
    for target in ["8.8.8.8:80", "1.1.1.1:80"] {
        if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(target).is_ok() {
                if let Ok(std::net::SocketAddr::V4(local)) = sock.local_addr() {
                    let ip = *local.ip();
                    if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                        return Some(ip);
                    }
                }
            }
        }
    }
    None
}

#[cfg(unix)]
fn enumerate_interface_ipv4s() -> Vec<(String, std::net::Ipv4Addr)> {
    let mut results = Vec::new();
    // Try Linux `ip -o -4 addr show` first
    if let Ok(out) = std::process::Command::new("ip")
        .args(["-o", "-4", "addr", "show"])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 4 && parts[2] == "inet" {
                    let iface = parts[1].to_string();
                    if let Some(ip_str) = parts[3].split('/').next() {
                        if let Ok(ip) = ip_str.parse::<std::net::Ipv4Addr>() {
                            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                                results.push((iface, ip));
                            }
                        }
                    }
                }
            }
            if !results.is_empty() {
                return results;
            }
        }
    }

    // Fallback to macOS / BSD `ifconfig`
    if let Ok(out) = std::process::Command::new("ifconfig").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut current_iface = String::new();
            for line in text.lines() {
                if !line.starts_with('\t') && !line.starts_with(' ') {
                    if let Some(name) = line.split(':').next() {
                        current_iface = name.trim().to_string();
                    }
                } else {
                    let trimmed = line.trim_start();
                    if let Some(rest) = trimmed.strip_prefix("inet ") {
                        if let Some(ip_str) = rest.split_whitespace().next() {
                            if let Ok(ip) = ip_str.parse::<std::net::Ipv4Addr>() {
                                if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local()
                                {
                                    results.push((current_iface.clone(), ip));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    results
}

#[cfg(windows)]
fn enumerate_interface_ipv4s() -> Vec<(String, std::net::Ipv4Addr)> {
    let mut results = Vec::new();
    if let Ok(out) = std::process::Command::new("ipconfig").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                if line.contains("IPv4") || line.contains("IP Address") {
                    if let Some((_, rhs)) = line.rsplit_once(':') {
                        let ip_str = rhs.trim().trim_end_matches("(Preferred)").trim();
                        if let Ok(ip) = ip_str.parse::<std::net::Ipv4Addr>() {
                            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                                results.push(("LAN".to_string(), ip));
                            }
                        }
                    }
                }
            }
        }
    }
    results
}

fn detect_network_candidates(web_port: u16) -> (String, Vec<Value>) {
    let mut ordered_ips: Vec<(String, std::net::Ipv4Addr)> = Vec::new();
    let iface_ips = enumerate_interface_ipv4s();

    if let Some(primary) = probe_default_route_ipv4() {
        let primary_iface = iface_ips
            .iter()
            .find(|(_, ip)| *ip == primary)
            .map(|(iface, _)| iface.clone())
            .unwrap_or_default();
        ordered_ips.push((primary_iface, primary));
    }

    for (iface, ip) in iface_ips {
        if !ordered_ips.iter().any(|(_, existing)| *existing == ip) {
            ordered_ips.push((iface, ip));
        }
    }

    let mut candidates: Vec<Value> = Vec::new();

    if let Ok(pub_origin) = std::env::var("WHOOSH_PUBLIC_WEB_ORIGIN") {
        let trimmed = pub_origin.trim().trim_end_matches('/').to_string();
        if !trimmed.is_empty() {
            candidates.push(json!({
                "label": format!("公网地址 · {trimmed}"),
                "origin": trimmed,
                "host": trimmed,
                "kind": "public"
            }));
        }
    }

    let default_lan_ip = ordered_ips
        .first()
        .map(|(_, ip)| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());

    for (iface, ip) in &ordered_ips {
        let ip_str = ip.to_string();
        let label = if iface.is_empty() {
            format!("局域网 IP · {ip_str}:{web_port}")
        } else {
            format!("局域网 IP ({iface}) · {ip_str}:{web_port}")
        };
        candidates.push(json!({
            "label": label,
            "origin": format!("http://{ip_str}:{web_port}"),
            "host": ip_str,
            "kind": "lan"
        }));
    }

    candidates.push(json!({
        "label": format!("仅本机调试 · 127.0.0.1:{web_port}"),
        "origin": format!("http://127.0.0.1:{web_port}"),
        "host": "127.0.0.1",
        "kind": "loopback"
    }));

    (default_lan_ip, candidates)
}

async fn network_addresses_handler(State(state): State<Arc<AppState>>) -> Response {
    let web_port = std::env::var("WHOOSH_WEB_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(5179);
    let (default_lan_ip, candidates) = detect_network_candidates(web_port);
    let default_origin = candidates
        .first()
        .and_then(|c| c.get("origin"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("http://127.0.0.1:{web_port}"));

    Json(ApiResponse::ok(json!({
        "default_lan_ip": default_lan_ip,
        "default_origin": default_origin,
        "web_port": web_port,
        "http_port": state.core.http_port,
        "candidates": candidates
    })))
    .into_response()
}

fn parse_stun_mapped_ipv4(pkt: &[u8], expected_tx_id: &[u8; 12]) -> Option<std::net::Ipv4Addr> {
    if pkt.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    let msg_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    let magic = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if msg_type != 0x0101 || magic != 0x2112_A442 || &pkt[8..20] != expected_tx_id {
        return None;
    }
    let end = (20 + msg_len).min(pkt.len());
    let mut pos = 20;
    let mut mapped_fallback: Option<std::net::Ipv4Addr> = None;

    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let attr_len = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > end {
            break;
        }
        let val = &pkt[pos..pos + attr_len];
        // XOR-MAPPED-ADDRESS (0x0020)
        if attr_type == 0x0020 && attr_len >= 8 && val[1] == 0x01 {
            let ip_bytes = [
                val[4] ^ 0x21,
                val[5] ^ 0x12,
                val[6] ^ 0xA4,
                val[7] ^ 0x42,
            ];
            return Some(std::net::Ipv4Addr::from(ip_bytes));
        }
        // MAPPED-ADDRESS (0x0001) fallback
        if attr_type == 0x0001 && attr_len >= 8 && val[1] == 0x01 {
            mapped_fallback = Some(std::net::Ipv4Addr::new(val[4], val[5], val[6], val[7]));
        }
        let padded = (attr_len + 3) & !3;
        pos = pos.saturating_add(padded);
    }

    mapped_fallback
}

async fn probe_public_ipv4_via_stun() -> Option<(std::net::Ipv4Addr, &'static str)> {
    const STUN_SERVERS: [&str; 2] = ["stun.cloudflare.com:3478", "stun.l.google.com:19302"];

    let socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let now_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut tx_id = [0u8; 12];
    tx_id[..8].copy_from_slice(&(now_nanos as u64).to_be_bytes());
    tx_id[8..12].copy_from_slice(&0x5748_5348u32.to_be_bytes());

    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&0x0001u16.to_be_bytes()); // Binding Request
    req[2..4].copy_from_slice(&0x0000u16.to_be_bytes()); // Length 0
    req[4..8].copy_from_slice(&0x2112_A442u32.to_be_bytes()); // Magic Cookie
    req[8..20].copy_from_slice(&tx_id);

    for server in STUN_SERVERS {
        let Ok(addrs) = tokio::time::timeout(
            Duration::from_millis(1200),
            tokio::net::lookup_host(server),
        )
        .await
        else {
            continue;
        };
        let Ok(addrs) = addrs else {
            continue;
        };
        let Some(target) = addrs.into_iter().find(|a| a.is_ipv4()) else {
            continue;
        };
        if socket.send_to(&req, target).await.is_err() {
            continue;
        }
        let mut buf = [0u8; 512];
        if let Ok(Ok((len, _))) = tokio::time::timeout(
            Duration::from_millis(1500),
            socket.recv_from(&mut buf),
        )
        .await
        {
            if let Some(ip) = parse_stun_mapped_ipv4(&buf[..len], &tx_id) {
                return Some((ip, server));
            }
        }
    }
    None
}

fn is_usable_public_ipv4(ip: std::net::Ipv4Addr) -> bool {
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_unspecified()
        && !ip.is_broadcast()
        && !ip.is_multicast()
}

fn extract_public_ipv4_from_api_body(body: &str) -> Option<std::net::Ipv4Addr> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        for field in ["ip", "public_ip", "origin", "ip_addr"] {
            if let Some(raw) = v.get(field).and_then(|x| x.as_str()) {
                for piece in raw.split(',') {
                    if let Ok(ip) = piece.trim().parse::<std::net::Ipv4Addr>() {
                        if is_usable_public_ipv4(ip) {
                            return Some(ip);
                        }
                    }
                }
            }
        }
    }
    for token in trimmed.split(|c: char| c.is_whitespace() || c == ',' || c == '"' || c == '\'') {
        if let Ok(ip) = token.trim().parse::<std::net::Ipv4Addr>() {
            if is_usable_public_ipv4(ip) {
                return Some(ip);
            }
        }
    }
    None
}

async fn probe_public_ipv4_from_http_endpoint(
    host: &str,
    port: u16,
    path: &str,
    host_header: &str,
) -> Option<std::net::Ipv4Addr> {
    let addrs = tokio::time::timeout(
        Duration::from_millis(1200),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .ok()?
    .ok()?;
    let target = addrs
        .into_iter()
        .find(|a| a.is_ipv4())?;
    let mut stream = tokio::time::timeout(
        Duration::from_millis(1300),
        tokio::net::TcpStream::connect(target),
    )
    .await
    .ok()?
    .ok()?;

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: whoosh/0.2\r\nAccept: application/json, text/plain\r\nConnection: close\r\n\r\n"
    );
    if tokio::time::timeout(Duration::from_millis(800), stream.write_all(req.as_bytes()))
        .await
        .is_err()
    {
        return None;
    }
    let mut raw = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let read_res = tokio::time::timeout(Duration::from_millis(1500), async {
        while raw.len() < 8192 {
            match stream.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
        }
    })
    .await;
    if read_res.is_err() && raw.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .or_else(|| text.split_once("\n\n"))?;
    let status_line = head.lines().next().unwrap_or("");
    if !status_line.contains(" 200 ") && !status_line.ends_with(" 200") {
        return None;
    }
    extract_public_ipv4_from_api_body(body)
}

async fn probe_public_ipv4_via_https_curl() -> Option<(std::net::Ipv4Addr, &'static str)> {
    const HTTPS_ENDPOINTS: [(&str, &str); 4] = [
        ("https://api4.ipify.org?format=json", "https://api4.ipify.org"),
        ("https://checkip.amazonaws.com", "https://checkip.amazonaws.com"),
        ("https://icanhazip.com", "https://icanhazip.com"),
        ("https://ifconfig.me/ip", "https://ifconfig.me/ip"),
    ];
    for (url, label) in HTTPS_ENDPOINTS {
        let Ok(Ok(output)) = tokio::time::timeout(
            Duration::from_millis(2000),
            tokio::process::Command::new("curl")
                .args(["-4", "-fsSL", "--max-time", "2", url])
                .output(),
        )
        .await
        else {
            continue;
        };
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if let Some(ip) = extract_public_ipv4_from_api_body(&stdout) {
                return Some((ip, label));
            }
        }
    }
    None
}

async fn probe_public_ipv4_via_web_api() -> Option<(std::net::Ipv4Addr, &'static str)> {
    const HTTP_ENDPOINTS: [(&str, u16, &str, &str); 3] = [
        ("api.ipify.org", 80, "/?format=json", "http://api.ipify.org"),
        ("checkip.amazonaws.com", 80, "/", "http://checkip.amazonaws.com"),
        ("icanhazip.com", 80, "/", "http://icanhazip.com"),
    ];
    for (host, port, path, label) in HTTP_ENDPOINTS {
        if let Some(ip) = probe_public_ipv4_from_http_endpoint(host, port, path, host).await {
            return Some((ip, label));
        }
    }
    probe_public_ipv4_via_https_curl().await
}

async fn resolve_public_ipv4_with_fallback(
    state: &AppState,
    force_refresh: bool,
) -> Option<(std::net::Ipv4Addr, String)> {
    if !force_refresh {
        let guard = state.cached_public_ip.lock().await;
        if let Some((ip, ref src, ts)) = *guard {
            if ts.elapsed() < Duration::from_secs(60) {
                return Some((ip, src.clone()));
            }
        }
    }

    let stun_res = probe_public_ipv4_via_stun()
        .await
        .filter(|(ip, _)| is_usable_public_ipv4(*ip))
        .map(|(ip, src)| (ip, format!("STUN ({src})")));

    let resolved = match stun_res {
        Some(hit) => Some(hit),
        None => probe_public_ipv4_via_web_api()
            .await
            .map(|(ip, src)| (ip, format!("WebAPI ({src})"))),
    };

    if let Some((ip, ref src)) = resolved {
        let mut guard = state.cached_public_ip.lock().await;
        *guard = Some((ip, src.clone(), Instant::now()));
    }
    resolved
}

async fn network_public_ip_handler(State(state): State<Arc<AppState>>) -> Response {
    let web_port = std::env::var("WHOOSH_WEB_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(5179);
    let (default_lan_ip, _) = detect_network_candidates(web_port);

    match resolve_public_ipv4_with_fallback(&state, true).await {
        Some((public_ip, source)) => {
            let public_str = public_ip.to_string();
            let behind_nat = public_str != default_lan_ip;
            Json(ApiResponse::ok(json!({
                "public_ip": public_str,
                "behind_nat": behind_nat,
                "default_lan_ip": default_lan_ip,
                "web_port": web_port,
                "origin": format!("http://{public_str}:{web_port}"),
                "source": source
            })))
            .into_response()
        }
        None => api_error(
            WhooshErrorCode::Sig400InvalidRoomFormat,
            "无法通过 STUN 或公网 IP API 探测出口地址，请检查外网连接",
        ),
    }
}

async fn network_set_public_ip_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let raw = body
        .get("public_ip")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if raw.is_empty() {
        let _ = state
            .core
            .store
            .put_kv_json("manual_public_ip", &String::new());
        return Json(ApiResponse::ok(json!({
            "public_ip": null,
            "manual_public_ip": null,
            "cleared": true
        })))
        .into_response();
    }
    let Some(parsed_ip) = parse_ip_literal(raw) else {
        return api_error(
            WhooshErrorCode::Sig400InvalidRoomFormat,
            "请输入有效的 IPv4 或 IPv6 公网地址",
        );
    };
    let canonical = parsed_ip.to_string();
    if let Err(err) = state.core.store.put_kv_json("manual_public_ip", &canonical) {
        return api_error(err, "保存手动公网 IP 失败");
    }
    Json(ApiResponse::ok(json!({
        "public_ip": canonical,
        "manual_public_ip": canonical,
        "ip_version": if parsed_ip.is_ipv6() { 6 } else { 4 }
    })))
    .into_response()
}

async fn network_qr_bundle_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let requested_room = body
        .get("room_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| is_valid_room_id(s))
        .map(|s| s.to_string());
    let room_id = requested_room.unwrap_or_else(generate_room_id);

    let (tx, _) = broadcast::channel(512);
    state.rooms.entry(room_id.clone()).or_insert(RoomSlot {
        peer_count: 1,
        locked: false,
        last_active: Instant::now(),
        relay_tx: tx,
    });

    let secret_key = body
        .get("secret_key")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(generate_random_signal_key);
    let include_public = body
        .get("include_public")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    if let Some(custom_val) = body.get("custom_public_ip").and_then(|v| v.as_str()) {
        let trimmed = custom_val.trim();
        if trimmed.is_empty() {
            let _ = state
                .core
                .store
                .put_kv_json("manual_public_ip", &String::new());
        } else if let Some(ip) = parse_ip_literal(trimmed) {
            let _ = state
                .core
                .store
                .put_kv_json("manual_public_ip", &ip.to_string());
        } else {
            return api_error(
                WhooshErrorCode::Sig400InvalidRoomFormat,
                "手动设置的公网地址无效，请输入合法的 IPv4 或 IPv6",
            );
        }
    }
    let manual_public_ip = state
        .core
        .store
        .get_kv_json::<String>("manual_public_ip")
        .ok()
        .flatten()
        .and_then(|s| parse_ip_literal(&s).map(|ip| ip.to_string()));

    state
        .core
        .qr_room_keys
        .insert(room_id.clone(), secret_key.clone());

    let web_port = std::env::var("WHOOSH_WEB_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(5179);

    let mut ordered_lan_ips = enumerate_interface_ipv4s();
    if let Some(default_ip) = probe_default_route_ipv4() {
        ordered_lan_ips.retain(|(_, ip)| *ip != default_ip);
        ordered_lan_ips.insert(0, ("default".into(), default_ip));
    }

    let mut ips: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (_, ip) in ordered_lan_ips {
        let s = ip.to_string();
        if seen.insert(s.clone()) {
            ips.push(s);
            if ips.len() >= 8 {
                break;
            }
        }
    }
    let has_lan = !ips.is_empty();

    let mut has_public = false;
    let mut auto_public_ok = false;
    let mut public_source = String::new();
    if include_public {
        if let Ok(Some((pub_ip, src))) = tokio::time::timeout(
            Duration::from_millis(2400),
            resolve_public_ipv4_with_fallback(&state, false),
        )
        .await
        {
            let pub_str = pub_ip.to_string();
            has_public = true;
            auto_public_ok = true;
            public_source = src;
            if seen.insert(pub_str.clone()) {
                ips.push(pub_str);
            }
        }
    }
    if let Some(ref manual_ip) = manual_public_ip {
        has_public = true;
        public_source = if auto_public_ok {
            format!("{public_source} + 手动设置")
        } else {
            "手动设置".to_string()
        };
        if seen.insert(manual_ip.clone()) {
            ips.push(manual_ip.clone());
        }
    }

    if (ips.is_empty() || cfg!(test)) && seen.insert("127.0.0.1".to_string()) {
        ips.push("127.0.0.1".to_string());
    }
    ips.truncate(10);

    let Ok(identity) = state.core.store.get_identity() else {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "读取本机身份失败");
    };
    let display_name = state
        .core
        .store
        .get_prefs()
        .map(|p| p.device_name)
        .unwrap_or_else(|_| "Whoosh Desktop".to_string());

    let bundle = QrEndpointBundle {
        v: 1,
        p: identity.peer_id,
        n: display_name,
        fp: identity.fingerprint,
        dt: "desktop".to_string(),
        t: state.core.tcp_port,
        h: state.core.http_port,
        w: web_port,
        ips,
    };

    let Ok(raw_json) = serde_json::to_vec(&bundle) else {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "序列化配对数据失败");
    };
    let Ok(sealed) = encrypt_signal_payload(&secret_key, &raw_json) else {
        return api_error(WhooshErrorCode::Sig400InvalidRoomFormat, "加密配对地址失败");
    };

    let pairing_url = format!("whoosh://pair?r={room_id}&ep={sealed}#key={secret_key}");
    Json(ApiResponse::ok(json!({
        "room_id": room_id,
        "secret_key": secret_key,
        "ep": sealed,
        "pairing_url": pairing_url,
        "endpoint_count": bundle.ips.len(),
        "has_lan": has_lan,
        "has_public": has_public,
        "public_ip_auto_failed": include_public && !auto_public_ok,
        "manual_public_ip": manual_public_ip,
        "public_source": public_source
    })))
    .into_response()
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> Response {
    ws.on_upgrade(move |socket| handle_ws_socket(socket, state))
}

async fn handle_ws_socket(socket: WebSocket, state: Arc<AppState>) {
    let conn_id = NEXT_WS_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (mut sender, mut receiver) = socket.split();
    let mut joined_room: Option<String> = None;
    let mut room_rx: Option<broadcast::Receiver<(u64, RoomRelayFrame)>> = None;

    loop {
        tokio::select! {
            inbound = receiver.next() => {
                let Some(Ok(msg)) = inbound else { break; };
                match msg {
                    Message::Text(txt) => {
                        if txt.len() > MAX_SIGNAL_FRAME_BYTES {
                            let err = WsSignalingPacket::Error {
                                error_code: WhooshErrorCode::Sig413FrameTooLarge.as_str().into(),
                                message: "信令帧超过 32 KB 上限".into(),
                            };
                            let _ = sender.send(Message::Text(serde_json::to_string(&err).unwrap())).await;
                            continue;
                        }
                        if let Ok(pkt) = serde_json::from_str::<WsSignalingPacket>(&txt) {
                            match pkt {
                                WsSignalingPacket::CreateRoom => {
                                    let room_id = generate_room_id();
                                    let (tx, rx) = broadcast::channel(512);
                                    state.rooms.insert(room_id.clone(), RoomSlot {
                                        peer_count: 1,
                                        locked: false,
                                        last_active: Instant::now(),
                                        relay_tx: tx,
                                    });
                                    joined_room = Some(room_id.clone());
                                    room_rx = Some(rx);
                                    let reply = WsSignalingPacket::RoomCreated {
                                        room_id,
                                        ttl_secs: ROOM_TTL_SECS,
                                    };
                                    let _ = sender.send(Message::Text(serde_json::to_string(&reply).unwrap())).await;
                                }
                                WsSignalingPacket::JoinRoom { room_id, peer_role } => {
                                    if !is_valid_room_id(&room_id) {
                                        let err = WsSignalingPacket::Error {
                                            error_code: WhooshErrorCode::Sig400InvalidRoomFormat.as_str().into(),
                                            message: "房间号格式不合法".into(),
                                        };
                                        let _ = sender.send(Message::Text(serde_json::to_string(&err).unwrap())).await;
                                        continue;
                                    }
                                    if let Some(mut slot) = state.rooms.get_mut(&room_id) {
                                        if slot.locked {
                                            let err = WsSignalingPacket::Error {
                                                error_code: WhooshErrorCode::Sig409RoomFull.as_str().into(),
                                                message: "房间人数已满（2/2）".into(),
                                            };
                                            let _ = sender.send(Message::Text(serde_json::to_string(&err).unwrap())).await;
                                        } else {
                                            slot.peer_count += 1;
                                            slot.locked = slot.peer_count >= 2;
                                            slot.last_active = Instant::now();
                                            joined_room = Some(room_id.clone());
                                            room_rx = Some(slot.relay_tx.subscribe());
                                            let mut joined_val = serde_json::to_value(&WsSignalingPacket::PeerJoined {
                                                room_id: room_id.clone(),
                                                locked: slot.locked,
                                                peer_count: slot.peer_count,
                                            }).unwrap();
                                            if let Some(ref role) = peer_role {
                                                if !role.trim().is_empty() {
                                                    joined_val["peer_role"] = Value::String(role.clone());
                                                }
                                            }
                                            let encoded = joined_val.to_string();
                                            let _ = slot.relay_tx.send((conn_id, RoomRelayFrame::Text(encoded.clone())));
                                            let _ = sender.send(Message::Text(encoded)).await;
                                        }
                                    } else {
                                        let err = WsSignalingPacket::Error {
                                            error_code: WhooshErrorCode::Sig404RoomNotFound.as_str().into(),
                                            message: "房间不存在或已过期".into(),
                                        };
                                        let _ = sender.send(Message::Text(serde_json::to_string(&err).unwrap())).await;
                                    }
                                }
                                WsSignalingPacket::SignalRelay { ref room_id, .. } => {
                                    if let Some(mut slot) = state.rooms.get_mut(room_id) {
                                        slot.last_active = Instant::now();
                                        let _ = slot.relay_tx.send((conn_id, RoomRelayFrame::Text(txt)));
                                    }
                                }
                                WsSignalingPacket::Heartbeat => {
                                    if let Some(ref rid) = joined_room {
                                        if let Some(mut slot) = state.rooms.get_mut(rid) {
                                            slot.last_active = Instant::now();
                                        }
                                    }
                                    let _ = sender.send(Message::Text(serde_json::to_string(&WsSignalingPacket::Heartbeat).unwrap())).await;
                                }
                                _ => {}
                            }
                        } else if let Some(ref rid) = joined_room {
                            if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                                let t = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
                                if matches!(
                                    t,
                                    "web_hello"
                                        | "peer_hello"
                                        | "rtc_pair_decision"
                                        | "file_offer"
                                        | "file_accept"
                                        | "file_meta"
                                        | "file_eof"
                                        | "file_cancel"
                                ) {
                                    if let Some(mut slot) = state.rooms.get_mut(rid) {
                                        slot.last_active = Instant::now();
                                        let _ = slot.relay_tx.send((conn_id, RoomRelayFrame::Text(txt)));
                                    }
                                }
                            }
                        }
                    }
                    Message::Binary(bin) => {
                        if bin.len() <= 1024 * 1024 {
                            if let Some(ref rid) = joined_room {
                                if let Some(mut slot) = state.rooms.get_mut(rid) {
                                    slot.last_active = Instant::now();
                                    let _ = slot.relay_tx.send((conn_id, RoomRelayFrame::Binary(bin)));
                                }
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            relayed = async {
                match room_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Ok((from_id, frame)) = relayed {
                    if from_id != conn_id {
                        let res = match frame {
                            RoomRelayFrame::Text(payload) => sender.send(Message::Text(payload)).await,
                            RoomRelayFrame::Binary(payload) => sender.send(Message::Binary(payload)).await,
                        };
                        if res.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }
}

async fn web_hello_handler(State(state): State<Arc<AppState>>) -> Response {
    let Ok(identity) = state.core.store.get_identity() else {
        return api_error(WhooshErrorCode::Dsk500IoFailure, "读取本地设备标识失败");
    };
    let Ok(prefs) = state.core.store.get_prefs() else {
        return api_error(WhooshErrorCode::Dsk500IoFailure, "读取本地配置失败");
    };
    let ws_port = if state.core.http_port > 0 {
        state.core.http_port
    } else {
        8080
    };
    Json(json!({
        "success": true,
        "peer_id": identity.peer_id,
        "display_name": prefs.device_name,
        "device_type": "desktop",
        "fingerprint": identity.fingerprint,
        "tcp_port": state.core.tcp_port,
        "ws_port": ws_port,
    }))
    .into_response()
}

async fn web_ws_handler(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let remote_ip = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split(',').next())
        .and_then(|s| parse_ip_literal(s))
        .map(|ip| normalize_ip_addr(ip).to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    ws.on_upgrade(move |socket| handle_web_direct_ws(socket, state, remote_ip))
}

async fn send_files_over_web_ws(
    state: &Arc<AppState>,
    target_peer: &str,
    ws_tx: &tokio::sync::mpsc::UnboundedSender<Message>,
    files: Vec<(String, Vec<u8>)>,
) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
    if files.is_empty() {
        return Err(WhooshErrorCode::Sig400InvalidRoomFormat);
    }
    let offer_id = format!("web_tx_{}", uuid::Uuid::new_v4().simple());
    let local_name = state
        .core
        .store
        .get_prefs()
        .map(|p| p.device_name)
        .unwrap_or_else(|_| "Whoosh Desktop".into());
    let peer_name = state
        .core
        .live_peers
        .get(target_peer)
        .map(|p| p.device.display_name.clone())
        .unwrap_or_else(|| "Whoosh Web".into());
    let files_json: Vec<Value> = files
        .iter()
        .map(|(n, b)| json!({ "name": n, "size": b.len() }))
        .collect();
    let (acc_tx, acc_rx) = tokio::sync::oneshot::channel::<bool>();
    state.web_accept_waiters.insert(offer_id.clone(), acc_tx);
    if ws_tx
        .send(Message::Text(
            json!({
                "type": "file_offer",
                "offerId": offer_id,
                "senderName": local_name,
                "files": files_json,
            })
            .to_string(),
        ))
        .is_err()
    {
        state.web_accept_waiters.remove(&offer_id);
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    let accepted = tokio::time::timeout(Duration::from_secs(60), acc_rx)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or(false);
    state.web_accept_waiters.remove(&offer_id);
    if !accepted {
        return Ok(files
            .into_iter()
            .enumerate()
            .map(|(idx, (fname, bytes))| TransferRecord {
                transfer_id: format!("{offer_id}_{}", idx + 1),
                peer_id: target_peer.to_string(),
                peer_name: peer_name.clone(),
                direction: "send".into(),
                file_name: fname,
                file_size_bytes: bytes.len() as u64,
                status: TransferStatus::Rejected,
                progress_pct: 0,
                speed_mbps: 0.0,
                speed_label: "对端拒收".into(),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: now_millis(),
                received_bytes: 0,
            })
            .collect());
    }

    let started = Instant::now();
    let total_bytes: u64 = files.iter().map(|(_, b)| b.len() as u64).sum();
    let mut records = Vec::with_capacity(files.len());
    for (idx, (fname, bytes)) in files.into_iter().enumerate() {
        let sz = bytes.len() as u64;
        if ws_tx
            .send(Message::Text(
                json!({ "type": "file_meta", "name": fname, "size": sz }).to_string(),
            ))
            .is_err()
        {
            return Err(WhooshErrorCode::Hw404DeviceNotFound);
        }
        for chunk in bytes.chunks(256 * 1024) {
            if ws_tx.send(Message::Binary(chunk.to_vec())).is_err() {
                return Err(WhooshErrorCode::Hw404DeviceNotFound);
            }
        }
        if ws_tx
            .send(Message::Text(
                json!({ "type": "file_eof", "name": fname }).to_string(),
            ))
            .is_err()
        {
            return Err(WhooshErrorCode::Hw404DeviceNotFound);
        }
        let secs = started.elapsed().as_secs_f64().max(0.001);
        let mbps = (total_bytes as f64 / (1024.0 * 1024.0)) / secs;
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let rec = TransferRecord {
            transfer_id: format!("{offer_id}_{}", idx + 1),
            peer_id: target_peer.to_string(),
            peer_name: peer_name.clone(),
            direction: "send".into(),
            file_name: fname,
            file_size_bytes: sz,
            status: TransferStatus::Completed,
            progress_pct: 100,
            speed_mbps: mbps,
            speed_label: format_speed_label(mbps),
            saved_path: None,
            blake3_hex: Some(digest),
            created_at_ms: now_millis(),
            received_bytes: sz,
        };
        let _ = state.core.store.add_transfer(&rec);
        records.push(rec);
    }
    Ok(records)
}

struct WebIncomingSlot {
    part_path: std::path::PathBuf,
    file: tokio::fs::File,
    safe_name: String,
    hasher: blake3::Hasher,
    written: u64,
}

async fn handle_web_direct_ws(socket: WebSocket, state: Arc<AppState>, remote_ip: String) {
    let (mut sender, mut receiver) = socket.split();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Message>();
    let mut keepalive_interval = tokio::time::interval(Duration::from_secs(2));
    keepalive_interval.tick().await;

    let mut connected_peer_id: Option<String> = None;
    let mut connected_peer_name = String::from("Whoosh Web");
    let mut connected_dtype = String::from("laptop");
    let mut connected_fp = String::new();

    let mut rx_offer_id: Option<String> = None;
    let mut rx_sender_name = String::from("Whoosh Web");
    let mut rx_total_bytes: u64 = 0;
    let mut rx_written_total: u64 = 0;
    let mut rx_expected_files: usize = 0;
    let mut rx_completed_files: usize = 0;
    let mut rx_started_at = Instant::now();
    let mut rx_slot: Option<WebIncomingSlot> = None;

    let mut pending_offer_rx: Option<tokio::sync::oneshot::Receiver<(bool, bool)>> = None;
    let mut pending_offer_meta: Option<(String, String, u64, usize)> = None;
    let mut pending_offer_deadline: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;

    loop {
        tokio::select! {
            maybe_out = rx.recv() => {
                let Some(msg) = maybe_out else { break; };
                if sender.send(msg).await.is_err() {
                    break;
                }
            }
            _ = keepalive_interval.tick() => {
                if let Some(ref pid) = connected_peer_id {
                    if let Some(mut entry) = state.core.live_peers.get_mut(pid) {
                        entry.last_seen = Instant::now();
                    }
                }
                if sender.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
            res = async {
                match pending_offer_rx.as_mut() {
                    Some(r) => r.await,
                    None => std::future::pending().await,
                }
            } => {
                pending_offer_rx = None;
                pending_offer_deadline = None;
                let accepted = matches!(res, Ok((true, _)));
                if let Some((oid, sname, total_bytes, file_count)) = pending_offer_meta.take() {
                    let _ = tx.send(Message::Text(
                        json!({
                            "type": "file_accept",
                            "offerId": oid,
                            "accepted": accepted,
                        })
                        .to_string(),
                    ));
                    if accepted {
                        rx_offer_id = Some(oid);
                        rx_sender_name = sname;
                        rx_total_bytes = total_bytes;
                        rx_written_total = 0;
                        rx_expected_files = file_count;
                        rx_completed_files = 0;
                        rx_started_at = Instant::now();
                    }
                }
            }
            _ = async {
                match pending_offer_deadline.as_mut() {
                    Some(d) => d.as_mut().await,
                    None => std::future::pending().await,
                }
            } => {
                pending_offer_rx = None;
                pending_offer_deadline = None;
                if let Some((oid, _, _, _)) = pending_offer_meta.take() {
                    state.core.pending_offers.remove(&oid);
                    let _ = tx.send(Message::Text(
                        json!({
                            "type": "file_accept",
                            "offerId": oid,
                            "accepted": false,
                        })
                        .to_string(),
                    ));
                }
            }
            inbound = receiver.next() => {
                let Some(Ok(msg)) = inbound else { break; };
                match msg {
                    Message::Text(txt) => {
                        let Ok(pkt) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        let pkt_type = pkt.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        match pkt_type {
                            "web_hello" => {
                                let pid = pkt
                                    .get("peerId")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                if pid.is_empty() {
                                    continue;
                                }
                                let pname = pkt
                                    .get("displayName")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("Whoosh Web")
                                    .trim()
                                    .to_string();
                                let dtype = pkt
                                    .get("deviceType")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("laptop")
                                    .trim()
                                    .to_string();
                                let fp = pkt
                                    .get("fingerprint")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                connected_peer_id = Some(pid.clone());
                                connected_peer_name = pname.clone();
                                connected_dtype = dtype.clone();
                                connected_fp = fp.clone();

                                state.web_ws_peers.insert(pid.clone(), tx.clone());
                                state.core.record_direct_peer(
                                    LanBeaconPacket {
                                        proto: "whoosh-lan-v1".into(),
                                        peer_id: pid.clone(),
                                        display_name: pname,
                                        device_type: dtype,
                                        fingerprint: fp,
                                        tcp_port: 0,
                                        http_port: 0,
                                        dnd_enabled: false,
                                        sent_at_ms: now_millis(),
                                    },
                                    remote_ip.clone(),
                                );
                                if let Some(mut live) = state.core.live_peers.get_mut(&pid) {
                                    live.device.network_hint = format!("Web IP 直连 · {remote_ip}");
                                }
                                if let (Ok(id), Ok(prefs)) = (
                                    state.core.store.get_identity(),
                                    state.core.store.get_prefs(),
                                ) {
                                    let _ = tx.send(Message::Text(
                                        json!({
                                            "type": "peer_hello",
                                            "peerId": id.peer_id,
                                            "displayName": prefs.device_name,
                                            "deviceType": "desktop",
                                            "fingerprint": id.fingerprint,
                                        })
                                        .to_string(),
                                    ));
                                }
                            }
                            "rtc_pair_decision" => {
                                let accepted = pkt
                                    .get("accepted")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                if let Some(ref pid) = connected_peer_id {
                                    if accepted {
                                        let peer_dev = PeerDevice {
                                            peer_id: pid.clone(),
                                            display_name: connected_peer_name.clone(),
                                            device_type: connected_dtype.clone(),
                                            fingerprint: connected_fp.clone(),
                                            transport: TransportKind::LanQuic,
                                            trust_level: TrustLevel::VerifiedSession,
                                            network_hint: format!("Web IP 直连 · {remote_ip}"),
                                            online: true,
                                            ip_addr: remote_ip.clone(),
                                            tcp_port: 0,
                                            http_port: 0,
                                            accent_hex: "#D0F0DC".into(),
                                            badge_hex: "#10B981".into(),
                                            remark: String::new(),
                                            error_message: String::new(),
                                        };
                                        let _ = state.core.store.upsert_trusted_peer(&peer_dev);
                                        let _ = tx.send(Message::Text(
                                            json!({
                                                "type": "rtc_pair_decision",
                                                "accepted": true,
                                            })
                                            .to_string(),
                                        ));
                                    } else {
                                        let _ = tx.send(Message::Text(
                                            json!({
                                                "type": "rtc_pair_decision",
                                                "accepted": false,
                                            })
                                            .to_string(),
                                        ));
                                        break;
                                    }
                                }
                            }
                            "file_accept" => {
                                let oid = pkt
                                    .get("offerId")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                let accepted = pkt
                                    .get("accepted")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                if let Some((_, waiter)) = state.web_accept_waiters.remove(oid) {
                                    let _ = waiter.send(accepted);
                                }
                            }
                            "file_offer" => {
                                let oid = pkt
                                    .get("offerId")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("web_rx_{}", uuid::Uuid::new_v4().simple()));
                                let sname = pkt
                                    .get("senderName")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(&connected_peer_name)
                                    .to_string();
                                let items: Vec<TransferOfferFileItem> = pkt
                                    .get("files")
                                    .and_then(|v| v.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .enumerate()
                                            .map(|(i, f)| TransferOfferFileItem {
                                                item_id: (i + 1) as u32,
                                                file_name: f
                                                    .get("name")
                                                    .and_then(|v| v.as_str())
                                                    .unwrap_or("received.bin")
                                                    .to_string(),
                                                size_bytes: f
                                                    .get("size")
                                                    .and_then(|v| v.as_u64())
                                                    .unwrap_or(0),
                                                blake3_hex: None,
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let total_bytes: u64 = items.iter().map(|f| f.size_bytes).sum();
                                let sender_key = connected_peer_id
                                    .clone()
                                    .unwrap_or_else(|| format!("web_guest_{remote_ip}"));
                                let is_trusted = matches!(
                                    state.core.store.get_peer_trust(&sender_key),
                                    Ok(Some(
                                        TrustLevel::TrustedPermanent | TrustLevel::VerifiedSession
                                    ))
                                );
                                let need_prompt = !is_trusted
                                    || state
                                        .core
                                        .require_accept_for_trusted
                                        .load(Ordering::Relaxed);
                                if !need_prompt {
                                    let _ = tx.send(Message::Text(
                                        json!({
                                            "type": "file_accept",
                                            "offerId": oid,
                                            "accepted": true,
                                        })
                                        .to_string(),
                                    ));
                                    rx_offer_id = Some(oid);
                                    rx_sender_name = sname;
                                    rx_total_bytes = total_bytes;
                                    rx_written_total = 0;
                                    rx_expected_files = items.len().max(1);
                                    rx_completed_files = 0;
                                    rx_started_at = Instant::now();
                                } else {
                                    if let Some((old_oid, _, _, _)) = pending_offer_meta.take() {
                                        state.core.pending_offers.remove(&old_oid);
                                    }
                                    let (acc_tx, acc_rx) = tokio::sync::oneshot::channel();
                                    let files_summary = items
                                        .first()
                                        .map(|f| {
                                            if items.len() == 1 {
                                                format!("{} ({} B)", f.file_name, f.size_bytes)
                                            } else {
                                                format!("{} 等 {} 项文件", f.file_name, items.len())
                                            }
                                        })
                                        .unwrap_or_else(|| "文件传输请求".into());
                                    let view = PendingTofuOfferView {
                                        offer_id: oid.clone(),
                                        sender_peer_id: sender_key,
                                        sender_name: sname.clone(),
                                        sender_fingerprint: connected_fp.clone(),
                                        pin_digits: [
                                            "0".into(),
                                            "0".into(),
                                            "0".into(),
                                            "0".into(),
                                        ],
                                        files_summary,
                                        total_bytes,
                                        created_at_ms: now_millis(),
                                        pair_only: false,
                                        already_trusted: is_trusted,
                                        files: items.clone(),
                                    };
                                    state.core.pending_offers.insert(
                                        oid.clone(),
                                        PendingTofuEntry {
                                            view,
                                            responder: acc_tx,
                                        },
                                    );
                                    pending_offer_meta = Some((
                                        oid,
                                        sname,
                                        total_bytes,
                                        items.len().max(1),
                                    ));
                                    pending_offer_rx = Some(acc_rx);
                                    pending_offer_deadline =
                                        Some(Box::pin(tokio::time::sleep(Duration::from_secs(60))));
                                }
                            }
                            "file_meta" => {
                                let raw_name = pkt
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("received.bin");
                                let safe_name = sanitize_filename(raw_name);
                                if let Ok(prefs) = state.core.store.get_prefs() {
                                    let inbox = Path::new(&prefs.save_dir);
                                    let _ = std::fs::create_dir_all(inbox);
                                    let part_path = inbox.join(format!(
                                        ".{}.{}.whooshpart",
                                        safe_name,
                                        uuid::Uuid::new_v4().simple()
                                    ));
                                    if let Ok(file) = tokio::fs::File::create(&part_path).await {
                                        if let Some(old) = rx_slot.take() {
                                            drop(old.file);
                                            let _ = tokio::fs::remove_file(&old.part_path).await;
                                        }
                                        let oid = rx_offer_id
                                            .get_or_insert_with(|| format!("web_rx_{}", uuid::Uuid::new_v4().simple()))
                                            .clone();
                                        state.core.active_transfer.insert(
                                            oid,
                                            TransferRecord {
                                                transfer_id: rx_offer_id.clone().unwrap_or_default(),
                                                peer_id: connected_peer_id
                                                    .clone()
                                                    .unwrap_or_else(|| "web_guest".into()),
                                                peer_name: rx_sender_name.clone(),
                                                direction: "receive".into(),
                                                file_name: safe_name.clone(),
                                                file_size_bytes: rx_total_bytes.max(
                                                    pkt.get("size").and_then(|v| v.as_u64()).unwrap_or(0),
                                                ),
                                                status: TransferStatus::Transferring,
                                                progress_pct: 0,
                                                speed_mbps: 0.0,
                                                speed_label: "0.0 MB/s".into(),
                                                saved_path: None,
                                                blake3_hex: None,
                                                created_at_ms: now_millis(),
                                                received_bytes: rx_written_total,
                                            },
                                        );
                                        rx_slot = Some(WebIncomingSlot {
                                            part_path,
                                            file,
                                            safe_name,
                                            hasher: blake3::Hasher::new(),
                                            written: 0,
                                        });
                                    }
                                }
                            }
                            "file_eof" => {
                                if let Some(mut slot) = rx_slot.take() {
                                    let _ = slot.file.flush().await;
                                    drop(slot.file);
                                    if let Ok(prefs) = state.core.store.get_prefs() {
                                        let inbox = Path::new(&prefs.save_dir);
                                        let _ = std::fs::create_dir_all(inbox);
                                        let final_path = resolve_non_colliding_path(inbox, &slot.safe_name);
                                        let moved = if tokio::fs::rename(&slot.part_path, &final_path).await.is_ok() {
                                            true
                                        } else {
                                            let ok = tokio::fs::copy(&slot.part_path, &final_path).await.is_ok();
                                            let _ = tokio::fs::remove_file(&slot.part_path).await;
                                            ok
                                        };
                                        if moved {
                                            let secs = rx_started_at.elapsed().as_secs_f64().max(0.001);
                                            let mbps = (rx_written_total as f64 / (1024.0 * 1024.0)) / secs;
                                            let digest = slot.hasher.finalize().to_hex().to_string();
                                            let final_name = final_path
                                                .file_name()
                                                .and_then(|s| s.to_str())
                                                .unwrap_or(&slot.safe_name)
                                                .to_string();
                                            let oid = rx_offer_id
                                                .clone()
                                                .unwrap_or_else(|| "web_rx".into());
                                            rx_completed_files += 1;
                                            let rec = TransferRecord {
                                                transfer_id: format!("{oid}_{rx_completed_files}"),
                                                peer_id: connected_peer_id
                                                    .clone()
                                                    .unwrap_or_else(|| "web_guest".into()),
                                                peer_name: rx_sender_name.clone(),
                                                direction: "receive".into(),
                                                file_name: final_name,
                                                file_size_bytes: slot.written,
                                                status: TransferStatus::Completed,
                                                progress_pct: 100,
                                                speed_mbps: mbps,
                                                speed_label: format_speed_label(mbps),
                                                saved_path: Some(final_path.to_string_lossy().to_string()),
                                                blake3_hex: Some(digest),
                                                created_at_ms: now_millis(),
                                                received_bytes: slot.written,
                                            };
                                            let _ = state.core.store.add_transfer(&rec);
                                        }
                                    }
                                    if let Some(ref oid) = rx_offer_id {
                                        if rx_completed_files >= rx_expected_files.max(1)
                                            || (rx_total_bytes > 0 && rx_written_total >= rx_total_bytes)
                                        {
                                            state.core.active_transfer.remove(oid);
                                            rx_offer_id = None;
                                        }
                                    }
                                }
                            }
                            "file_cancel" => {
                                if let Some(slot) = rx_slot.take() {
                                    drop(slot.file);
                                    let _ = tokio::fs::remove_file(&slot.part_path).await;
                                }
                                if let Some(oid) = rx_offer_id.take() {
                                    state.core.active_transfer.remove(&oid);
                                }
                            }
                            _ => {}
                        }
                    }
                    Message::Binary(bin) => {
                        if let Some(slot) = rx_slot.as_mut() {
                            if slot.file.write_all(&bin).await.is_ok() {
                                slot.hasher.update(&bin);
                                slot.written += bin.len() as u64;
                                rx_written_total += bin.len() as u64;
                                if let Some(ref oid) = rx_offer_id {
                                    if let Some(mut act) = state.core.active_transfer.get_mut(oid) {
                                        let secs = rx_started_at.elapsed().as_secs_f64().max(0.001);
                                        let mbps = (rx_written_total as f64 / (1024.0 * 1024.0)) / secs;
                                        let denom = rx_total_bytes.max(act.file_size_bytes).max(1);
                                        act.received_bytes = rx_written_total;
                                        act.progress_pct = ((rx_written_total * 100) / denom).min(100) as u8;
                                        act.speed_mbps = mbps;
                                        act.speed_label = format_speed_label(mbps);
                                    }
                                }
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    if let Some(slot) = rx_slot.take() {
        drop(slot.file);
        let _ = tokio::fs::remove_file(&slot.part_path).await;
    }
    if let Some(oid) = rx_offer_id.take() {
        state.core.active_transfer.remove(&oid);
    }
    if let Some((oid, _, _, _)) = pending_offer_meta.take() {
        state.core.pending_offers.remove(&oid);
    }
    if let Some(pid) = connected_peer_id {
        state.web_ws_peers.remove(&pid);
        state.core.live_peers.remove(&pid);
        state.core.known_direct_peers.remove(&pid);
        state.core.probe_failures.remove(&pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;
    use uuid::Uuid;
    use whoosh_core::WhooshStore;

    async fn test_app() -> Router {
        let store = Arc::new(WhooshStore::open(None).unwrap());
        let core = WhooshCoreNode::start(store, 0, 0, false).await.unwrap();
        build_app(AppState::new(core))
    }

    #[tokio::test]
    async fn empty_startup_has_zero_fake_peers_and_room_lock_works() {
        let app = test_app().await;

        let list_res = app
            .clone()
            .oneshot(
                Request::get("/v1/ipc/discovery.list_peers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list_res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(list_res.into_body(), 1024 * 64)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["data"]["peers"].as_array().unwrap().len(), 0);
        assert_eq!(v["data"]["peak_speed"].as_str().unwrap(), "0.0 MB/s");

        // Room create + lock
        let create_res = app
            .clone()
            .oneshot(
                Request::post("/v1/room.create")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"client_id":"tester"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let cb = axum::body::to_bytes(create_res.into_body(), 1024 * 64)
            .await
            .unwrap();
        let cv: Value = serde_json::from_slice(&cb).unwrap();
        let rid = cv["data"]["room_id"].as_str().unwrap();

        let j2 = app
            .clone()
            .oneshot(
                Request::post("/v1/room/join")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(r#"{{"room_id":"{rid}","enforce_lock":true}}"#)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(j2.status(), StatusCode::OK);

        let j3 = app
            .clone()
            .oneshot(
                Request::post("/v1/room/join")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(r#"{{"room_id":"{rid}","enforce_lock":true}}"#)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(j3.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn announce_and_real_transfer_offer_write_real_history() {
        let store_a = Arc::new(WhooshStore::open(None).unwrap());
        let core_a = WhooshCoreNode::start(store_a, 0, 0, false).await.unwrap();
        let app_a = build_app(AppState::new(core_a.clone()));

        let store_b = Arc::new(WhooshStore::open(None).unwrap());
        let id_b = store_b.get_identity().unwrap();
        let tmp_inbox = std::env::temp_dir().join(format!("whoosh_b_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_inbox).unwrap();
        let mut prefs_b = store_b.get_prefs().unwrap();
        prefs_b.save_dir = tmp_inbox.to_string_lossy().to_string();
        store_b.save_prefs(&prefs_b).unwrap();

        let id_a = core_a.store.get_identity().unwrap();
        store_b
            .upsert_trusted_peer(&whoosh_core::PeerDevice {
                peer_id: id_a.peer_id.clone(),
                display_name: "Node A".into(),
                device_type: "desktop".into(),
                fingerprint: id_a.fingerprint.clone(),
                transport: whoosh_protocol::TransportKind::LanQuic,
                trust_level: TrustLevel::TrustedPermanent,
                network_hint: "trusted".into(),
                online: true,
                ip_addr: "127.0.0.1".into(),
                tcp_port: 0,
                http_port: 0,
                accent_hex: "#C8D6FC".into(),
                badge_hex: "#638CEB".into(),
                remark: String::new(),
                error_message: String::new(),
            })
            .unwrap();
        let core_b = WhooshCoreNode::start(store_b.clone(), 0, 0, false).await.unwrap();

        // Announce B to A
        let ann = app_a
            .clone()
            .oneshot(
                Request::post("/v1/ipc/discovery.announce")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"peer_id":"{}","display_name":"Real Peer B","ip_addr":"127.0.0.1","tcp_port":{},"device_type":"mobile"}}"#,
                        id_b.peer_id, core_b.tcp_port
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ann.status(), StatusCode::OK);

        // Send real bytes from A to B via HTTP IPC
        let payload_b64 = STANDARD.encode(b"Hello real P2P stream!");
        let tx_res = app_a
            .clone()
            .oneshot(
                Request::post("/v1/ipc/transfer.offer")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"target_peer_id":"{}","file_name":"hello_real.txt","bytes_base64":"{}"}}"#,
                        id_b.peer_id, payload_b64
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(tx_res.status(), StatusCode::OK);

        let b_hist = store_b.list_transfers().unwrap();
        assert_eq!(b_hist.len(), 1);
        assert_eq!(b_hist[0].file_name, "hello_real.txt");
        let content = std::fs::read_to_string(b_hist[0].saved_path.as_ref().unwrap()).unwrap();
        assert_eq!(content, "Hello real P2P stream!");

        std::fs::remove_dir_all(&tmp_inbox).unwrap();
    }

    #[tokio::test]
    async fn ws_signaling_filters_self_echo_and_delivers_peer_joined_once() {
        use tokio_tungstenite::connect_async;
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        let store = Arc::new(WhooshStore::open(None).unwrap());
        let core = WhooshCoreNode::start(store, 0, 0, false).await.unwrap();
        let app = build_app(AppState::new(core));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });

        let ws_url = format!("ws://{addr}/v1/ws");
        let (mut ws_a, _) = connect_async(&ws_url).await.unwrap();
        let (mut ws_b, _) = connect_async(&ws_url).await.unwrap();

        ws_a.send(WsMsg::Text(r#"{"type":"create_room"}"#.into()))
            .await
            .unwrap();
        let msg_a1 = ws_a.next().await.unwrap().unwrap().into_text().unwrap();
        let v_a1: Value = serde_json::from_str(&msg_a1).unwrap();
        assert_eq!(v_a1["type"], "room_created");
        let room_id = v_a1["room_id"].as_str().unwrap().to_string();

        ws_b.send(WsMsg::Text(
            json!({"type":"join_room","room_id":room_id,"peer_role":"guest"}).to_string(),
        ))
        .await
        .unwrap();

        let msg_a2 = ws_a.next().await.unwrap().unwrap().into_text().unwrap();
        let msg_b1 = ws_b.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&msg_a2).unwrap()["type"], "peer_joined");
        assert_eq!(serde_json::from_str::<Value>(&msg_b1).unwrap()["type"], "peer_joined");

        // Ensure client B does NOT receive a duplicate peer_joined
        let dup_check = tokio::time::timeout(Duration::from_millis(80), ws_b.next()).await;
        assert!(dup_check.is_err(), "joiner should not receive duplicate peer_joined");

        // Client A sends encrypted relay payload -> B receives it, A receives NO self-echo
        let relay = json!({"type":"signal_relay","room_id":room_id,"payload":{"sealed":"abc123"}}).to_string();
        ws_a.send(WsMsg::Text(relay)).await.unwrap();
        let recv_b = ws_b.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&recv_b).unwrap()["payload"]["sealed"], "abc123");

        let echo_a = tokio::time::timeout(Duration::from_millis(80), ws_a.next()).await;
        assert!(echo_a.is_err(), "sender must never receive its own signal_relay echo");
    }

    #[tokio::test]
    async fn network_addresses_endpoint_returns_valid_candidates() {
        let app = test_app().await;
        let res = app
            .oneshot(
                Request::get("/v1/network/addresses")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 1024 * 64)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["success"], true);
        let candidates = v["data"]["candidates"].as_array().unwrap();
        assert!(!candidates.is_empty());
        assert!(v["data"]["default_origin"]
            .as_str()
            .unwrap()
            .starts_with("http"));
    }

    #[test]
    fn stun_xor_mapped_address_decodes_ipv4() {
        let tx_id = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        // XOR-MAPPED-ADDRESS for 203.0.113.45:5179 XORed with magic cookie 0x2112A442
        let mut pkt = vec![
            0x01, 0x01, // Binding Success Response
            0x00, 0x0c, // Attr length = 12
            0x21, 0x12, 0xA4, 0x42, // Magic cookie
        ];
        pkt.extend_from_slice(&tx_id);
        pkt.extend_from_slice(&[
            0x00, 0x20, // XOR-MAPPED-ADDRESS
            0x00, 0x08, // length 8
            0x00, 0x01, // IPv4 family
            0x35, 0x29, // x-port
            203 ^ 0x21,
            0 ^ 0x12,
            113 ^ 0xA4,
            45 ^ 0x42,
        ]);
        let ip = parse_stun_mapped_ipv4(&pkt, &tx_id).expect("decoded ipv4");
        assert_eq!(ip, std::net::Ipv4Addr::new(203, 0, 113, 45));
    }

    #[tokio::test]
    async fn scan_or_join_registers_mobile_reverse_lan_direct_peer() {
        let app = test_app().await;
        let payload = json!({
            "url": "http://192.168.1.88:54321/?r=room1234567890123456&peer=peer_mob_1&name=My%20iPhone&fp=sha256%3Aabc&dt=mobile#key=secret123"
        });
        let res = app
            .clone()
            .oneshot(
                Request::post("/v1/ipc/cmd_scan_or_join_room")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 1024 * 64)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["data"]["direct_peer"]["peer_id"], "peer_mob_1");
        assert_eq!(v["data"]["direct_peer"]["ip_addr"], "192.168.1.88");
        assert_eq!(v["data"]["direct_peer"]["tcp_port"], 54321);

        let peers_res = app
            .oneshot(
                Request::get("/v1/ipc/discovery.list_peers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let p_bytes = axum::body::to_bytes(peers_res.into_body(), 1024 * 64)
            .await
            .unwrap();
        let p_json: Value = serde_json::from_slice(&p_bytes).unwrap();
        let peers = p_json["data"]["peers"].as_array().unwrap();
        assert!(peers.iter().any(|p| p["peer_id"] == "peer_mob_1" && p["ip_addr"] == "192.168.1.88"));
    }

    #[tokio::test]
    async fn scan_or_join_establishes_bidirectional_reverse_lan_control_and_pull_stream() {
        let app = test_app().await;
        let mobile_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mob_port = mobile_listener.local_addr().unwrap().port();
        let mob_peer_id = "peer_mob_rev_bi_1";

        let payload = json!({
            "url": format!(
                "http://127.0.0.1:{mob_port}/?r=room1234567890123456&peer={mob_peer_id}&name=TestPhone&fp=sha256%3Amobfp&dt=mobile#key=secret123"
            )
        });
        let res = app
            .clone()
            .oneshot(
                Request::post("/v1/ipc/cmd_scan_or_join_room")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // 1. Mobile accepts Desktop's persistent reverse-LAN control stream ("transport": "lan_quic")
        let (ctrl_stream, _) = tokio::time::timeout(Duration::from_secs(3), mobile_listener.accept())
            .await
            .expect("reverse tunnel accept timeout")
            .unwrap();
        let (r, mut w) = tokio::io::split(ctrl_stream);
        let mut reader = BufReader::new(r);
        let mut hello_line = String::new();
        reader.read_line(&mut hello_line).await.unwrap();
        let hello: Value = serde_json::from_str(&hello_line).unwrap();
        assert_eq!(hello["packet_kind"], "usb_hello");
        assert_eq!(hello["transport"], "lan_quic");

        w.write_all(
            format!(
                "{{\"packet_kind\":\"usb_hello_ack\",\"peer_id\":\"{mob_peer_id}\",\"display_name\":\"TestPhone\",\"device_type\":\"mobile\",\"fingerprint\":\"sha256:mobfp\",\"tcp_port\":{mob_port}}}\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        w.flush().await.unwrap();

        // 2. Mobile requests reverse data channel via usb_pull_request -> Desktop dials back usb_pull_ready
        w.write_all(b"{\"packet_kind\":\"usb_pull_request\",\"pull_id\":\"pull_rev_1\"}\n")
            .await
            .unwrap();
        w.flush().await.unwrap();

        let (data_stream, _) = tokio::time::timeout(Duration::from_secs(3), mobile_listener.accept())
            .await
            .expect("reverse data pull timeout")
            .unwrap();
        let mut data_reader = BufReader::new(data_stream);
        let mut ready_line = String::new();
        data_reader.read_line(&mut ready_line).await.unwrap();
        let ready: Value = serde_json::from_str(&ready_line).unwrap();
        assert_eq!(ready["packet_kind"], "usb_pull_ready");
        assert_eq!(ready["pull_id"], "pull_rev_1");
    }

    #[tokio::test]
    async fn encryption_mismatch_rejects_and_history_delete_works() {
        let store_rx = Arc::new(WhooshStore::open(None).unwrap());
        let tmp_rx = std::env::temp_dir().join(format!("whoosh_enc_rx_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_rx).unwrap();
        let mut prefs_rx = store_rx.get_prefs().unwrap();
        prefs_rx.save_dir = tmp_rx.to_string_lossy().to_string();
        prefs_rx.encrypt_file_transfer = false;
        store_rx.save_prefs(&prefs_rx).unwrap();

        let store_tx = Arc::new(WhooshStore::open(None).unwrap());
        let id_tx = store_tx.get_identity().unwrap();
        store_rx
            .upsert_trusted_peer(&whoosh_core::PeerDevice {
                peer_id: id_tx.peer_id.clone(),
                display_name: "TxNode".into(),
                device_type: "desktop".into(),
                fingerprint: id_tx.fingerprint.clone(),
                transport: whoosh_protocol::TransportKind::LanQuic,
                trust_level: TrustLevel::TrustedPermanent,
                network_hint: "trusted".into(),
                online: true,
                ip_addr: "127.0.0.1".into(),
                tcp_port: 0,
                http_port: 0,
                accent_hex: "#D0F0DC".into(),
                badge_hex: "#10B981".into(),
                remark: String::new(),
                error_message: String::new(),
            })
            .unwrap();

        let core_rx = WhooshCoreNode::start(store_rx.clone(), 0, 0, false).await.unwrap();
        let core_tx = WhooshCoreNode::start(store_tx.clone(), 0, 0, false).await.unwrap();
        let id_rx = store_rx.get_identity().unwrap();
        let rx_addr: SocketAddr = format!("127.0.0.1:{}", core_rx.tcp_port).parse().unwrap();

        // 1. Tx encrypted (true) -> Rx unencrypted (false) must return Sec409EncryptionMismatch & record peer error
        let mismatch_err = core_tx
            .send_bytes_to_addr(rx_addr, &id_rx.peer_id, "RxNode", "secret.txt", b"abc")
            .await
            .unwrap_err();
        assert_eq!(mismatch_err, WhooshErrorCode::Sec409EncryptionMismatch);
        assert!(core_rx.peer_errors.get(&id_tx.peer_id).is_some());
        assert!(!core_rx.list_system_alerts().is_empty());

        // 2. Match both to unencrypted (false) -> succeeds & clears peer error
        let mut prefs_tx = store_tx.get_prefs().unwrap();
        prefs_tx.encrypt_file_transfer = false;
        store_tx.save_prefs(&prefs_tx).unwrap();
        let ok_rec = core_tx
            .send_bytes_to_addr(rx_addr, &id_rx.peer_id, "RxNode", "plain.txt", b"hello plain")
            .await
            .unwrap();
        assert_eq!(ok_rec.status, TransferStatus::Completed);
        assert!(core_tx.peer_errors.get(&id_rx.peer_id).is_none());

        // 3. Test /ipc/history.delete HTTP endpoint on single & multiple items
        let rec2 = core_tx
            .send_bytes_to_addr(rx_addr, &id_rx.peer_id, "RxNode", "plain2.txt", b"two")
            .await
            .unwrap();
        let app_tx = build_app(AppState::new(core_tx.clone()));
        assert_eq!(store_tx.list_transfers().unwrap().len(), 2);

        let del_res = app_tx
            .clone()
            .oneshot(
                Request::post("/v1/ipc/history.delete")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "transfer_ids": [ok_rec.transfer_id] }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_res.status(), StatusCode::OK);
        let remain = store_tx.list_transfers().unwrap();
        assert_eq!(remain.len(), 1);
        assert_eq!(remain[0].transfer_id, rec2.transfer_id);
        let _ = std::fs::remove_dir_all(&tmp_rx);
    }

    #[tokio::test]
    async fn public_ip_api_body_parser_handles_json_and_plaintext_and_rejects_private() {
        assert_eq!(
            extract_public_ipv4_from_api_body(r#"{"ip":"203.0.113.77"}"#),
            Some(std::net::Ipv4Addr::new(203, 0, 113, 77))
        );
        assert_eq!(
            extract_public_ipv4_from_api_body("198.51.100.12\n"),
            Some(std::net::Ipv4Addr::new(198, 51, 100, 12))
        );
        assert_eq!(
            extract_public_ipv4_from_api_body(r#"{"origin":"192.168.1.1, 203.0.113.99"}"#),
            Some(std::net::Ipv4Addr::new(203, 0, 113, 99))
        );
        assert_eq!(extract_public_ipv4_from_api_body("192.168.1.1"), None);
        assert_eq!(extract_public_ipv4_from_api_body("<html>error</html>"), None);

        let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_port = mock_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = mock_listener.accept().await {
                let mut req_buf = [0u8; 512];
                let _ = sock.read(&mut req_buf).await;
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"ip\":\"203.0.113.55\"}";
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let detected =
            probe_public_ipv4_from_http_endpoint("127.0.0.1", mock_port, "/", "127.0.0.1").await;
        assert_eq!(detected, Some(std::net::Ipv4Addr::new(203, 0, 113, 55)));
    }

    #[tokio::test]
    async fn qr_bundle_encrypts_ips_and_scan_or_join_probes_sequentially_to_reachable_ip() {
        let app = test_app().await;

        // 1. /v1/network/qr_bundle seals all IPs into `ep` with zero plaintext IPs in pairing_url
        let bundle_res = app
            .clone()
            .oneshot(
                Request::post("/v1/network/qr_bundle")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "include_public": false }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bundle_res.status(), StatusCode::OK);
        let b_bytes = axum::body::to_bytes(bundle_res.into_body(), 1024 * 64)
            .await
            .unwrap();
        let b_json: Value = serde_json::from_slice(&b_bytes).unwrap();
        assert_eq!(b_json["success"], true);
        let pairing_url = b_json["data"]["pairing_url"].as_str().unwrap();
        let secret_key = b_json["data"]["secret_key"].as_str().unwrap();
        let ep = b_json["data"]["ep"].as_str().unwrap();
        assert!(pairing_url.starts_with("whoosh://pair?"));
        assert!(pairing_url.contains("ep="));
        assert!(pairing_url.contains("#key="));
        assert!(!pairing_url.contains("127.0.0.1"));
        assert!(!pairing_url.contains("192.168."));
        assert!(!pairing_url.contains("10."));
        let decrypted = decrypt_signal_payload(secret_key, ep).unwrap();
        let bundle_parsed: QrEndpointBundle = serde_json::from_slice(&decrypted).unwrap();
        assert!(!bundle_parsed.ips.is_empty());

        // 2. Sequential probing: first IP (192.0.2.1 TEST-NET) unreachable -> falls back to second IP (127.0.0.1)
        let mobile_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mob_port = mobile_listener.local_addr().unwrap().port();
        let mob_key = generate_random_signal_key();
        let mob_bundle = QrEndpointBundle {
            v: 1,
            p: "peer_mob_enc_seq_1".into(),
            n: "EncryptedPhone".into(),
            fp: "sha256:encphone".into(),
            dt: "mobile".into(),
            t: mob_port,
            h: 0,
            w: 0,
            ips: vec!["192.0.2.1".into(), "127.0.0.1".into()],
        };
        let mob_ep =
            encrypt_signal_payload(&mob_key, &serde_json::to_vec(&mob_bundle).unwrap()).unwrap();
        let enc_url = format!("whoosh://pair?r=room1234567890123456&ep={mob_ep}#key={mob_key}");

        // Mobile listener replies to usb_hello with usb_hello_ack so inline application-layer handshake completes.
        let accept_task = tokio::spawn(async move {
            let (ctrl_stream, _) =
                tokio::time::timeout(Duration::from_secs(4), mobile_listener.accept())
                    .await
                    .expect("reverse tunnel accept timeout")
                    .unwrap();
            let (r, mut w) = tokio::io::split(ctrl_stream);
            let mut reader = BufReader::new(r);
            let mut hello_line = String::new();
            reader.read_line(&mut hello_line).await.unwrap();
            let hello: Value = serde_json::from_str(&hello_line).unwrap();
            assert_eq!(hello["packet_kind"], "usb_hello");
            w.write_all(
                format!(
                    "{{\"packet_kind\":\"usb_hello_ack\",\"peer_id\":\"peer_mob_enc_seq_1\",\"display_name\":\"EncryptedPhone\",\"device_type\":\"mobile\",\"fingerprint\":\"sha256:encphone\",\"tcp_port\":{mob_port}}}\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            w.flush().await.unwrap();
        });

        let join_res = app
            .clone()
            .oneshot(
                Request::post("/v1/ipc/cmd_scan_or_join_room")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "url": enc_url }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(join_res.status(), StatusCode::OK);
        let j_bytes = axum::body::to_bytes(join_res.into_body(), 1024 * 64)
            .await
            .unwrap();
        let j_json: Value = serde_json::from_slice(&j_bytes).unwrap();
        assert_eq!(j_json["data"]["encrypted"], true);
        assert_eq!(j_json["data"]["probed_attempts"], 2);
        assert_eq!(j_json["data"]["total_candidates"], 2);
        assert_eq!(j_json["data"]["direct_peer"]["ip_addr"], "127.0.0.1");
        assert_eq!(j_json["data"]["direct_peer"]["tcp_port"], mob_port);
        accept_task.await.unwrap();
    }

    #[tokio::test]
    async fn kvm_service_arrange_confirm_and_udp_input_delivery() {
        let store_a = Arc::new(whoosh_core::WhooshStore::open(None).unwrap());
        let store_b = Arc::new(whoosh_core::WhooshStore::open(None).unwrap());
        let node_a = WhooshCoreNode::start(store_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(store_b.clone(), 0, 0, false).await.unwrap();
        let id_b = store_b.get_identity().unwrap();

        let state_a = AppState::new(node_a.clone());
        let state_b = AppState::new(node_b.clone());
        let app_a = build_app(state_a.clone());
        let app_b = build_app(state_b.clone());

        node_a.record_beacon(
            LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: id_b.peer_id.clone(),
                display_name: "Desktop B".into(),
                device_type: "desktop".into(),
                fingerprint: id_b.fingerprint.clone(),
                tcp_port: node_b.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        // 1. Enable KVM service on both A and B
        for app in [&app_a, &app_b] {
            let res = app
                .clone()
                .oneshot(
                    Request::post("/v1/ipc/kvm.service")
                        .header("content-type", "application/json")
                        .body(Body::from(json!({ "enabled": true }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
        }

        // 2. Probe peers from A -> finds B with real latency and udp_port
        let probe_res = app_a
            .clone()
            .oneshot(Request::post("/v1/ipc/kvm.probe_peers").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(probe_res.status(), StatusCode::OK);
        let p_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(probe_res.into_body(), 1024 * 64).await.unwrap(),
        )
        .unwrap();
        let peers = p_json["data"]["eligible_peers"].as_array().unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0]["kvm_service_enabled"], true);
        assert!(peers[0]["latency_ms"].as_u64().unwrap() >= 1);

        // 3. Request arrangement from A
        let req_res = app_a
            .clone()
            .oneshot(
                Request::post("/v1/ipc/kvm.session.request")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "target_peer_id": id_b.peer_id,
                            "placement": "right",
                            "clipboard_sync": true,
                            "edge_debounce_ms": 120
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(req_res.status(), StatusCode::OK);
        let r_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(req_res.into_body(), 1024 * 64).await.unwrap(),
        )
        .unwrap();
        let session_id = r_json["data"]["session"]["session_id"].as_str().unwrap().to_string();

        // 4. B confirms arrangement via HTTP endpoint
        let resp_res = app_b
            .clone()
            .oneshot(
                Request::post("/v1/ipc/kvm.session.respond")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "session_id": session_id, "accepted": true }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_res.status(), StatusCode::OK);

        // 5. A sends mouse move via /ipc/kvm.send_input -> B receives via real UDP relay
        let in_res = app_a
            .clone()
            .oneshot(
                Request::post("/v1/ipc/kvm.send_input")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "kind": 1, "dx": 25, "dy": -10 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(in_res.status(), StatusCode::OK);

        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(state_a.kvm_tx_packets.load(Ordering::Relaxed), 1);
        assert_eq!(state_b.kvm_input_sink.total_applied.load(Ordering::Relaxed), 1);

        // 6. Stop session from A -> sends 0xFF panic release + closes B's session
        let stop_res = app_a
            .clone()
            .oneshot(
                Request::post("/v1/ipc/kvm.session.stop")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stop_res.status(), StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!node_b.kvm_active_gate.load(Ordering::Relaxed));
        assert!(node_b.kvm_session.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn prefs_lan_discoverable_toggle_persists_and_evicts_passive_peers() {
        let store = Arc::new(whoosh_core::WhooshStore::open(None).unwrap());
        let node = WhooshCoreNode::start(store.clone(), 0, 0, false).await.unwrap();
        let app = build_app(AppState::new(node.clone()));

        node.record_beacon(
            LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: "peer_lan_passive".into(),
                display_name: "LAN Passive".into(),
                device_type: "desktop".into(),
                fingerprint: "sha256:lanpassive".into(),
                tcp_port: 42001,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "192.168.1.50".into(),
        );
        node.record_direct_peer(
            LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: "peer_qr_invited".into(),
                display_name: "QR Invited".into(),
                device_type: "mobile".into(),
                fingerprint: "sha256:qrinvited".into(),
                tcp_port: 42002,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "192.168.1.51".into(),
        );

        let upd = app
            .clone()
            .oneshot(
                Request::post("/v1/ipc/cmd_update_desktop_prefs")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "lan_discoverable": false }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(upd.status(), StatusCode::OK);

        let list = app
            .clone()
            .oneshot(Request::get("/v1/ipc/discovery.list_peers").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(list.status(), StatusCode::OK);
        let l_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(list.into_body(), 1024 * 64).await.unwrap(),
        )
        .unwrap();
        assert_eq!(l_json["data"]["lan_discoverable"], false);
        let peers = l_json["data"]["peers"].as_array().unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0]["peer_id"], "peer_qr_invited");
    }

    #[tokio::test]
    async fn manual_public_ipv6_updates_qr_bundle_and_end_to_end_qr_join_registers_on_both_peers() {
        let store_a = Arc::new(whoosh_core::WhooshStore::open(None).unwrap());
        let store_b = Arc::new(whoosh_core::WhooshStore::open(None).unwrap());
        let node_a = WhooshCoreNode::start(store_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(store_b.clone(), 0, 0, false).await.unwrap();
        let id_b = store_b.get_identity().unwrap();
        let app_a = build_app(AppState::new(node_a.clone()));
        let app_b = build_app(AppState::new(node_b.clone()));

        // 1. Invalid IP fails validation cleanly
        let bad_ip = app_a
            .clone()
            .oneshot(
                Request::post("/v1/network/public_ip")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "public_ip": "not_an_ip" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_ip.status(), StatusCode::BAD_REQUEST);

        // 2. Manual IPv6 configuration persists & appears inside QR bundle
        let set_v6 = app_a
            .clone()
            .oneshot(
                Request::post("/v1/network/public_ip")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "public_ip": "[2408:8207:1800::88]" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(set_v6.status(), StatusCode::OK);
        let v6_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(set_v6.into_body(), 1024 * 64).await.unwrap(),
        )
        .unwrap();
        assert_eq!(v6_json["data"]["manual_public_ip"], "2408:8207:1800::88");
        assert_eq!(v6_json["data"]["ip_version"], 6);

        let qr_res = app_a
            .clone()
            .oneshot(
                Request::post("/v1/network/qr_bundle")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "include_public": false }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(qr_res.status(), StatusCode::OK);
        let qr_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(qr_res.into_body(), 1024 * 64).await.unwrap(),
        )
        .unwrap();
        assert_eq!(qr_json["data"]["has_public"], true);
        assert_eq!(qr_json["data"]["manual_public_ip"], "2408:8207:1800::88");
        let pairing_url = qr_json["data"]["pairing_url"].as_str().unwrap().to_string();
        let secret_key = qr_json["data"]["secret_key"].as_str().unwrap();
        let ep = qr_json["data"]["ep"].as_str().unwrap();
        let decrypted: QrEndpointBundle =
            serde_json::from_slice(&decrypt_signal_payload(secret_key, ep).unwrap()).unwrap();
        assert!(decrypted.ips.iter().any(|ip| ip == "2408:8207:1800::88"));

        // 3. Node B joins Node A's encrypted QR pairing_url -> Node A must list Node B online immediately
        let join_res = app_b
            .clone()
            .oneshot(
                Request::post("/v1/ipc/cmd_scan_or_join_room")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "url": pairing_url }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(join_res.status(), StatusCode::OK);
        let j_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(join_res.into_body(), 1024 * 64).await.unwrap(),
        )
        .unwrap();
        assert_eq!(j_json["data"]["direct_peer"]["already_trusted"], false);

        let list_a = app_a
            .clone()
            .oneshot(Request::get("/v1/ipc/discovery.list_peers").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let list_a_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(list_a.into_body(), 1024 * 64).await.unwrap(),
        )
        .unwrap();
        let peers_on_a = list_a_json["data"]["peers"].as_array().unwrap();
        let b_entry = peers_on_a
            .iter()
            .find(|p| p["peer_id"] == id_b.peer_id)
            .expect("Device A must show Device B online right after B joins A's QR link");
        assert_eq!(b_entry["trust_level"], "unverified");

        // 4. Save permanent trust & delete peer endpoint clears trusted_peers and live_peers
        let save_res = app_a
            .clone()
            .oneshot(
                Request::post("/v1/ipc/trust.save_trusted_peer")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "peer_id": id_b.peer_id,
                            "display_name": "Peer B",
                            "device_type": "desktop",
                            "fingerprint": id_b.fingerprint,
                            "transport": "webrtc"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(save_res.status(), StatusCode::OK);
        assert_eq!(store_a.list_trusted_peers().unwrap().len(), 1);

        let del_res = app_a
            .clone()
            .oneshot(
                Request::post("/v1/ipc/trust.delete_peer")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "peer_id": id_b.peer_id }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_res.status(), StatusCode::OK);
        assert!(store_a.list_trusted_peers().unwrap().is_empty());
        assert!(!node_a.list_online_peers().iter().any(|p| p.peer_id == id_b.peer_id));
    }

    #[tokio::test]
    async fn handshake_control_stream_receives_clipboard_push_from_mobile() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let store = Arc::new(WhooshStore::open(None).unwrap());
        let core = WhooshCoreNode::start(store, 0, 0, false).await.unwrap();
        let app_state = AppState::new(core.clone());
        let app = build_app(app_state);

        let mobile_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mob_port = mobile_listener.local_addr().unwrap().port();
        let mob_peer_id = format!("peer_mob_cb_{}", Uuid::new_v4().simple());

        let mob_pid_task = mob_peer_id.clone();
        let accept_task = tokio::spawn(async move {
            let (ctrl_stream, _) =
                tokio::time::timeout(Duration::from_secs(3), mobile_listener.accept())
                    .await
                    .expect("reverse tunnel accept timeout")
                    .unwrap();
            let (r, mut w) = tokio::io::split(ctrl_stream);
            let mut reader = BufReader::new(r);
            let mut hello_line = String::new();
            reader.read_line(&mut hello_line).await.unwrap();
            let ack = format!(
                "{{\"packet_kind\":\"usb_hello_ack\",\"peer_id\":\"{mob_pid_task}\",\"display_name\":\"Sender iPhone\",\"device_type\":\"mobile\",\"fingerprint\":\"sha256:mobcb\",\"tcp_port\":{mob_port}}}\n"
            );
            w.write_all(ack.as_bytes()).await.unwrap();
            w.flush().await.unwrap();

            let clip_pkt = format!(
                "{{\"packet_kind\":\"clipboard_push\",\"clip_id\":\"clip_mob_ctrl_1\",\"sender_peer_id\":\"{mob_pid_task}\",\"sender_name\":\"Sender iPhone\",\"text\":\"Mobile To Desktop Over Control Tunnel\",\"sent_at_ms\":1700000000000}}\n"
            );
            w.write_all(clip_pkt.as_bytes()).await.unwrap();
            w.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(250)).await;
        });

        let join_res = app
            .clone()
            .oneshot(
                Request::post("/v1/ipc/cmd_scan_or_join_room")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "url": format!(
                                "http://127.0.0.1:{mob_port}/?r=roomcb12345678901234&peer={mob_peer_id}&name=Sender%20iPhone&fp=sha256%3Amobcb&dt=mobile#key=secretcb123"
                            )
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(join_res.status(), StatusCode::OK);

        let mut received = Vec::new();
        for _ in 0..40 {
            received = core.list_incoming_clipboards();
            if !received.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].clip_id, "clip_mob_ctrl_1");
        assert_eq!(received[0].text, "Mobile To Desktop Over Control Tunnel");
        let _ = accept_task.await;
    }

    #[tokio::test]
    async fn manual_ip_scan_join_supports_probe_only_and_connects_to_mobile_tcp_peer() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let store = Arc::new(WhooshStore::open(None).unwrap());
        let core = WhooshCoreNode::start(store, 0, 0, false).await.unwrap();
        let app_state = AppState::new(core.clone());
        let app = build_app(app_state);

        let mobile_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mob_port = mobile_listener.local_addr().unwrap().port();
        let mob_peer_id = format!("peer_manual_ip_{}", Uuid::new_v4().simple());

        let mob_pid_task = mob_peer_id.clone();
        let server_task = tokio::spawn(async move {
            for _ in 0..3 {
                let (stream, _) =
                    tokio::time::timeout(Duration::from_secs(3), mobile_listener.accept())
                        .await
                        .expect("mobile accept timeout")
                        .unwrap();
                let (r, mut w) = tokio::io::split(stream);
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                let kind = req
                    .get("packet_kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if kind == "whoosh_probe_ping" {
                    let pong = json!({
                        "packet_kind": "whoosh_probe_pong",
                        "peer_id": mob_pid_task,
                        "display_name": "Manual IP iPhone",
                        "device_type": "mobile",
                        "fingerprint": "sha256:manualipfp",
                        "tcp_port": mob_port,
                        "http_port": 0,
                    });
                    w.write_all(format!("{pong}\n").as_bytes()).await.unwrap();
                    w.flush().await.unwrap();
                } else if kind == "usb_hello" {
                    let ack = json!({
                        "packet_kind": "usb_hello_ack",
                        "peer_id": mob_pid_task,
                        "display_name": "Manual IP iPhone",
                        "device_type": "mobile",
                        "fingerprint": "sha256:manualipfp",
                        "tcp_port": mob_port,
                    });
                    w.write_all(format!("{ack}\n").as_bytes()).await.unwrap();
                    w.flush().await.unwrap();
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    break;
                }
            }
        });

        let target_input = format!("127.0.0.1:{mob_port}");
        let probe_res = app
            .clone()
            .oneshot(
                Request::post("/v1/ipc/cmd_scan_or_join_room")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "url": target_input,
                            "probe_only": true,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(probe_res.status(), StatusCode::OK);
        let probe_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(probe_res.into_body(), 1024 * 64)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(probe_json["data"]["probe_only"], true);
        assert_eq!(probe_json["data"]["connected"], false);
        assert_eq!(probe_json["data"]["direct_peer"]["peer_id"], mob_peer_id);
        assert_eq!(
            probe_json["data"]["direct_peer"]["display_name"],
            "Manual IP iPhone"
        );
        assert!(
            !core
                .list_online_peers()
                .iter()
                .any(|p| p.peer_id == mob_peer_id),
            "probe_only must not register peer before user confirms"
        );

        let connect_res = app
            .clone()
            .oneshot(
                Request::post("/v1/ipc/cmd_scan_or_join_room")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "url": target_input,
                            "probe_only": false,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(connect_res.status(), StatusCode::OK);
        let conn_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(connect_res.into_body(), 1024 * 64)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(conn_json["data"]["connected"], true);
        assert_eq!(conn_json["data"]["manual_ip"], true);
        assert!(core
            .list_online_peers()
            .iter()
            .any(|p| p.peer_id == mob_peer_id && p.ip_addr == "127.0.0.1"));

        let _ = server_task.await;
    }

    #[tokio::test]
    async fn web_direct_ip_ws_bidirectional_transfer_without_key() {
        let store = Arc::new(whoosh_core::WhooshStore::open(None).unwrap());
        let rx_dir = std::env::temp_dir().join(format!("whoosh_web_desk_rx_{}", Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&rx_dir);
        let mut prefs = store.get_prefs().unwrap();
        prefs.save_dir = rx_dir.to_string_lossy().to_string();
        store.save_prefs(&prefs).unwrap();

        let core = WhooshCoreNode::start(store.clone(), 0, 0, false)
            .await
            .unwrap();
        let app = build_app(AppState::new(core.clone()));

        // 1. Bare-IP HTTP hello works without pairing token or key
        let hello_res = app
            .clone()
            .oneshot(
                Request::get("/v1/web/hello")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(hello_res.status(), StatusCode::OK);
        let hello_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(hello_res.into_body(), 1024 * 64)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(hello_json["success"], true);
        assert_eq!(hello_json["device_type"], "desktop");
        let desk_peer_id = hello_json["peer_id"].as_str().unwrap().to_string();

        // 2. Bind real listener & connect over /v1/web/ws
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let ws_url = format!("ws://127.0.0.1:{}/v1/web/ws", addr.port());
        let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
        use tokio_tungstenite::tungstenite::Message as TMsg;

        ws_stream
            .send(TMsg::Text(
                json!({
                    "type": "web_hello",
                    "peerId": "web_direct_ip_peer",
                    "displayName": "Web Bare-IP Client",
                    "deviceType": "laptop",
                    "fingerprint": "sha256:web_bare"
                })
                .to_string(),
            ))
            .await
            .unwrap();

        // Wait for peer_hello
        let peer_hello_pkt: Value = loop {
            match ws_stream.next().await.unwrap().unwrap() {
                TMsg::Text(txt) => break serde_json::from_str(&txt).unwrap(),
                TMsg::Ping(p) => {
                    let _ = ws_stream.send(TMsg::Pong(p)).await;
                }
                _ => {}
            }
        };
        assert_eq!(peer_hello_pkt["type"], "peer_hello");
        assert_eq!(peer_hello_pkt["peerId"], desk_peer_id);

        // Trust without 4-digit PIN modal
        ws_stream
            .send(TMsg::Text(
                json!({ "type": "rtc_pair_decision", "accepted": true }).to_string(),
            ))
            .await
            .unwrap();
        let trust_pkt: Value = loop {
            match ws_stream.next().await.unwrap().unwrap() {
                TMsg::Text(txt) => break serde_json::from_str(&txt).unwrap(),
                TMsg::Ping(p) => {
                    let _ = ws_stream.send(TMsg::Pong(p)).await;
                }
                _ => {}
            }
        };
        assert_eq!(trust_pkt["type"], "rtc_pair_decision");
        assert_eq!(trust_pkt["accepted"], true);

        // 3. Web -> Desktop file transfer
        let up_bytes = b"web_to_desktop_direct_payload".to_vec();
        ws_stream
            .send(TMsg::Text(
                json!({
                    "type": "file_offer",
                    "offerId": "w2d_offer_1",
                    "senderName": "Web Bare-IP Client",
                    "files": [{ "name": "bare_ip_upload.txt", "size": up_bytes.len() }]
                })
                .to_string(),
            ))
            .await
            .unwrap();
        let acc_pkt: Value = loop {
            match ws_stream.next().await.unwrap().unwrap() {
                TMsg::Text(txt) => break serde_json::from_str(&txt).unwrap(),
                TMsg::Ping(p) => {
                    let _ = ws_stream.send(TMsg::Pong(p)).await;
                }
                _ => {}
            }
        };
        assert_eq!(acc_pkt["type"], "file_accept");
        assert_eq!(acc_pkt["accepted"], true);

        ws_stream
            .send(TMsg::Text(
                json!({ "type": "file_meta", "name": "bare_ip_upload.txt", "size": up_bytes.len() })
                    .to_string(),
            ))
            .await
            .unwrap();
        ws_stream.send(TMsg::Binary(up_bytes.clone())).await.unwrap();
        ws_stream
            .send(TMsg::Text(
                json!({ "type": "file_eof", "name": "bare_ip_upload.txt" }).to_string(),
            ))
            .await
            .unwrap();

        let saved_path = rx_dir.join("bare_ip_upload.txt");
        for _ in 0..40 {
            if saved_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(saved_path.exists());
        assert_eq!(std::fs::read(&saved_path).unwrap(), up_bytes);

        // 4. Desktop -> Web file transfer via /v1/ipc/transfer.send_paths
        let desk_src_file = rx_dir.join("desk_to_web.bin");
        let down_bytes: Vec<u8> = (0..2048).map(|i| (i % 251) as u8).collect();
        std::fs::write(&desk_src_file, &down_bytes).unwrap();

        let send_fut = tokio::spawn({
            let port = addr.port();
            let path_str = desk_src_file.to_string_lossy().to_string();
            async move {
                use tokio::io::AsyncWriteExt;
                let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                let body = json!({
                    "target_peer_id": "web_direct_ip_peer",
                    "paths": [path_str],
                })
                .to_string();
                let req = format!(
                    "POST /v1/ipc/transfer.send_paths HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(req.as_bytes()).await.unwrap();
                let mut raw_resp = Vec::new();
                let _ = tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut raw_resp).await;
                String::from_utf8_lossy(&raw_resp).to_string()
            }
        });

        let mut received_from_desk = Vec::new();
        loop {
            match ws_stream.next().await.unwrap().unwrap() {
                TMsg::Text(txt) => {
                    let pkt: Value = serde_json::from_str(&txt).unwrap();
                    if pkt["type"] == "file_offer" {
                        ws_stream
                            .send(TMsg::Text(
                                json!({
                                    "type": "file_accept",
                                    "offerId": pkt["offerId"],
                                    "accepted": true
                                })
                                .to_string(),
                            ))
                            .await
                            .unwrap();
                    } else if pkt["type"] == "file_eof" {
                        break;
                    }
                }
                TMsg::Binary(chunk) => received_from_desk.extend_from_slice(&chunk),
                TMsg::Ping(p) => {
                    let _ = ws_stream.send(TMsg::Pong(p)).await;
                }
                _ => {}
            }
        }
        assert_eq!(received_from_desk, down_bytes);
        let http_resp = send_fut.await.unwrap();
        assert!(http_resp.contains("\"accepted\":true"), "resp={http_resp}");

        let _ = std::fs::remove_dir_all(&rx_dir);
        server_task.abort();
    }

    #[tokio::test]
    async fn ws_room_relays_mobile_web_bridge_text_and_binary_with_compact_key() {
        let key = generate_random_signal_key();
        assert_eq!(key.len(), 22);
        let sealed = encrypt_signal_payload(&key, b"whoosh-compact-key").unwrap();
        assert_eq!(decrypt_signal_payload(&key, &sealed).unwrap(), b"whoosh-compact-key");

        let store = Arc::new(whoosh_core::WhooshStore::open(None).unwrap());
        let core = WhooshCoreNode::start(store, 0, 0, false).await.unwrap();
        let app = build_app(AppState::new(core));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        use tokio_tungstenite::tungstenite::Message as TMsg;
        let ws_url = format!("ws://127.0.0.1:{}/v1/ws", addr.port());
        let (mut web_ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
        web_ws
            .send(TMsg::Text(json!({ "type": "create_room" }).to_string()))
            .await
            .unwrap();
        let created: Value = match web_ws.next().await.unwrap().unwrap() {
            TMsg::Text(t) => serde_json::from_str(&t).unwrap(),
            other => panic!("expected text, got {other:?}"),
        };
        let room_id = created["room_id"].as_str().unwrap().to_string();

        let (mut mob_ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
        mob_ws
            .send(TMsg::Text(
                json!({ "type": "join_room", "room_id": room_id, "peer_role": "mobile_ws" })
                    .to_string(),
            ))
            .await
            .unwrap();

        let joined_on_web: Value = match web_ws.next().await.unwrap().unwrap() {
            TMsg::Text(t) => serde_json::from_str(&t).unwrap(),
            other => panic!("expected peer_joined, got {other:?}"),
        };
        assert_eq!(joined_on_web["type"], "peer_joined");
        assert_eq!(joined_on_web["peer_role"], "mobile_ws");

        let _ = mob_ws.next().await.unwrap().unwrap();
        mob_ws
            .send(TMsg::Text(
                json!({ "type": "web_hello", "peerId": "mob_ws_1", "displayName": "My Phone" })
                    .to_string(),
            ))
            .await
            .unwrap();
        let hello_on_web: Value = match web_ws.next().await.unwrap().unwrap() {
            TMsg::Text(t) => serde_json::from_str(&t).unwrap(),
            other => panic!("expected web_hello, got {other:?}"),
        };
        assert_eq!(hello_on_web["type"], "web_hello");
        assert_eq!(hello_on_web["peerId"], "mob_ws_1");

        mob_ws
            .send(TMsg::Binary(vec![0xAA, 0xBB, 0xCC, 0xDD]))
            .await
            .unwrap();
        let bin_on_web = match web_ws.next().await.unwrap().unwrap() {
            TMsg::Binary(b) => b,
            other => panic!("expected binary chunk, got {other:?}"),
        };
        assert_eq!(bin_on_web, vec![0xAA, 0xBB, 0xCC, 0xDD]);

        server_task.abort();
    }

    #[tokio::test]
    async fn cmd_scan_or_join_decrypts_web_multi_ip_bundle_and_returns_ws_url() {
        let store = Arc::new(whoosh_core::WhooshStore::open(None).unwrap());
        let core = WhooshCoreNode::start(store, 0, 0, false).await.unwrap();
        let app = build_app(AppState::new(core));

        // Mock Web Hub /v1/health endpoint
        let web_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web_port = web_listener.local_addr().unwrap().port();
        let web_mock = tokio::spawn(async move {
            let mock_app = Router::new().route(
                "/v1/health",
                get(move || async move {
                    Json(json!({
                        "code": 0,
                        "success": true,
                        "data": {
                            "status": "ok",
                            "service": "whoosh-web-hub",
                            "device_type": "web_hub",
                            "ws_port": web_port
                        }
                    }))
                }),
            );
            let _ = axum::serve(web_listener, mock_app).await;
        });

        let key = generate_random_signal_key();
        let bundle_json = json!({
            "v": 1,
            "p": "web_peer_1",
            "n": "Whoosh Web",
            "dt": "web",
            "t": 0,
            "h": 0,
            "w": web_port,
            "ips": ["192.0.2.1", "127.0.0.1"]
        })
        .to_string();
        let ep = encrypt_signal_payload(&key, bundle_json.as_bytes()).unwrap();
        let url = format!("http://192.0.2.1:{web_port}/?r=webroom12345678&ep={ep}#key={key}");

        let res = app
            .oneshot(
                Request::post("/v1/ipc/cmd_scan_or_join_room")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "url": url }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1024 * 64)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["success"], true);
        assert_eq!(
            body["data"]["web_ws_url"],
            format!("ws://127.0.0.1:{web_port}/v1/ws")
        );
        assert_eq!(body["data"]["probed_attempts"], 2);
        web_mock.abort();
    }
}
