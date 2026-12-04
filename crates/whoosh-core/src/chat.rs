use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::warn;
use uuid::Uuid;
use whoosh_protocol::{
    derive_direct_chat_id, derive_direct_chat_key, derive_group_chat_key, generate_group_key_b64,
    open_chat_payload, seal_chat_payload, WhooshErrorCode,
};

use crate::lan_p2p::{parse_host_port, WhooshCoreNode};
use crate::store::{now_millis, sanitize_filename, PeerDevice, WhooshStore};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatProfile {
    pub nickname: String,
    pub avatar: String,
    pub avatar_color: String,
}

impl ChatProfile {
    pub fn default_for_name(name: &str) -> Self {
        Self {
            nickname: if name.trim().is_empty() {
                "Whoosh 桌面端".to_string()
            } else {
                name.to_string()
            },
            avatar: "avatar-01".to_string(),
            avatar_color: "#638CEB".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatAttachment {
    pub file_name: String,
    pub file_size: u64,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub saved_path: Option<String>,
    #[serde(default)]
    pub preview_data_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMember {
    pub peer_id: String,
    pub display_name: String,
    pub fingerprint: String,
    #[serde(default)]
    pub ip_addr: String,
    #[serde(default)]
    pub tcp_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatConversation {
    pub chat_id: String,
    pub chat_type: String, // "direct" | "group"
    pub title: String,
    pub members: Vec<ChatMember>,
    #[serde(default)]
    pub group_key_b64: String,
    #[serde(default)]
    pub unread_count: u32,
    pub updated_at_ms: i64,
}

fn default_send_status() -> String {
    "sent".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub msg_id: String,
    pub chat_id: String,
    pub sender_peer_id: String,
    pub sender_nickname: String,
    pub sender_avatar: String,
    pub sender_avatar_color: String,
    pub text: String,
    pub encrypted: bool,
    pub burn_after_read: bool,
    pub burn_seconds: u32,
    pub revealed_at_ms: Option<i64>,
    pub burned: bool,
    pub outgoing: bool,
    pub sent_at_ms: i64,
    #[serde(default)]
    pub attachment: Option<ChatAttachment>,
    #[serde(default)]
    pub read_at_ms: Option<i64>,
    #[serde(default = "default_send_status")]
    pub send_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChatPlaintextPayload {
    text: String,
    nickname: String,
    avatar: String,
    avatar_color: String,
    burn_after_read: bool,
    burn_seconds: u32,
    sent_at_ms: i64,
    #[serde(default)]
    attachment: Option<ChatAttachment>,
}

impl WhooshStore {
    pub fn get_chat_profile(&self) -> ChatProfile {
        if let Ok(Some(prof)) = self.get_kv_json::<ChatProfile>("chat_profile") {
            return prof;
        }
        let default_name = self
            .get_prefs()
            .map(|p| p.device_name)
            .unwrap_or_else(|_| "Whoosh 桌面端".to_string());
        ChatProfile::default_for_name(&default_name)
    }

    pub fn save_chat_profile(&self, profile: &ChatProfile) -> Result<(), WhooshErrorCode> {
        self.put_kv_json("chat_profile", profile)
    }

    pub fn list_chat_conversations(&self) -> Result<Vec<ChatConversation>, WhooshErrorCode> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT chat_id, chat_type, title, members_json, group_key_b64, unread_count, updated_at_ms
                     FROM chat_conversations ORDER BY updated_at_ms DESC",
                )
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let rows = stmt
                .query_map([], |row| {
                    let members_raw: String = row.get(3)?;
                    let members: Vec<ChatMember> =
                        serde_json::from_str(&members_raw).unwrap_or_default();
                    Ok(ChatConversation {
                        chat_id: row.get(0)?,
                        chat_type: row.get(1)?,
                        title: row.get(2)?,
                        members,
                        group_key_b64: row.get(4)?,
                        unread_count: row.get::<_, i64>(5)? as u32,
                        updated_at_ms: row.get(6)?,
                    })
                })
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|_| WhooshErrorCode::Dsk500IoFailure)?);
            }
            Ok(out)
        })
    }

    pub fn get_chat_conversation(
        &self,
        chat_id: &str,
    ) -> Result<Option<ChatConversation>, WhooshErrorCode> {
        let list = self.list_chat_conversations()?;
        Ok(list.into_iter().find(|c| c.chat_id == chat_id))
    }

    pub fn upsert_chat_conversation(&self, conv: &ChatConversation) -> Result<(), WhooshErrorCode> {
        self.with_conn(|conn| {
            let members_json = serde_json::to_string(&conv.members)
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            conn.execute(
                "INSERT OR REPLACE INTO chat_conversations
                 (chat_id, chat_type, title, members_json, group_key_b64, unread_count, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    conv.chat_id,
                    conv.chat_type,
                    conv.title,
                    members_json,
                    conv.group_key_b64,
                    conv.unread_count as i64,
                    conv.updated_at_ms,
                ],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            Ok(())
        })
    }

    pub fn delete_chat_conversation(&self, chat_id: &str) -> Result<(), WhooshErrorCode> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM chat_messages WHERE chat_id = ?1",
                params![chat_id],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            conn.execute(
                "DELETE FROM chat_conversations WHERE chat_id = ?1",
                params![chat_id],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            Ok(())
        })
    }

    pub fn reset_chat_unread(&self, chat_id: &str) -> Result<(), WhooshErrorCode> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE chat_conversations SET unread_count = 0 WHERE chat_id = ?1",
                params![chat_id],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            Ok(())
        })
    }

    pub fn reset_all_chat_unread(&self) -> Result<(), WhooshErrorCode> {
        self.with_conn(|conn| {
            conn.execute("UPDATE chat_conversations SET unread_count = 0", [])
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            Ok(())
        })
    }

    pub fn list_chat_messages(
        &self,
        chat_id: Option<&str>,
    ) -> Result<Vec<ChatMessage>, WhooshErrorCode> {
        self.with_conn(|conn| {
            let sql = if chat_id.is_some() {
                "SELECT msg_id, chat_id, sender_peer_id, sender_nickname, sender_avatar, sender_avatar_color,
                        text, encrypted, burn_after_read, burn_seconds, revealed_at_ms, burned, outgoing, sent_at_ms, attachment_json, read_at_ms, send_status
                 FROM chat_messages WHERE chat_id = ?1 ORDER BY sent_at_ms ASC"
            } else {
                "SELECT msg_id, chat_id, sender_peer_id, sender_nickname, sender_avatar, sender_avatar_color,
                        text, encrypted, burn_after_read, burn_seconds, revealed_at_ms, burned, outgoing, sent_at_ms, attachment_json, read_at_ms, send_status
                 FROM chat_messages ORDER BY sent_at_ms ASC"
            };
            let mut stmt = conn
                .prepare(sql)
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ChatMessage> {
                let att_raw: Option<String> = row.get(14).ok().flatten();
                let attachment = att_raw.and_then(|s| serde_json::from_str::<ChatAttachment>(&s).ok());
                Ok(ChatMessage {
                    msg_id: row.get(0)?,
                    chat_id: row.get(1)?,
                    sender_peer_id: row.get(2)?,
                    sender_nickname: row.get(3)?,
                    sender_avatar: row.get(4)?,
                    sender_avatar_color: row.get(5)?,
                    text: row.get(6)?,
                    encrypted: row.get::<_, i64>(7)? != 0,
                    burn_after_read: row.get::<_, i64>(8)? != 0,
                    burn_seconds: row.get::<_, i64>(9)? as u32,
                    revealed_at_ms: row.get(10)?,
                    burned: row.get::<_, i64>(11)? != 0,
                    outgoing: row.get::<_, i64>(12)? != 0,
                    sent_at_ms: row.get(13)?,
                    attachment,
                    read_at_ms: row.get(15).ok().flatten(),
                    send_status: row
                        .get::<_, Option<String>>(16)
                        .ok()
                        .flatten()
                        .unwrap_or_else(default_send_status),
                })
            };
            let rows = if let Some(cid) = chat_id {
                stmt.query_map(params![cid], map_row)
            } else {
                stmt.query_map([], map_row)
            }
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|_| WhooshErrorCode::Dsk500IoFailure)?);
            }
            Ok(out)
        })
    }

    pub fn get_chat_message(&self, msg_id: &str) -> Result<Option<ChatMessage>, WhooshErrorCode> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT msg_id, chat_id, sender_peer_id, sender_nickname, sender_avatar, sender_avatar_color,
                            text, encrypted, burn_after_read, burn_seconds, revealed_at_ms, burned, outgoing, sent_at_ms, attachment_json, read_at_ms, send_status
                     FROM chat_messages WHERE msg_id = ?1",
                )
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let mut rows = stmt
                .query_map(params![msg_id], |row| {
                    let att_raw: Option<String> = row.get(14).ok().flatten();
                    let attachment = att_raw.and_then(|s| serde_json::from_str::<ChatAttachment>(&s).ok());
                    Ok(ChatMessage {
                        msg_id: row.get(0)?,
                        chat_id: row.get(1)?,
                        sender_peer_id: row.get(2)?,
                        sender_nickname: row.get(3)?,
                        sender_avatar: row.get(4)?,
                        sender_avatar_color: row.get(5)?,
                        text: row.get(6)?,
                        encrypted: row.get::<_, i64>(7)? != 0,
                        burn_after_read: row.get::<_, i64>(8)? != 0,
                        burn_seconds: row.get::<_, i64>(9)? as u32,
                        revealed_at_ms: row.get(10)?,
                        burned: row.get::<_, i64>(11)? != 0,
                        outgoing: row.get::<_, i64>(12)? != 0,
                        sent_at_ms: row.get(13)?,
                        attachment,
                        read_at_ms: row.get(15).ok().flatten(),
                        send_status: row
                            .get::<_, Option<String>>(16)
                            .ok()
                            .flatten()
                            .unwrap_or_else(default_send_status),
                    })
                })
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            if let Some(res) = rows.next() {
                return Ok(Some(res.map_err(|_| WhooshErrorCode::Dsk500IoFailure)?));
            }
            Ok(None)
        })
    }

    pub fn insert_chat_message(&self, msg: &ChatMessage) -> Result<(), WhooshErrorCode> {
        self.with_conn(|conn| {
            let att_json = msg
                .attachment
                .as_ref()
                .and_then(|a| serde_json::to_string(a).ok());
            conn.execute(
                "INSERT OR IGNORE INTO chat_messages
                 (msg_id, chat_id, sender_peer_id, sender_nickname, sender_avatar, sender_avatar_color,
                  text, encrypted, burn_after_read, burn_seconds, revealed_at_ms, burned, outgoing, sent_at_ms, attachment_json, read_at_ms, send_status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                params![
                    msg.msg_id,
                    msg.chat_id,
                    msg.sender_peer_id,
                    msg.sender_nickname,
                    msg.sender_avatar,
                    msg.sender_avatar_color,
                    msg.text,
                    if msg.encrypted { 1 } else { 0 },
                    if msg.burn_after_read { 1 } else { 0 },
                    msg.burn_seconds as i64,
                    msg.revealed_at_ms,
                    if msg.burned { 1 } else { 0 },
                    if msg.outgoing { 1 } else { 0 },
                    msg.sent_at_ms,
                    att_json,
                    msg.read_at_ms,
                    msg.send_status,
                ],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            Ok(())
        })
    }

    pub fn delete_chat_message(&self, msg_id: &str) -> Result<(), WhooshErrorCode> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM chat_messages WHERE msg_id = ?1", params![msg_id])
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            Ok(())
        })
    }

    pub fn mark_chat_message_revealed(
        &self,
        msg_id: &str,
        revealed_at_ms: i64,
    ) -> Result<(), WhooshErrorCode> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE chat_messages SET revealed_at_ms = COALESCE(revealed_at_ms, ?1) WHERE msg_id = ?2",
                params![revealed_at_ms, msg_id],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            Ok(())
        })
    }

    pub fn burn_chat_message(&self, msg_id: &str) -> Result<(), WhooshErrorCode> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE chat_messages SET text = '', burned = 1 WHERE msg_id = ?1",
                params![msg_id],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            Ok(())
        })
    }

    pub fn list_unseen_incoming_chat_msgs(
        &self,
        chat_id: &str,
    ) -> Result<Vec<(String, String)>, WhooshErrorCode> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT msg_id, sender_peer_id FROM chat_messages
                     WHERE chat_id = ?1 AND outgoing = 0 AND read_at_ms IS NULL",
                )
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let rows = stmt
                .query_map(params![chat_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|_| WhooshErrorCode::Dsk500IoFailure)?);
            }
            Ok(out)
        })
    }

    pub fn mark_chat_messages_read(
        &self,
        msg_ids: &[String],
        read_at_ms: i64,
        outgoing_only: bool,
    ) -> Result<(), WhooshErrorCode> {
        if msg_ids.is_empty() {
            return Ok(());
        }
        self.with_conn(|conn| {
            let sql = if outgoing_only {
                "UPDATE chat_messages SET read_at_ms = COALESCE(read_at_ms, ?1) WHERE msg_id = ?2 AND outgoing = 1"
            } else {
                "UPDATE chat_messages SET read_at_ms = COALESCE(read_at_ms, ?1) WHERE msg_id = ?2"
            };
            let mut stmt = conn
                .prepare(sql)
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            for id in msg_ids {
                stmt.execute(params![read_at_ms, id])
                    .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            }
            Ok(())
        })
    }
}

impl WhooshCoreNode {
    fn find_peer_for_chat(&self, peer_id: &str) -> Option<PeerDevice> {
        let online = self.list_online_peers();
        if let Some(p) = online.into_iter().find(|p| p.peer_id == peer_id) {
            return Some(p);
        }
        self.store
            .list_trusted_peers()
            .ok()?
            .into_iter()
            .find(|p| p.peer_id == peer_id)
    }

    async fn send_chat_packet_with_ack(
        &self,
        peer_id: &str,
        addr_hint: Option<(&str, u16)>,
        json_val: &Value,
    ) -> Result<(), WhooshErrorCode> {
        let mut line = serde_json::to_string(json_val).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        line.push('\n');

        // 1. Prefer active persistent USB / reverse-LAN control tunnel
        if let Some(tx) = self.usb_tx_channels.get(peer_id) {
            if !tx.is_closed() && tx.send(line.clone()).is_ok() {
                return Ok(());
            }
            drop(tx);
            self.usb_tx_channels.remove(peer_id);
        }

        // 2. Verify live online peer & pre-check reachability before sending
        let live_addr = self.live_peers.get(peer_id).and_then(|e| {
            let d = &e.value().device;
            if !d.ip_addr.is_empty() && d.tcp_port > 0 {
                parse_host_port(&d.ip_addr, d.tcp_port)
            } else {
                None
            }
        });
        let target_addr = live_addr.or_else(|| {
            let (ip, port) = addr_hint?;
            if !ip.is_empty() && ip != "127.0.0.1" && port > 0 && self.live_peers.contains_key(peer_id) {
                parse_host_port(ip, port)
            } else {
                None
            }
        });
        let Some(addr) = target_addr else {
            return Err(WhooshErrorCode::Hw404DeviceNotFound);
        };

        let Some(pong_pid) = Self::probe_whoosh_peer_addr(addr, Duration::from_millis(1200)).await else {
            self.live_peers.remove(peer_id);
            return Err(WhooshErrorCode::Hw404DeviceNotFound);
        };
        if !pong_pid.is_empty() && pong_pid != peer_id {
            self.live_peers.remove(peer_id);
            return Err(WhooshErrorCode::Hw404DeviceNotFound);
        }

        let stream = match tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr)).await {
            Ok(Ok(s)) => s,
            Ok(Err(_)) | Err(_) => return Err(WhooshErrorCode::Trn408IceTimeout),
        };
        let (read_half, mut write_half) = stream.into_split();
        let write_res = tokio::time::timeout(Duration::from_secs(4), async {
            write_half.write_all(line.as_bytes()).await?;
            write_half.flush().await
        })
        .await;
        if !matches!(write_res, Ok(Ok(()))) {
            return Err(WhooshErrorCode::Trn408IceTimeout);
        }
        let mut reader = tokio::io::BufReader::new(read_half);
        let mut ack_line = String::new();
        let ack_res = tokio::time::timeout(Duration::from_secs(4), reader.read_line(&mut ack_line)).await;
        if !matches!(ack_res, Ok(Ok(n)) if n > 0) {
            return Err(WhooshErrorCode::Trn408IceTimeout);
        }
        Ok(())
    }

    async fn send_json_line_to_peer(&self, peer_id: &str, addr_hint: Option<(&str, u16)>, json_val: &Value) -> bool {
        let mut line = match serde_json::to_string(json_val) {
            Ok(s) => s,
            Err(_) => return false,
        };
        line.push('\n');

        // 1. Prefer persistent USB tunnel if active for this peer
        if let Some(tx) = self.usb_tx_channels.get(peer_id) {
            if !tx.is_closed() && tx.send(line.clone()).is_ok() {
                return true;
            }
        }

        // 2. Otherwise connect only if peer is currently online in live_peers (never dial stale loopback USB proxy ports!)
        let live_addr = self.live_peers.get(peer_id).and_then(|e| {
            let d = &e.value().device;
            if !d.ip_addr.is_empty() && d.tcp_port > 0 {
                parse_host_port(&d.ip_addr, d.tcp_port)
            } else {
                None
            }
        });
        let target_addr = live_addr.or_else(|| {
            let (ip, port) = addr_hint?;
            if !ip.is_empty() && ip != "127.0.0.1" && port > 0 && self.live_peers.contains_key(peer_id) {
                parse_host_port(ip, port)
            } else {
                None
            }
        });
        let Some(addr) = target_addr else {
            return false;
        };
        match tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr)).await {
            Ok(Ok(mut stream)) => {
                let _ = tokio::time::timeout(Duration::from_secs(4), async {
                    stream.write_all(line.as_bytes()).await?;
                    stream.flush().await
                })
                .await;
                true
            }
            _ => false,
        }
    }

    pub fn create_or_open_direct_chat(
        &self,
        peer_id: &str,
    ) -> Result<ChatConversation, WhooshErrorCode> {
        let own_id = self.store.get_identity()?;
        let own_prefs = self.store.get_prefs()?;
        let peer = self
            .find_peer_for_chat(peer_id)
            .ok_or(WhooshErrorCode::Hw404DeviceNotFound)?;
        let chat_id = derive_direct_chat_id(&own_id.peer_id, &peer.peer_id);
        let peer_label = if !peer.remark.trim().is_empty() {
            peer.remark.clone()
        } else {
            peer.display_name.clone()
        };

        if let Some(mut existing) = self.store.get_chat_conversation(&chat_id)? {
            existing.title = peer_label.clone();
            existing.members = vec![
                ChatMember {
                    peer_id: own_id.peer_id,
                    display_name: own_prefs.device_name,
                    fingerprint: own_id.fingerprint,
                    ip_addr: String::new(),
                    tcp_port: self.tcp_port,
                },
                ChatMember {
                    peer_id: peer.peer_id,
                    display_name: peer_label,
                    fingerprint: peer.fingerprint,
                    ip_addr: peer.ip_addr,
                    tcp_port: peer.tcp_port,
                },
            ];
            existing.unread_count = 0;
            self.store.upsert_chat_conversation(&existing)?;
            return Ok(existing);
        }

        let conv = ChatConversation {
            chat_id,
            chat_type: "direct".into(),
            title: peer_label.clone(),
            members: vec![
                ChatMember {
                    peer_id: own_id.peer_id,
                    display_name: own_prefs.device_name,
                    fingerprint: own_id.fingerprint,
                    ip_addr: String::new(),
                    tcp_port: self.tcp_port,
                },
                ChatMember {
                    peer_id: peer.peer_id,
                    display_name: peer_label,
                    fingerprint: peer.fingerprint,
                    ip_addr: peer.ip_addr,
                    tcp_port: peer.tcp_port,
                },
            ],
            group_key_b64: String::new(),
            unread_count: 0,
            updated_at_ms: now_millis(),
        };
        self.store.upsert_chat_conversation(&conv)?;
        Ok(conv)
    }

    pub fn create_group_chat(
        self: &Arc<Self>,
        title: &str,
        member_peer_ids: Vec<String>,
    ) -> Result<ChatConversation, WhooshErrorCode> {
        let own_id = self.store.get_identity()?;
        let own_prefs = self.store.get_prefs()?;
        let profile = self.store.get_chat_profile();

        let group_key_b64 = generate_group_key_b64();
        let chat_id = format!("grp_{}", Uuid::new_v4().simple());

        let mut members = vec![ChatMember {
            peer_id: own_id.peer_id.clone(),
            display_name: if !profile.nickname.is_empty() {
                profile.nickname.clone()
            } else {
                own_prefs.device_name.clone()
            },
            fingerprint: own_id.fingerprint.clone(),
            ip_addr: String::new(),
            tcp_port: self.tcp_port,
        }];

        for pid in member_peer_ids {
            if pid == own_id.peer_id || members.iter().any(|m| m.peer_id == pid) {
                continue;
            }
            if let Some(peer) = self.find_peer_for_chat(&pid) {
                members.push(ChatMember {
                    peer_id: peer.peer_id,
                    display_name: if !peer.remark.trim().is_empty() {
                        peer.remark
                    } else {
                        peer.display_name
                    },
                    fingerprint: peer.fingerprint,
                    ip_addr: peer.ip_addr,
                    tcp_port: peer.tcp_port,
                });
            }
        }

        let conv = ChatConversation {
            chat_id: chat_id.clone(),
            chat_type: "group".into(),
            title: if title.trim().is_empty() {
                format!("加密群聊 ({}人)", members.len())
            } else {
                title.trim().to_string()
            },
            members: members.clone(),
            group_key_b64: group_key_b64.clone(),
            unread_count: 0,
            updated_at_ms: now_millis(),
        };
        self.store.upsert_chat_conversation(&conv)?;

        let node = self.clone();
        let conv_clone = conv.clone();
        let sender_fp = own_id.fingerprint.clone();
        let sender_pid = own_id.peer_id.clone();
        let sender_name = own_prefs.device_name.clone();
        let own_tcp = self.tcp_port;
        tokio::spawn(async move {
            for m in &conv_clone.members {
                if m.peer_id == sender_pid || m.fingerprint.is_empty() {
                    continue;
                }
                let dm_id = derive_direct_chat_id(&sender_pid, &m.peer_id);
                let pair_key = derive_direct_chat_key(&dm_id, &sender_fp, &m.fingerprint);
                let Ok(sealed_group_key) =
                    seal_chat_payload(&pair_key, conv_clone.group_key_b64.as_bytes())
                else {
                    continue;
                };
                let pkt = json!({
                    "packet_kind": "chat_group_invite",
                    "chat_id": conv_clone.chat_id,
                    "title": conv_clone.title,
                    "sender_peer_id": sender_pid,
                    "sender_name": sender_name,
                    "sender_fingerprint": sender_fp,
                    "sender_tcp_port": own_tcp,
                    "members": conv_clone.members,
                    "sealed_group_key": sealed_group_key,
                });
                node.send_json_line_to_peer(&m.peer_id, Some((&m.ip_addr, m.tcp_port)), &pkt)
                    .await;
            }
        });

        Ok(conv)
    }

    pub async fn send_chat_message(
        self: &Arc<Self>,
        chat_id: &str,
        text: &str,
        burn_after_read: bool,
        burn_seconds: u32,
    ) -> Result<ChatMessage, WhooshErrorCode> {
        self.send_chat_internal(chat_id, text, None, burn_after_read, burn_seconds)
            .await
    }

    pub async fn send_chat_file(
        self: &Arc<Self>,
        chat_id: &str,
        file_name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
        burn_after_read: bool,
        burn_seconds: u32,
    ) -> Result<ChatMessage, WhooshErrorCode> {
        let conv = self
            .store
            .get_chat_conversation(chat_id)?
            .ok_or(WhooshErrorCode::Hw404DeviceNotFound)?;
        let own_id = self.store.get_identity()?;
        let safe_name = sanitize_filename(file_name);

        let mut sent_any = false;
        let mut last_err: Option<WhooshErrorCode> = None;
        for m in &conv.members {
            if m.peer_id == own_id.peer_id {
                continue;
            }
            if let Some(live) = self.live_peers.get(&m.peer_id) {
                let d = live.value().device.clone();
                drop(live);
                if !d.ip_addr.is_empty() && d.tcp_port > 0 {
                    if let Some(addr) = parse_host_port(&d.ip_addr, d.tcp_port) {
                        match self
                            .send_chat_attachment_to_addr(
                                addr,
                                &d.peer_id,
                                &d.display_name,
                                &safe_name,
                                &bytes,
                            )
                            .await
                        {
                            Ok(rec) => {
                                if rec.status == whoosh_protocol::TransferStatus::Completed {
                                    sent_any = true;
                                }
                            }
                            Err(err) => {
                                if err == WhooshErrorCode::Sec409EncryptionMismatch {
                                    return Err(err);
                                }
                                last_err = Some(err);
                            }
                        }
                    }
                }
            }
        }
        if !sent_any {
            return Err(last_err.unwrap_or(WhooshErrorCode::Hw404DeviceNotFound));
        }

        let local_saved_path = self.store.get_prefs().ok().and_then(|prefs| {
            let sent_dir = Path::new(&prefs.save_dir).join("sent");
            let _ = std::fs::create_dir_all(&sent_dir);
            let target = crate::store::resolve_non_colliding_path(&sent_dir, &safe_name);
            if std::fs::write(&target, &bytes).is_ok() {
                Some(target.to_string_lossy().to_string())
            } else {
                None
            }
        });

        let attachment = ChatAttachment {
            file_name: safe_name.clone(),
            file_size: bytes.len() as u64,
            mime_type: mime_type.to_string(),
            saved_path: local_saved_path,
            preview_data_url: None,
        };
        let label = format!("[文件] {safe_name}");
        self.send_chat_internal(chat_id, &label, Some(attachment), burn_after_read, burn_seconds)
            .await
    }

    async fn send_chat_internal(
        self: &Arc<Self>,
        chat_id: &str,
        text: &str,
        attachment: Option<ChatAttachment>,
        burn_after_read: bool,
        burn_seconds: u32,
    ) -> Result<ChatMessage, WhooshErrorCode> {
        let trimmed = text.trim();
        if trimmed.is_empty() && attachment.is_none() {
            return Err(WhooshErrorCode::Sig400InvalidRoomFormat);
        }
        let mut conv = self
            .store
            .get_chat_conversation(chat_id)?
            .ok_or(WhooshErrorCode::Hw404DeviceNotFound)?;
        let own_id = self.store.get_identity()?;
        let own_prefs = self.store.get_prefs()?;
        let profile = self.store.get_chat_profile();

        let sent_at_ms = now_millis();
        let msg_id = format!("msg_{}", Uuid::new_v4().simple());
        let eff_burn_secs = if burn_after_read {
            burn_seconds.clamp(3, 300)
        } else {
            0
        };

        let mut wire_attachment = attachment.clone();
        if let Some(ref mut att) = wire_attachment {
            att.saved_path = None;
        }
        let payload = ChatPlaintextPayload {
            text: trimmed.to_string(),
            nickname: profile.nickname.clone(),
            avatar: profile.avatar.clone(),
            avatar_color: profile.avatar_color.clone(),
            burn_after_read,
            burn_seconds: eff_burn_secs,
            sent_at_ms,
            attachment: wire_attachment,
        };
        let payload_bytes =
            serde_json::to_vec(&payload).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;

        let mut remote_count = 0usize;
        let mut delivered_count = 0usize;
        let mut last_err = WhooshErrorCode::Hw404DeviceNotFound;
        for member in &conv.members {
            if member.peer_id == own_id.peer_id {
                continue;
            }
            remote_count += 1;
            let key = if conv.chat_type == "group" {
                derive_group_chat_key(&conv.group_key_b64)
                    .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?
            } else {
                let fp = if !member.fingerprint.is_empty() {
                    member.fingerprint.clone()
                } else {
                    self.find_peer_for_chat(&member.peer_id)
                        .map(|p| p.fingerprint)
                        .unwrap_or_default()
                };
                derive_direct_chat_key(chat_id, &own_id.fingerprint, &fp)
            };
            let sealed_payload = seal_chat_payload(&key, &payload_bytes)
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;

            let mut pkt = json!({
                "packet_kind": "chat_msg",
                "msg_id": msg_id,
                "chat_id": conv.chat_id,
                "chat_type": conv.chat_type,
                "chat_title": conv.title,
                "sender_peer_id": own_id.peer_id,
                "sender_name": own_prefs.device_name,
                "sender_fingerprint": own_id.fingerprint,
                "sender_tcp_port": self.tcp_port,
                "sealed_payload": sealed_payload,
            });
            if conv.chat_type == "group" {
                pkt["members"] = serde_json::to_value(&conv.members).unwrap_or(Value::Null);
            }
            match self
                .send_chat_packet_with_ack(
                    &member.peer_id,
                    Some((&member.ip_addr, member.tcp_port)),
                    &pkt,
                )
                .await
            {
                Ok(()) => {
                    delivered_count += 1;
                }
                Err(e) => {
                    last_err = e;
                    warn!(peer_id = %member.peer_id, ?e, "failed delivering encrypted chat packet");
                }
            }
        }

        if remote_count > 0 && delivered_count == 0 {
            let failed_msg = ChatMessage {
                msg_id,
                chat_id: chat_id.to_string(),
                sender_peer_id: own_id.peer_id,
                sender_nickname: profile.nickname,
                sender_avatar: profile.avatar,
                sender_avatar_color: profile.avatar_color,
                text: trimmed.to_string(),
                encrypted: true,
                burn_after_read,
                burn_seconds: eff_burn_secs,
                revealed_at_ms: None,
                burned: false,
                outgoing: true,
                sent_at_ms,
                attachment,
                read_at_ms: None,
                send_status: "failed".to_string(),
            };
            let _ = self.store.insert_chat_message(&failed_msg);
            conv.updated_at_ms = sent_at_ms;
            let _ = self.store.upsert_chat_conversation(&conv);
            return Err(last_err);
        }

        let msg = ChatMessage {
            msg_id,
            chat_id: chat_id.to_string(),
            sender_peer_id: own_id.peer_id,
            sender_nickname: profile.nickname,
            sender_avatar: profile.avatar,
            sender_avatar_color: profile.avatar_color,
            text: trimmed.to_string(),
            encrypted: true,
            burn_after_read,
            burn_seconds: eff_burn_secs,
            revealed_at_ms: None,
            burned: false,
            outgoing: true,
            sent_at_ms,
            attachment,
            read_at_ms: None,
            send_status: "sent".to_string(),
        };
        self.store.insert_chat_message(&msg)?;
        conv.updated_at_ms = sent_at_ms;
        self.store.upsert_chat_conversation(&conv)?;

        Ok(msg)
    }

    pub fn reveal_burn_message(self: &Arc<Self>, msg_id: &str) -> Option<ChatMessage> {
        let mut msg = self.store.get_chat_message(msg_id).ok().flatten()?;
        if msg.burned {
            return Some(msg);
        }
        let now = now_millis();
        if msg.revealed_at_ms.is_none() {
            msg.revealed_at_ms = Some(now);
            let _ = self.store.mark_chat_message_revealed(msg_id, now);

            let secs = msg.burn_seconds.max(5) as u64;
            let store = self.store.clone();
            let mid = msg.msg_id.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(secs)).await;
                let _ = store.burn_chat_message(&mid);
            });

            if !msg.outgoing {
                let node = self.clone();
                let target_peer_id = msg.sender_peer_id.clone();
                let chat_id = msg.chat_id.clone();
                let mid2 = msg.msg_id.clone();
                let own_id = self.store.get_identity().ok();
                tokio::spawn(async move {
                    let pkt = json!({
                        "packet_kind": "chat_read_ack",
                        "chat_id": chat_id,
                        "msg_id": mid2,
                        "reader_peer_id": own_id.map(|i| i.peer_id).unwrap_or_default(),
                    });
                    node.send_json_line_to_peer(&target_peer_id, None, &pkt).await;
                });
            }
        }
        Some(msg)
    }

    pub fn mark_chat_seen_and_ack(self: &Arc<Self>, chat_id: &str) {
        if chat_id.is_empty() {
            return;
        }
        let unseen = self
            .store
            .list_unseen_incoming_chat_msgs(chat_id)
            .unwrap_or_default();
        if unseen.is_empty() {
            return;
        }
        let now = now_millis();
        let all_ids: Vec<String> = unseen.iter().map(|(id, _)| id.clone()).collect();
        let _ = self.store.mark_chat_messages_read(&all_ids, now, false);

        let mut by_sender: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (msg_id, sender_peer_id) in unseen {
            if !sender_peer_id.is_empty() {
                by_sender.entry(sender_peer_id).or_default().push(msg_id);
            }
        }
        let own_peer_id = self
            .store
            .get_identity()
            .map(|i| i.peer_id)
            .unwrap_or_default();
        let conv_opt = self.store.get_chat_conversation(chat_id).ok().flatten();
        for (sender_peer_id, msg_ids) in by_sender {
            let fallback_hint: Option<(String, u16)> = conv_opt
                .as_ref()
                .and_then(|c| c.members.iter().find(|m| m.peer_id == sender_peer_id))
                .filter(|m| !m.ip_addr.is_empty() && m.tcp_port > 0)
                .map(|m| (m.ip_addr.clone(), m.tcp_port));
            let node = self.clone();
            let cid = chat_id.to_string();
            let reader_id = own_peer_id.clone();
            tokio::spawn(async move {
                let pkt = json!({
                    "packet_kind": "chat_seen_ack",
                    "chat_id": cid,
                    "msg_ids": msg_ids,
                    "reader_peer_id": reader_id,
                });
                let hint = fallback_hint
                    .as_ref()
                    .map(|(ip, port)| (ip.as_str(), *port));
                node.send_json_line_to_peer(&sender_peer_id, hint, &pkt)
                    .await;
            });
        }
    }

    pub fn handle_incoming_chat_packet(self: &Arc<Self>, val: Value, remote_ip: String) {
        let kind = val.get("packet_kind").and_then(|v| v.as_str()).unwrap_or("");
        let Ok(own_id) = self.store.get_identity() else {
            return;
        };
        let Ok(own_prefs) = self.store.get_prefs() else {
            return;
        };

        if kind == "chat_group_invite" {
            let chat_id = val.get("chat_id").and_then(|v| v.as_str()).unwrap_or("");
            let title = val
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("加密群聊");
            let sender_pid = val
                .get("sender_peer_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let sender_fp = val
                .get("sender_fingerprint")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let sealed_key = val
                .get("sealed_group_key")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if chat_id.is_empty() || sender_pid.is_empty() || sealed_key.is_empty() {
                return;
            }
            let dm_id = derive_direct_chat_id(&own_id.peer_id, sender_pid);
            let pair_key = derive_direct_chat_key(&dm_id, &own_id.fingerprint, sender_fp);
            let Ok(raw_key) = open_chat_payload(&pair_key, sealed_key) else {
                return;
            };
            let group_key_b64 = String::from_utf8_lossy(&raw_key).to_string();
            let mut members: Vec<ChatMember> = val
                .get("members")
                .and_then(|m| serde_json::from_value(m.clone()).ok())
                .unwrap_or_default();
            let sender_tcp = val
                .get("sender_tcp_port")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u16;
            for m in &mut members {
                if m.peer_id == sender_pid && m.ip_addr.is_empty() {
                    m.ip_addr = remote_ip.clone();
                    if sender_tcp > 0 {
                        m.tcp_port = sender_tcp;
                    }
                }
            }
            let conv = ChatConversation {
                chat_id: chat_id.to_string(),
                chat_type: "group".into(),
                title: title.to_string(),
                members,
                group_key_b64,
                unread_count: 1,
                updated_at_ms: now_millis(),
            };
            let _ = self.store.upsert_chat_conversation(&conv);
            if !sender_pid.is_empty() && !remote_ip.is_empty() {
                let sname = val
                    .get("sender_name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Whoosh Peer")
                    .to_string();
                self.record_direct_peer(
                    whoosh_protocol::LanBeaconPacket {
                        proto: "whoosh-lan-v1".into(),
                        peer_id: sender_pid.to_string(),
                        display_name: sname,
                        device_type: "desktop".into(),
                        fingerprint: sender_fp.to_string(),
                        tcp_port: sender_tcp,
                        http_port: 0,
                        dnd_enabled: false,
                        sent_at_ms: now_millis(),
                    },
                    remote_ip,
                );
            }
            return;
        }

        if kind == "chat_seen_ack" {
            let msg_ids: Vec<String> = val
                .get("msg_ids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if !msg_ids.is_empty() {
                let _ = self
                    .store
                    .mark_chat_messages_read(&msg_ids, now_millis(), true);
            }
            return;
        }

        if kind == "chat_read_ack" {
            let Some(msg_id) = val.get("msg_id").and_then(|v| v.as_str()) else {
                return;
            };
            if let Ok(Some(msg)) = self.store.get_chat_message(msg_id) {
                if msg.burn_after_read && !msg.burned {
                    let now = now_millis();
                    let _ = self.store.mark_chat_message_revealed(msg_id, now);
                    let store = self.store.clone();
                    let mid = msg_id.to_string();
                    let secs = msg.burn_seconds.max(3) as u64;
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(secs)).await;
                        let _ = store.burn_chat_message(&mid);
                    });
                }
            }
            return;
        }

        if kind == "chat_msg" {
            let msg_id = val.get("msg_id").and_then(|v| v.as_str()).unwrap_or("");
            let raw_chat_id = val.get("chat_id").and_then(|v| v.as_str()).unwrap_or("");
            let chat_type = val
                .get("chat_type")
                .and_then(|v| v.as_str())
                .unwrap_or("direct");
            let sender_pid = val
                .get("sender_peer_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let sender_name = val
                .get("sender_name")
                .and_then(|v| v.as_str())
                .unwrap_or("Whoosh Peer");
            let sender_fp = val
                .get("sender_fingerprint")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let sender_tcp = val
                .get("sender_tcp_port")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u16;
            let sealed_payload = val
                .get("sealed_payload")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if msg_id.is_empty() || raw_chat_id.is_empty() || sender_pid.is_empty() || sealed_payload.is_empty() {
                return;
            }

            let eff_chat_id = if chat_type == "direct" {
                derive_direct_chat_id(&own_id.peer_id, sender_pid)
            } else {
                raw_chat_id.to_string()
            };

            let mut conv = self
                .store
                .get_chat_conversation(&eff_chat_id)
                .ok()
                .flatten();

            let key = if chat_type == "group" {
                let Some(ref c) = conv else {
                    return;
                };
                let Ok(k) = derive_group_chat_key(&c.group_key_b64) else {
                    return;
                };
                k
            } else {
                derive_direct_chat_key(&eff_chat_id, &own_id.fingerprint, sender_fp)
            };

            let Ok(pt_bytes) = open_chat_payload(&key, sealed_payload) else {
                return;
            };
            let Ok(pt) = serde_json::from_slice::<ChatPlaintextPayload>(&pt_bytes) else {
                return;
            };

            let remarks = self.store.get_peer_remarks();
            let display_title = remarks
                .get(sender_pid)
                .cloned()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if !pt.nickname.is_empty() {
                        pt.nickname.clone()
                    } else {
                        sender_name.to_string()
                    }
                });

            let now = now_millis();
            match conv.as_mut() {
                Some(c) => {
                    c.unread_count = c.unread_count.saturating_add(1);
                    c.updated_at_ms = now;
                    if chat_type == "direct" {
                        c.title = display_title.clone();
                        if let Some(m) = c.members.iter_mut().find(|m| m.peer_id == sender_pid) {
                            if !remote_ip.is_empty() {
                                m.ip_addr = remote_ip.clone();
                            }
                            if sender_tcp > 0 {
                                m.tcp_port = sender_tcp;
                            }
                        }
                    }
                    let _ = self.store.upsert_chat_conversation(c);
                }
                None => {
                    let members = vec![
                        ChatMember {
                            peer_id: own_id.peer_id,
                            display_name: own_prefs.device_name,
                            fingerprint: own_id.fingerprint,
                            ip_addr: String::new(),
                            tcp_port: self.tcp_port,
                        },
                        ChatMember {
                            peer_id: sender_pid.to_string(),
                            display_name: display_title.clone(),
                            fingerprint: sender_fp.to_string(),
                            ip_addr: remote_ip.clone(),
                            tcp_port: sender_tcp,
                        },
                    ];
                    let new_conv = ChatConversation {
                        chat_id: eff_chat_id.clone(),
                        chat_type: chat_type.to_string(),
                        title: val
                            .get("chat_title")
                            .and_then(|v| v.as_str())
                            .filter(|_| chat_type == "group")
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| display_title.clone()),
                        members,
                        group_key_b64: String::new(),
                        unread_count: 1,
                        updated_at_ms: now,
                    };
                    let _ = self.store.upsert_chat_conversation(&new_conv);
                }
            }

            if !remote_ip.is_empty() || sender_tcp > 0 {
                self.record_direct_peer(
                    whoosh_protocol::LanBeaconPacket {
                        proto: "whoosh-lan-v1".into(),
                        peer_id: sender_pid.to_string(),
                        display_name: if sender_name.trim().is_empty() {
                            display_title
                        } else {
                            sender_name.to_string()
                        },
                        device_type: "desktop".into(),
                        fingerprint: sender_fp.to_string(),
                        tcp_port: sender_tcp,
                        http_port: 0,
                        dnd_enabled: false,
                        sent_at_ms: now,
                    },
                    remote_ip,
                );
            }

            let mut attachment = pt.attachment;
            if let Some(ref mut att) = attachment {
                att.saved_path = None;
                let safe = sanitize_filename(&att.file_name);
                if let Ok(records) = self.store.list_transfers() {
                    let cutoff = now.saturating_sub(180_000);
                    let stem = Path::new(&safe)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&safe);
                    if let Some(found) = records.into_iter().find(|r| {
                        r.direction == "receive"
                            && r.peer_id == sender_pid
                            && r.created_at_ms >= cutoff
                            && (r.file_name == safe || r.file_name.starts_with(&format!("{stem} (")))
                            && r.saved_path.as_deref().map(|p| Path::new(p).exists()).unwrap_or(false)
                    }) {
                        att.saved_path = found.saved_path;
                    }
                }
                if att.saved_path.is_none() {
                    let candidate = Path::new(&own_prefs.save_dir).join(&safe);
                    if candidate.exists() {
                        att.saved_path = Some(candidate.to_string_lossy().to_string());
                    }
                }
            }

            let msg = ChatMessage {
                msg_id: msg_id.to_string(),
                chat_id: eff_chat_id,
                sender_peer_id: sender_pid.to_string(),
                sender_nickname: if pt.nickname.is_empty() {
                    sender_name.to_string()
                } else {
                    pt.nickname
                },
                sender_avatar: if pt.avatar.is_empty() {
                    "avatar-02".to_string()
                } else {
                    pt.avatar
                },
                sender_avatar_color: if pt.avatar_color.is_empty() {
                    "#EC6E9B".to_string()
                } else {
                    pt.avatar_color
                },
                text: pt.text,
                encrypted: true,
                burn_after_read: pt.burn_after_read,
                burn_seconds: pt.burn_seconds,
                revealed_at_ms: None,
                burned: false,
                outgoing: false,
                sent_at_ms: pt.sent_at_ms,
                attachment,
                read_at_ms: None,
                send_status: "sent".to_string(),
            };
            let _ = self.store.insert_chat_message(&msg);
        }
    }

    pub fn get_chat_state(&self) -> Value {
        let profile = self.store.get_chat_profile();
        let conversations = self.store.list_chat_conversations().unwrap_or_default();
        let messages = self.store.list_chat_messages(None).unwrap_or_default();
        let total_unread: u32 = conversations.iter().map(|c| c.unread_count).sum();
        json!({
            "profile": profile,
            "conversations": conversations,
            "messages": messages,
            "total_unread": total_unread,
        })
    }
}
