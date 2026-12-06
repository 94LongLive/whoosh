use std::collections::{HashMap, VecDeque};
use std::io::SeekFrom;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dashmap::{DashMap, DashSet};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::oneshot;
use tracing::{debug, info, warn};
use uuid::Uuid;
use whoosh_protocol::{
    decrypt_signal_payload, derive_transfer_aead_key, open_chunk_payload, seal_chunk_payload,
    FileChunkHeader, LanBeaconPacket, TransferCompletePacket, TransferDecisionPacket,
    TransferOfferFileItem, TransferOfferHeader, TransferStatus, TransportKind, TrustLevel,
    WhooshErrorCode, CHUNK_SIZE_BYTES, CIPHER_CHACHA20_POLY1305, CIPHER_NONE, LAN_DISCOVERY_PORT,
};

use crate::kvm::{KvmActiveSession, KvmPeerProbe, KvmSessionOffer};
use crate::store::{
    now_millis, resolve_non_colliding_path, sanitize_filename, PeerDevice, ResumeCheckpoint,
    TransferRecord, WhooshStore,
};

#[derive(Debug, Clone)]
pub struct LiveDiscoveredPeer {
    pub device: PeerDevice,
    pub last_seen: Instant,
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncomingClipboardView {
    pub clip_id: String,
    pub sender_peer_id: String,
    pub sender_name: String,
    pub text: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhooshProbePeerInfo {
    pub peer_id: String,
    pub display_name: String,
    pub device_type: String,
    pub fingerprint: String,
    pub tcp_port: u16,
    pub http_port: u16,
}

#[derive(Debug, Clone)]
pub struct DesktopIncomingAlert {
    pub title: String,
    pub body: String,
    pub is_file: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingTofuOfferView {
    pub offer_id: String,
    pub sender_peer_id: String,
    pub sender_name: String,
    pub sender_fingerprint: String,
    pub pin_digits: [String; 4],
    pub files_summary: String,
    pub total_bytes: u64,
    pub created_at_ms: i64,
    #[serde(default)]
    pub pair_only: bool,
    #[serde(default)]
    pub already_trusted: bool,
    #[serde(default)]
    pub files: Vec<TransferOfferFileItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutgoingPairView {
    pub offer_id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub pin_digits: [String; 4],
    pub status: String,
    pub created_at_ms: i64,
}

pub struct PendingTofuEntry {
    pub view: PendingTofuOfferView,
    pub responder: oneshot::Sender<(bool, bool)>,
}

pub const MDNS_SERVICE_TYPE: &str = "_whoosh._tcp.local.";

pub fn build_mdns_properties(
    peer_id: &str,
    display_name: &str,
    device_type: &str,
    fingerprint: &str,
    http_port: u16,
    dnd_enabled: bool,
) -> HashMap<String, String> {
    let mut props = HashMap::new();
    props.insert("proto".into(), "whoosh-lan-v1".into());
    props.insert("peer_id".into(), peer_id.to_string());
    props.insert("name".into(), display_name.to_string());
    props.insert("dtype".into(), device_type.to_string());
    props.insert("fp".into(), fingerprint.to_string());
    props.insert("http".into(), http_port.to_string());
    props.insert("dnd".into(), if dnd_enabled { "1" } else { "0" }.into());
    props
}

pub fn beacon_from_mdns_properties(
    props: &HashMap<String, String>,
    tcp_port: u16,
) -> Option<LanBeaconPacket> {
    let peer_id = props.get("peer_id")?.trim().to_string();
    let fingerprint = props.get("fp")?.trim().to_string();
    if peer_id.is_empty() || fingerprint.is_empty() {
        return None;
    }
    let proto = props
        .get("proto")
        .cloned()
        .unwrap_or_else(|| "whoosh-lan-v1".into());
    if proto != "whoosh-lan-v1" {
        return None;
    }
    let display_name = props
        .get("name")
        .cloned()
        .unwrap_or_else(|| "Whoosh Node".into());
    let device_type = props
        .get("dtype")
        .cloned()
        .unwrap_or_else(|| "desktop".into());
    let http_port = props
        .get("http")
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let dnd_enabled = props
        .get("dnd")
        .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    Some(LanBeaconPacket {
        proto,
        peer_id,
        display_name,
        device_type,
        fingerprint,
        tcp_port,
        http_port,
        dnd_enabled,
        sent_at_ms: now_millis(),
    })
}

/// Derive symmetric 4-digit TOFU verification PIN aligned across Rust & Dart (`acc = (acc * 131 + b) % 10000`).
pub fn derive_tofu_pin(tls_export: &[u8], pk_a: &[u8], pk_b: &[u8]) -> [String; 4] {
    let (pk_min, pk_max) = if pk_a <= pk_b {
        (pk_a, pk_b)
    } else {
        (pk_b, pk_a)
    };
    let mut acc: u32 = 0;
    for &b in tls_export
        .iter()
        .chain(b"|".iter())
        .chain(pk_min.iter())
        .chain(b"|".iter())
        .chain(pk_max.iter())
    {
        acc = (acc.wrapping_mul(131).wrapping_add(b as u32)) % 10_000;
    }
    let code = format!("{acc:04}");
    let ch: Vec<String> = code.chars().map(|c| c.to_string()).collect();
    [ch[0].clone(), ch[1].clone(), ch[2].clone(), ch[3].clone()]
}

pub fn bind_reusable_udp_socket(port: u16) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port);
    socket.bind(&addr.into())?;
    let std_udp: std::net::UdpSocket = socket.into();
    UdpSocket::from_std(std_udp)
}

pub fn format_speed_label(mbps: f64) -> String {
    if mbps <= 0.005 {
        "0.0 MB/s".to_string()
    } else if mbps >= 10.0 {
        format!("{mbps:.1} MB/s")
    } else {
        format!("{mbps:.2} MB/s")
    }
}

/// Normalize IPv4-mapped IPv6 (`::ffff:a.b.c.d`) into plain `IpAddr::V4` so dual-stack listeners
/// record clean IPv4 addresses alongside true IPv6 addresses.
pub fn normalize_ip_addr(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    }
}

/// Parse an IPv4 or IPv6 literal string (with optional `[...]` brackets), rejecting unspecified addresses.
pub fn parse_ip_literal(raw: &str) -> Option<IpAddr> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(stripped) = s.strip_prefix('[') {
        if let Some((inside, _rest)) = stripped.split_once(']') {
            s = inside.trim();
        }
    }
    let ip: IpAddr = s.parse().ok()?;
    let norm = normalize_ip_addr(ip);
    if norm.is_unspecified() {
        return None;
    }
    Some(norm)
}

/// Parse a host IP (IPv4 or bare/bracketed IPv6) and port into a `SocketAddr`.
pub fn parse_host_port(host: &str, port: u16) -> Option<SocketAddr> {
    if port == 0 {
        return None;
    }
    if let Some(ip) = parse_ip_literal(host) {
        return Some(SocketAddr::new(ip, port));
    }
    format!("{}:{}", host.trim(), port).parse::<SocketAddr>().ok()
}

/// Format an IP + port string safely, wrapping IPv6 hosts in `[...]`.
pub fn format_host_port(host: &str, port: u16) -> String {
    let trimmed = host.trim();
    if trimmed.contains(':') && !trimmed.starts_with('[') {
        format!("[{trimmed}]:{port}")
    } else {
        format!("{trimmed}:{port}")
    }
}

/// Bind a dual-stack IPv6+IPv4 TCP listener (`[::]:port` with `IPV6_V6ONLY = false`),
/// falling back to `0.0.0.0:port` on IPv4-only environments.
pub fn bind_dual_stack_tcp_listener(port: u16) -> std::io::Result<TcpListener> {
    let v6_attempt = (|| -> std::io::Result<TcpListener> {
        let sock = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
        sock.set_reuse_address(true)?;
        sock.set_only_v6(false)?;
        sock.set_nonblocking(true)?;
        let addr = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0));
        sock.bind(&addr.into())?;
        sock.listen(1024)?;
        let std_listener: std::net::TcpListener = sock.into();
        TcpListener::from_std(std_listener)
    })();
    if let Ok(listener) = v6_attempt {
        return Ok(listener);
    }
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    sock.set_reuse_address(true)?;
    sock.set_nonblocking(true)?;
    let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port));
    sock.bind(&addr.into())?;
    sock.listen(1024)?;
    let std_listener: std::net::TcpListener = sock.into();
    TcpListener::from_std(std_listener)
}

pub struct WhooshCoreNode {
    pub store: Arc<WhooshStore>,
    pub live_peers: Arc<DashMap<String, LiveDiscoveredPeer>>,
    pub pending_offers: Arc<DashMap<String, PendingTofuEntry>>,
    pub outgoing_pairs: Arc<DashMap<String, OutgoingPairView>>,
    pub active_transfer: Arc<DashMap<String, TransferRecord>>,
    pub active_send_streams: Arc<DashMap<String, Arc<tokio::sync::Mutex<ActiveLanSendStream>>>>,
    pub aborted_transfers: Arc<DashSet<String>>,
    pub usb_tx_channels: Arc<DashMap<String, tokio::sync::mpsc::UnboundedSender<String>>>,
    pub qr_room_keys: Arc<DashMap<String, String>>,
    pub require_accept_for_trusted: AtomicBool,
    pub tcp_port: u16,
    pub http_port: u16,
    pub peak_speed_mbps: Arc<std::sync::Mutex<f64>>,
    pub peer_errors: Arc<DashMap<String, String>>,
    pub system_alerts: Arc<std::sync::Mutex<Vec<(u64, String)>>>,
    pub next_alert_seq: AtomicU64,
    pub kvm_service_enabled: AtomicBool,
    pub kvm_udp_port: AtomicU16,
    pub kvm_local_screen: Mutex<(i32, i32)>,
    pub kvm_peer_probes: Arc<DashMap<String, KvmPeerProbe>>,
    pub kvm_pending_incoming: Arc<Mutex<Option<KvmSessionOffer>>>,
    pub kvm_session: Arc<Mutex<Option<KvmActiveSession>>>,
    pub kvm_active_gate: Arc<AtomicBool>,
    pub kvm_last_probe_at: Mutex<Option<Instant>>,
    pub kvm_pending_drop_files: Mutex<Vec<std::path::PathBuf>>,
    pub kvm_drag_drop_armed: AtomicBool,
    pub kvm_armed_drop_norm: Mutex<Option<(i16, i16)>>,
    pub kvm_last_local_cb_change: AtomicI64,
    pub kvm_last_remote_cb_change: AtomicI64,
    pub kvm_drop_trigger_fn:
        Mutex<Option<Arc<dyn Fn(&[std::path::PathBuf], Option<(i16, i16)>) + Send + Sync>>>,
    pub incoming_clipboards: Mutex<VecDeque<IncomingClipboardView>>,
    pub desktop_alert_hook: Mutex<Option<Arc<dyn Fn(DesktopIncomingAlert) + Send + Sync>>>,
    pub known_direct_peers: Arc<DashMap<String, PeerDevice>>,
    pub probe_failures: Arc<DashMap<String, u8>>,
    pub mdns_state: Mutex<Option<(mdns_sd::ServiceDaemon, Option<String>)>>,
}

pub struct LanStreamSendItemState {
    pub item_id: u32,
    pub file_name: String,
    pub size_bytes: u64,
    pub offset: u64,
    pub hasher: blake3::Hasher,
}

pub struct ActiveLanSendStream {
    pub offer_id: String,
    pub target_peer_id: String,
    pub target_peer_name: String,
    pub files: Vec<LanStreamSendItemState>,
    pub aead_key: Option<[u8; 32]>,
    pub reader: BufReader<tokio::net::tcp::OwnedReadHalf>,
    pub write_half: tokio::net::tcp::OwnedWriteHalf,
    pub started: Instant,
    pub started_at_ms: i64,
    pub total_bytes: u64,
    pub total_sent: u64,
}

#[derive(Debug, Clone)]
pub enum LanStreamStartOutcome {
    Accepted {
        offer_id: String,
        resume_offsets: Vec<(u32, u64)>,
    },
    Rejected(Vec<TransferRecord>),
}

fn temp_zip_directory_for_drag(dir: &Path) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    #[cfg(target_os = "macos")]
    {
        let dir_name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("folder");
        let work_dir = std::env::temp_dir().join(format!("whoosh_drag_{}", Uuid::new_v4().simple()));
        if std::fs::create_dir_all(&work_dir).is_err() {
            return None;
        }
        let zip_path = work_dir.join(format!("{dir_name}.zip"));
        let status = std::process::Command::new("/usr/bin/ditto")
            .args([
                "-c",
                "-k",
                "--sequesterRsrc",
                "--keepParent",
                &dir.to_string_lossy(),
                &zip_path.to_string_lossy(),
            ])
            .status();
        if status.map(|s| s.success()).unwrap_or(false) && zip_path.is_file() {
            return Some((zip_path, work_dir));
        }
        let _ = std::fs::remove_dir_all(&work_dir);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = dir;
    None
}

impl WhooshCoreNode {
    pub async fn start(
        store: Arc<WhooshStore>,
        http_port: u16,
        preferred_tcp_port: u16,
        enable_udp_discovery: bool,
    ) -> Result<Arc<Self>, std::io::Error> {
        let listener = match bind_dual_stack_tcp_listener(preferred_tcp_port) {
            Ok(l) => l,
            Err(_) => bind_dual_stack_tcp_listener(0)?,
        };
        let tcp_port = listener.local_addr()?.port();

        let known_direct_peers = Arc::new(DashMap::new());
        if let Ok(Some(saved_pinned)) = store.get_kv_json::<Vec<PeerDevice>>("pinned_direct_peers") {
            for p in saved_pinned {
                if !p.peer_id.is_empty() && !p.ip_addr.is_empty() && p.tcp_port > 0 {
                    known_direct_peers.insert(p.peer_id.clone(), p);
                }
            }
        }
        if let Ok(trusted) = store.list_trusted_peers() {
            for p in trusted {
                if !p.peer_id.is_empty()
                    && !p.ip_addr.is_empty()
                    && p.tcp_port > 0
                    && p.transport != TransportKind::UsbDirect
                {
                    known_direct_peers.entry(p.peer_id.clone()).or_insert(p);
                }
            }
        }

        let node = Arc::new(Self {
            store,
            live_peers: Arc::new(DashMap::new()),
            pending_offers: Arc::new(DashMap::new()),
            outgoing_pairs: Arc::new(DashMap::new()),
            active_transfer: Arc::new(DashMap::new()),
            active_send_streams: Arc::new(DashMap::new()),
            aborted_transfers: Arc::new(DashSet::new()),
            usb_tx_channels: Arc::new(DashMap::new()),
            qr_room_keys: Arc::new(DashMap::new()),
            require_accept_for_trusted: AtomicBool::new(false),
            tcp_port,
            http_port,
            peak_speed_mbps: Arc::new(std::sync::Mutex::new(0.0)),
            peer_errors: Arc::new(DashMap::new()),
            system_alerts: Arc::new(std::sync::Mutex::new(Vec::new())),
            next_alert_seq: AtomicU64::new(1),
            kvm_service_enabled: AtomicBool::new(false),
            kvm_udp_port: AtomicU16::new(0),
            kvm_local_screen: Mutex::new((2560, 1440)),
            kvm_peer_probes: Arc::new(DashMap::new()),
            kvm_pending_incoming: Arc::new(Mutex::new(None)),
            kvm_session: Arc::new(Mutex::new(None)),
            kvm_active_gate: Arc::new(AtomicBool::new(false)),
            kvm_last_probe_at: Mutex::new(None),
            kvm_pending_drop_files: Mutex::new(Vec::new()),
            kvm_drag_drop_armed: AtomicBool::new(false),
            kvm_armed_drop_norm: Mutex::new(None),
            kvm_last_local_cb_change: AtomicI64::new(-1),
            kvm_last_remote_cb_change: AtomicI64::new(-1),
            kvm_drop_trigger_fn: Mutex::new(None),
            incoming_clipboards: Mutex::new(VecDeque::new()),
            desktop_alert_hook: Mutex::new(None),
            known_direct_peers,
            probe_failures: Arc::new(DashMap::new()),
            mdns_state: Mutex::new(None),
        });

        let accept_node = node.clone();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, addr)) => {
                        let norm_addr = SocketAddr::new(normalize_ip_addr(addr.ip()), addr.port());
                        let n = accept_node.clone();
                        tokio::spawn(async move {
                            if let Err(e) = n.handle_incoming_stream(stream, norm_addr).await {
                                debug!(addr = %norm_addr, error = %e, "incoming P2P transfer closed");
                            }
                        });
                    }
                    Err(e) => {
                        warn!(error = %e, "TCP transfer accept error");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        });

        if enable_udp_discovery {
            node.spawn_udp_discovery();
            node.spawn_mdns_discovery();
        }
        node.spawn_peer_reachability_monitor();

        info!(tcp_port, http_port, "whoosh-core live P2P runtime started");
        Ok(node)
    }

    pub fn is_lan_discoverable(&self) -> bool {
        self.store
            .get_prefs()
            .map(|p| p.lan_discoverable)
            .unwrap_or(true)
    }

    fn build_own_mdns_service_info(&self) -> Option<(mdns_sd::ServiceInfo, String, String)> {
        let id = self.store.get_identity().ok()?;
        let prefs = self.store.get_prefs().ok();
        let display_name = prefs
            .as_ref()
            .map(|p| p.device_name.as_str())
            .unwrap_or("Whoosh Node");
        let dnd = prefs.as_ref().map(|p| p.dnd_enabled).unwrap_or(false);
        let host_name = format!("{}.local.", id.peer_id);
        let props = build_mdns_properties(
            &id.peer_id,
            display_name,
            "desktop",
            &id.fingerprint,
            self.http_port,
            dnd,
        );
        let info = mdns_sd::ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &id.peer_id,
            &host_name,
            "",
            self.tcp_port,
            props,
        )
        .ok()?
        .enable_addr_auto();
        let fullname = info.get_fullname().to_string();
        Some((info, fullname, id.peer_id))
    }

    pub fn apply_lan_discoverable(&self, enabled: bool) {
        if enabled {
            if let Ok(mut guard) = self.mdns_state.lock() {
                if let Some((ref daemon, ref mut reg)) = *guard {
                    if reg.is_none() {
                        if let Some((info, fullname, _)) = self.build_own_mdns_service_info() {
                            if daemon.register(info).is_ok() {
                                *reg = Some(fullname);
                            }
                        }
                    }
                }
            }
        } else {
            if let Ok(mut guard) = self.mdns_state.lock() {
                if let Some((ref daemon, ref mut reg)) = *guard {
                    if let Some(fullname) = reg.take() {
                        let _ = daemon.unregister(&fullname);
                    }
                }
            }
            let remove_ids: Vec<String> = self
                .live_peers
                .iter()
                .filter(|e| !e.value().pinned && !self.usb_tx_channels.contains_key(e.key()))
                .map(|e| e.key().clone())
                .collect();
            for id in remove_ids {
                self.live_peers.remove(&id);
            }
        }
    }

    fn spawn_mdns_discovery(self: &Arc<Self>) {
        let daemon = match mdns_sd::ServiceDaemon::new() {
            Ok(d) => d,
            Err(e) => {
                warn!(error = %e, "failed starting mDNS daemon; falling back to UDP discovery");
                return;
            }
        };

        let mut own_peer_id = String::new();
        let mut registered_fullname = None;
        if let Some((info, fullname, pid)) = self.build_own_mdns_service_info() {
            own_peer_id = pid;
            if self.is_lan_discoverable() {
                if let Err(e) = daemon.register(info) {
                    warn!(error = %e, "failed registering mDNS service");
                } else {
                    info!(service_type = MDNS_SERVICE_TYPE, tcp_port = self.tcp_port, "mDNS service registered");
                    registered_fullname = Some(fullname);
                }
            }
        }
        if let Ok(mut guard) = self.mdns_state.lock() {
            *guard = Some((daemon.clone(), registered_fullname));
        }

        let rx = match daemon.browse(MDNS_SERVICE_TYPE) {
            Ok(r) => r,
            Err(e) => {
                warn!(error = %e, "failed browsing mDNS service");
                return;
            }
        };

        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let _keep_daemon_alive = daemon;
            while let Ok(event) = rx.recv() {
                if let mdns_sd::ServiceEvent::ServiceResolved(info) = event {
                    if !this.is_lan_discoverable() {
                        continue;
                    }
                    let props: HashMap<String, String> = info
                        .get_properties()
                        .iter()
                        .map(|p| (p.key().to_string(), p.val_str().to_string()))
                        .collect();
                    if let Some(pkt) = beacon_from_mdns_properties(&props, info.get_port()) {
                        if pkt.peer_id != own_peer_id {
                            let ipv4 = info
                                .get_addresses_v4()
                                .into_iter()
                                .find(|ip| !ip.is_loopback())
                                .or_else(|| info.get_addresses_v4().into_iter().next())
                                .copied();
                            if let Some(ip) = ipv4 {
                                this.record_beacon(pkt, ip.to_string());
                            }
                        }
                    }
                }
            }
        });
    }

    fn spawn_udp_discovery(self: &Arc<Self>) {
        let socket = match bind_reusable_udp_socket(LAN_DISCOVERY_PORT) {
            Ok(s) => Arc::new(s),
            Err(e) => {
                warn!(error = %e, "failed binding UDP LAN discovery port 45888");
                return;
            }
        };

        let rx_sock = socket.clone();
        let rx_node = self.clone();
        tokio::spawn(async move {
            let own_id = rx_node
                .store
                .get_identity()
                .map(|i| i.peer_id)
                .unwrap_or_default();
            let mut buf = [0u8; 4096];
            loop {
                match rx_sock.recv_from(&mut buf).await {
                    Ok((len, src_addr)) => {
                        if let Ok(pkt) = serde_json::from_slice::<LanBeaconPacket>(&buf[..len]) {
                            if pkt.proto == "whoosh-lan-v1" && pkt.peer_id != own_id {
                                let is_known = rx_node.known_direct_peers.contains_key(&pkt.peer_id);
                                if !rx_node.is_lan_discoverable() && !is_known {
                                    continue;
                                }
                                let peer_id = pkt.peer_id.clone();
                                let peer_port = pkt.tcp_port;
                                let src_ip = normalize_ip_addr(src_addr.ip()).to_string();
                                rx_node.record_beacon(pkt, src_ip.clone());
                                if is_known
                                    && peer_port > 0
                                    && !rx_node.usb_tx_channels.contains_key(&peer_id)
                                {
                                    if let Some(addr) = parse_host_port(&src_ip, peer_port) {
                                        let node_c = rx_node.clone();
                                        let pid_c = peer_id;
                                        tokio::spawn(async move {
                                            let _ = node_c
                                                .establish_outbound_lan_control_stream(addr, pid_c)
                                                .await;
                                        });
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                }
            }
        });

        let tx_sock = socket;
        let tx_node = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(2));
            let targets = [
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, LAN_DISCOVERY_PORT)),
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, LAN_DISCOVERY_PORT)),
            ];
            loop {
                ticker.tick().await;
                if tx_node.is_lan_discoverable() {
                    if let Ok(id) = tx_node.store.get_identity() {
                        let prefs = tx_node.store.get_prefs().ok();
                        let packet = LanBeaconPacket {
                            proto: "whoosh-lan-v1".into(),
                            peer_id: id.peer_id,
                            display_name: prefs
                                .as_ref()
                                .map(|p| p.device_name.clone())
                                .unwrap_or_else(|| "Whoosh Node".into()),
                            device_type: "desktop".into(),
                            fingerprint: id.fingerprint,
                            tcp_port: tx_node.tcp_port,
                            http_port: tx_node.http_port,
                            dnd_enabled: prefs.map(|p| p.dnd_enabled).unwrap_or(false),
                            sent_at_ms: now_millis(),
                        };
                        if let Ok(encoded) = serde_json::to_vec(&packet) {
                            for target in targets {
                                let _ = tx_sock.send_to(&encoded, target).await;
                            }
                        }
                    }
                }
                // Evict stale offline peers (>12s silent), keeping manually pinned LAN direct peers and active USB channels
                let now = Instant::now();
                let stale: Vec<String> = tx_node
                    .live_peers
                    .iter()
                    .filter(|e| {
                        let is_usb_active = tx_node.usb_tx_channels.contains_key(e.key());
                        !e.value().pinned
                            && !is_usb_active
                            && now.duration_since(e.value().last_seen) > Duration::from_secs(12)
                    })
                    .map(|e| e.key().clone())
                    .collect();
                for k in stale {
                    tx_node.live_peers.remove(&k);
                }
            }
        });
    }

    pub fn record_beacon(&self, pkt: LanBeaconPacket, ip_addr: String) {
        if !self.is_lan_discoverable() && !self.known_direct_peers.contains_key(&pkt.peer_id) {
            return;
        }
        self.insert_peer_internal(pkt, ip_addr, false, TransportKind::LanQuic, false);
    }

    pub fn record_direct_peer(&self, pkt: LanBeaconPacket, ip_addr: String) {
        self.insert_peer_internal(pkt, ip_addr, true, TransportKind::LanQuic, false);
    }

    pub fn record_usb_peer(&self, pkt: LanBeaconPacket, ip_addr: String) {
        self.insert_peer_internal(pkt, ip_addr, true, TransportKind::UsbDirect, true);
    }

    pub fn delete_peer_record(&self, peer_id: &str) -> Result<bool, WhooshErrorCode> {
        let deleted = self.store.delete_trusted_peer(peer_id)?;
        let _ = self.set_kvm_peer_trusted(peer_id, false);
        self.peer_errors.remove(peer_id);
        self.probe_failures.remove(peer_id);
        let removed_known = self.known_direct_peers.remove(peer_id).is_some();
        if removed_known {
            self.persist_known_direct_peers();
        }
        let is_usb_active = self
            .live_peers
            .get(peer_id)
            .map(|e| e.device.transport == TransportKind::UsbDirect)
            .unwrap_or(false);
        let removed_live = if !is_usb_active {
            self.live_peers.remove(peer_id).is_some()
        } else {
            false
        };
        Ok(deleted || removed_known || removed_live)
    }

    fn persist_known_direct_peers(&self) {
        let list: Vec<PeerDevice> = self
            .known_direct_peers
            .iter()
            .map(|e| e.value().clone())
            .collect();
        let _ = self.store.put_kv_json("pinned_direct_peers", &list);
    }

    pub fn list_offline_known_peers(&self) -> Vec<PeerDevice> {
        let remarks = self.store.get_peer_remarks();
        self.known_direct_peers
            .iter()
            .filter(|e| !self.live_peers.contains_key(e.key()))
            .map(|e| {
                let mut dev = e.value().clone();
                if let Ok(Some(tl)) = self.store.get_peer_trust(&dev.peer_id) {
                    dev.trust_level = tl;
                }
                if let Some(r) = remarks.get(&dev.peer_id) {
                    dev.remark = r.clone();
                }
                dev.online = false;
                dev.network_hint = "中断 · 不在线（上线后自动重连）".to_string();
                dev
            })
            .collect()
    }

    fn insert_peer_internal(
        &self,
        mut pkt: LanBeaconPacket,
        mut ip_addr: String,
        force_pin: bool,
        transport: TransportKind,
        auto_trust_permanent: bool,
    ) {
        if transport == TransportKind::LanQuic
            && self
                .live_peers
                .get(&pkt.peer_id)
                .map(|e| e.device.transport == TransportKind::UsbDirect)
                .unwrap_or(false)
        {
            if let Some(mut entry) = self.live_peers.get_mut(&pkt.peer_id) {
                entry.last_seen = Instant::now();
                return;
            }
        }
        let existing = self.live_peers.get(&pkt.peer_id);
        let was_pinned = existing.as_ref().map(|e| e.pinned).unwrap_or(false)
            || self.known_direct_peers.contains_key(&pkt.peer_id);
        if pkt.tcp_port == 0 {
            if let Some(prev_port) = existing
                .as_ref()
                .map(|e| e.device.tcp_port)
                .filter(|p| *p > 0)
                .or_else(|| {
                    self.known_direct_peers
                        .get(&pkt.peer_id)
                        .map(|e| e.tcp_port)
                        .filter(|p| *p > 0)
                })
            {
                pkt.tcp_port = prev_port;
            }
        }
        if pkt.http_port == 0 {
            if let Some(prev_http) =
                existing.as_ref().map(|e| e.device.http_port).filter(|p| *p > 0)
            {
                pkt.http_port = prev_http;
            }
        }
        if ip_addr.is_empty() {
            if let Some(prev_ip) = existing
                .as_ref()
                .map(|e| e.device.ip_addr.clone())
                .filter(|s| !s.is_empty())
            {
                ip_addr = prev_ip;
            }
        }
        let mut trust = existing
            .as_ref()
            .map(|e| e.device.trust_level)
            .filter(|t| *t == TrustLevel::VerifiedSession)
            .or_else(|| self.store.get_peer_trust(&pkt.peer_id).ok().flatten())
            .unwrap_or(TrustLevel::Unverified);
        drop(existing);

        if auto_trust_permanent && trust != TrustLevel::Revoked {
            trust = TrustLevel::TrustedPermanent;
        }

        let is_pinned = (force_pin || was_pinned) && transport != TransportKind::UsbDirect;
        let (accent, badge, mut hint) = Self::styling_for_peer(&pkt.device_type, trust, &ip_addr);
        if transport == TransportKind::UsbDirect {
            let is_trusted = matches!(
                trust,
                TrustLevel::TrustedPermanent | TrustLevel::VerifiedSession
            );
            hint = if is_trusted {
                "已信任 · USB 有线直连".to_string()
            } else {
                "USB 有线直连".to_string()
            };
        } else if is_pinned {
            let is_trusted = matches!(
                trust,
                TrustLevel::TrustedPermanent | TrustLevel::VerifiedSession
            );
            hint = if is_trusted {
                format!("已信任 · 反向直连 {ip_addr}:{}", pkt.tcp_port)
            } else {
                format!("反向直连 · {ip_addr}:{} · 需核对码", pkt.tcp_port)
            };
        }

        let remark = self
            .store
            .get_peer_remarks()
            .get(&pkt.peer_id)
            .cloned()
            .unwrap_or_default();

        let err_msg = self
            .peer_errors
            .get(&pkt.peer_id)
            .map(|e| e.value().clone())
            .or_else(|| {
                if trust == TrustLevel::Revoked {
                    Some("已吊销信任".to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        let dev = PeerDevice {
            peer_id: pkt.peer_id.clone(),
            display_name: pkt.display_name,
            device_type: pkt.device_type,
            fingerprint: pkt.fingerprint,
            transport,
            trust_level: trust,
            network_hint: hint,
            online: true,
            ip_addr,
            tcp_port: pkt.tcp_port,
            http_port: pkt.http_port,
            accent_hex: accent,
            badge_hex: badge,
            remark,
            error_message: err_msg,
        };
        if auto_trust_permanent && trust == TrustLevel::TrustedPermanent {
            let _ = self.store.upsert_trusted_peer(&dev);
        }
        if is_pinned && !dev.ip_addr.is_empty() && dev.tcp_port > 0 {
            self.known_direct_peers.insert(pkt.peer_id.clone(), dev.clone());
            self.persist_known_direct_peers();
        }
        self.probe_failures.remove(&pkt.peer_id);
        self.live_peers.insert(
            pkt.peer_id,
            LiveDiscoveredPeer {
                device: dev,
                last_seen: Instant::now(),
                pinned: is_pinned,
            },
        );
    }

    fn styling_for_peer(device_type: &str, trust: TrustLevel, ip_addr: &str) -> (String, String, String) {
        let _ = device_type;
        let (accent, badge) = if trust == TrustLevel::Revoked {
            ("#FEE2E2".to_string(), "#EF4444".to_string())
        } else if matches!(trust, TrustLevel::TrustedPermanent | TrustLevel::VerifiedSession) {
            ("#D0F0DC".to_string(), "#10B981".to_string())
        } else {
            ("#DBEAFE".to_string(), "#3B82F6".to_string())
        };
        let hint = match trust {
            TrustLevel::TrustedPermanent | TrustLevel::VerifiedSession => {
                format!("已信任 · LAN {ip_addr}")
            }
            TrustLevel::Revoked => "已吊销信任".to_string(),
            TrustLevel::Unverified => format!("LAN {ip_addr} · 需核对码"),
        };
        (accent, badge, hint)
    }

    pub fn set_peer_error(&self, peer_id: &str, msg: impl Into<String>) {
        if !peer_id.is_empty() {
            let text = msg.into();
            self.peer_errors.insert(peer_id.to_string(), text.clone());
            if let Some(mut entry) = self.live_peers.get_mut(peer_id) {
                entry.device.error_message = text;
                entry.device.accent_hex = "#FEE2E2".into();
                entry.device.badge_hex = "#EF4444".into();
            }
        }
    }

    pub fn clear_peer_error(&self, peer_id: &str) {
        self.peer_errors.remove(peer_id);
        if let Some(mut entry) = self.live_peers.get_mut(peer_id) {
            entry.device.error_message.clear();
            let (accent, badge, _) = Self::styling_for_peer(
                &entry.device.device_type,
                entry.device.trust_level,
                &entry.device.ip_addr,
            );
            entry.device.accent_hex = accent;
            entry.device.badge_hex = badge;
        }
    }

    pub fn push_system_alert(&self, msg: impl Into<String>) {
        let seq = self.next_alert_seq.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.system_alerts.lock().unwrap();
        guard.push((seq, msg.into()));
        if guard.len() > 20 {
            let drain = guard.len() - 20;
            guard.drain(0..drain);
        }
    }

    pub fn list_system_alerts(&self) -> Vec<(u64, String)> {
        self.system_alerts.lock().unwrap().clone()
    }

    fn mark_peer_trusted_internal(
        &self,
        peer_id: &str,
        fallback_name: &str,
        fallback_fp: &str,
        trust_level: TrustLevel,
    ) {
        if let Some(mut entry) = self.live_peers.get_mut(peer_id) {
            entry.device.trust_level = trust_level;
            let (accent, badge, hint) =
                Self::styling_for_peer(&entry.device.device_type, trust_level, &entry.device.ip_addr);
            entry.device.accent_hex = accent;
            entry.device.badge_hex = badge;
            entry.device.network_hint = hint;
            if trust_level == TrustLevel::TrustedPermanent {
                let _ = self.store.upsert_trusted_peer(&entry.device);
            }
            return;
        }
        if trust_level == TrustLevel::TrustedPermanent {
            let remark = self
                .store
                .get_peer_remarks()
                .get(peer_id)
                .cloned()
                .unwrap_or_default();
            let peer = PeerDevice {
                peer_id: peer_id.to_string(),
                display_name: fallback_name.to_string(),
                device_type: "desktop".into(),
                fingerprint: fallback_fp.to_string(),
                transport: TransportKind::LanQuic,
                trust_level: TrustLevel::TrustedPermanent,
                network_hint: "已信任永久直连".into(),
                online: true,
                ip_addr: String::new(),
                tcp_port: 0,
                http_port: 0,
                accent_hex: "#D0F0DC".into(),
                badge_hex: "#10B981".into(),
                remark,
                error_message: String::new(),
            };
            let _ = self.store.upsert_trusted_peer(&peer);
        }
    }

    pub fn list_online_peers(&self) -> Vec<PeerDevice> {
        let remarks = self.store.get_peer_remarks();
        self.live_peers
            .iter()
            .map(|e| {
                let mut dev = e.value().device.clone();
                if let Ok(Some(tl)) = self.store.get_peer_trust(&dev.peer_id) {
                    dev.trust_level = tl;
                    if dev.transport == TransportKind::UsbDirect {
                        dev.network_hint = if matches!(
                            tl,
                            TrustLevel::TrustedPermanent | TrustLevel::VerifiedSession
                        ) {
                            "已信任 · USB 有线直连".into()
                        } else {
                            "USB 有线直连 · 需核对码".into()
                        };
                    } else {
                        let (accent, badge, hint) =
                            Self::styling_for_peer(&dev.device_type, tl, &dev.ip_addr);
                        dev.accent_hex = accent;
                        dev.badge_hex = badge;
                        dev.network_hint = hint;
                    }
                }
                if let Some(r) = remarks.get(&dev.peer_id) {
                    dev.remark = r.clone();
                }
                if let Some(err) = self.peer_errors.get(&dev.peer_id) {
                    dev.error_message = err.value().clone();
                    dev.accent_hex = "#FEE2E2".into();
                    dev.badge_hex = "#EF4444".into();
                } else if dev.trust_level == TrustLevel::Revoked {
                    dev.error_message = "已吊销信任".into();
                    dev.accent_hex = "#FEE2E2".into();
                    dev.badge_hex = "#EF4444".into();
                } else {
                    dev.error_message.clear();
                }
                dev
            })
            .collect()
    }

    pub fn list_pending_offers(&self) -> Vec<PendingTofuOfferView> {
        self.pending_offers
            .iter()
            .map(|e| e.value().view.clone())
            .collect()
    }

    pub fn list_outgoing_pairs(&self) -> Vec<OutgoingPairView> {
        self.outgoing_pairs
            .iter()
            .map(|e| e.value().clone())
            .collect()
    }

    pub fn respond_to_offer(&self, offer_id: &str, accept: bool, trust_permanently: bool) -> bool {
        if let Some((_, entry)) = self.pending_offers.remove(offer_id) {
            if accept {
                let level = if trust_permanently {
                    TrustLevel::TrustedPermanent
                } else {
                    TrustLevel::VerifiedSession
                };
                self.mark_peer_trusted_internal(
                    &entry.view.sender_peer_id,
                    &entry.view.sender_name,
                    &entry.view.sender_fingerprint,
                    level,
                );
            }
            let _ = entry.responder.send((accept, trust_permanently));
            return true;
        }
        false
    }

    /// Initiate a proactive 4-digit TOFU verification handshake with no file transfer payload.
    pub fn start_pair_verification(
        self: &Arc<Self>,
        target_peer_id: &str,
    ) -> Result<OutgoingPairView, WhooshErrorCode> {
        let online = self.list_online_peers();
        let peer = online
            .into_iter()
            .find(|p| p.peer_id == target_peer_id || p.display_name == target_peer_id)
            .ok_or(WhooshErrorCode::Hw404DeviceNotFound)?;

        let own_id = self.store.get_identity()?;
        let prefs = self.store.get_prefs()?;
        let offer_id = format!("pair_{}", Uuid::new_v4().simple());
        let nonce = Uuid::new_v4().simple().to_string();
        let pin = derive_tofu_pin(
            nonce.as_bytes(),
            own_id.fingerprint.as_bytes(),
            peer.fingerprint.as_bytes(),
        );
        let view = OutgoingPairView {
            offer_id: offer_id.clone(),
            peer_id: peer.peer_id.clone(),
            peer_name: peer.display_name.clone(),
            pin_digits: pin,
            status: "waiting".into(),
            created_at_ms: now_millis(),
        };
        self.outgoing_pairs.insert(offer_id.clone(), view.clone());

        if peer.tcp_port > 0 && !peer.ip_addr.is_empty() {
            if let Some(target_addr) = parse_host_port(&peer.ip_addr, peer.tcp_port) {
                let this = self.clone();
                let offer_id_bg = offer_id.clone();
                let peer_clone = peer.clone();
                let offer = TransferOfferHeader {
                    offer_id,
                    sender_peer_id: own_id.peer_id,
                    sender_name: prefs.device_name,
                    sender_fingerprint: own_id.fingerprint,
                    session_nonce: nonce,
                    files: vec![],
                    cipher_suite: None,
                    sender_tcp_port: self.tcp_port,
                    sender_device_type: Some("desktop".into()),
                    chat_attachment: false,
                    kvm_drag_drop: false,
                };
                tokio::spawn(async move {
                    let ok = match TcpStream::connect(target_addr).await {
                        Ok(stream) => {
                            let (read_half, mut write_half) = stream.into_split();
                            let mut reader = BufReader::new(read_half);
                            let mut line = serde_json::to_vec(&offer).unwrap_or_default();
                            line.push(b'\n');
                            if write_half.write_all(&line).await.is_ok()
                                && write_half.flush().await.is_ok()
                            {
                                let mut dec_line = String::new();
                                if reader.read_line(&mut dec_line).await.is_ok() {
                                    serde_json::from_str::<TransferDecisionPacket>(&dec_line)
                                        .map(|d| d.accepted)
                                        .unwrap_or(false)
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        }
                        Err(_) => false,
                    };
                    if ok {
                        this.mark_peer_trusted_internal(
                            &peer_clone.peer_id,
                            &peer_clone.display_name,
                            &peer_clone.fingerprint,
                            TrustLevel::TrustedPermanent,
                        );
                    }
                    if let Some(mut entry) = this.outgoing_pairs.get_mut(&offer_id_bg) {
                        entry.status = if ok {
                            "accepted".to_string()
                        } else {
                            "rejected".to_string()
                        };
                    }
                });
            }
        }
        Ok(view)
    }

    pub fn confirm_local_pair(&self, target_peer_id: &str) -> bool {
        let online = self.list_online_peers();
        let matched = online
            .into_iter()
            .find(|p| p.peer_id == target_peer_id || p.display_name == target_peer_id);
        let Some(peer) = matched else {
            return false;
        };
        self.mark_peer_trusted_internal(
            &peer.peer_id,
            &peer.display_name,
            &peer.fingerprint,
            TrustLevel::TrustedPermanent,
        );
        for mut pair in self.outgoing_pairs.iter_mut() {
            if pair.peer_id == peer.peer_id && pair.status == "waiting" {
                pair.status = "accepted".into();
            }
        }
        true
    }

    pub fn measured_peak_speed_label(&self) -> String {
        let peak = *self.peak_speed_mbps.lock().unwrap();
        format_speed_label(peak)
    }

    fn update_peak_speed(&self, mbps: f64) {
        let mut g = self.peak_speed_mbps.lock().unwrap();
        if mbps > *g {
            *g = mbps;
        }
    }

    pub async fn handle_incoming_stream(
        self: &Arc<Self>,
        stream: TcpStream,
        addr: SocketAddr,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        if line.trim().is_empty() {
            return Ok(());
        }
        let val: serde_json::Value = serde_json::from_str(&line)?;
        if let Some(kind) = val.get("packet_kind").and_then(|v| v.as_str()) {
            if kind == "whoosh_probe_ping" {
                let own_id = self.store.get_identity().ok();
                let own_prefs = self.store.get_prefs().ok();
                let pong = serde_json::json!({
                    "packet_kind": "whoosh_probe_pong",
                    "peer_id": own_id.as_ref().map(|i| i.peer_id.as_str()).unwrap_or(""),
                    "display_name": own_prefs.as_ref().map(|p| p.device_name.as_str()).unwrap_or(""),
                    "device_type": "desktop",
                    "fingerprint": own_id.as_ref().map(|i| i.fingerprint.as_str()).unwrap_or(""),
                    "tcp_port": self.tcp_port,
                    "http_port": self.http_port,
                });
                let mut pong_line = serde_json::to_vec(&pong).unwrap_or_default();
                pong_line.push(b'\n');
                let _ = write_half.write_all(&pong_line).await;
                let _ = write_half.flush().await;
                return Ok(());
            }
            if kind == "usb_hello" {
                let peer_id = val
                    .get("peer_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let own_id = self.store.get_identity().ok();
                if peer_id.is_empty()
                    || own_id
                        .as_ref()
                        .map(|i| i.peer_id == peer_id)
                        .unwrap_or(false)
                {
                    return Ok(());
                }
                let transport_kind = val
                    .get("transport")
                    .and_then(|v| v.as_str())
                    .unwrap_or("lan_quic")
                    .to_string();
                let display_name = val
                    .get("display_name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("whoosh! 对端设备")
                    .to_string();
                let device_type = val
                    .get("device_type")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("desktop")
                    .to_string();
                let fingerprint = val
                    .get("fingerprint")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("sha256:direct")
                    .to_string();
                let peer_tcp_port = val
                    .get("tcp_port")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u16;
                let peer_http_port = val
                    .get("http_port")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u16;
                let claimed_lan_ip = val
                    .get("lan_ip")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let room_id = val
                    .get("room_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let qr_proof = val
                    .get("qr_proof")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();

                let qr_verified = !room_id.is_empty()
                    && !qr_proof.is_empty()
                    && self
                        .qr_room_keys
                        .get(room_id)
                        .and_then(|secret| decrypt_signal_payload(secret.value(), qr_proof).ok())
                        .map(|pt| pt == peer_id.as_bytes())
                        .unwrap_or(false);

                let remote_ip = normalize_ip_addr(addr.ip());
                let peer_ip = if !remote_ip.is_loopback() && !remote_ip.is_unspecified() {
                    remote_ip.to_string()
                } else if let Some(ip) = parse_ip_literal(claimed_lan_ip) {
                    ip.to_string()
                } else {
                    remote_ip.to_string()
                };

                let pkt = LanBeaconPacket {
                    proto: "whoosh-lan-v1".into(),
                    peer_id: peer_id.clone(),
                    display_name: display_name.clone(),
                    device_type,
                    fingerprint: fingerprint.clone(),
                    tcp_port: peer_tcp_port,
                    http_port: peer_http_port,
                    dnd_enabled: false,
                    sent_at_ms: now_millis(),
                };
                if transport_kind == "usb_direct" {
                    self.record_usb_peer(pkt, peer_ip.clone());
                } else {
                    self.record_direct_peer(pkt, peer_ip.clone());
                }

                let own_name = self
                    .store
                    .get_prefs()
                    .map(|p| p.device_name)
                    .unwrap_or_else(|_| "Whoosh Desktop".into());
                let ack = serde_json::json!({
                    "packet_kind": "usb_hello_ack",
                    "peer_id": own_id.as_ref().map(|i| i.peer_id.as_str()).unwrap_or(""),
                    "display_name": own_name,
                    "device_type": "desktop",
                    "fingerprint": own_id.as_ref().map(|i| i.fingerprint.as_str()).unwrap_or(""),
                    "tcp_port": self.tcp_port,
                    "http_port": self.http_port,
                    "qr_verified": qr_verified,
                });
                let mut ack_line = serde_json::to_vec(&ack).unwrap_or_default();
                ack_line.push(b'\n');
                write_half.write_all(&ack_line).await?;
                write_half.flush().await?;

                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                let tx_pong = tx.clone();
                let tx_cleanup = tx.clone();
                self.usb_tx_channels.insert(peer_id.clone(), tx);

                loop {
                    line.clear();
                    tokio::select! {
                        read_res = reader.read_line(&mut line) => {
                            match read_res {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    if let Ok(inner_val) = serde_json::from_str::<serde_json::Value>(&line) {
                                        let inner_kind = inner_val
                                            .get("packet_kind")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        if inner_kind == "usb_ping" {
                                            if let Some(mut entry) = self.live_peers.get_mut(&peer_id) {
                                                entry.last_seen = Instant::now();
                                            }
                                            let _ = tx_pong.send("{\"packet_kind\":\"usb_pong\"}\n".to_string());
                                        } else if inner_kind == "usb_pong" {
                                            if let Some(mut entry) = self.live_peers.get_mut(&peer_id) {
                                                entry.last_seen = Instant::now();
                                            }
                                        } else if inner_kind == "usb_bye" {
                                            break;
                                        } else if matches!(inner_kind, "chat_msg" | "chat_group_invite" | "chat_read_ack" | "chat_seen_ack") {
                                            self.handle_incoming_chat_packet(inner_val, peer_ip.clone());
                                        } else if inner_kind == "clipboard_push" {
                                            self.handle_incoming_clipboard_packet(inner_val, peer_ip.clone());
                                        } else if inner_kind == "usb_pull_request" {
                                            let pull_id = inner_val
                                                .get("pull_id")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("")
                                                .to_string();
                                            let fb = parse_host_port(&peer_ip, peer_tcp_port);
                                            self.spawn_reverse_pull_stream(&peer_id, pull_id, fb);
                                        }
                                    }
                                }
                            }
                        }
                        maybe_out = rx.recv() => {
                            let Some(out_line) = maybe_out else { break; };
                            if write_half.write_all(out_line.as_bytes()).await.is_err()
                                || write_half.flush().await.is_err()
                            {
                                break;
                            }
                            if out_line.contains("\"usb_bye\"") {
                                break;
                            }
                        }
                    }
                }

                let was_current = self
                    .usb_tx_channels
                    .remove_if(&peer_id, |_, cur| cur.same_channel(&tx_cleanup))
                    .is_some();
                if was_current {
                    if transport_kind == "usb_direct" {
                        if self
                            .live_peers
                            .get(&peer_id)
                            .map(|e| e.device.transport == TransportKind::UsbDirect)
                            .unwrap_or(false)
                        {
                            self.live_peers.remove(&peer_id);
                        }
                    } else if let Some(addr) = self
                        .live_peers
                        .get(&peer_id)
                        .and_then(|e| parse_host_port(&e.device.ip_addr, e.device.tcp_port))
                    {
                        if Self::probe_whoosh_peer_addr(addr, Duration::from_millis(800))
                            .await
                            .is_none()
                        {
                            self.live_peers.remove(&peer_id);
                        }
                    }
                }
                return Ok(());
            }
            if matches!(kind, "chat_msg" | "chat_group_invite" | "chat_read_ack" | "chat_seen_ack") {
                self.handle_incoming_chat_packet(val, addr.ip().to_string());
                let _ = write_half.write_all(b"{\"ok\":true}\n").await;
                let _ = write_half.flush().await;
                return Ok(());
            }
            if kind == "clipboard_push" {
                self.handle_incoming_clipboard_packet(val, addr.ip().to_string());
                let _ = write_half.write_all(b"{\"ok\":true}\n").await;
                let _ = write_half.flush().await;
                return Ok(());
            }
            if matches!(
                kind,
                "kvm_probe"
                    | "kvm_arrange_offer"
                    | "kvm_arrange_response"
                    | "kvm_session_stop"
                    | "kvm_clipboard_sync"
                    | "kvm_clipboard_pull"
                    | "kvm_drag_drop_commit"
            ) {
                let kind_owned = kind.to_string();
                let reply = self.handle_incoming_kvm_packet(&kind_owned, val, addr.ip().to_string());
                let mut reply_line = serde_json::to_vec(&reply).unwrap_or_default();
                reply_line.push(b'\n');
                let _ = write_half.write_all(&reply_line).await;
                let _ = write_half.flush().await;
                return Ok(());
            }
        }
        let offer: TransferOfferHeader = serde_json::from_value(val)?;
        let own_id = self.store.get_identity().map_err(|e| e.as_str().to_string())?;
        let pin = derive_tofu_pin(
            offer.session_nonce.as_bytes(),
            own_id.fingerprint.as_bytes(),
            offer.sender_fingerprint.as_bytes(),
        );
        let prefs = self.store.get_prefs().map_err(|e| e.as_str().to_string())?;
        let session_trusted = self
            .live_peers
            .get(&offer.sender_peer_id)
            .map(|e| e.device.trust_level == TrustLevel::VerifiedSession)
            .unwrap_or(false);
        let store_trust = self
            .store
            .get_peer_trust(&offer.sender_peer_id)
            .ok()
            .flatten()
            .unwrap_or(TrustLevel::Unverified);
        let usb_connected = self
            .live_peers
            .get(&offer.sender_peer_id)
            .map(|e| e.device.transport == TransportKind::UsbDirect)
            .unwrap_or(false);
        let is_trusted = usb_connected
            || session_trusted
            || matches!(
                store_trust,
                TrustLevel::TrustedPermanent | TrustLevel::VerifiedSession
            );

        // Pure TOFU pairing handshake (no file payload)
        if offer.files.is_empty() {
            let accepted = if prefs.dnd_enabled && !is_trusted {
                false
            } else {
                let (tx, rx) = oneshot::channel();
                let view = PendingTofuOfferView {
                    offer_id: offer.offer_id.clone(),
                    sender_peer_id: offer.sender_peer_id.clone(),
                    sender_name: offer.sender_name.clone(),
                    sender_fingerprint: offer.sender_fingerprint.clone(),
                    pin_digits: pin.clone(),
                    files_summary: "首次连接安全核对请求".into(),
                    total_bytes: 0,
                    created_at_ms: now_millis(),
                    pair_only: true,
                    already_trusted: is_trusted,
                    files: vec![],
                };
                self.pending_offers.insert(
                    offer.offer_id.clone(),
                    PendingTofuEntry {
                        view,
                        responder: tx,
                    },
                );
                match tokio::time::timeout(Duration::from_secs(60), rx).await {
                    Ok(Ok((ok, _trust))) => {
                        if ok && !offer.sender_peer_id.is_empty() {
                            self.record_direct_peer(
                                LanBeaconPacket {
                                    proto: "whoosh-lan-v1".into(),
                                    peer_id: offer.sender_peer_id.clone(),
                                    display_name: offer.sender_name.clone(),
                                    device_type: offer
                                        .sender_device_type
                                        .clone()
                                        .unwrap_or_else(|| "mobile".into()),
                                    fingerprint: offer.sender_fingerprint.clone(),
                                    tcp_port: offer.sender_tcp_port,
                                    http_port: 0,
                                    dnd_enabled: false,
                                    sent_at_ms: now_millis(),
                                },
                                addr.ip().to_string(),
                            );
                        }
                        ok
                    }
                    _ => {
                        self.pending_offers.remove(&offer.offer_id);
                        false
                    }
                }
            };
            let decision = TransferDecisionPacket {
                offer_id: offer.offer_id,
                accepted,
                reason: if accepted { None } else { Some("rejected".into()) },
                pin_code: Some(pin.join("")),
                resume_offsets: vec![],
                cipher_suite: None,
                receiver_fingerprint: None,
            };
            let mut decision_line = serde_json::to_vec(&decision)?;
            decision_line.push(b'\n');
            write_half.write_all(&decision_line).await?;
            write_half.flush().await?;
            return Ok(());
        }

        let Some(first_file) = offer.files.first().cloned() else {
            return Ok(());
        };

        let local_enc = prefs.encrypt_file_transfer;
        let offer_cipher = offer.cipher_suite.as_deref();
        if offer_cipher == Some(CIPHER_CHACHA20_POLY1305) && !local_enc {
            self.set_peer_error(&offer.sender_peer_id, "加密设置不一致");
            self.push_system_alert(format!(
                "已拦截来自 {} 的加密文件请求：本机未开启「文件发送加密」，请在设置中开启后重试",
                offer.sender_name
            ));
            let decision = TransferDecisionPacket {
                offer_id: offer.offer_id.clone(),
                accepted: false,
                reason: Some("encryption_mismatch_sender_on_receiver_off".into()),
                pin_code: Some(pin.join("")),
                resume_offsets: vec![],
                cipher_suite: None,
                receiver_fingerprint: None,
            };
            let mut decision_line = serde_json::to_vec(&decision)?;
            decision_line.push(b'\n');
            write_half.write_all(&decision_line).await?;
            write_half.flush().await?;
            return Ok(());
        }
        if offer_cipher == Some(CIPHER_NONE) && local_enc {
            self.set_peer_error(&offer.sender_peer_id, "加密设置不一致");
            self.push_system_alert(format!(
                "已拦截来自 {} 的未加密文件请求：本机要求「文件发送加密」，请双方统一加密设置后重试",
                offer.sender_name
            ));
            let decision = TransferDecisionPacket {
                offer_id: offer.offer_id.clone(),
                accepted: false,
                reason: Some("encryption_mismatch_sender_off_receiver_on".into()),
                pin_code: Some(pin.join("")),
                resume_offsets: vec![],
                cipher_suite: None,
                receiver_fingerprint: None,
            };
            let mut decision_line = serde_json::to_vec(&decision)?;
            decision_line.push(b'\n');
            write_half.write_all(&decision_line).await?;
            write_half.flush().await?;
            return Ok(());
        }

        let total_bytes: u64 = offer.files.iter().map(|f| f.size_bytes).sum();
        let files_summary = if offer.files.len() == 1 {
            format!("{} ({} B)", first_file.file_name, first_file.size_bytes)
        } else {
            format!("{} 等 {} 项文件", first_file.file_name, offer.files.len())
        };

        if !offer.kvm_drag_drop && !offer.chat_attachment {
            self.fire_desktop_alert(
                format!("收到来自 {} 的文件", offer.sender_name),
                files_summary.clone(),
                true,
            );
        }

        let kvm_drag_active = offer.kvm_drag_drop
            && self
                .kvm_session
                .lock()
                .ok()
                .and_then(|g| {
                    g.as_ref()
                        .map(|s| s.status == "active" && s.peer_id == offer.sender_peer_id)
                })
                .unwrap_or(false);
        let need_prompt = !kvm_drag_active
            && !(offer.chat_attachment && is_trusted)
            && (!is_trusted || self.require_accept_for_trusted.load(Ordering::Relaxed));
        let accepted = if prefs.dnd_enabled && !is_trusted && !kvm_drag_active {
            false
        } else if !need_prompt {
            true
        } else {
            let (tx, rx) = oneshot::channel();
            let view = PendingTofuOfferView {
                offer_id: offer.offer_id.clone(),
                sender_peer_id: offer.sender_peer_id.clone(),
                sender_name: offer.sender_name.clone(),
                sender_fingerprint: offer.sender_fingerprint.clone(),
                pin_digits: pin.clone(),
                files_summary: files_summary.clone(),
                total_bytes,
                created_at_ms: now_millis(),
                pair_only: false,
                already_trusted: is_trusted,
                files: offer.files.clone(),
            };
            self.pending_offers.insert(
                offer.offer_id.clone(),
                PendingTofuEntry {
                    view,
                    responder: tx,
                },
            );
            tokio::pin!(rx);
            let deadline = tokio::time::sleep(Duration::from_secs(60));
            tokio::pin!(deadline);
            let mut sender_aborted_while_waiting = false;
            let accepted = tokio::select! {
                res = &mut rx => match res {
                    Ok((ok, _trust)) => ok,
                    Err(_) => {
                        self.pending_offers.remove(&offer.offer_id);
                        false
                    }
                },
                _ = &mut deadline => {
                    self.pending_offers.remove(&offer.offer_id);
                    false
                }
                peek = reader.fill_buf() => {
                    if peek.map(|b| b.is_empty()).unwrap_or(true) {
                        self.pending_offers.remove(&offer.offer_id);
                        sender_aborted_while_waiting = true;
                        false
                    } else {
                        tokio::select! {
                            res = &mut rx => matches!(res, Ok((true, _))),
                            _ = &mut deadline => {
                                self.pending_offers.remove(&offer.offer_id);
                                false
                            }
                        }
                    }
                }
            };
            if sender_aborted_while_waiting {
                self.push_system_alert(format!("来自 {} 的文件传输请求已取消", offer.sender_name));
                return Ok(());
            }
            accepted
        };

        if !accepted {
            let decision = TransferDecisionPacket {
                offer_id: offer.offer_id.clone(),
                accepted: false,
                reason: Some("rejected".into()),
                pin_code: Some(pin.join("")),
                resume_offsets: vec![],
                cipher_suite: None,
                receiver_fingerprint: None,
            };
            let mut decision_line = serde_json::to_vec(&decision)?;
            decision_line.push(b'\n');
            write_half.write_all(&decision_line).await?;
            write_half.flush().await?;
            return Ok(());
        }
        self.clear_peer_error(&offer.sender_peer_id);
        if !offer.sender_peer_id.is_empty() && offer.sender_tcp_port > 0 {
            self.record_direct_peer(
                LanBeaconPacket {
                    proto: "whoosh-lan-v1".into(),
                    peer_id: offer.sender_peer_id.clone(),
                    display_name: offer.sender_name.clone(),
                    device_type: offer
                        .sender_device_type
                        .clone()
                        .unwrap_or_else(|| "desktop".into()),
                    fingerprint: offer.sender_fingerprint.clone(),
                    tcp_port: offer.sender_tcp_port,
                    http_port: 0,
                    dnd_enabled: false,
                    sent_at_ms: now_millis(),
                },
                addr.ip().to_string(),
            );
        } else if !offer.sender_peer_id.is_empty() {
            if let Some(mut entry) = self.live_peers.get_mut(&offer.sender_peer_id) {
                entry.last_seen = Instant::now();
            }
        }

        struct IncomingItemState {
            meta: TransferOfferFileItem,
            safe_name: String,
            temp_path: std::path::PathBuf,
            out_file: tokio::fs::File,
            hasher: blake3::Hasher,
            written: u64,
        }

        let inbox_dir = std::path::Path::new(&prefs.save_dir);
        let _ = std::fs::create_dir_all(inbox_dir);

        let mut items: HashMap<u32, IncomingItemState> = HashMap::new();
        let mut resume_offsets: Vec<(u32, u64)> = Vec::new();
        for f in &offer.files {
            let safe_name = sanitize_filename(&f.file_name);
            let mut resumed_state: Option<IncomingItemState> = None;

            if let Some(cp) = self
                .store
                .get_checkpoint(&offer.offer_id, f.item_id)
                .ok()
                .flatten()
            {
                let cp_path = std::path::PathBuf::from(&cp.temp_path);
                if cp_path.exists() && cp.received_bytes > 0 && cp.received_bytes <= f.size_bytes {
                    if let Ok(meta) = tokio::fs::metadata(&cp_path).await {
                        if meta.len() >= cp.received_bytes {
                            if let Ok(mut out_file) = tokio::fs::OpenOptions::new()
                                .read(true)
                                .write(true)
                                .open(&cp_path)
                                .await
                            {
                                out_file.set_len(cp.received_bytes).await?;
                                out_file.seek(SeekFrom::Start(0)).await?;
                                let mut hasher = blake3::Hasher::new();
                                let mut remaining = cp.received_bytes;
                                let mut buf = [0u8; 65536];
                                while remaining > 0 {
                                    let to_read = (remaining as usize).min(buf.len());
                                    let n = out_file.read(&mut buf[..to_read]).await?;
                                    if n == 0 {
                                        break;
                                    }
                                    hasher.update(&buf[..n]);
                                    remaining -= n as u64;
                                }
                                if remaining == 0 {
                                    out_file.seek(SeekFrom::Start(cp.received_bytes)).await?;
                                    resume_offsets.push((f.item_id, cp.received_bytes));
                                    resumed_state = Some(IncomingItemState {
                                        meta: f.clone(),
                                        safe_name: safe_name.clone(),
                                        temp_path: cp_path,
                                        out_file,
                                        hasher,
                                        written: cp.received_bytes,
                                    });
                                }
                            }
                        }
                    }
                }
            }

            let state = match resumed_state {
                Some(st) => st,
                None => {
                    let temp_path = inbox_dir.join(format!(
                        ".{}.{}.{}.whooshpart",
                        safe_name, offer.offer_id, f.item_id
                    ));
                    let out_file = tokio::fs::File::create(&temp_path).await?;
                    IncomingItemState {
                        meta: f.clone(),
                        safe_name,
                        temp_path,
                        out_file,
                        hasher: blake3::Hasher::new(),
                        written: 0,
                    }
                }
            };
            items.insert(f.item_id, state);
        }

        let use_aead = offer.cipher_suite.as_deref() == Some(CIPHER_CHACHA20_POLY1305);
        let aead_key = if use_aead {
            Some(derive_transfer_aead_key(
                &offer.session_nonce,
                &own_id.fingerprint,
                &offer.sender_fingerprint,
            ))
        } else {
            None
        };

        let decision = TransferDecisionPacket {
            offer_id: offer.offer_id.clone(),
            accepted: true,
            reason: None,
            pin_code: Some(pin.join("")),
            resume_offsets,
            cipher_suite: if use_aead {
                Some(CIPHER_CHACHA20_POLY1305.into())
            } else {
                None
            },
            receiver_fingerprint: if use_aead {
                Some(own_id.fingerprint.clone())
            } else {
                None
            },
        };
        let mut decision_line = serde_json::to_vec(&decision)?;
        decision_line.push(b'\n');
        if let Err(err) = write_half.write_all(&decision_line).await {
            let failed_rec = TransferRecord {
                transfer_id: offer.offer_id.clone(),
                peer_id: offer.sender_peer_id.clone(),
                peer_name: offer.sender_name.clone(),
                direction: "receive".into(),
                file_name: files_summary.clone(),
                file_size_bytes: total_bytes,
                status: TransferStatus::Failed,
                progress_pct: 0,
                speed_mbps: 0.0,
                speed_label: "传输已中断".into(),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: now_millis(),
                received_bytes: 0,
            };
            let _ = self.store.add_transfer(&failed_rec);
            self.push_system_alert(format!("来自 {} 的文件接收已中断", offer.sender_name));
            return Err(err.into());
        }
        if let Err(err) = write_half.flush().await {
            let failed_rec = TransferRecord {
                transfer_id: offer.offer_id.clone(),
                peer_id: offer.sender_peer_id.clone(),
                peer_name: offer.sender_name.clone(),
                direction: "receive".into(),
                file_name: files_summary.clone(),
                file_size_bytes: total_bytes,
                status: TransferStatus::Failed,
                progress_pct: 0,
                speed_mbps: 0.0,
                speed_label: "传输已中断".into(),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: now_millis(),
                received_bytes: 0,
            };
            let _ = self.store.add_transfer(&failed_rec);
            self.push_system_alert(format!("来自 {} 的文件接收已中断", offer.sender_name));
            return Err(err.into());
        }

        let mut total_written: u64 = items.values().map(|s| s.written).sum();
        let mut session_written: u64 = 0;
        let initial_pct = if total_bytes > 0 {
            ((total_written * 100) / total_bytes).min(100) as u8
        } else {
            0
        };
        let started_at_ms = now_millis();

        self.active_transfer.insert(
            offer.offer_id.clone(),
            TransferRecord {
                transfer_id: offer.offer_id.clone(),
                peer_id: offer.sender_peer_id.clone(),
                peer_name: offer.sender_name.clone(),
                direction: "receive".into(),
                file_name: files_summary.clone(),
                file_size_bytes: total_bytes,
                status: TransferStatus::Transferring,
                progress_pct: initial_pct,
                speed_mbps: 0.0,
                speed_label: "0.0 MB/s".into(),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: started_at_ms,
                received_bytes: total_written,
            },
        );

        let started = Instant::now();
        let mut eof_received = false;

        loop {
            if self.aborted_transfers.remove(&offer.offer_id).is_some() {
                break;
            }
            let mut len_buf = [0u8; 4];
            match tokio::time::timeout(Duration::from_secs(12), reader.read_exact(&mut len_buf))
                .await
            {
                Ok(Ok(_)) => {}
                _ => break,
            }
            let frame_len = u32::from_be_bytes(len_buf) as usize;
            if frame_len == 0 {
                eof_received = true;
                break; // EOF sentinel
            }
            if frame_len < FileChunkHeader::HEADER_LEN || frame_len > CHUNK_SIZE_BYTES + 1024 {
                break;
            }
            let mut frame = vec![0u8; frame_len];
            match tokio::time::timeout(Duration::from_secs(15), reader.read_exact(&mut frame)).await
            {
                Ok(Ok(_)) => {}
                _ => break,
            }
            let Ok((hdr, raw_payload)) = FileChunkHeader::decode_frame(&frame) else {
                break;
            };

            let decrypted_buf;
            let payload: &[u8] = if let Some(ref key) = aead_key {
                let Ok(plain) = open_chunk_payload(key, hdr.item_id, hdr.offset, raw_payload)
                else {
                    break;
                };
                decrypted_buf = plain;
                &decrypted_buf
            } else {
                raw_payload
            };

            let target_item_id = if items.contains_key(&hdr.item_id) {
                Some(hdr.item_id)
            } else {
                items.keys().next().copied()
            };
            let mut disk_write_ok = true;
            let active_name = if let Some(st) = target_item_id.and_then(|id| items.get_mut(&id)) {
                if st.out_file.write_all(payload).await.is_err() {
                    disk_write_ok = false;
                } else {
                    st.hasher.update(payload);
                    st.written += payload.len() as u64;
                    let _ = self.store.upsert_checkpoint(&ResumeCheckpoint {
                        offer_id: offer.offer_id.clone(),
                        item_id: st.meta.item_id,
                        temp_path: st.temp_path.to_string_lossy().to_string(),
                        received_bytes: st.written,
                        updated_at_ms: now_millis(),
                    });
                }
                st.safe_name.clone()
            } else {
                first_file.file_name.clone()
            };
            if !disk_write_ok {
                break;
            }

            total_written += payload.len() as u64;
            session_written += payload.len() as u64;
            let secs = started.elapsed().as_secs_f64().max(0.001);
            let mbps = (session_written as f64 / (1024.0 * 1024.0)) / secs;
            let pct = if total_bytes > 0 {
                ((total_written * 100) / total_bytes).min(100) as u8
            } else {
                100
            };
            self.active_transfer.insert(
                offer.offer_id.clone(),
                TransferRecord {
                    transfer_id: offer.offer_id.clone(),
                    peer_id: offer.sender_peer_id.clone(),
                    peer_name: offer.sender_name.clone(),
                    direction: "receive".into(),
                    file_name: active_name,
                    file_size_bytes: total_bytes,
                    status: TransferStatus::Transferring,
                    progress_pct: pct,
                    speed_mbps: mbps,
                    speed_label: format_speed_label(mbps),
                    saved_path: None,
                    blake3_hex: None,
                    created_at_ms: started_at_ms,
                    received_bytes: total_written,
                },
            );
        }

        if !eof_received {
            for st in items.values_mut() {
                let _ = st.out_file.flush().await;
            }
            let pct = if total_bytes > 0 {
                ((total_written * 100) / total_bytes).min(99) as u8
            } else {
                0
            };
            let failed_rec = TransferRecord {
                transfer_id: offer.offer_id.clone(),
                peer_id: offer.sender_peer_id.clone(),
                peer_name: offer.sender_name.clone(),
                direction: "receive".into(),
                file_name: files_summary.clone(),
                file_size_bytes: total_bytes,
                status: TransferStatus::Failed,
                progress_pct: pct,
                speed_mbps: 0.0,
                speed_label: "传输已中断".into(),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: now_millis(),
                received_bytes: total_written,
            };
            let _ = self.store.add_transfer(&failed_rec);
            self.active_transfer.remove(&offer.offer_id);
            self.push_system_alert(format!("来自 {} 的文件接收已中断", offer.sender_name));
            return Ok(());
        }

        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        let speed_mbps = (session_written as f64 / (1024.0 * 1024.0)) / elapsed;
        self.update_peak_speed(speed_mbps);

        self.active_transfer.insert(
            offer.offer_id.clone(),
            TransferRecord {
                transfer_id: offer.offer_id.clone(),
                peer_id: offer.sender_peer_id.clone(),
                peer_name: offer.sender_name.clone(),
                direction: "receive".into(),
                file_name: files_summary.clone(),
                file_size_bytes: total_bytes,
                status: TransferStatus::Transferring,
                progress_pct: 100,
                speed_mbps,
                speed_label: format_speed_label(speed_mbps),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: started_at_ms,
                received_bytes: total_written,
            },
        );

        let mut all_verified = true;
        let mut last_digest = String::new();
        let mut saved_paths: Vec<std::path::PathBuf> = Vec::new();
        let multi = items.len() > 1;
        for f in &offer.files {
            let Some(mut st) = items.remove(&f.item_id) else {
                continue;
            };
            if let Err(err) = st.out_file.flush().await {
                let failed_rec = TransferRecord {
                    transfer_id: offer.offer_id.clone(),
                    peer_id: offer.sender_peer_id.clone(),
                    peer_name: offer.sender_name.clone(),
                    direction: "receive".into(),
                    file_name: files_summary.clone(),
                    file_size_bytes: total_bytes,
                    status: TransferStatus::Failed,
                    progress_pct: 99,
                    speed_mbps: 0.0,
                    speed_label: "保存失败".into(),
                    saved_path: None,
                    blake3_hex: None,
                    created_at_ms: now_millis(),
                    received_bytes: total_written,
                };
                let _ = self.store.add_transfer(&failed_rec);
                self.active_transfer.remove(&offer.offer_id);
                return Err(err.into());
            }
            drop(st.out_file);
            let digest_hex = st.hasher.finalize().to_hex().to_string();
            let size_ok = st.written == st.meta.size_bytes;
            let verified = size_ok
                && st
                    .meta
                    .blake3_hex
                    .as_ref()
                    .map(|expected| expected == &digest_hex)
                    .unwrap_or(true);
            all_verified &= verified;
            last_digest = digest_hex.clone();

            let final_path = resolve_non_colliding_path(inbox_dir, &st.safe_name);
            if let Err(err) = tokio::fs::rename(&st.temp_path, &final_path).await {
                let failed_rec = TransferRecord {
                    transfer_id: offer.offer_id.clone(),
                    peer_id: offer.sender_peer_id.clone(),
                    peer_name: offer.sender_name.clone(),
                    direction: "receive".into(),
                    file_name: files_summary.clone(),
                    file_size_bytes: total_bytes,
                    status: TransferStatus::Failed,
                    progress_pct: 99,
                    speed_mbps: 0.0,
                    speed_label: "保存失败".into(),
                    saved_path: None,
                    blake3_hex: None,
                    created_at_ms: now_millis(),
                    received_bytes: total_written,
                };
                let _ = self.store.add_transfer(&failed_rec);
                self.active_transfer.remove(&offer.offer_id);
                return Err(err.into());
            }
            saved_paths.push(final_path.clone());
            let _ = self.store.delete_checkpoint(&offer.offer_id, f.item_id);
            let rec_id = if multi {
                format!("{}_{}", offer.offer_id, f.item_id)
            } else {
                offer.offer_id.clone()
            };
            let rec = TransferRecord {
                transfer_id: rec_id,
                peer_id: offer.sender_peer_id.clone(),
                peer_name: offer.sender_name.clone(),
                direction: "receive".into(),
                file_name: final_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&st.safe_name)
                    .to_string(),
                file_size_bytes: st.written,
                status: if verified {
                    TransferStatus::Completed
                } else {
                    TransferStatus::Failed
                },
                progress_pct: 100,
                speed_mbps,
                speed_label: format_speed_label(speed_mbps),
                saved_path: Some(final_path.to_string_lossy().to_string()),
                blake3_hex: Some(digest_hex),
                created_at_ms: now_millis(),
                received_bytes: st.written,
            };
            let _ = self.store.add_transfer(&rec);
        }
        // Only remove from active_transfer after all completed TransferRecords are persisted to SQLite
        // so UI polls never observe an empty active_transfer gap before history is visible.
        self.active_transfer.remove(&offer.offer_id);

        if offer.kvm_drag_drop && all_verified && !saved_paths.is_empty() {
            let armed = self.kvm_drag_drop_armed.swap(false, Ordering::SeqCst);
            if armed {
                let norm = self.kvm_armed_drop_norm.lock().ok().and_then(|mut g| g.take());
                if let Some(cb) = self.kvm_drop_trigger_fn.lock().ok().and_then(|g| g.clone()) {
                    cb(&saved_paths, norm);
                }
            } else if let Ok(mut pending) = self.kvm_pending_drop_files.lock() {
                *pending = saved_paths.clone();
            }
            self.push_system_alert(format!(
                "跨屏拖入已送达：{}（已自动衔接粘贴至光标位置）",
                files_summary
            ));
        }

        let complete = TransferCompletePacket {
            offer_id: offer.offer_id,
            verified: all_verified,
            bytes_written: total_written,
            blake3_hex: last_digest,
        };
        let mut ack_line = serde_json::to_vec(&complete)?;
        ack_line.push(b'\n');
        let _ = write_half.write_all(&ack_line).await;
        let _ = write_half.flush().await;
        Ok(())
    }

    /// Stream a real local file to a target peer over TCP in 256 KB frames with streaming BLAKE3 digest.
    pub async fn send_file_to_addr(
        &self,
        target_addr: SocketAddr,
        target_peer_id: &str,
        target_peer_name: &str,
        file_path: &Path,
    ) -> Result<TransferRecord, WhooshErrorCode> {
        let mut list = self
            .send_file_paths_with_flags(
                target_addr,
                target_peer_id,
                target_peer_name,
                format!("tx_{}", Uuid::new_v4().simple()),
                vec![file_path.to_path_buf()],
                false,
                false,
            )
            .await?;
        list.pop().ok_or(WhooshErrorCode::Dsk500IoFailure)
    }

    pub async fn send_bytes_to_addr(
        &self,
        target_addr: SocketAddr,
        target_peer_id: &str,
        target_peer_name: &str,
        file_name: &str,
        bytes: &[u8],
    ) -> Result<TransferRecord, WhooshErrorCode> {
        let mut list = self
            .send_batch_bytes_with_offer_id_ext(
                target_addr,
                target_peer_id,
                target_peer_name,
                format!("tx_{}", Uuid::new_v4().simple()),
                vec![(file_name.to_string(), bytes.to_vec())],
                false,
            )
            .await?;
        list.pop().ok_or(WhooshErrorCode::Dsk500IoFailure)
    }

    pub async fn send_chat_attachment_to_addr(
        &self,
        target_addr: SocketAddr,
        target_peer_id: &str,
        target_peer_name: &str,
        file_name: &str,
        bytes: &[u8],
    ) -> Result<TransferRecord, WhooshErrorCode> {
        let mut list = self
            .send_batch_bytes_with_offer_id_ext(
                target_addr,
                target_peer_id,
                target_peer_name,
                format!("tx_{}", Uuid::new_v4().simple()),
                vec![(file_name.to_string(), bytes.to_vec())],
                true,
            )
            .await?;
        list.pop().ok_or(WhooshErrorCode::Dsk500IoFailure)
    }

    pub async fn send_batch_bytes_to_addr(
        &self,
        target_addr: SocketAddr,
        target_peer_id: &str,
        target_peer_name: &str,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
        let offer_id = format!("tx_{}", Uuid::new_v4().simple());
        self.send_batch_bytes_with_offer_id_ext(
            target_addr,
            target_peer_id,
            target_peer_name,
            offer_id,
            files,
            false,
        )
        .await
    }

    pub async fn send_batch_bytes_with_offer_id(
        &self,
        target_addr: SocketAddr,
        target_peer_id: &str,
        target_peer_name: &str,
        offer_id: String,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
        self.send_batch_bytes_with_offer_id_ext(
            target_addr,
            target_peer_id,
            target_peer_name,
            offer_id,
            files,
            false,
        )
        .await
    }

    pub async fn probe_whoosh_peer_info(
        target_addr: SocketAddr,
        timeout_dur: Duration,
    ) -> Option<WhooshProbePeerInfo> {
        let Ok(Ok(stream)) = tokio::time::timeout(timeout_dur, TcpStream::connect(target_addr)).await
        else {
            return None;
        };
        let (read_half, mut write_half) = stream.into_split();
        let ping = b"{\"packet_kind\":\"whoosh_probe_ping\"}\n";
        if tokio::time::timeout(timeout_dur, async {
            write_half.write_all(ping).await?;
            write_half.flush().await
        })
        .await
        .is_err()
        {
            return None;
        }
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        let Ok(Ok(n)) = tokio::time::timeout(timeout_dur, reader.read_line(&mut line)).await else {
            return None;
        };
        if n == 0 {
            return None;
        }
        let val: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        if val.get("packet_kind").and_then(|v| v.as_str()) == Some("whoosh_probe_pong") {
            let tcp_port = val
                .get("tcp_port")
                .and_then(|v| v.as_u64())
                .and_then(|v| u16::try_from(v).ok())
                .filter(|p| *p > 0)
                .unwrap_or(target_addr.port());
            let http_port = val
                .get("http_port")
                .and_then(|v| v.as_u64())
                .and_then(|v| u16::try_from(v).ok())
                .unwrap_or(0);
            return Some(WhooshProbePeerInfo {
                peer_id: val
                    .get("peer_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                display_name: val
                    .get("display_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                device_type: val
                    .get("device_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                fingerprint: val
                    .get("fingerprint")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                tcp_port,
                http_port,
            });
        }
        None
    }

    pub async fn probe_whoosh_peer_addr(
        target_addr: SocketAddr,
        timeout_dur: Duration,
    ) -> Option<String> {
        Self::probe_whoosh_peer_info(target_addr, timeout_dur)
            .await
            .map(|info| info.peer_id)
    }

    pub async fn verify_peer_online_for_send(
        &self,
        target_peer_id: &str,
    ) -> Result<PeerDevice, WhooshErrorCode> {
        let peer = self
            .list_online_peers()
            .into_iter()
            .find(|p| p.peer_id == target_peer_id || p.display_name == target_peer_id)
            .ok_or(WhooshErrorCode::Hw404DeviceNotFound)?;
        if !peer.online {
            return Err(WhooshErrorCode::Hw404DeviceNotFound);
        }
        if let Some(tx) = self.usb_tx_channels.get(&peer.peer_id) {
            if !tx.is_closed() {
                return Ok(peer);
            }
            drop(tx);
            self.usb_tx_channels.remove(&peer.peer_id);
            self.live_peers.remove(&peer.peer_id);
            return Err(WhooshErrorCode::Hw404DeviceNotFound);
        }
        if !peer.ip_addr.is_empty() && peer.tcp_port > 0 {
            let addr = parse_host_port(&peer.ip_addr, peer.tcp_port)
                .ok_or(WhooshErrorCode::Hw404DeviceNotFound)?;
            if let Some(pong_pid) =
                Self::probe_whoosh_peer_addr(addr, Duration::from_millis(1200)).await
            {
                if pong_pid.is_empty() || pong_pid == peer.peer_id {
                    if let Some(mut entry) = self.live_peers.get_mut(&peer.peer_id) {
                        entry.last_seen = Instant::now();
                    }
                    return Ok(peer);
                }
            }
            self.live_peers.remove(&peer.peer_id);
        }
        Err(WhooshErrorCode::Hw404DeviceNotFound)
    }

    pub fn spawn_peer_reachability_monitor(self: &Arc<Self>) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(4));
            interval.tick().await;
            loop {
                interval.tick().await;
                this.run_reachability_probe_once().await;
            }
        });
    }

    pub async fn run_reachability_probe_once(self: &Arc<Self>) {
        let now = Instant::now();
        let live_snapshot: Vec<LiveDiscoveredPeer> =
            self.live_peers.iter().map(|e| e.value().clone()).collect();

        for entry in live_snapshot {
            let pid = &entry.device.peer_id;
            let tx_opt = self.usb_tx_channels.get(pid).map(|r| r.value().clone());
            if let Some(tx) = tx_opt {
                if !tx.is_closed() {
                    if entry.device.transport != TransportKind::UsbDirect
                        && now.duration_since(entry.last_seen) >= Duration::from_secs(12)
                    {
                        let _ = tx.send("{\"packet_kind\":\"usb_bye\"}\n".to_string());
                        self.usb_tx_channels
                            .remove_if(pid, |_, cur| cur.same_channel(&tx));
                        let alive = match parse_host_port(&entry.device.ip_addr, entry.device.tcp_port) {
                            Some(addr) => Self::probe_whoosh_peer_addr(addr, Duration::from_millis(1000))
                                .await
                                .map(|pong_pid| pong_pid.is_empty() || pong_pid == *pid)
                                .unwrap_or(false),
                            None => false,
                        };
                        if alive {
                            self.probe_failures.remove(pid);
                            if let Some(mut live) = self.live_peers.get_mut(pid) {
                                live.last_seen = Instant::now();
                            }
                            if let Some(addr) = parse_host_port(&entry.device.ip_addr, entry.device.tcp_port) {
                                let this = self.clone();
                                let pid_clone = pid.clone();
                                tokio::spawn(async move {
                                    let _ = this.establish_outbound_lan_control_stream(addr, pid_clone).await;
                                });
                            }
                        } else {
                            self.live_peers.remove(pid);
                            self.probe_failures.remove(pid);
                        }
                        continue;
                    }
                    self.probe_failures.remove(pid);
                    if now.duration_since(entry.last_seen) >= Duration::from_secs(4) {
                        let _ = tx.send("{\"packet_kind\":\"usb_ping\"}\n".to_string());
                    }
                    continue;
                }
            }
            if entry.device.transport == TransportKind::UsbDirect {
                self.live_peers.remove(pid);
                continue;
            }
            if now.duration_since(entry.last_seen) < Duration::from_secs(5) {
                continue;
            }
            let alive = match parse_host_port(&entry.device.ip_addr, entry.device.tcp_port) {
                Some(addr) => Self::probe_whoosh_peer_addr(addr, Duration::from_millis(1200))
                    .await
                    .map(|pong_pid| pong_pid.is_empty() || pong_pid == *pid)
                    .unwrap_or(false),
                None => false,
            };
            if alive {
                self.probe_failures.remove(pid);
                if let Some(mut live) = self.live_peers.get_mut(pid) {
                    live.last_seen = Instant::now();
                }
            } else {
                let fails = {
                    let mut count = self.probe_failures.entry(pid.clone()).or_insert(0);
                    *count = count.saturating_add(1);
                    *count
                };
                if fails >= 2
                    || (!entry.pinned && now.duration_since(entry.last_seen) > Duration::from_secs(12))
                {
                    self.live_peers.remove(pid);
                    self.probe_failures.remove(pid);
                }
            }
        }

        // Probe disconnected direct/QR-paired peers so they automatically come back online without re-scanning QR
        let known_snapshot: Vec<PeerDevice> = self
            .known_direct_peers
            .iter()
            .map(|e| e.value().clone())
            .collect();
        for peer in known_snapshot {
            if self.live_peers.contains_key(&peer.peer_id)
                || peer.transport == TransportKind::UsbDirect
                || peer.ip_addr.is_empty()
                || peer.tcp_port == 0
            {
                continue;
            }
            let Some(addr) = parse_host_port(&peer.ip_addr, peer.tcp_port) else {
                continue;
            };
            let Some(pong_pid) =
                Self::probe_whoosh_peer_addr(addr, Duration::from_millis(1200)).await
            else {
                continue;
            };
            if !pong_pid.is_empty() && pong_pid != peer.peer_id {
                continue;
            }
            self.record_direct_peer(
                LanBeaconPacket {
                    proto: "whoosh-lan-v1".into(),
                    peer_id: peer.peer_id.clone(),
                    display_name: peer.display_name.clone(),
                    device_type: peer.device_type.clone(),
                    fingerprint: peer.fingerprint.clone(),
                    tcp_port: peer.tcp_port,
                    http_port: peer.http_port,
                    dnd_enabled: false,
                    sent_at_ms: now_millis(),
                },
                peer.ip_addr.clone(),
            );
            if !self.usb_tx_channels.contains_key(&peer.peer_id) {
                let this = self.clone();
                let pid_clone = peer.peer_id.clone();
                tokio::spawn(async move {
                    let _ = this.establish_outbound_lan_control_stream(addr, pid_clone).await;
                });
            }
        }
    }

    pub async fn establish_outbound_lan_control_stream(
        self: &Arc<Self>,
        addr: SocketAddr,
        expected_peer_id: String,
    ) -> Result<(), String> {
        let own_id = self
            .store
            .get_identity()
            .map_err(|_| "missing own identity".to_string())?;
        let own_name = self
            .store
            .get_prefs()
            .map(|p| p.device_name)
            .unwrap_or_else(|_| "Whoosh Desktop".into());

        let stream = tokio::time::timeout(Duration::from_millis(1200), TcpStream::connect(addr))
            .await
            .map_err(|_| "connect timeout".to_string())?
            .map_err(|e| format!("connect error: {e}"))?;
        let (read_half, mut write_half) = stream.into_split();

        let hello = serde_json::json!({
            "packet_kind": "usb_hello",
            "transport": "lan_quic",
            "peer_id": own_id.peer_id,
            "display_name": own_name,
            "device_type": "desktop",
            "fingerprint": own_id.fingerprint,
            "tcp_port": self.tcp_port,
            "http_port": self.http_port,
            "lan_ip": "",
        });
        let mut hello_line = serde_json::to_string(&hello).map_err(|e| e.to_string())?;
        hello_line.push('\n');
        tokio::time::timeout(Duration::from_millis(1200), async {
            write_half.write_all(hello_line.as_bytes()).await?;
            write_half.flush().await
        })
        .await
        .map_err(|_| "write timeout".to_string())?
        .map_err(|e| e.to_string())?;

        let mut reader = BufReader::new(read_half);
        let mut ack_line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut ack_line))
            .await
            .map_err(|_| "ack timeout".to_string())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("empty ack".into());
        }
        let ack: serde_json::Value =
            serde_json::from_str(&ack_line).map_err(|e| e.to_string())?;
        if ack.get("packet_kind").and_then(|v| v.as_str()) != Some("usb_hello_ack") {
            return Err("unexpected ack kind".into());
        }
        let remote_id = ack
            .get("peer_id")
            .and_then(|v| v.as_str())
            .unwrap_or(&expected_peer_id)
            .to_string();
        if remote_id.is_empty() || remote_id == own_id.peer_id {
            return Err("invalid remote peer_id".into());
        }

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let tx_pong = tx.clone();
        let tx_cleanup = tx.clone();
        self.usb_tx_channels.insert(remote_id.clone(), tx);

        let this = self.clone();
        let pid_loop = remote_id.clone();
        let peer_ip_str = normalize_ip_addr(addr.ip()).to_string();
        tokio::spawn(async move {
            let mut line = String::new();
            let mut ping_interval = tokio::time::interval(Duration::from_secs(5));
            ping_interval.tick().await;
            loop {
                tokio::select! {
                    read_res = reader.read_line(&mut line) => {
                        match read_res {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) {
                                    let kind = val.get("packet_kind").and_then(|v| v.as_str()).unwrap_or("");
                                    if kind == "usb_ping" {
                                        if let Some(mut entry) = this.live_peers.get_mut(&pid_loop) {
                                            entry.last_seen = Instant::now();
                                        }
                                        let _ = tx_pong.send("{\"packet_kind\":\"usb_pong\"}\n".to_string());
                                    } else if kind == "usb_pong" {
                                        if let Some(mut entry) = this.live_peers.get_mut(&pid_loop) {
                                            entry.last_seen = Instant::now();
                                        }
                                    } else if kind == "usb_bye" {
                                        break;
                                    } else if matches!(kind, "chat_msg" | "chat_group_invite" | "chat_read_ack" | "chat_seen_ack") {
                                        this.handle_incoming_chat_packet(val, peer_ip_str.clone());
                                    } else if kind == "clipboard_push" {
                                        this.handle_incoming_clipboard_packet(val, peer_ip_str.clone());
                                    } else if kind == "usb_pull_request" {
                                        let pull_id = val
                                            .get("pull_id")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        this.spawn_reverse_pull_stream(&pid_loop, pull_id, Some(addr));
                                    }
                                }
                                line.clear();
                            }
                        }
                    }
                    maybe_out = rx.recv() => {
                        let Some(out_line) = maybe_out else { break; };
                        if write_half.write_all(out_line.as_bytes()).await.is_err()
                            || write_half.flush().await.is_err()
                        {
                            break;
                        }
                        if out_line.contains("\"usb_bye\"") {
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
            let was_current = this
                .usb_tx_channels
                .remove_if(&pid_loop, |_, cur| cur.same_channel(&tx_cleanup))
                .is_some();
            if was_current
                && Self::probe_whoosh_peer_addr(addr, Duration::from_millis(800))
                    .await
                    .is_none()
            {
                this.live_peers.remove(&pid_loop);
            }
        });

        Ok(())
    }

    pub(crate) fn spawn_reverse_pull_stream(
        self: &Arc<Self>,
        peer_id: &str,
        pull_id: String,
        fallback_addr: Option<SocketAddr>,
    ) {
        if pull_id.is_empty() {
            return;
        }
        let dial_addr = self
            .live_peers
            .get(peer_id)
            .filter(|e| e.device.transport != TransportKind::UsbDirect)
            .and_then(|e| parse_host_port(&e.device.ip_addr, e.device.tcp_port))
            .or_else(|| {
                self.known_direct_peers
                    .get(peer_id)
                    .and_then(|d| parse_host_port(&d.ip_addr, d.tcp_port))
            })
            .or(fallback_addr);
        let Some(target) = dial_addr else {
            return;
        };
        let node = self.clone();
        tokio::spawn(async move {
            let Ok(Ok(mut stream)) =
                tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(target)).await
            else {
                return;
            };
            let ready_line =
                format!("{{\"packet_kind\":\"usb_pull_ready\",\"pull_id\":\"{pull_id}\"}}\n");
            if stream.write_all(ready_line.as_bytes()).await.is_err()
                || stream.flush().await.is_err()
            {
                return;
            }
            let _ = node.handle_incoming_stream(stream, target).await;
        });
    }

    pub fn set_desktop_alert_hook(
        &self,
        hook: Arc<dyn Fn(DesktopIncomingAlert) + Send + Sync>,
    ) {
        if let Ok(mut guard) = self.desktop_alert_hook.lock() {
            *guard = Some(hook);
        }
    }

    pub fn fire_desktop_alert(&self, title: String, body: String, is_file: bool) {
        if let Ok(guard) = self.desktop_alert_hook.lock() {
            if let Some(hook) = guard.as_ref() {
                hook(DesktopIncomingAlert {
                    title,
                    body,
                    is_file,
                });
            }
        }
    }

    pub fn list_incoming_clipboards(&self) -> Vec<IncomingClipboardView> {
        self.incoming_clipboards
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn dismiss_incoming_clipboard(&self, clip_id: Option<&str>) {
        if let Ok(mut q) = self.incoming_clipboards.lock() {
            if let Some(id) = clip_id.filter(|s| !s.trim().is_empty()) {
                q.retain(|item| item.clip_id != id);
            } else {
                q.pop_front();
            }
        }
    }

    pub fn handle_incoming_clipboard_packet(&self, val: serde_json::Value, _remote_ip: String) {
        let text = val
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if text.trim().is_empty() {
            return;
        }
        let sender_peer_id = val
            .get("sender_peer_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let raw_name = val
            .get("sender_name")
            .and_then(|v| v.as_str())
            .unwrap_or("对端设备")
            .to_string();
        let remarks = self.store.get_peer_remarks();
        let sender_name = remarks
            .get(&sender_peer_id)
            .filter(|r| !r.trim().is_empty())
            .cloned()
            .unwrap_or(raw_name);
        let clip_id = val
            .get("clip_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("clip_{}", Uuid::new_v4().simple()));
        let created_at_ms = val
            .get("sent_at_ms")
            .and_then(|v| v.as_i64())
            .unwrap_or_else(now_millis);

        if let Some(mut entry) = self.live_peers.get_mut(&sender_peer_id) {
            entry.last_seen = Instant::now();
        }

        let view = IncomingClipboardView {
            clip_id: clip_id.clone(),
            sender_peer_id,
            sender_name: sender_name.clone(),
            text: text.clone(),
            created_at_ms,
        };
        if let Ok(mut q) = self.incoming_clipboards.lock() {
            if !q.iter().any(|x| x.clip_id == clip_id) {
                if q.len() >= 20 {
                    q.pop_back();
                }
                q.push_front(view);
            }
        }

        let preview: String = text.chars().take(60).collect();
        self.fire_desktop_alert(
            format!("收到来自 {sender_name} 的剪切板"),
            preview,
            false,
        );
    }

    pub async fn send_clipboard_text_to_peer(
        &self,
        target_peer_id: &str,
        text: &str,
    ) -> Result<String, (WhooshErrorCode, String)> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err((
                WhooshErrorCode::Sig400InvalidRoomFormat,
                "剪贴板文本为空".into(),
            ));
        }
        let peer = self.verify_peer_online_for_send(target_peer_id).await.map_err(|e| {
            (
                e,
                format!("目标设备 {target_peer_id} 当前不在线，请确认设备在线后再发送"),
            )
        })?;
        let own_id = self
            .store
            .get_identity()
            .map_err(|e| (e, "读取本机身份失败".into()))?;
        let own_name = self
            .store
            .get_prefs()
            .map(|p| p.device_name)
            .unwrap_or_else(|_| "Whoosh Desktop".into());
        let clip_id = format!("clip_{}", Uuid::new_v4().simple());
        let pkt = serde_json::json!({
            "packet_kind": "clipboard_push",
            "clip_id": clip_id,
            "sender_peer_id": own_id.peer_id,
            "sender_name": own_name,
            "sender_fingerprint": own_id.fingerprint,
            "sender_tcp_port": self.tcp_port,
            "text": trimmed,
            "sent_at_ms": now_millis(),
        });
        let mut line = serde_json::to_string(&pkt)
            .map_err(|_| (WhooshErrorCode::Dsk500IoFailure, "序列化剪贴板失败".into()))?;
        line.push('\n');

        if let Some(tx) = self.usb_tx_channels.get(&peer.peer_id) {
            if !tx.is_closed() && tx.send(line.clone()).is_ok() {
                return Ok(peer.display_name);
            }
        }

        let addr = parse_host_port(&peer.ip_addr, peer.tcp_port).ok_or((
            WhooshErrorCode::Hw404DeviceNotFound,
            format!("目标设备 {} 端口不可达", peer.display_name),
        ))?;
        let stream = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr))
            .await
            .map_err(|_| (WhooshErrorCode::Trn408IceTimeout, "连接对端超时".into()))?
            .map_err(|_| (WhooshErrorCode::Hw404DeviceNotFound, "无法连接对端".into()))?;
        let (r, mut w) = stream.into_split();
        tokio::time::timeout(Duration::from_secs(4), w.write_all(line.as_bytes()))
            .await
            .map_err(|_| (WhooshErrorCode::Trn408IceTimeout, "发送剪贴板写入超时".into()))?
            .map_err(|_| (WhooshErrorCode::Trn408IceTimeout, "发送剪贴板写入失败".into()))?;
        tokio::time::timeout(Duration::from_secs(4), w.flush())
            .await
            .map_err(|_| (WhooshErrorCode::Trn408IceTimeout, "发送剪贴板刷新超时".into()))?
            .map_err(|_| (WhooshErrorCode::Trn408IceTimeout, "发送剪贴板刷新失败".into()))?;

        let mut reader = BufReader::new(r);
        let mut ack_line = String::new();
        let ack_ok = tokio::time::timeout(Duration::from_secs(4), reader.read_line(&mut ack_line))
            .await
            .map(|res| matches!(res, Ok(n) if n > 0))
            .unwrap_or(false);
        if !ack_ok {
            return Err((
                WhooshErrorCode::Trn408IceTimeout,
                "等待对端剪贴板接收确认超时".into(),
            ));
        }
        Ok(peer.display_name)
    }

    pub async fn send_paths_to_peer(
        self: &Arc<Self>,
        target_peer_id: &str,
        file_paths: Vec<std::path::PathBuf>,
    ) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
        let mut send_paths: Vec<std::path::PathBuf> = Vec::new();
        let mut cleanup_dirs: Vec<std::path::PathBuf> = Vec::new();
        for p in file_paths {
            if p.is_file() {
                send_paths.push(p);
            } else if p.is_dir() {
                if let Some((zip_path, temp_dir)) = temp_zip_directory_for_drag(&p) {
                    send_paths.push(zip_path);
                    cleanup_dirs.push(temp_dir);
                }
            }
        }
        if send_paths.is_empty() {
            return Ok(Vec::new());
        }
        let peer = match self.verify_peer_online_for_send(target_peer_id).await {
            Ok(p) => p,
            Err(e) => {
                for d in cleanup_dirs {
                    let _ = std::fs::remove_dir_all(d);
                }
                return Err(e);
            }
        };
        let target_addr = match parse_host_port(&peer.ip_addr, peer.tcp_port) {
            Some(a) => a,
            None => {
                for d in cleanup_dirs {
                    let _ = std::fs::remove_dir_all(d);
                }
                return Err(WhooshErrorCode::Trn408IceTimeout);
            }
        };

        let res = self
            .send_file_paths_with_flags(
                target_addr,
                &peer.peer_id,
                &peer.display_name,
                format!("tx_{}", Uuid::new_v4().simple()),
                send_paths,
                false,
                false,
            )
            .await;
        for d in cleanup_dirs {
            let _ = std::fs::remove_dir_all(d);
        }
        res
    }

    pub async fn send_kvm_drag_files_to_peer(
        self: &Arc<Self>,
        peer_id: &str,
        file_paths: Vec<std::path::PathBuf>,
    ) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
        let mut send_paths: Vec<std::path::PathBuf> = Vec::new();
        let mut cleanup_dirs: Vec<std::path::PathBuf> = Vec::new();
        for p in file_paths {
            if p.is_file() {
                send_paths.push(p);
            } else if p.is_dir() {
                if let Some((zip_path, temp_dir)) = temp_zip_directory_for_drag(&p) {
                    send_paths.push(zip_path);
                    cleanup_dirs.push(temp_dir);
                }
            }
        }
        if send_paths.is_empty() {
            return Ok(Vec::new());
        }
        let _ = self.verify_peer_online_for_send(peer_id).await;
        let (target_addr, peer_name) = self
            .live_peers
            .get(peer_id)
            .and_then(|e| {
                let addr = parse_host_port(&e.device.ip_addr, e.device.tcp_port)?;
                Some((addr, e.device.display_name.clone()))
            })
            .or_else(|| {
                self.kvm_session.lock().ok().and_then(|g| {
                    g.as_ref()
                        .filter(|s| s.peer_id == peer_id)
                        .and_then(|s| {
                            let addr = parse_host_port(&s.peer_ip, s.peer_tcp_port)?;
                            Some((addr, s.peer_name.clone()))
                        })
                })
            })
            .ok_or(WhooshErrorCode::Hw404DeviceNotFound)?;

        let res = self
            .send_file_paths_with_flags(
                target_addr,
                peer_id,
                &peer_name,
                format!("kvmdrag_{}", Uuid::new_v4().simple()),
                send_paths,
                false,
                true,
            )
            .await;
        for d in cleanup_dirs {
            let _ = std::fs::remove_dir_all(d);
        }
        res
    }

    async fn wait_for_transfer_decision(
        &self,
        offer_id: &str,
        reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    ) -> Result<TransferDecisionPacket, WhooshErrorCode> {
        let mut dec_line = String::new();
        let deadline = tokio::time::sleep(Duration::from_secs(30));
        tokio::pin!(deadline);
        let read_fut = reader.read_line(&mut dec_line);
        tokio::pin!(read_fut);
        loop {
            if self.aborted_transfers.remove(offer_id).is_some() {
                self.active_transfer.remove(offer_id);
                return Err(WhooshErrorCode::Dsk500IoFailure);
            }
            tokio::select! {
                res = &mut read_fut => {
                    if !matches!(res, Ok(n) if n > 0) {
                        self.active_transfer.remove(offer_id);
                        return Err(WhooshErrorCode::Trn408IceTimeout);
                    }
                    break;
                }
                _ = &mut deadline => {
                    self.active_transfer.remove(offer_id);
                    return Err(WhooshErrorCode::Trn408IceTimeout);
                }
                _ = tokio::time::sleep(Duration::from_millis(150)) => {}
            }
        }
        serde_json::from_str::<TransferDecisionPacket>(&dec_line).map_err(|_| {
            self.active_transfer.remove(offer_id);
            WhooshErrorCode::Trn408IceTimeout
        })
    }

    pub async fn send_file_paths_with_flags(
        &self,
        target_addr: SocketAddr,
        target_peer_id: &str,
        target_peer_name: &str,
        offer_id: String,
        file_paths: Vec<std::path::PathBuf>,
        chat_attachment: bool,
        kvm_drag_drop: bool,
    ) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
        if file_paths.is_empty() {
            return Ok(Vec::new());
        }
        let identity = self.store.get_identity()?;
        let prefs = self.store.get_prefs()?;

        struct FileMetaEntry {
            path: std::path::PathBuf,
            item_id: u32,
            file_name: String,
            size_bytes: u64,
        }
        let mut entries = Vec::with_capacity(file_paths.len());
        let mut items = Vec::with_capacity(file_paths.len());
        let mut total_bytes: u64 = 0;
        for (idx, path) in file_paths.into_iter().enumerate() {
            let meta = tokio::fs::metadata(&path)
                .await
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let size_bytes = meta.len();
            let file_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("transfer.bin")
                .to_string();
            let item_id = (idx + 1) as u32;
            total_bytes = total_bytes.saturating_add(size_bytes);
            items.push(TransferOfferFileItem {
                item_id,
                file_name: file_name.clone(),
                size_bytes,
                blake3_hex: None,
            });
            entries.push(FileMetaEntry {
                path,
                item_id,
                file_name,
                size_bytes,
            });
        }

        let offer = TransferOfferHeader {
            offer_id: offer_id.clone(),
            sender_peer_id: identity.peer_id,
            sender_name: prefs.device_name,
            sender_fingerprint: identity.fingerprint.clone(),
            session_nonce: Uuid::new_v4().simple().to_string(),
            files: items,
            cipher_suite: Some(if prefs.encrypt_file_transfer {
                CIPHER_CHACHA20_POLY1305.into()
            } else {
                CIPHER_NONE.into()
            }),
            sender_tcp_port: self.tcp_port,
            sender_device_type: Some("desktop".into()),
            chat_attachment,
            kvm_drag_drop,
        };

        let stream = match tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(target_addr)).await {
            Ok(Ok(s)) => s,
            _ => {
                self.set_peer_error(target_peer_id, "连接超时");
                return Err(WhooshErrorCode::Trn408IceTimeout);
            }
        };
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);

        let first_file_label = if entries.len() == 1 {
            entries[0].file_name.clone()
        } else {
            format!("{} 等 {} 项文件", entries[0].file_name, entries.len())
        };
        let started_at_ms = now_millis();
        self.active_transfer.insert(
            offer_id.clone(),
            TransferRecord {
                transfer_id: offer_id.clone(),
                peer_id: target_peer_id.to_string(),
                peer_name: target_peer_name.to_string(),
                direction: "send".into(),
                file_name: first_file_label.clone(),
                file_size_bytes: total_bytes,
                status: TransferStatus::Transferring,
                progress_pct: 0,
                speed_mbps: 0.0,
                speed_label: "等待对方确认…".into(),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: started_at_ms,
                received_bytes: 0,
            },
        );

        let mut offer_line = match serde_json::to_vec(&offer) {
            Ok(v) => v,
            Err(_) => {
                self.active_transfer.remove(&offer_id);
                return Err(WhooshErrorCode::Dsk500IoFailure);
            }
        };
        offer_line.push(b'\n');
        let hdr_res = tokio::time::timeout(Duration::from_secs(5), async {
            write_half.write_all(&offer_line).await?;
            write_half.flush().await
        })
        .await;
        if !matches!(hdr_res, Ok(Ok(()))) {
            self.active_transfer.remove(&offer_id);
            self.set_peer_error(target_peer_id, "发送超时");
            return Err(WhooshErrorCode::Trn408IceTimeout);
        }

        let decision = self.wait_for_transfer_decision(&offer_id, &mut reader).await?;
        if !decision.accepted {
            self.active_transfer.remove(&offer_id);
            if let Some(reason) = decision.reason.as_deref() {
                if reason.starts_with("encryption_mismatch") {
                    self.set_peer_error(target_peer_id, "加密设置不一致");
                    self.push_system_alert(if reason == "encryption_mismatch_sender_on_receiver_off" {
                        format!(
                            "发送失败：本机已开启「文件发送加密」，但接收方（{}）未开启加密，请双方统一设置",
                            target_peer_name
                        )
                    } else {
                        format!(
                            "发送失败：本机未开启「文件发送加密」，但接收方（{}）要求加密传输，请在设置中开启加密",
                            target_peer_name
                        )
                    });
                    return Err(WhooshErrorCode::Sec409EncryptionMismatch);
                }
            }
            let mut rejected = Vec::new();
            let multi = entries.len() > 1;
            for (idx, ent) in entries.iter().enumerate() {
                let rej = TransferRecord {
                    transfer_id: if multi {
                        format!("{offer_id}_{}", idx + 1)
                    } else {
                        offer_id.clone()
                    },
                    peer_id: target_peer_id.to_string(),
                    peer_name: target_peer_name.to_string(),
                    direction: "send".into(),
                    file_name: ent.file_name.clone(),
                    file_size_bytes: ent.size_bytes,
                    status: TransferStatus::Rejected,
                    progress_pct: 0,
                    speed_mbps: 0.0,
                    speed_label: "0.0 MB/s".into(),
                    saved_path: None,
                    blake3_hex: None,
                    created_at_ms: now_millis(),
                    received_bytes: 0,
                };
                self.store.add_transfer(&rej)?;
                rejected.push(rej);
            }
            return Ok(rejected);
        }

        let aead_key = if decision.cipher_suite.as_deref() == Some(CIPHER_CHACHA20_POLY1305) {
            decision
                .receiver_fingerprint
                .as_ref()
                .map(|rx_fp| {
                    derive_transfer_aead_key(&offer.session_nonce, &identity.fingerprint, rx_fp)
                })
        } else {
            None
        };
        let resume_map: HashMap<u32, u64> = decision.resume_offsets.into_iter().collect();

        let started = Instant::now();
        let stream_started_ms = now_millis();
        let mut total_sent: u64 = 0;
        let mut digests = Vec::with_capacity(entries.len());
        let mut buf = vec![0u8; CHUNK_SIZE_BYTES];
        for ent in &entries {
            if self.aborted_transfers.remove(&offer_id).is_some() {
                self.active_transfer.remove(&offer_id);
                return Err(WhooshErrorCode::Dsk500IoFailure);
            }
            let mut file = match tokio::fs::File::open(&ent.path).await {
                Ok(f) => f,
                Err(_) => {
                    self.active_transfer.remove(&offer_id);
                    return Err(WhooshErrorCode::Dsk500IoFailure);
                }
            };
            let start_offset = resume_map
                .get(&ent.item_id)
                .copied()
                .unwrap_or(0)
                .min(ent.size_bytes);
            if start_offset > 0 {
                if file.seek(SeekFrom::Start(start_offset)).await.is_err() {
                    self.active_transfer.remove(&offer_id);
                    return Err(WhooshErrorCode::Dsk500IoFailure);
                }
            }
            let mut offset = start_offset;
            let mut hasher = blake3::Hasher::new();
            loop {
                if self.aborted_transfers.remove(&offer_id).is_some() {
                    self.active_transfer.remove(&offer_id);
                    return Err(WhooshErrorCode::Dsk500IoFailure);
                }
                let n = match file.read(&mut buf).await {
                    Ok(n) => n,
                    Err(_) => {
                        self.active_transfer.remove(&offer_id);
                        return Err(WhooshErrorCode::Dsk500IoFailure);
                    }
                };
                if n == 0 {
                    break;
                }
                let chunk = &buf[..n];
                hasher.update(chunk);
                let hdr = FileChunkHeader {
                    reserved: [0, 0, 0, 1],
                    item_id: ent.item_id,
                    offset,
                };
                let frame = if let Some(ref key) = aead_key {
                    let Ok(sealed) = seal_chunk_payload(key, ent.item_id, offset, chunk) else {
                        self.active_transfer.remove(&offer_id);
                        return Err(WhooshErrorCode::Dsk500IoFailure);
                    };
                    hdr.encode_frame(&sealed)
                } else {
                    hdr.encode_frame(chunk)
                };
                let len_prefix = (frame.len() as u32).to_be_bytes();
                let write_res = tokio::time::timeout(Duration::from_secs(15), async {
                    write_half.write_all(&len_prefix).await?;
                    write_half.write_all(&frame).await
                })
                .await;
                if !matches!(write_res, Ok(Ok(()))) {
                    self.active_transfer.remove(&offer_id);
                    return Err(WhooshErrorCode::Dsk500IoFailure);
                }
                offset += n as u64;
                total_sent += n as u64;

                let secs = started.elapsed().as_secs_f64().max(0.001);
                let mbps = (total_sent as f64 / (1024.0 * 1024.0)) / secs;
                let pct = if total_bytes > 0 {
                    ((total_sent * 100) / total_bytes).min(100) as u8
                } else {
                    100
                };
                self.active_transfer.insert(
                    offer_id.clone(),
                    TransferRecord {
                        transfer_id: offer_id.clone(),
                        peer_id: target_peer_id.to_string(),
                        peer_name: target_peer_name.to_string(),
                        direction: "send".into(),
                        file_name: ent.file_name.clone(),
                        file_size_bytes: total_bytes,
                        status: TransferStatus::Transferring,
                        progress_pct: pct,
                        speed_mbps: mbps,
                        speed_label: format_speed_label(mbps),
                        saved_path: None,
                        blake3_hex: None,
                        created_at_ms: stream_started_ms,
                        received_bytes: total_sent,
                    },
                );
            }
            digests.push(hasher.finalize().to_hex().to_string());
        }

        let eof_res = tokio::time::timeout(Duration::from_secs(15), async {
            write_half.write_all(&0u32.to_be_bytes()).await?;
            write_half.flush().await
        })
        .await;
        if !matches!(eof_res, Ok(Ok(()))) {
            self.active_transfer.remove(&offer_id);
            return Err(WhooshErrorCode::Dsk500IoFailure);
        }

        let mut ack_line = String::new();
        let _ = tokio::time::timeout(Duration::from_secs(15), reader.read_line(&mut ack_line)).await;
        let complete = serde_json::from_str::<TransferCompletePacket>(&ack_line).ok();
        self.active_transfer.remove(&offer_id);

        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        let speed_mbps = (total_sent as f64 / (1024.0 * 1024.0)) / elapsed;
        self.update_peak_speed(speed_mbps);

        let verified = complete.as_ref().map(|c| c.verified).unwrap_or(true);
        if verified {
            self.clear_peer_error(target_peer_id);
        }
        let multi = entries.len() > 1;
        let mut out = Vec::with_capacity(entries.len());
        for (idx, (ent, digest_hex)) in entries.iter().zip(digests.iter()).enumerate() {
            let rec = TransferRecord {
                transfer_id: if multi {
                    format!("{offer_id}_{}", idx + 1)
                } else {
                    offer_id.clone()
                },
                peer_id: target_peer_id.to_string(),
                peer_name: target_peer_name.to_string(),
                direction: "send".into(),
                file_name: ent.file_name.clone(),
                file_size_bytes: ent.size_bytes,
                status: if verified {
                    TransferStatus::Completed
                } else {
                    TransferStatus::Failed
                },
                progress_pct: 100,
                speed_mbps,
                speed_label: format_speed_label(speed_mbps),
                saved_path: None,
                blake3_hex: Some(digest_hex.clone()),
                created_at_ms: now_millis(),
                received_bytes: ent.size_bytes,
            };
            self.store.add_transfer(&rec)?;
            out.push(rec);
        }
        Ok(out)
    }

    pub async fn start_lan_stream_offer(
        &self,
        target_peer_id: &str,
        files_meta: Vec<(String, u64)>,
        chat_attachment: bool,
    ) -> Result<LanStreamStartOutcome, WhooshErrorCode> {
        if files_meta.is_empty() {
            return Err(WhooshErrorCode::Sig400InvalidRoomFormat);
        }
        let peer = self.verify_peer_online_for_send(target_peer_id).await?;
        let target_addr: SocketAddr =
            parse_host_port(&peer.ip_addr, peer.tcp_port).ok_or(WhooshErrorCode::Trn408IceTimeout)?;

        let identity = self.store.get_identity()?;
        let prefs = self.store.get_prefs()?;
        let offer_id = format!("tx_{}", Uuid::new_v4().simple());

        let mut items = Vec::with_capacity(files_meta.len());
        let mut state_items = Vec::with_capacity(files_meta.len());
        let mut total_bytes: u64 = 0;
        for (idx, (fname, size_bytes)) in files_meta.into_iter().enumerate() {
            let item_id = (idx + 1) as u32;
            total_bytes = total_bytes.saturating_add(size_bytes);
            items.push(TransferOfferFileItem {
                item_id,
                file_name: fname.clone(),
                size_bytes,
                blake3_hex: None,
            });
            state_items.push(LanStreamSendItemState {
                item_id,
                file_name: fname,
                size_bytes,
                offset: 0,
                hasher: blake3::Hasher::new(),
            });
        }

        let offer = TransferOfferHeader {
            offer_id: offer_id.clone(),
            sender_peer_id: identity.peer_id,
            sender_name: prefs.device_name,
            sender_fingerprint: identity.fingerprint.clone(),
            session_nonce: Uuid::new_v4().simple().to_string(),
            files: items,
            cipher_suite: Some(if prefs.encrypt_file_transfer {
                CIPHER_CHACHA20_POLY1305.into()
            } else {
                CIPHER_NONE.into()
            }),
            sender_tcp_port: self.tcp_port,
            sender_device_type: Some("desktop".into()),
            chat_attachment,
            kvm_drag_drop: false,
        };

        let stream = match tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(target_addr)).await {
            Ok(Ok(s)) => s,
            _ => {
                self.set_peer_error(&peer.peer_id, "连接超时");
                return Err(WhooshErrorCode::Trn408IceTimeout);
            }
        };
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);

        let first_summary = if state_items.len() == 1 {
            state_items[0].file_name.clone()
        } else {
            format!("{} 等 {} 项文件", state_items[0].file_name, state_items.len())
        };
        let started_at_ms = now_millis();
        self.active_transfer.insert(
            offer_id.clone(),
            TransferRecord {
                transfer_id: offer_id.clone(),
                peer_id: peer.peer_id.clone(),
                peer_name: peer.display_name.clone(),
                direction: "send".into(),
                file_name: first_summary.clone(),
                file_size_bytes: total_bytes,
                status: TransferStatus::Transferring,
                progress_pct: 0,
                speed_mbps: 0.0,
                speed_label: "等待对方确认…".into(),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: started_at_ms,
                received_bytes: 0,
            },
        );

        let mut offer_line = match serde_json::to_vec(&offer) {
            Ok(v) => v,
            Err(_) => {
                self.active_transfer.remove(&offer_id);
                return Err(WhooshErrorCode::Dsk500IoFailure);
            }
        };
        offer_line.push(b'\n');
        let hdr_res = tokio::time::timeout(Duration::from_secs(5), async {
            write_half.write_all(&offer_line).await?;
            write_half.flush().await
        })
        .await;
        if !matches!(hdr_res, Ok(Ok(()))) {
            self.active_transfer.remove(&offer_id);
            self.set_peer_error(&peer.peer_id, "发送超时");
            return Err(WhooshErrorCode::Trn408IceTimeout);
        }

        let decision = self.wait_for_transfer_decision(&offer_id, &mut reader).await?;
        if !decision.accepted {
            self.active_transfer.remove(&offer_id);
            if let Some(reason) = decision.reason.as_deref() {
                if reason.starts_with("encryption_mismatch") {
                    self.set_peer_error(&peer.peer_id, "加密设置不一致");
                    self.push_system_alert(if reason == "encryption_mismatch_sender_on_receiver_off" {
                        format!(
                            "发送失败：本机已开启「文件发送加密」，但接收方（{}）未开启加密，请双方统一设置",
                            peer.display_name
                        )
                    } else {
                        format!(
                            "发送失败：本机未开启「文件发送加密」，但接收方（{}）要求加密传输，请在设置中开启加密",
                            peer.display_name
                        )
                    });
                    return Err(WhooshErrorCode::Sec409EncryptionMismatch);
                }
            }
            let mut rejected = Vec::new();
            let multi = state_items.len() > 1;
            for (idx, it) in state_items.iter().enumerate() {
                let rej = TransferRecord {
                    transfer_id: if multi {
                        format!("{offer_id}_{}", idx + 1)
                    } else {
                        offer_id.clone()
                    },
                    peer_id: peer.peer_id.clone(),
                    peer_name: peer.display_name.clone(),
                    direction: "send".into(),
                    file_name: it.file_name.clone(),
                    file_size_bytes: it.size_bytes,
                    status: TransferStatus::Rejected,
                    progress_pct: 0,
                    speed_mbps: 0.0,
                    speed_label: "0.0 MB/s".into(),
                    saved_path: None,
                    blake3_hex: None,
                    created_at_ms: now_millis(),
                    received_bytes: 0,
                };
                self.store.add_transfer(&rej)?;
                rejected.push(rej);
            }
            return Ok(LanStreamStartOutcome::Rejected(rejected));
        }

        let aead_key = if decision.cipher_suite.as_deref() == Some(CIPHER_CHACHA20_POLY1305) {
            decision
                .receiver_fingerprint
                .as_ref()
                .map(|rx_fp| {
                    derive_transfer_aead_key(&offer.session_nonce, &identity.fingerprint, rx_fp)
                })
        } else {
            None
        };
        let resume_offsets = decision.resume_offsets.clone();
        let mut initial_sent = 0u64;
        for (rid, roff) in &resume_offsets {
            if let Some(it) = state_items.iter_mut().find(|x| x.item_id == *rid) {
                it.offset = (*roff).min(it.size_bytes);
                initial_sent += it.offset;
            }
        }
        let initial_pct = if total_bytes > 0 {
            ((initial_sent * 100) / total_bytes).min(100) as u8
        } else {
            0
        };
        self.active_transfer.insert(
            offer_id.clone(),
            TransferRecord {
                transfer_id: offer_id.clone(),
                peer_id: peer.peer_id.clone(),
                peer_name: peer.display_name.clone(),
                direction: "send".into(),
                file_name: first_summary,
                file_size_bytes: total_bytes,
                status: TransferStatus::Transferring,
                progress_pct: initial_pct,
                speed_mbps: 0.0,
                speed_label: "0.0 MB/s".into(),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: started_at_ms,
                received_bytes: initial_sent,
            },
        );

        let stream_state = Arc::new(tokio::sync::Mutex::new(ActiveLanSendStream {
            offer_id: offer_id.clone(),
            target_peer_id: peer.peer_id,
            target_peer_name: peer.display_name,
            files: state_items,
            aead_key,
            reader,
            write_half,
            started: Instant::now(),
            started_at_ms,
            total_bytes,
            total_sent: initial_sent,
        }));
        self.active_send_streams
            .insert(offer_id.clone(), stream_state);
        Ok(LanStreamStartOutcome::Accepted {
            offer_id,
            resume_offsets,
        })
    }

    pub async fn write_lan_stream_chunk(
        &self,
        offer_id: &str,
        item_id: u32,
        chunk_bytes: &[u8],
    ) -> Result<u64, WhooshErrorCode> {
        if self.aborted_transfers.remove(offer_id).is_some() {
            self.active_send_streams.remove(offer_id);
            self.active_transfer.remove(offer_id);
            return Err(WhooshErrorCode::Dsk500IoFailure);
        }
        let stream_arc = self
            .active_send_streams
            .get(offer_id)
            .map(|e| e.value().clone())
            .ok_or(WhooshErrorCode::Hw404DeviceNotFound)?;
        let mut st = stream_arc.lock().await;
        let aead_key = st.aead_key;
        let idx = st
            .files
            .iter()
            .position(|f| f.item_id == item_id)
            .ok_or(WhooshErrorCode::Sig400InvalidRoomFormat)?;
        let file_name = st.files[idx].file_name.clone();
        let peer_id = st.target_peer_id.clone();
        let peer_name = st.target_peer_name.clone();
        let total_bytes = st.total_bytes;

        for sub in chunk_bytes.chunks(CHUNK_SIZE_BYTES) {
            if self.aborted_transfers.remove(offer_id).is_some() {
                drop(st);
                self.active_send_streams.remove(offer_id);
                self.active_transfer.remove(offer_id);
                return Err(WhooshErrorCode::Dsk500IoFailure);
            }
            let offset = st.files[idx].offset;
            st.files[idx].hasher.update(sub);
            let hdr = FileChunkHeader {
                reserved: [0, 0, 0, 1],
                item_id,
                offset,
            };
            let frame = if let Some(ref key) = aead_key {
                let Ok(sealed) = seal_chunk_payload(key, item_id, offset, sub) else {
                    drop(st);
                    self.active_send_streams.remove(offer_id);
                    self.active_transfer.remove(offer_id);
                    return Err(WhooshErrorCode::Dsk500IoFailure);
                };
                hdr.encode_frame(&sealed)
            } else {
                hdr.encode_frame(sub)
            };
            let len_prefix = (frame.len() as u32).to_be_bytes();
            let write_res = tokio::time::timeout(Duration::from_secs(15), async {
                st.write_half.write_all(&len_prefix).await?;
                st.write_half.write_all(&frame).await
            })
            .await;
            if !matches!(write_res, Ok(Ok(()))) {
                drop(st);
                self.active_send_streams.remove(offer_id);
                self.active_transfer.remove(offer_id);
                return Err(WhooshErrorCode::Dsk500IoFailure);
            }
            st.files[idx].offset += sub.len() as u64;
            st.total_sent += sub.len() as u64;
        }

        let secs = st.started.elapsed().as_secs_f64().max(0.001);
        let total_sent = st.total_sent;
        let mbps = (total_sent as f64 / (1024.0 * 1024.0)) / secs;
        let pct = if total_bytes > 0 {
            ((total_sent * 100) / total_bytes).min(100) as u8
        } else {
            100
        };
        self.active_transfer.insert(
            offer_id.to_string(),
            TransferRecord {
                transfer_id: offer_id.to_string(),
                peer_id,
                peer_name,
                direction: "send".into(),
                file_name,
                file_size_bytes: total_bytes,
                status: TransferStatus::Transferring,
                progress_pct: pct,
                speed_mbps: mbps,
                speed_label: format_speed_label(mbps),
                saved_path: None,
                blake3_hex: None,
                created_at_ms: st.started_at_ms,
                received_bytes: total_sent,
            },
        );
        Ok(total_sent)
    }

    pub async fn finish_lan_stream_offer(
        &self,
        offer_id: &str,
    ) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
        if self.aborted_transfers.remove(offer_id).is_some() {
            self.active_send_streams.remove(offer_id);
            self.active_transfer.remove(offer_id);
            return Err(WhooshErrorCode::Dsk500IoFailure);
        }
        let (_, stream_arc) = self
            .active_send_streams
            .remove(offer_id)
            .ok_or(WhooshErrorCode::Hw404DeviceNotFound)?;
        let mut st = stream_arc.lock().await;
        let eof_res = tokio::time::timeout(Duration::from_secs(15), async {
            st.write_half.write_all(&0u32.to_be_bytes()).await?;
            st.write_half.flush().await
        })
        .await;
        if !matches!(eof_res, Ok(Ok(()))) {
            self.active_transfer.remove(offer_id);
            return Err(WhooshErrorCode::Dsk500IoFailure);
        }

        let mut ack_line = String::new();
        let _ = tokio::time::timeout(Duration::from_secs(15), st.reader.read_line(&mut ack_line))
            .await;
        let complete = serde_json::from_str::<TransferCompletePacket>(&ack_line).ok();
        self.active_transfer.remove(offer_id);

        let elapsed = st.started.elapsed().as_secs_f64().max(0.001);
        let speed_mbps = (st.total_sent as f64 / (1024.0 * 1024.0)) / elapsed;
        self.update_peak_speed(speed_mbps);

        let verified = complete.as_ref().map(|c| c.verified).unwrap_or(true);
        if verified {
            self.clear_peer_error(&st.target_peer_id);
        }
        let multi = st.files.len() > 1;
        let mut out = Vec::with_capacity(st.files.len());
        for (idx, it) in st.files.iter().enumerate() {
            let digest_hex = it.hasher.clone().finalize().to_hex().to_string();
            let rec = TransferRecord {
                transfer_id: if multi {
                    format!("{offer_id}_{}", idx + 1)
                } else {
                    offer_id.to_string()
                },
                peer_id: st.target_peer_id.clone(),
                peer_name: st.target_peer_name.clone(),
                direction: "send".into(),
                file_name: it.file_name.clone(),
                file_size_bytes: it.size_bytes,
                status: if verified {
                    TransferStatus::Completed
                } else {
                    TransferStatus::Failed
                },
                progress_pct: 100,
                speed_mbps,
                speed_label: format_speed_label(speed_mbps),
                saved_path: None,
                blake3_hex: Some(digest_hex),
                created_at_ms: now_millis(),
                received_bytes: it.size_bytes,
            };
            self.store.add_transfer(&rec)?;
            out.push(rec);
        }
        Ok(out)
    }

    pub fn abort_lan_stream_offer(&self, offer_id: &str) {
        if offer_id.is_empty()
            || offer_id == "*"
            || offer_id.starts_with("tx_pending_")
            || offer_id.starts_with("drop_tx_")
        {
            let active_ids: Vec<String> = self
                .active_transfer
                .iter()
                .map(|e| e.key().clone())
                .chain(self.active_send_streams.iter().map(|e| e.key().clone()))
                .collect();
            for id in active_ids {
                self.aborted_transfers.insert(id.clone());
                self.active_send_streams.remove(&id);
                self.active_transfer.remove(&id);
                if let Some((_, pending)) = self.pending_offers.remove(&id) {
                    let _ = pending.responder.send((false, false));
                }
            }
            return;
        }
        self.aborted_transfers.insert(offer_id.to_string());
        self.active_send_streams.remove(offer_id);
        self.active_transfer.remove(offer_id);
        if let Some((_, pending)) = self.pending_offers.remove(offer_id) {
            let _ = pending.responder.send((false, false));
        }
    }

    pub async fn send_batch_bytes_with_offer_id_ext(
        &self,
        target_addr: SocketAddr,
        target_peer_id: &str,
        target_peer_name: &str,
        offer_id: String,
        files: Vec<(String, Vec<u8>)>,
        chat_attachment: bool,
    ) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
        self.send_batch_bytes_with_offer_id_flags(
            target_addr,
            target_peer_id,
            target_peer_name,
            offer_id,
            files,
            chat_attachment,
            false,
        )
        .await
    }

    pub async fn send_batch_bytes_with_offer_id_flags(
        &self,
        target_addr: SocketAddr,
        target_peer_id: &str,
        target_peer_name: &str,
        offer_id: String,
        files: Vec<(String, Vec<u8>)>,
        chat_attachment: bool,
        kvm_drag_drop: bool,
    ) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let identity = self.store.get_identity()?;
        let prefs = self.store.get_prefs()?;

        let mut items = Vec::with_capacity(files.len());
        let mut digests = Vec::with_capacity(files.len());
        for (idx, (fname, data)) in files.iter().enumerate() {
            let digest_hex = blake3::hash(data).to_hex().to_string();
            digests.push(digest_hex.clone());
            items.push(TransferOfferFileItem {
                item_id: (idx + 1) as u32,
                file_name: fname.clone(),
                size_bytes: data.len() as u64,
                blake3_hex: Some(digest_hex),
            });
        }

        let offer = TransferOfferHeader {
            offer_id: offer_id.clone(),
            sender_peer_id: identity.peer_id,
            sender_name: prefs.device_name,
            sender_fingerprint: identity.fingerprint.clone(),
            session_nonce: Uuid::new_v4().simple().to_string(),
            files: items,
            cipher_suite: Some(if prefs.encrypt_file_transfer {
                CIPHER_CHACHA20_POLY1305.into()
            } else {
                CIPHER_NONE.into()
            }),
            sender_tcp_port: self.tcp_port,
            sender_device_type: Some("desktop".into()),
            chat_attachment,
            kvm_drag_drop,
        };

        let stream = match tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(target_addr)).await {
            Ok(Ok(s)) => s,
            _ => {
                self.set_peer_error(target_peer_id, "连接超时");
                return Err(WhooshErrorCode::Trn408IceTimeout);
            }
        };
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);

        let mut offer_line = serde_json::to_vec(&offer).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        offer_line.push(b'\n');
        write_half
            .write_all(&offer_line)
            .await
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        write_half
            .flush()
            .await
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;

        let mut dec_line = String::new();
        reader
            .read_line(&mut dec_line)
            .await
            .map_err(|_| WhooshErrorCode::Trn408IceTimeout)?;
        let decision: TransferDecisionPacket =
            serde_json::from_str(&dec_line).map_err(|_| WhooshErrorCode::Trn408IceTimeout)?;
        if !decision.accepted {
            if let Some(reason) = decision.reason.as_deref() {
                if reason.starts_with("encryption_mismatch") {
                    self.set_peer_error(target_peer_id, "加密设置不一致");
                    self.push_system_alert(if reason == "encryption_mismatch_sender_on_receiver_off" {
                        format!(
                            "发送失败：本机已开启「文件发送加密」，但接收方（{}）未开启加密，请双方统一设置",
                            target_peer_name
                        )
                    } else {
                        format!(
                            "发送失败：本机未开启「文件发送加密」，但接收方（{}）要求加密传输，请在设置中开启加密",
                            target_peer_name
                        )
                    });
                    return Err(WhooshErrorCode::Sec409EncryptionMismatch);
                }
            }
            let mut rejected = Vec::new();
            let multi = files.len() > 1;
            for (idx, ((fname, data), digest_hex)) in files.iter().zip(digests.iter()).enumerate() {
                let rej = TransferRecord {
                    transfer_id: if multi {
                        format!("{offer_id}_{}", idx + 1)
                    } else {
                        offer_id.clone()
                    },
                    peer_id: target_peer_id.to_string(),
                    peer_name: target_peer_name.to_string(),
                    direction: "send".into(),
                    file_name: fname.clone(),
                    file_size_bytes: data.len() as u64,
                    status: TransferStatus::Rejected,
                    progress_pct: 0,
                    speed_mbps: 0.0,
                    speed_label: "0.0 MB/s".into(),
                    saved_path: None,
                    blake3_hex: Some(digest_hex.clone()),
                    created_at_ms: now_millis(),
                    received_bytes: 0,
                };
                self.store.add_transfer(&rej)?;
                rejected.push(rej);
            }
            return Ok(rejected);
        }

        let aead_key = if decision.cipher_suite.as_deref() == Some(CIPHER_CHACHA20_POLY1305) {
            decision
                .receiver_fingerprint
                .as_ref()
                .map(|rx_fp| {
                    derive_transfer_aead_key(&offer.session_nonce, &identity.fingerprint, rx_fp)
                })
        } else {
            None
        };
        let resume_map: HashMap<u32, u64> = decision.resume_offsets.into_iter().collect();

        let started = Instant::now();
        let mut total_sent: u64 = 0;
        for (idx, (_, data)) in files.iter().enumerate() {
            let item_id = (idx + 1) as u32;
            let start_offset = resume_map
                .get(&item_id)
                .copied()
                .unwrap_or(0)
                .min(data.len() as u64);
            let mut offset = start_offset;
            for chunk in data[start_offset as usize..].chunks(CHUNK_SIZE_BYTES) {
                let hdr = FileChunkHeader {
                    reserved: [0, 0, 0, 1],
                    item_id,
                    offset,
                };
                let frame = if let Some(ref key) = aead_key {
                    let sealed = seal_chunk_payload(key, item_id, offset, chunk)
                        .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
                    hdr.encode_frame(&sealed)
                } else {
                    hdr.encode_frame(chunk)
                };
                let len_prefix = (frame.len() as u32).to_be_bytes();
                write_half
                    .write_all(&len_prefix)
                    .await
                    .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
                write_half
                    .write_all(&frame)
                    .await
                    .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
                offset += chunk.len() as u64;
                total_sent += chunk.len() as u64;
            }
        }
        // EOF sentinel (frame_len = 0)
        write_half
            .write_all(&0u32.to_be_bytes())
            .await
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        write_half
            .flush()
            .await
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;

        let mut ack_line = String::new();
        let _ = reader.read_line(&mut ack_line).await;
        let complete = serde_json::from_str::<TransferCompletePacket>(&ack_line).ok();

        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        let speed_mbps = (total_sent as f64 / (1024.0 * 1024.0)) / elapsed;
        self.update_peak_speed(speed_mbps);

        let verified = complete.as_ref().map(|c| c.verified).unwrap_or(true);
        if verified {
            self.clear_peer_error(target_peer_id);
        }
        let multi = files.len() > 1;
        let mut out = Vec::with_capacity(files.len());
        for (idx, ((fname, data), digest_hex)) in files.iter().zip(digests.iter()).enumerate() {
            let rec = TransferRecord {
                transfer_id: if multi {
                    format!("{offer_id}_{}", idx + 1)
                } else {
                    offer_id.clone()
                },
                peer_id: target_peer_id.to_string(),
                peer_name: target_peer_name.to_string(),
                direction: "send".into(),
                file_name: fname.clone(),
                file_size_bytes: data.len() as u64,
                status: if verified {
                    TransferStatus::Completed
                } else {
                    TransferStatus::Failed
                },
                progress_pct: 100,
                speed_mbps,
                speed_label: format_speed_label(speed_mbps),
                saved_path: None,
                blake3_hex: Some(digest_hex.clone()),
                created_at_ms: now_millis(),
                received_bytes: data.len() as u64,
            };
            self.store.add_transfer(&rec)?;
            out.push(rec);
        }
        Ok(out)
    }
}
