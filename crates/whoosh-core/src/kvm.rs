use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use uuid::Uuid;
use whoosh_protocol::WhooshErrorCode;

use crate::lan_p2p::WhooshCoreNode;
use crate::store::now_millis;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvmPeerProbe {
    pub peer_id: String,
    pub display_name: String,
    pub remark: String,
    pub device_type: String,
    pub ip_addr: String,
    pub tcp_port: u16,
    pub transport: String,
    pub kvm_service_enabled: bool,
    pub kvm_udp_port: u16,
    pub screen_width: i32,
    pub screen_height: i32,
    pub latency_ms: Option<u32>,
    pub reachable: bool,
    pub probed_at_ms: i64,
    #[serde(default)]
    pub kvm_trusted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvmSessionOffer {
    pub session_id: String,
    pub controller_peer_id: String,
    pub controller_name: String,
    pub controller_ip: String,
    pub controller_tcp_port: u16,
    pub controller_udp_port: u16,
    pub target_peer_id: String,
    pub target_name: String,
    pub placement: String,
    pub screens: Vec<serde_json::Value>,
    pub clipboard_sync: bool,
    pub edge_debounce_ms: u32,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvmActiveSession {
    pub session_id: String,
    pub role: String,
    pub status: String,
    pub peer_id: String,
    pub peer_name: String,
    pub peer_ip: String,
    pub peer_tcp_port: u16,
    pub peer_udp_port: u16,
    pub placement: String,
    pub screens: Vec<serde_json::Value>,
    pub clipboard_sync: bool,
    pub edge_debounce_ms: u32,
    pub latency_ms: Option<u32>,
    pub started_at_ms: i64,
    pub last_error: Option<String>,
}

/// Returns true for desktop/laptop device types eligible for cross-screen KVM.
pub fn is_kvm_eligible_device_type(device_type: &str) -> bool {
    let lower = device_type.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "mobile" | "phone" | "ios" | "android" | "iphone" | "ipad" | "tablet"
    ) {
        return false;
    }
    true
}

async fn send_tcp_json_line(
    addr: SocketAddr,
    payload: &serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value, String> {
    let stream = tokio::time::timeout(timeout, TcpStream::connect(addr))
        .await
        .map_err(|_| "连接超时".to_string())?
        .map_err(|e| format!("TCP 连接失败: {e}"))?;
    let (read_half, mut write_half) = stream.into_split();
    let mut bytes = serde_json::to_vec(payload).map_err(|e| format!("序列化失败: {e}"))?;
    bytes.push(b'\n');
    tokio::time::timeout(timeout, write_half.write_all(&bytes))
        .await
        .map_err(|_| "发送超时".to_string())?
        .map_err(|e| format!("发送失败: {e}"))?;
    let _ = write_half.flush().await;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    tokio::time::timeout(timeout, reader.read_line(&mut line))
        .await
        .map_err(|_| "等待响应超时".to_string())?
        .map_err(|e| format!("读取响应失败: {e}"))?;
    if line.trim().is_empty() {
        return Err("空响应".to_string());
    }
    serde_json::from_str(&line).map_err(|e| format!("解析响应失败: {e}"))
}

impl WhooshCoreNode {
    pub fn list_kvm_trusted_peers(&self) -> Vec<String> {
        self.store
            .get_kv_json::<Vec<String>>("kvm_trusted_peers")
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn is_kvm_peer_trusted(&self, peer_id: &str) -> bool {
        !peer_id.is_empty() && self.list_kvm_trusted_peers().iter().any(|p| p == peer_id)
    }

    pub fn set_kvm_peer_trusted(&self, peer_id: &str, trusted: bool) -> Vec<String> {
        let mut list = self.list_kvm_trusted_peers();
        if trusted {
            if !peer_id.is_empty() && !list.iter().any(|p| p == peer_id) {
                list.push(peer_id.to_string());
            }
        } else {
            list.retain(|p| p != peer_id);
        }
        let _ = self.store.put_kv_json("kvm_trusted_peers", &list);
        if let Some(mut cached) = self.kvm_peer_probes.get_mut(peer_id) {
            cached.kvm_trusted = trusted;
        }
        list
    }

    fn local_display_label(&self) -> String {
        self.store
            .get_prefs()
            .map(|p| p.device_name)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(crate::identity::real_host_display_name)
    }

    pub async fn probe_kvm_peers(self: &Arc<Self>) -> Vec<KvmPeerProbe> {
        if let Ok(mut guard) = self.kvm_last_probe_at.lock() {
            *guard = Some(Instant::now());
        }

        let online_peers: Vec<_> = self
            .list_online_peers()
            .into_iter()
            .filter(|p| is_kvm_eligible_device_type(&p.device_type))
            .collect();

        let active_ids: std::collections::HashSet<String> =
            online_peers.iter().map(|p| p.peer_id.clone()).collect();
        let existing_keys: Vec<String> = self
            .kvm_peer_probes
            .iter()
            .map(|e| e.key().clone())
            .collect();
        for k in existing_keys {
            if !active_ids.contains(&k) {
                self.kvm_peer_probes.remove(&k);
            }
        }

        let mut handles = Vec::with_capacity(online_peers.len());
        for peer in online_peers {
            let node = self.clone();
            handles.push(tokio::spawn(async move {
                let transport_str = format!("{:?}", peer.transport);
                let prev = node.kvm_peer_probes.get(&peer.peer_id).map(|v| v.clone());
                let addr_opt: Option<SocketAddr> = if peer.tcp_port > 0 && !peer.ip_addr.is_empty()
                {
                    format!("{}:{}", peer.ip_addr, peer.tcp_port).parse().ok()
                } else {
                    None
                };

                let probe = match addr_opt {
                    Some(addr) => {
                        let started = Instant::now();
                        let req = serde_json::json!({ "packet_kind": "kvm_probe" });
                        match send_tcp_json_line(addr, &req, Duration::from_millis(800)).await {
                            Ok(reply) => {
                                let rtt = started.elapsed().as_millis().max(1) as u32;
                                let kvm_enabled = reply
                                    .get("kvm_service_enabled")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                let udp_port = reply
                                    .get("kvm_udp_port")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0) as u16;
                                let sw = reply
                                    .get("screen_width")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(2560) as i32;
                                let sh = reply
                                    .get("screen_height")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(1440) as i32;
                                let name = reply
                                    .get("display_name")
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.trim().is_empty())
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| peer.display_name.clone());
                                KvmPeerProbe {
                                    peer_id: peer.peer_id.clone(),
                                    display_name: name,
                                    remark: peer.remark.clone(),
                                    device_type: peer.device_type.clone(),
                                    ip_addr: peer.ip_addr.clone(),
                                    tcp_port: peer.tcp_port,
                                    transport: transport_str,
                                    kvm_service_enabled: kvm_enabled,
                                    kvm_udp_port: udp_port,
                                    screen_width: sw,
                                    screen_height: sh,
                                    latency_ms: Some(rtt),
                                    reachable: true,
                                    probed_at_ms: now_millis(),
                                    kvm_trusted: node.is_kvm_peer_trusted(&peer.peer_id),
                                }
                            }
                            Err(_) => KvmPeerProbe {
                                peer_id: peer.peer_id.clone(),
                                display_name: peer.display_name.clone(),
                                remark: peer.remark.clone(),
                                device_type: peer.device_type.clone(),
                                ip_addr: peer.ip_addr.clone(),
                                tcp_port: peer.tcp_port,
                                transport: transport_str,
                                kvm_service_enabled: prev
                                    .as_ref()
                                    .map(|p| p.kvm_service_enabled)
                                    .unwrap_or(false),
                                kvm_udp_port: prev.as_ref().map(|p| p.kvm_udp_port).unwrap_or(0),
                                screen_width: prev.as_ref().map(|p| p.screen_width).unwrap_or(2560),
                                screen_height: prev
                                    .as_ref()
                                    .map(|p| p.screen_height)
                                    .unwrap_or(1440),
                                latency_ms: None,
                                reachable: false,
                                probed_at_ms: now_millis(),
                                kvm_trusted: node.is_kvm_peer_trusted(&peer.peer_id),
                            },
                        }
                    }
                    None => KvmPeerProbe {
                        peer_id: peer.peer_id.clone(),
                        display_name: peer.display_name.clone(),
                        remark: peer.remark.clone(),
                        device_type: peer.device_type.clone(),
                        ip_addr: peer.ip_addr.clone(),
                        tcp_port: peer.tcp_port,
                        transport: transport_str,
                        kvm_service_enabled: false,
                        kvm_udp_port: 0,
                        screen_width: 2560,
                        screen_height: 1440,
                        latency_ms: None,
                        reachable: false,
                        probed_at_ms: now_millis(),
                        kvm_trusted: node.is_kvm_peer_trusted(&peer.peer_id),
                    },
                };
                node.kvm_peer_probes
                    .insert(peer.peer_id.clone(), probe.clone());
                probe
            }));
        }

        let mut out = Vec::with_capacity(handles.len());
        for h in handles {
            if let Ok(item) = h.await {
                out.push(item);
            }
        }
        sort_kvm_probes(&mut out);
        out
    }

    pub fn list_cached_kvm_peers(&self) -> Vec<KvmPeerProbe> {
        let mut out: Vec<KvmPeerProbe> = self
            .list_online_peers()
            .into_iter()
            .filter(|p| is_kvm_eligible_device_type(&p.device_type))
            .map(|peer| {
                if let Some(cached) = self.kvm_peer_probes.get(&peer.peer_id) {
                    let mut p = cached.value().clone();
                    p.remark = peer.remark.clone();
                    p.ip_addr = peer.ip_addr.clone();
                    p.tcp_port = peer.tcp_port;
                    p.kvm_trusted = self.is_kvm_peer_trusted(&peer.peer_id);
                    p
                } else {
                    let trusted = self.is_kvm_peer_trusted(&peer.peer_id);
                    KvmPeerProbe {
                        peer_id: peer.peer_id,
                        display_name: peer.display_name,
                        remark: peer.remark,
                        device_type: peer.device_type,
                        ip_addr: peer.ip_addr,
                        tcp_port: peer.tcp_port,
                        transport: format!("{:?}", peer.transport),
                        kvm_service_enabled: false,
                        kvm_udp_port: 0,
                        screen_width: 2560,
                        screen_height: 1440,
                        latency_ms: None,
                        reachable: false,
                        probed_at_ms: 0,
                        kvm_trusted: trusted,
                    }
                }
            })
            .collect();
        sort_kvm_probes(&mut out);
        out
    }

    pub async fn send_kvm_arrange_offer(
        self: &Arc<Self>,
        target_peer_id: &str,
        placement: String,
        screens: Vec<serde_json::Value>,
        clipboard_sync: bool,
        edge_debounce_ms: u32,
    ) -> Result<KvmActiveSession, (WhooshErrorCode, String)> {
        if !self.kvm_service_enabled.load(Ordering::Relaxed) {
            return Err((
                WhooshErrorCode::Kvm403PermissionRequired,
                "请先在本机开启跨屏服务".into(),
            ));
        }

        if let Ok(guard) = self.kvm_session.lock() {
            if let Some(existing) = guard.as_ref() {
                if matches!(existing.status.as_str(), "pending_outgoing" | "active") {
                    return Err((
                        WhooshErrorCode::Sig409RoomFull,
                        "当前已有跨屏会话或待确认请求，请先断开".into(),
                    ));
                }
            }
        }

        let peer = self
            .live_peers
            .get(target_peer_id)
            .map(|e| e.value().device.clone())
            .ok_or((
                WhooshErrorCode::Hw404DeviceNotFound,
                "目标设备当前不在线或已离线".into(),
            ))?;

        let target_addr: SocketAddr = format!("{}:{}", peer.ip_addr, peer.tcp_port)
            .parse()
            .map_err(|_| {
                (
                    WhooshErrorCode::Hw404DeviceNotFound,
                    "目标设备地址无效".into(),
                )
            })?;

        let own_id = self
            .store
            .get_identity()
            .map_err(|e| (e, "读取本机设备身份失败".into()))?;
        let own_name = self.local_display_label();
        let own_udp_port = self.kvm_udp_port.load(Ordering::Relaxed);
        let session_id = format!("kvm_{}", Uuid::new_v4().simple());
        let created_at_ms = now_millis();

        let packet = serde_json::json!({
            "packet_kind": "kvm_arrange_offer",
            "session_id": session_id,
            "controller_peer_id": own_id.peer_id,
            "controller_name": own_name,
            "controller_ip": "",
            "controller_tcp_port": self.tcp_port,
            "controller_udp_port": own_udp_port,
            "target_peer_id": peer.peer_id,
            "target_name": peer.display_name,
            "placement": placement,
            "screens": screens,
            "clipboard_sync": clipboard_sync,
            "edge_debounce_ms": edge_debounce_ms,
            "created_at_ms": created_at_ms,
        });

        let reply = send_tcp_json_line(target_addr, &packet, Duration::from_secs(3))
            .await
            .map_err(|e| (WhooshErrorCode::Hw404DeviceNotFound, format!("发送编排请求失败: {e}")))?;

        let ok = reply.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        if !ok {
            let msg = reply
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("对方拒绝或暂不可用")
                .to_string();
            return Err((WhooshErrorCode::Kvm403PermissionRequired, msg));
        }

        let auto_accepted = reply
            .get("accepted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || reply.get("status").and_then(|v| v.as_str()) == Some("auto_accepted");
        let controlled_udp_port = reply
            .get("controlled_udp_port")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u16;

        let probe_info = self.kvm_peer_probes.get(&peer.peer_id).map(|v| v.clone());
        let session = KvmActiveSession {
            session_id,
            role: "controller".into(),
            status: if auto_accepted {
                "active".into()
            } else {
                "pending_outgoing".into()
            },
            peer_id: peer.peer_id.clone(),
            peer_name: if peer.remark.trim().is_empty() {
                peer.display_name.clone()
            } else {
                peer.remark.clone()
            },
            peer_ip: peer.ip_addr.clone(),
            peer_tcp_port: peer.tcp_port,
            peer_udp_port: if controlled_udp_port > 0 {
                controlled_udp_port
            } else {
                probe_info.as_ref().map(|p| p.kvm_udp_port).unwrap_or(0)
            },
            placement,
            screens,
            clipboard_sync,
            edge_debounce_ms,
            latency_ms: probe_info.and_then(|p| p.latency_ms),
            started_at_ms: created_at_ms,
            last_error: None,
        };

        if let Ok(mut guard) = self.kvm_session.lock() {
            *guard = Some(session.clone());
        }
        self.kvm_last_local_cb_change
            .store(local_clipboard_change_count(), Ordering::SeqCst);
        self.kvm_last_remote_cb_change.store(-1, Ordering::SeqCst);
        Ok(session)
    }

    pub async fn respond_kvm_arrange_offer(
        self: &Arc<Self>,
        session_id: &str,
        accepted: bool,
        reason: Option<String>,
    ) -> Result<Option<KvmActiveSession>, (WhooshErrorCode, String)> {
        let offer = {
            let mut guard = self
                .kvm_pending_incoming
                .lock()
                .map_err(|_| (WhooshErrorCode::Dsk500IoFailure, "锁状态异常".into()))?;
            let matches = guard
                .as_ref()
                .map(|o| session_id.is_empty() || o.session_id == session_id)
                .unwrap_or(false);
            if !matches {
                return Err((
                    WhooshErrorCode::Hw404DeviceNotFound,
                    "未找到待确认的跨屏编排请求".into(),
                ));
            }
            guard.take().unwrap()
        };

        let controller_addr: SocketAddr =
            format!("{}:{}", offer.controller_ip, offer.controller_tcp_port)
                .parse()
                .map_err(|_| {
                    (
                        WhooshErrorCode::Hw404DeviceNotFound,
                        "主控端网络地址无效".into(),
                    )
                })?;

        let controlled_udp_port = if accepted {
            self.kvm_udp_port.load(Ordering::Relaxed)
        } else {
            0
        };
        let reject_reason = reason.unwrap_or_else(|| "对方拒绝了跨屏编排请求".into());
        let resp_packet = serde_json::json!({
            "packet_kind": "kvm_arrange_response",
            "session_id": offer.session_id,
            "accepted": accepted,
            "controlled_udp_port": controlled_udp_port,
            "reason": if accepted { Value::Null } else { Value::String(reject_reason.clone()) },
        });

        send_tcp_json_line(controller_addr, &resp_packet, Duration::from_secs(3))
            .await
            .map_err(|e| {
                (
                    WhooshErrorCode::Hw404DeviceNotFound,
                    format!("回传确认结果失败: {e}"),
                )
            })?;

        if accepted {
            self.kvm_active_gate.store(true, Ordering::SeqCst);
            let session = KvmActiveSession {
                session_id: offer.session_id,
                role: "controlled".into(),
                status: "active".into(),
                peer_id: offer.controller_peer_id,
                peer_name: offer.controller_name,
                peer_ip: offer.controller_ip,
                peer_tcp_port: offer.controller_tcp_port,
                peer_udp_port: offer.controller_udp_port,
                placement: offer.placement,
                screens: offer.screens,
                clipboard_sync: offer.clipboard_sync,
                edge_debounce_ms: offer.edge_debounce_ms,
                latency_ms: None,
                started_at_ms: now_millis(),
                last_error: None,
            };
            if let Ok(mut guard) = self.kvm_session.lock() {
                *guard = Some(session.clone());
            }
            self.kvm_last_local_cb_change
                .store(local_clipboard_change_count(), Ordering::SeqCst);
            self.kvm_last_remote_cb_change.store(-1, Ordering::SeqCst);
            Ok(Some(session))
        } else {
            self.kvm_active_gate.store(false, Ordering::SeqCst);
            Ok(None)
        }
    }

    pub async fn stop_kvm_session(
        self: &Arc<Self>,
        reason: Option<String>,
    ) -> Option<KvmActiveSession> {
        self.kvm_active_gate.store(false, Ordering::SeqCst);
        let prev_session = self.kvm_session.lock().ok().and_then(|mut g| g.take());
        let prev_offer = self
            .kvm_pending_incoming
            .lock()
            .ok()
            .and_then(|mut g| g.take());

        let reason_text = reason.unwrap_or_else(|| "对方已断开跨屏连接".into());

        if let Some(ref sess) = prev_session {
            if matches!(sess.status.as_str(), "active" | "pending_outgoing") {
                if let Ok(addr) = format!("{}:{}", sess.peer_ip, sess.peer_tcp_port).parse() {
                    let pkt = serde_json::json!({
                        "packet_kind": "kvm_session_stop",
                        "session_id": sess.session_id,
                        "reason": reason_text,
                    });
                    let _ = send_tcp_json_line(addr, &pkt, Duration::from_millis(1500)).await;
                }
            }
        } else if let Some(offer) = prev_offer {
            if let Ok(addr) =
                format!("{}:{}", offer.controller_ip, offer.controller_tcp_port).parse()
            {
                let pkt = serde_json::json!({
                    "packet_kind": "kvm_session_stop",
                    "session_id": offer.session_id,
                    "reason": reason_text,
                });
                let _ = send_tcp_json_line(addr, &pkt, Duration::from_millis(1500)).await;
            }
        }

        prev_session
    }

    pub fn handle_incoming_kvm_packet(
        &self,
        kind: &str,
        val: serde_json::Value,
        remote_ip: String,
    ) -> serde_json::Value {
        match kind {
            "kvm_probe" => {
                let (sw, sh) = self
                    .kvm_local_screen
                    .lock()
                    .map(|g| *g)
                    .unwrap_or((2560, 1440));
                serde_json::json!({
                    "packet_kind": "kvm_probe_reply",
                    "kvm_service_enabled": self.kvm_service_enabled.load(Ordering::Relaxed),
                    "kvm_udp_port": self.kvm_udp_port.load(Ordering::Relaxed),
                    "screen_width": sw,
                    "screen_height": sh,
                    "display_name": self.local_display_label(),
                })
            }
            "kvm_arrange_offer" => {
                if !self.kvm_service_enabled.load(Ordering::Relaxed) {
                    return serde_json::json!({
                        "ok": false,
                        "error": "KVM_SERVICE_DISABLED",
                        "message": "对方尚未开启跨屏服务",
                    });
                }

                let busy_session = self
                    .kvm_session
                    .lock()
                    .ok()
                    .and_then(|g| {
                        g.as_ref()
                            .map(|s| matches!(s.status.as_str(), "active" | "pending_outgoing"))
                    })
                    .unwrap_or(false);
                let busy_pending = self
                    .kvm_pending_incoming
                    .lock()
                    .ok()
                    .map(|g| g.is_some())
                    .unwrap_or(false);
                if busy_session || busy_pending {
                    return serde_json::json!({
                        "ok": false,
                        "error": "KVM_BUSY",
                        "message": "对方正在跨屏会话中",
                    });
                }

                let Ok(mut offer) = serde_json::from_value::<KvmSessionOffer>(val) else {
                    return serde_json::json!({
                        "ok": false,
                        "error": "KVM_INVALID_OFFER",
                        "message": "编排请求格式无效",
                    });
                };
                if !remote_ip.is_empty() {
                    offer.controller_ip = remote_ip;
                }
                if self.is_kvm_peer_trusted(&offer.controller_peer_id) {
                    let controlled_udp_port = self.kvm_udp_port.load(Ordering::Relaxed);
                    self.kvm_active_gate.store(true, Ordering::SeqCst);
                    let controller_name = offer.controller_name.clone();
                    let session = KvmActiveSession {
                        session_id: offer.session_id,
                        role: "controlled".into(),
                        status: "active".into(),
                        peer_id: offer.controller_peer_id,
                        peer_name: controller_name.clone(),
                        peer_ip: offer.controller_ip,
                        peer_tcp_port: offer.controller_tcp_port,
                        peer_udp_port: offer.controller_udp_port,
                        placement: offer.placement,
                        screens: offer.screens,
                        clipboard_sync: offer.clipboard_sync,
                        edge_debounce_ms: offer.edge_debounce_ms,
                        latency_ms: None,
                        started_at_ms: now_millis(),
                        last_error: None,
                    };
                    if let Ok(mut guard) = self.kvm_session.lock() {
                        *guard = Some(session);
                    }
                    self.kvm_last_local_cb_change
                        .store(local_clipboard_change_count(), Ordering::SeqCst);
                    self.kvm_last_remote_cb_change.store(-1, Ordering::SeqCst);
                    self.push_system_alert(format!(
                        "已自动接受已信任设备 {} 的跨屏连接",
                        controller_name
                    ));
                    return serde_json::json!({
                        "ok": true,
                        "status": "auto_accepted",
                        "accepted": true,
                        "controlled_udp_port": controlled_udp_port,
                    });
                }
                if let Ok(mut guard) = self.kvm_pending_incoming.lock() {
                    *guard = Some(offer);
                }
                serde_json::json!({
                    "ok": true,
                    "status": "pending_confirmation",
                })
            }
            "kvm_arrange_response" => {
                let session_id = val.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
                let accepted = val.get("accepted").and_then(|v| v.as_bool()).unwrap_or(false);
                let controlled_udp_port = val
                    .get("controlled_udp_port")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u16;
                let reason = val
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "对方拒绝了跨屏编排请求".into());

                if let Ok(mut guard) = self.kvm_session.lock() {
                    if let Some(sess) = guard.as_mut() {
                        if sess.session_id == session_id {
                            if accepted {
                                sess.status = "active".into();
                                if controlled_udp_port > 0 {
                                    sess.peer_udp_port = controlled_udp_port;
                                }
                                sess.started_at_ms = now_millis();
                                sess.last_error = None;
                                self.kvm_last_local_cb_change
                                    .store(local_clipboard_change_count(), Ordering::SeqCst);
                                self.kvm_last_remote_cb_change.store(-1, Ordering::SeqCst);
                            } else {
                                sess.status = "rejected".into();
                                sess.last_error = Some(reason.clone());
                                self.push_system_alert(format!(
                                    "{} 拒绝了跨屏编排请求：{}",
                                    sess.peer_name, reason
                                ));
                            }
                        }
                    }
                }
                serde_json::json!({ "ok": true })
            }
            "kvm_session_stop" => {
                let session_id = val.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
                let reason = val
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("跨屏会话已断开");
                let mut cleared = false;
                if let Ok(mut guard) = self.kvm_session.lock() {
                    if guard
                        .as_ref()
                        .map(|s| session_id.is_empty() || s.session_id == session_id)
                        .unwrap_or(false)
                    {
                        *guard = None;
                        cleared = true;
                    }
                }
                if let Ok(mut guard) = self.kvm_pending_incoming.lock() {
                    if guard
                        .as_ref()
                        .map(|o| session_id.is_empty() || o.session_id == session_id)
                        .unwrap_or(false)
                    {
                        *guard = None;
                        cleared = true;
                    }
                }
                if cleared {
                    self.kvm_active_gate.store(false, Ordering::SeqCst);
                    self.kvm_drag_drop_armed.store(false, Ordering::SeqCst);
                    if let Ok(mut g) = self.kvm_armed_drop_norm.lock() {
                        *g = None;
                    }
                    if let Ok(mut g) = self.kvm_pending_drop_files.lock() {
                        g.clear();
                    }
                    self.push_system_alert(reason.to_string());
                }
                serde_json::json!({ "ok": true })
            }
            "kvm_clipboard_sync" => {
                let text = val.get("text").and_then(|v| v.as_str()).unwrap_or("");
                if !text.is_empty() {
                    write_local_clipboard_text(text);
                    self.kvm_last_local_cb_change
                        .store(local_clipboard_change_count(), Ordering::SeqCst);
                }
                serde_json::json!({ "ok": true })
            }
            "kvm_clipboard_pull" => {
                let text = read_local_clipboard_text();
                let change_count = local_clipboard_change_count();
                serde_json::json!({ "ok": true, "text": text, "change_count": change_count })
            }
            "kvm_drag_drop_commit" => {
                let norm = match (
                    val.get("norm_x").and_then(|v| v.as_i64()),
                    val.get("norm_y").and_then(|v| v.as_i64()),
                ) {
                    (Some(nx), Some(ny)) => Some((
                        nx.clamp(0, 10000) as i16,
                        ny.clamp(0, 10000) as i16,
                    )),
                    _ => None,
                };
                let ready = self
                    .kvm_pending_drop_files
                    .lock()
                    .ok()
                    .map(|mut g| std::mem::take(&mut *g))
                    .unwrap_or_default();
                if !ready.is_empty() {
                    self.kvm_drag_drop_armed.store(false, Ordering::SeqCst);
                    if let Ok(mut g) = self.kvm_armed_drop_norm.lock() {
                        *g = None;
                    }
                    if let Some(cb) = self.kvm_drop_trigger_fn.lock().ok().and_then(|g| g.clone()) {
                        cb(&ready, norm);
                    }
                } else {
                    if let Ok(mut g) = self.kvm_armed_drop_norm.lock() {
                        *g = norm;
                    }
                    self.kvm_drag_drop_armed.store(true, Ordering::SeqCst);
                }
                serde_json::json!({ "ok": true, "committed": !ready.is_empty() })
            }
            _ => serde_json::json!({ "ok": false, "error": "UNKNOWN_KVM_PACKET" }),
        }
    }

    pub async fn push_kvm_clipboard_to_peer(self: &Arc<Self>, peer_id: &str) {
        let cur = local_clipboard_change_count();
        if cur >= 0 {
            let prev = self.kvm_last_local_cb_change.swap(cur, Ordering::SeqCst);
            if cur == prev {
                return;
            }
        }
        let text = read_local_clipboard_text();
        if text.is_empty() || text.len() > 64 * 1024 {
            return;
        }
        let addr_opt: Option<SocketAddr> = self
            .live_peers
            .get(peer_id)
            .and_then(|e| format!("{}:{}", e.device.ip_addr, e.device.tcp_port).parse().ok())
            .or_else(|| {
                self.kvm_session.lock().ok().and_then(|g| {
                    g.as_ref()
                        .filter(|s| s.peer_id == peer_id)
                        .and_then(|s| format!("{}:{}", s.peer_ip, s.peer_tcp_port).parse().ok())
                })
            });
        if let Some(addr) = addr_opt {
            let pkt = serde_json::json!({
                "packet_kind": "kvm_clipboard_sync",
                "text": text,
            });
            let _ = send_tcp_json_line(addr, &pkt, Duration::from_millis(800)).await;
        }
    }

    pub async fn pull_kvm_clipboard_from_peer(self: &Arc<Self>, peer_id: &str) {
        let addr_opt: Option<SocketAddr> = self
            .live_peers
            .get(peer_id)
            .and_then(|e| format!("{}:{}", e.device.ip_addr, e.device.tcp_port).parse().ok())
            .or_else(|| {
                self.kvm_session.lock().ok().and_then(|g| {
                    g.as_ref()
                        .filter(|s| s.peer_id == peer_id)
                        .and_then(|s| format!("{}:{}", s.peer_ip, s.peer_tcp_port).parse().ok())
                })
            });
        if let Some(addr) = addr_opt {
            let pkt = serde_json::json!({ "packet_kind": "kvm_clipboard_pull" });
            if let Ok(reply) = send_tcp_json_line(addr, &pkt, Duration::from_millis(800)).await {
                let change_count = reply
                    .get("change_count")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-1);
                if let Some(text) = reply.get("text").and_then(|v| v.as_str()) {
                    let prev_remote = self.kvm_last_remote_cb_change.load(Ordering::SeqCst);
                    let changed = change_count < 0 || change_count != prev_remote;
                    if changed && !text.is_empty() && text.len() <= 64 * 1024 {
                        write_local_clipboard_text(text);
                        if change_count >= 0 {
                            self.kvm_last_remote_cb_change
                                .store(change_count, Ordering::SeqCst);
                        }
                        self.kvm_last_local_cb_change
                            .store(local_clipboard_change_count(), Ordering::SeqCst);
                    }
                }
            }
        }
    }

    pub async fn send_kvm_drag_drop_commit(
        self: &Arc<Self>,
        peer_id: &str,
        norm_x: i16,
        norm_y: i16,
    ) {
        let addr_opt: Option<SocketAddr> = self
            .live_peers
            .get(peer_id)
            .and_then(|e| format!("{}:{}", e.device.ip_addr, e.device.tcp_port).parse().ok())
            .or_else(|| {
                self.kvm_session.lock().ok().and_then(|g| {
                    g.as_ref()
                        .filter(|s| s.peer_id == peer_id)
                        .and_then(|s| format!("{}:{}", s.peer_ip, s.peer_tcp_port).parse().ok())
                })
            });
        if let Some(addr) = addr_opt {
            let pkt = serde_json::json!({
                "packet_kind": "kvm_drag_drop_commit",
                "norm_x": norm_x,
                "norm_y": norm_y,
            });
            let _ = send_tcp_json_line(addr, &pkt, Duration::from_millis(1200)).await;
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_clipboard {
    use std::ffi::{c_char, c_void, CStr, CString};

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}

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

    unsafe fn msg_isize(obj: *mut c_void, s: *mut c_void) -> isize {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> isize =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(obj, s)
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

    pub fn change_count() -> i64 {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"generalPasteboard\0"));
            let cnt = if !pb.is_null() {
                msg_isize(pb, sel(b"changeCount\0")) as i64
            } else {
                -1
            };
            objc_autoreleasePoolPop(pool);
            cnt
        }
    }

    pub fn read_text() -> String {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"generalPasteboard\0"));
            let mut out = String::new();
            if !pb.is_null() {
                let utf8_type = nsstring("public.utf8-plain-text");
                if !utf8_type.is_null() {
                    let s = msg1(pb, sel(b"stringForType:\0"), utf8_type);
                    if let Some(txt) = nsstring_to_string(s) {
                        out = txt;
                    }
                }
                if out.is_empty() {
                    let legacy_type = nsstring("NSStringPboardType");
                    if !legacy_type.is_null() {
                        let s = msg1(pb, sel(b"stringForType:\0"), legacy_type);
                        if let Some(txt) = nsstring_to_string(s) {
                            out = txt;
                        }
                    }
                }
            }
            objc_autoreleasePoolPop(pool);
            out
        }
    }

    pub fn write_text(text: &str) {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let pb_cls = cls(b"NSPasteboard\0");
            let pb = msg0(pb_cls, sel(b"generalPasteboard\0"));
            if !pb.is_null() {
                let ns_txt = nsstring(text);
                let utf8_type = nsstring("public.utf8-plain-text");
                if !ns_txt.is_null() && !utf8_type.is_null() {
                    msg_usize(pb, sel(b"clearContents\0"));
                    let _ = msg2_bool(pb, sel(b"setString:forType:\0"), ns_txt, utf8_type);
                }
            }
            objc_autoreleasePoolPop(pool);
        }
    }
}

fn local_clipboard_change_count() -> i64 {
    #[cfg(target_os = "macos")]
    {
        return macos_clipboard::change_count();
    }
    #[cfg(not(target_os = "macos"))]
    {
        -1
    }
}

fn read_local_clipboard_text() -> String {
    #[cfg(target_os = "macos")]
    {
        return macos_clipboard::read_text();
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Get-Clipboard -Raw",
            ])
            .output()
        {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout).to_string();
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        String::new()
    }
    #[cfg(target_os = "windows")]
    String::new()
}

fn write_local_clipboard_text(text: &str) {
    #[cfg(target_os = "macos")]
    {
        macos_clipboard::write_text(text);
    }
    #[cfg(target_os = "windows")]
    {
        use std::io::Write;
        if let Ok(mut child) = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; Set-Clipboard -Value ([Console]::In.ReadToEnd())",
            ])
            .stdin(std::process::Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = text;
    }
}

fn sort_kvm_probes(list: &mut [KvmPeerProbe]) {
    list.sort_by(|a, b| {
        b.reachable
            .cmp(&a.reachable)
            .then_with(|| b.kvm_service_enabled.cmp(&a.kvm_service_enabled))
            .then_with(|| {
                a.latency_ms
                    .unwrap_or(u32::MAX)
                    .cmp(&b.latency_ms.unwrap_or(u32::MAX))
            })
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
}

