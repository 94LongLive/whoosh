use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use whoosh_protocol::{TransferStatus, TransportKind, TrustLevel, WhooshErrorCode, ROOM_TTL_SECS};

use crate::identity::{default_inbox_dir, real_host_display_name, DeviceIdentity};

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerDevice {
    pub peer_id: String,
    pub display_name: String,
    pub device_type: String,
    pub fingerprint: String,
    pub transport: TransportKind,
    pub trust_level: TrustLevel,
    pub network_hint: String,
    pub online: bool,
    pub ip_addr: String,
    pub tcp_port: u16,
    pub http_port: u16,
    pub accent_hex: String,
    pub badge_hex: String,
    #[serde(default)]
    pub remark: String,
    #[serde(default)]
    pub error_message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferRecord {
    pub transfer_id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub direction: String,
    pub file_name: String,
    pub file_size_bytes: u64,
    pub status: TransferStatus,
    pub progress_pct: u8,
    pub speed_mbps: f64,
    pub speed_label: String,
    pub saved_path: Option<String>,
    pub blake3_hex: Option<String>,
    pub created_at_ms: i64,
    #[serde(default)]
    pub received_bytes: u64,
}

fn default_encrypt_file_transfer() -> bool {
    true
}

fn default_lan_discoverable() -> bool {
    true
}

fn default_peer_view_mode() -> String {
    "grid".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopPrefs {
    pub device_name: String,
    pub save_dir: String,
    pub auto_start: bool,
    pub dnd_enabled: bool,
    pub active_skin: String,
    pub floating_island_enabled: bool,
    pub default_target_device: String,
    #[serde(default = "default_encrypt_file_transfer")]
    pub encrypt_file_transfer: bool,
    #[serde(default = "default_lan_discoverable")]
    pub lan_discoverable: bool,
    #[serde(default = "default_peer_view_mode")]
    pub peer_view_mode: String,
    #[serde(default = "default_true")]
    pub notify_on_incoming_file: bool,
    #[serde(default = "default_true")]
    pub auto_focus_on_incoming_file: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeCheckpoint {
    pub offer_id: String,
    pub item_id: u32,
    pub temp_path: String,
    pub received_bytes: u64,
    pub updated_at_ms: i64,
}

pub struct WhooshStore {
    conn: Mutex<Connection>,
}

impl WhooshStore {
    /// Open SQLite storage with ZERO seed/mock data.
    pub fn open(db_path: Option<&Path>) -> Result<Self, WhooshErrorCode> {
        let conn = match db_path {
            Some(path) => {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                Connection::open(path).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?
            }
            None => Connection::open_in_memory().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?,
        };
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<(), WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS trusted_peers (
              peer_id TEXT PRIMARY KEY,
              display_name TEXT NOT NULL,
              device_type TEXT NOT NULL,
              fingerprint TEXT NOT NULL,
              transport TEXT NOT NULL,
              trust_level TEXT NOT NULL,
              network_hint TEXT NOT NULL,
              accent_hex TEXT NOT NULL,
              badge_hex TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS transfer_history (
              transfer_id TEXT PRIMARY KEY,
              peer_id TEXT NOT NULL,
              peer_name TEXT NOT NULL,
              direction TEXT NOT NULL,
              file_name TEXT NOT NULL,
              file_size_bytes INTEGER NOT NULL,
              status TEXT NOT NULL,
              progress_pct INTEGER NOT NULL,
              speed_mbps REAL NOT NULL,
              speed_label TEXT NOT NULL,
              saved_path TEXT,
              blake3_hex TEXT,
              created_at_ms INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS resume_checkpoints (
              offer_id TEXT NOT NULL,
              item_id INTEGER NOT NULL,
              temp_path TEXT NOT NULL,
              received_bytes INTEGER NOT NULL,
              updated_at_ms INTEGER NOT NULL,
              PRIMARY KEY (offer_id, item_id)
            );

            CREATE TABLE IF NOT EXISTS kv_config (
              k TEXT PRIMARY KEY,
              v TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS chat_conversations (
              chat_id TEXT PRIMARY KEY,
              chat_type TEXT NOT NULL,
              title TEXT NOT NULL,
              members_json TEXT NOT NULL,
              group_key_b64 TEXT NOT NULL,
              unread_count INTEGER NOT NULL DEFAULT 0,
              updated_at_ms INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS chat_messages (
              msg_id TEXT PRIMARY KEY,
              chat_id TEXT NOT NULL,
              sender_peer_id TEXT NOT NULL,
              sender_nickname TEXT NOT NULL,
              sender_avatar TEXT NOT NULL,
              sender_avatar_color TEXT NOT NULL,
              text TEXT NOT NULL,
              encrypted INTEGER NOT NULL DEFAULT 1,
              burn_after_read INTEGER NOT NULL DEFAULT 0,
              burn_seconds INTEGER NOT NULL DEFAULT 0,
              revealed_at_ms INTEGER,
              burned INTEGER NOT NULL DEFAULT 0,
              outgoing INTEGER NOT NULL DEFAULT 0,
              sent_at_ms INTEGER NOT NULL,
              attachment_json TEXT,
              read_at_ms INTEGER,
              send_status TEXT NOT NULL DEFAULT 'sent'
            );
            "#,
        )
        .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let _ = conn.execute("ALTER TABLE chat_messages ADD COLUMN attachment_json TEXT", []);
        let _ = conn.execute("ALTER TABLE chat_messages ADD COLUMN read_at_ms INTEGER", []);
        let _ = conn.execute(
            "ALTER TABLE chat_messages ADD COLUMN send_status TEXT NOT NULL DEFAULT 'sent'",
            [],
        );

        let has_id: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM kv_config WHERE k = 'device_identity'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if has_id == 0 {
            let id = DeviceIdentity::generate();
            let json = serde_json::to_string(&id).unwrap();
            conn.execute(
                "INSERT INTO kv_config (k, v) VALUES ('device_identity', ?1)",
                params![json],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        }

        let has_prefs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM kv_config WHERE k = 'desktop_prefs'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if has_prefs == 0 {
            let inbox = default_inbox_dir().to_string_lossy().to_string();
            let prefs = DesktopPrefs {
                device_name: real_host_display_name(),
                save_dir: inbox,
                auto_start: true,
                dnd_enabled: false,
                active_skin: "Periwinkle & Sakura".to_string(),
                floating_island_enabled: false,
                default_target_device: String::new(),
                encrypt_file_transfer: true,
                lan_discoverable: true,
                peer_view_mode: "grid".to_string(),
                notify_on_incoming_file: true,
                auto_focus_on_incoming_file: true,
            };
            let json = serde_json::to_string(&prefs).unwrap();
            conn.execute(
                "INSERT INTO kv_config (k, v) VALUES ('desktop_prefs', ?1)",
                params![json],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        }

        Ok(())
    }

    pub fn get_identity(&self) -> Result<DeviceIdentity, WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let raw: String = conn
            .query_row(
                "SELECT v FROM kv_config WHERE k = 'device_identity'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        serde_json::from_str(&raw).map_err(|_| WhooshErrorCode::Dsk500IoFailure)
    }

    pub fn list_trusted_peers(&self) -> Result<Vec<PeerDevice>, WhooshErrorCode> {
        let remarks = self.get_peer_remarks();
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let mut stmt = conn
            .prepare(
                "SELECT peer_id, display_name, device_type, fingerprint, transport, trust_level, network_hint, accent_hex, badge_hex
                 FROM trusted_peers ORDER BY rowid ASC",
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let rows = stmt
            .query_map([], |row| {
                let tr_s: String = row.get(4)?;
                let tl_s: String = row.get(5)?;
                let pid: String = row.get(0)?;
                Ok(PeerDevice {
                    peer_id: pid.clone(),
                    display_name: row.get(1)?,
                    device_type: row.get(2)?,
                    fingerprint: row.get(3)?,
                    transport: serde_json::from_str(&format!("\"{tr_s}\""))
                        .unwrap_or(TransportKind::LanQuic),
                    trust_level: serde_json::from_str(&format!("\"{tl_s}\""))
                        .unwrap_or(TrustLevel::Unverified),
                    network_hint: row.get(6)?,
                    online: false,
                    ip_addr: String::new(),
                    tcp_port: 0,
                    http_port: 0,
                    accent_hex: row.get(7)?,
                    badge_hex: row.get(8)?,
                    remark: remarks.get(&pid).cloned().unwrap_or_default(),
                    error_message: String::new(),
                })
            })
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|_| WhooshErrorCode::Dsk500IoFailure)?);
        }
        Ok(out)
    }

    pub fn get_peer_remarks(&self) -> HashMap<String, String> {
        self.get_kv_json::<HashMap<String, String>>("peer_remarks")
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn set_peer_remark(
        &self,
        peer_id: &str,
        remark: &str,
    ) -> Result<HashMap<String, String>, WhooshErrorCode> {
        let mut map = self.get_peer_remarks();
        let trimmed = remark.trim();
        if trimmed.is_empty() {
            map.remove(peer_id);
        } else {
            map.insert(peer_id.to_string(), trimmed.to_string());
        }
        self.put_kv_json("peer_remarks", &map)?;
        Ok(map)
    }

    pub(crate) fn with_conn<F, R>(&self, f: F) -> Result<R, WhooshErrorCode>
    where
        F: FnOnce(&Connection) -> Result<R, WhooshErrorCode>,
    {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        f(&conn)
    }

    pub fn upsert_trusted_peer(&self, peer: &PeerDevice) -> Result<(), WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let tr_json = serde_json::to_string(&peer.transport).unwrap();
        let tl_json = serde_json::to_string(&peer.trust_level).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO trusted_peers
             (peer_id, display_name, device_type, fingerprint, transport, trust_level, network_hint, accent_hex, badge_hex)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                peer.peer_id,
                peer.display_name,
                peer.device_type,
                peer.fingerprint,
                tr_json.trim_matches('"'),
                tl_json.trim_matches('"'),
                peer.network_hint,
                peer.accent_hex,
                peer.badge_hex,
            ],
        )
        .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        Ok(())
    }

    pub fn get_peer_trust(&self, peer_id: &str) -> Result<Option<TrustLevel>, WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let mut stmt = conn
            .prepare("SELECT trust_level FROM trusted_peers WHERE peer_id = ?1")
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let mut rows = stmt
            .query(params![peer_id])
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        if let Some(row) = rows.next().map_err(|_| WhooshErrorCode::Dsk500IoFailure)? {
            let tl_s: String = row.get(0).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let tl = serde_json::from_str(&format!("\"{tl_s}\""))
                .unwrap_or(TrustLevel::Unverified);
            return Ok(Some(tl));
        }
        Ok(None)
    }

    pub fn set_peer_trust(
        &self,
        peer_id: &str,
        trust_level: TrustLevel,
        hint: &str,
    ) -> Result<bool, WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let tl_json = serde_json::to_string(&trust_level).unwrap();
        let tl_str = tl_json.trim_matches('"');
        let affected = conn
            .execute(
                "UPDATE trusted_peers SET trust_level = ?1, network_hint = ?2 WHERE peer_id = ?3 OR display_name = ?3",
                params![tl_str, hint, peer_id],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        Ok(affected > 0)
    }

    pub fn delete_trusted_peer(&self, peer_id: &str) -> Result<bool, WhooshErrorCode> {
        let affected = {
            let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            conn.execute(
                "DELETE FROM trusted_peers WHERE peer_id = ?1",
                params![peer_id],
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?
        };
        let _ = self.set_peer_remark(peer_id, "");
        Ok(affected > 0)
    }

    pub fn list_transfers(&self) -> Result<Vec<TransferRecord>, WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let mut stmt = conn
            .prepare(
                "SELECT transfer_id, peer_id, peer_name, direction, file_name, file_size_bytes, status, progress_pct, speed_mbps, speed_label, saved_path, blake3_hex, created_at_ms
                 FROM transfer_history ORDER BY created_at_ms DESC",
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let rows = stmt
            .query_map([], |row| {
                let st_s: String = row.get(6)?;
                let st: TransferStatus = serde_json::from_str(&format!("\"{st_s}\""))
                    .unwrap_or(TransferStatus::Completed);
                let size_u64 = row.get::<_, i64>(5)? as u64;
                Ok(TransferRecord {
                    transfer_id: row.get(0)?,
                    peer_id: row.get(1)?,
                    peer_name: row.get(2)?,
                    direction: row.get(3)?,
                    file_name: row.get(4)?,
                    file_size_bytes: size_u64,
                    status: st,
                    progress_pct: row.get::<_, i64>(7)? as u8,
                    speed_mbps: row.get(8)?,
                    speed_label: row.get(9)?,
                    saved_path: row.get(10)?,
                    blake3_hex: row.get(11)?,
                    created_at_ms: row.get(12)?,
                    received_bytes: if st == TransferStatus::Completed { size_u64 } else { 0 },
                })
            })
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|_| WhooshErrorCode::Dsk500IoFailure)?);
        }
        Ok(out)
    }

    pub fn add_transfer(&self, record: &TransferRecord) -> Result<(), WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let st_json = serde_json::to_string(&record.status).unwrap();
        let st_str = st_json.trim_matches('"');
        conn.execute(
            "INSERT OR REPLACE INTO transfer_history
             (transfer_id, peer_id, peer_name, direction, file_name, file_size_bytes, status, progress_pct, speed_mbps, speed_label, saved_path, blake3_hex, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                record.transfer_id,
                record.peer_id,
                record.peer_name,
                record.direction,
                record.file_name,
                record.file_size_bytes as i64,
                st_str,
                record.progress_pct as i64,
                record.speed_mbps,
                record.speed_label,
                record.saved_path,
                record.blake3_hex,
                record.created_at_ms,
            ],
        )
        .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        Ok(())
    }

    pub fn clear_transfers(&self) -> Result<(), WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        conn.execute("DELETE FROM transfer_history", [])
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        Ok(())
    }

    pub fn delete_transfers(
        &self,
        ids: &[String],
        delete_local_files: bool,
    ) -> Result<usize, WhooshErrorCode> {
        if ids.is_empty() {
            return Ok(0);
        }
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        if delete_local_files {
            for id in ids {
                if let Ok(Some(path)) = conn.query_row(
                    "SELECT saved_path FROM transfer_history WHERE transfer_id = ?1",
                    params![id],
                    |r| r.get::<_, Option<String>>(0),
                ) {
                    if !path.is_empty() {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
        }
        let mut removed = 0usize;
        for id in ids {
            removed += conn
                .execute(
                    "DELETE FROM transfer_history WHERE transfer_id = ?1",
                    params![id],
                )
                .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        }
        Ok(removed)
    }

    pub fn get_checkpoint(&self, offer_id: &str, item_id: u32) -> Result<Option<ResumeCheckpoint>, WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let cutoff = now_millis() - (ROOM_TTL_SECS as i64 * 1000);
        let _ = conn.execute(
            "DELETE FROM resume_checkpoints WHERE updated_at_ms < ?1",
            params![cutoff],
        );
        let mut stmt = conn
            .prepare(
                "SELECT offer_id, item_id, temp_path, received_bytes, updated_at_ms
                 FROM resume_checkpoints WHERE offer_id = ?1 AND item_id = ?2",
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let mut rows = stmt
            .query(params![offer_id, item_id as i64])
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        if let Some(row) = rows.next().map_err(|_| WhooshErrorCode::Dsk500IoFailure)? {
            return Ok(Some(ResumeCheckpoint {
                offer_id: row.get(0).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?,
                item_id: row.get::<_, i64>(1).map_err(|_| WhooshErrorCode::Dsk500IoFailure)? as u32,
                temp_path: row.get(2).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?,
                received_bytes: row.get::<_, i64>(3).map_err(|_| WhooshErrorCode::Dsk500IoFailure)? as u64,
                updated_at_ms: row.get(4).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?,
            }));
        }
        Ok(None)
    }

    pub fn upsert_checkpoint(&self, cp: &ResumeCheckpoint) -> Result<(), WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        conn.execute(
            "INSERT OR REPLACE INTO resume_checkpoints (offer_id, item_id, temp_path, received_bytes, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                cp.offer_id,
                cp.item_id as i64,
                cp.temp_path,
                cp.received_bytes as i64,
                cp.updated_at_ms,
            ],
        )
        .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        Ok(())
    }

    pub fn delete_checkpoint(&self, offer_id: &str, item_id: u32) -> Result<(), WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        conn.execute(
            "DELETE FROM resume_checkpoints WHERE offer_id = ?1 AND item_id = ?2",
            params![offer_id, item_id as i64],
        )
        .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        Ok(())
    }

    pub fn get_prefs(&self) -> Result<DesktopPrefs, WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let raw: String = conn
            .query_row(
                "SELECT v FROM kv_config WHERE k = 'desktop_prefs'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        serde_json::from_str(&raw).map_err(|_| WhooshErrorCode::Dsk500IoFailure)
    }

    pub fn save_prefs(&self, prefs: &DesktopPrefs) -> Result<(), WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let json = serde_json::to_string(prefs).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        conn.execute(
            "INSERT OR REPLACE INTO kv_config (k, v) VALUES ('desktop_prefs', ?1)",
            params![json],
        )
        .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        Ok(())
    }

    pub fn get_kv_json<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<Option<T>, WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let mut stmt = conn
            .prepare("SELECT v FROM kv_config WHERE k = ?1")
            .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let mut rows = stmt.query(params![key]).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        if let Some(row) = rows.next().map_err(|_| WhooshErrorCode::Dsk500IoFailure)? {
            let raw: String = row.get(0).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            let parsed = serde_json::from_str(&raw).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
            return Ok(Some(parsed));
        }
        Ok(None)
    }

    pub fn put_kv_json<T: Serialize>(&self, key: &str, value: &T) -> Result<(), WhooshErrorCode> {
        let conn = self.conn.lock().map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        let json = serde_json::to_string(value).map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        conn.execute(
            "INSERT OR REPLACE INTO kv_config (k, v) VALUES (?1, ?2)",
            params![key, json],
        )
        .map_err(|_| WhooshErrorCode::Dsk500IoFailure)?;
        Ok(())
    }
}

/// Sanitize peer-supplied filename against path traversal (`BR-303`) and auto-rename collisions.
pub fn sanitize_filename(raw_name: &str) -> String {
    let stripped = raw_name
        .replace('\\', "/")
        .split('/')
        .rfind(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .unwrap_or("unnamed_file")
        .chars()
        .filter(|c| !c.is_control() && *c != '\0')
        .collect::<String>()
        .trim_matches('.')
        .to_string();

    if stripped.is_empty() {
        "unnamed_file".to_string()
    } else {
        stripped
    }
}

pub fn resolve_non_colliding_path(dir: &Path, raw_name: &str) -> PathBuf {
    let safe_name = sanitize_filename(raw_name);
    let candidate = dir.join(&safe_name);
    if !candidate.exists() {
        return candidate;
    }

    let path_obj = Path::new(&safe_name);
    let stem = path_obj
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&safe_name);
    let ext = path_obj.extension().and_then(|e| e.to_str());

    for idx in 1..=9999u32 {
        let next_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
            _ => format!("{stem} ({idx})"),
        };
        let p = dir.join(next_name);
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}_{}.bin", now_millis()))
}
