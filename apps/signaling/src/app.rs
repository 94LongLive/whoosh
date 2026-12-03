use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{ConnectInfo, DefaultBodyLimit, State, WebSocketUpgrade};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use dashmap::DashMap;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tower_http::cors::{Any, CorsLayer};
use whoosh_core::{
    format_speed_label, generate_room_id, is_valid_room_id, now_millis, resolve_non_colliding_path,
    TransferRecord, WhooshCoreNode,
};
use whoosh_hwlink::{open_adb_forward_tunnel, probe_physical_links, validate_usb_tunnel_activation};
use whoosh_kvm::{probe_local_kvm_layout, validate_kvm_layout, KvmLayoutConfig, ScreenRect};
use whoosh_protocol::{
    ApiResponse, LanBeaconPacket, TransferStatus, TrustLevel, WhooshErrorCode, WsSignalingPacket,
    MAX_SIGNAL_FRAME_BYTES, ROOM_TTL_SECS,
};

static NEXT_WS_CONN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub struct RoomSlot {
    pub peer_count: usize,
    pub locked: bool,
    pub last_active: Instant,
    pub relay_tx: broadcast::Sender<(u64, String)>,
}

pub struct AppState {
    pub core: Arc<WhooshCoreNode>,
    pub rooms: DashMap<String, RoomSlot>,
    pub create_rate_limits: DashMap<String, VecDeque<Instant>>,
    pub web_net_config: DashMap<String, Value>,
    pub hw_usb_active: DashMap<String, bool>,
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

        // Initialize real local KVM layout once if absent
        if core.store.get_kv_json::<KvmLayoutConfig>("kvm_layout").ok().flatten().is_none() {
            let layout = probe_local_kvm_layout();
            let _ = core.store.put_kv_json("kvm_layout", &layout);
        }

        Arc::new(Self {
            core,
            rooms: DashMap::new(),
            create_rate_limits: DashMap::new(),
            web_net_config,
            hw_usb_active,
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
        .allow_headers(Any);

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
        .route("/ipc/hw.list_links", get(hw_list_links_handler))
        .route("/ipc/hw.open_usb_tunnel", post(hw_open_usb_handler))
        .route("/ipc/kvm.list", get(kvm_get_handler))
        .route("/ipc/kvm.display_layout", post(kvm_layout_handler))
        .route("/ipc/cmd_scan_or_join_room", post(scan_or_join_handler))
        .route("/ipc/cmd_update_desktop_prefs", post(update_prefs_handler))
        .route("/ipc/trust.revoke_peer", post(revoke_peer_handler))
        .route("/ipc/trust.request_pair", post(request_pair_handler))
        .route("/ipc/trust.confirm_local_pair", post(confirm_local_pair_handler))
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
        .route("/ipc/transfer.answer", post(transfer_answer_handler))
        .route(
            "/ipc/webrtc.save_received",
            post(webrtc_save_received_handler).layer(DefaultBodyLimit::disable()),
        )
        .route("/ipc/native.reveal_path", post(native_reveal_path_handler))
        .route(
            "/ipc/mobile/floating_island.configure",
            post(floating_island_handler),
        )
        .route(
            "/ipc/mobile/clipboard.send_current",
            post(clipboard_send_handler),
        )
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
    let (tx, _) = broadcast::channel(64);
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
            delivered = slot.relay_tx.send((0, body.to_string())).is_ok();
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
        .map(|s| s.to_string())
        .or_else(|| connect_info.map(|c| c.0.ip().to_string()))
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

    state.core.record_beacon(
        LanBeaconPacket {
            proto: "whoosh-lan-v1".into(),
            peer_id: peer_id.to_string(),
            display_name: display_name.to_string(),
            device_type,
            fingerprint,
            tcp_port,
            http_port,
            dnd_enabled: false,
            sent_at_ms: now_millis(),
        },
        ip,
    );

    Json(ApiResponse::ok(json!({
        "announced": true,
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

    Json(ApiResponse::ok(json!({
        "self_identity": identity,
        "self_tcp_port": state.core.tcp_port,
        "peers": online,
        "pending_tofu": pending.first().cloned(),
        "pending_offers": pending,
        "outgoing_pairs": outgoing_pairs,
        "active_skin_label": skin,
        "greeting_title": "Hey, Whoosh",
        "local_network_badge": format!("本机：{dev_name} · UDP:45888 / TCP:{}", state.core.tcp_port),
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
            .map(|t| format!("正在接收来自 {} · {}%", t.peer_name, t.progress_pct))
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
    let active_rx = state
        .core
        .active_transfer
        .iter()
        .find(|e| e.value().direction == "receive")
        .map(|e| e.value().clone());
    let active = active_rx
        .clone()
        .or_else(|| state.core.active_transfer.iter().next().map(|e| e.value().clone()))
        .or_else(|| transfers.first().cloned());

    Json(ApiResponse::ok(json!({
        "items": transfers,
        "transfers": transfers,
        "active_receive": active_rx,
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

    let mut adb_tunnel_established = false;
    if enable_usb {
        if let Some(adb_link) = report.links.iter().find(|l| l.link_id.starts_with("adb-")) {
            let serial = adb_link.link_id.trim_start_matches("adb-");
            if open_adb_forward_tunnel(serial, 53318, state.core.tcp_port).is_ok() {
                adb_tunnel_established = true;
            }
        }
    }
    state.hw_usb_active.insert("usb".into(), enable_usb);

    Json(ApiResponse::ok(json!({
        "usb_tunnel_active": enable_usb,
        "adb_tunnel_established": adb_tunnel_established,
        "links": report.links,
        "transport": "usb_direct"
    })))
    .into_response()
}

async fn kvm_get_handler(State(state): State<Arc<AppState>>) -> Response {
    let layout = state
        .core
        .store
        .get_kv_json::<KvmLayoutConfig>("kvm_layout")
        .ok()
        .flatten()
        .unwrap_or_else(probe_local_kvm_layout);
    Json(ApiResponse::ok(json!({ "layout": layout }))).into_response()
}

#[derive(Deserialize)]
struct PartialKvmPatch {
    master_enabled: Option<bool>,
    clipboard_sync: Option<bool>,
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
                current.master_enabled = m;
            }
            if let Some(c) = patch.clipboard_sync {
                current.clipboard_sync = c;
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

async fn scan_or_join_handler(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let body = parse_optional_json(&bytes);
    let url = body.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let room_id = if let Some(idx) = url.find("r=") {
        let rest = &url[idx + 2..];
        rest.split(['&', '#'])
            .next()
            .filter(|s| is_valid_room_id(s))
            .map(|s| s.to_string())
            .unwrap_or_else(generate_room_id)
    } else {
        generate_room_id()
    };

    let (tx, _) = broadcast::channel(64);
    state.rooms.entry(room_id.clone()).or_insert(RoomSlot {
        peer_count: 1,
        locked: false,
        last_active: Instant::now(),
        relay_tx: tx,
    });

    Json(ApiResponse::ok(json!({
        "room_id": room_id,
        "connected": true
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

    if let Err(e) = state.core.store.save_prefs(&prefs) {
        return api_error(e, "保存配置失败");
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
    } else if let Some(first_key) = state.core.pending_offers.iter().next().map(|e| e.key().clone()) {
        state.core.respond_to_offer(&first_key, accept, trust)
    } else {
        false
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
    let batch_files: Vec<(String, Vec<u8>)> = body
        .get("files")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let fname = item.get("file_name").and_then(|v| v.as_str())?.to_string();
                    let raw = item
                        .get("bytes_base64")
                        .and_then(|v| v.as_str())
                        .and_then(|s| STANDARD.decode(s).ok())
                        .unwrap_or_default();
                    Some((fname, raw))
                })
                .collect()
        })
        .unwrap_or_default();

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

    let target_addr: SocketAddr = format!("{}:{}", peer.ip_addr, peer.tcp_port)
        .parse()
        .map_err(|_| WhooshErrorCode::Trn408IceTimeout)
        .unwrap();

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
            STANDARD.decode(b64_bytes).unwrap_or_default()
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
        Err(err) => api_error(err, "P2P 直传发送失败"),
    }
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
    if !path.is_empty() {
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open").args(["-R", path]).spawn();
        #[cfg(target_os = "linux")]
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
        #[cfg(target_os = "windows")]
        let _ = std::process::Command::new("explorer")
            .args(["/select,", path])
            .spawn();
    }
    Json(ApiResponse::ok(json!({ "revealed": !path.is_empty(), "path": path }))).into_response()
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

    if target.is_empty() || text.is_empty() {
        return Json(ApiResponse::ok(json!({
            "sent": false,
            "message": "剪贴板为空或未指定目标设备"
        })))
        .into_response();
    }

    let online_peers = state.core.list_online_peers();
    if let Some(peer) = online_peers
        .iter()
        .find(|p| p.peer_id == target || p.display_name == target)
    {
        if let Ok(addr) = format!("{}:{}", peer.ip_addr, peer.tcp_port).parse::<SocketAddr>() {
            let fname = "clipboard_snippet.txt";
            if let Ok(rec) = state
                .core
                .send_bytes_to_addr(addr, &peer.peer_id, &peer.display_name, fname, text.as_bytes())
                .await
            {
                return Json(ApiResponse::ok(json!({
                    "sent": rec.status == TransferStatus::Completed,
                    "transfer": rec,
                    "target_peer": peer.display_name,
                    "clipboard_summary": format!("已发往 {}：{} 字节", peer.display_name, text.len())
                })))
                .into_response();
            }
        }
    }

    api_error(
        WhooshErrorCode::Hw404DeviceNotFound,
        format!("目标设备 {target} 当前不在线，无法投送剪贴板"),
    )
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

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> Response {
    ws.on_upgrade(move |socket| handle_ws_socket(socket, state))
}

async fn handle_ws_socket(socket: WebSocket, state: Arc<AppState>) {
    let conn_id = NEXT_WS_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (mut sender, mut receiver) = socket.split();
    let mut joined_room: Option<String> = None;
    let mut room_rx: Option<broadcast::Receiver<(u64, String)>> = None;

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
                                    let (tx, rx) = broadcast::channel(64);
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
                                WsSignalingPacket::JoinRoom { room_id, .. } => {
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
                                            let joined = WsSignalingPacket::PeerJoined {
                                                room_id: room_id.clone(),
                                                locked: slot.locked,
                                                peer_count: slot.peer_count,
                                            };
                                            let encoded = serde_json::to_string(&joined).unwrap();
                                            let _ = slot.relay_tx.send((conn_id, encoded.clone()));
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
                                        let _ = slot.relay_tx.send((conn_id, txt));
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
                if let Ok((from_id, payload)) = relayed {
                    if from_id != conn_id {
                        if sender.send(Message::Text(payload)).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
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
}
