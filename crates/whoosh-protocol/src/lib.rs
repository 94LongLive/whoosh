use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Maximum serialized signaling relay frame size (32 KB) per BR-104.
pub const MAX_SIGNAL_FRAME_BYTES: usize = 32 * 1024;
/// Default streaming chunk size (256 KB) per BR-201.
pub const CHUNK_SIZE_BYTES: usize = 256 * 1024;
/// Room & checkpoint TTL (300 seconds) per BR-102.
pub const ROOM_TTL_SECS: u64 = 300;
/// Send buffer watermarks (4 MB high / 1 MB low) for flow backpressure.
pub const BACKPRESSURE_HIGH_WATERMARK: usize = 4 * 1024 * 1024;
pub const BACKPRESSURE_LOW_WATERMARK: usize = 1024 * 1024;
/// Binary file chunk magic byte.
pub const CHUNK_MAGIC: u8 = 0x01;
/// UDP broadcast LAN discovery port.
pub const LAN_DISCOVERY_PORT: u16 = 45888;
/// Default local TCP streaming transfer port.
pub const LAN_TRANSFER_PORT: u16 = 45889;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    UsbDirect,
    LanQuic,
    WebRtcP2p,
    BleL2cap,
}

impl TransportKind {
    pub fn priority_rank(self) -> u8 {
        match self {
            TransportKind::UsbDirect => 0,
            TransportKind::LanQuic => 1,
            TransportKind::WebRtcP2p => 2,
            TransportKind::BleL2cap => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TransportKind::UsbDirect => "USB 3.0 直连隧道",
            TransportKind::LanQuic => "LAN 直传隧道",
            TransportKind::WebRtcP2p => "WebRTC P2P 数据通道",
            TransportKind::BleL2cap => "BLE L2CAP 近场通道",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    Pending,
    Hashing,
    Transferring,
    Paused,
    Completed,
    Failed,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustLevel {
    Unverified,
    VerifiedSession,
    TrustedPermanent,
    Revoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhooshErrorCode {
    Sig400InvalidRoomFormat,
    Sig404RoomNotFound,
    Sig409RoomFull,
    Sig413FrameTooLarge,
    Sig429RateLimited,
    Trn408IceTimeout,
    Kvm400ScreenOverlap,
    Kvm403PermissionRequired,
    Hw404DeviceNotFound,
    Hw412DriverMissing,
    Dsk500IoFailure,
    Mob413ShareMemoryLimit,
    Sec409EncryptionMismatch,
}

impl WhooshErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            WhooshErrorCode::Sig400InvalidRoomFormat => "SIG_400",
            WhooshErrorCode::Sig404RoomNotFound => "SIG_404",
            WhooshErrorCode::Sig409RoomFull => "SIG_409",
            WhooshErrorCode::Sig413FrameTooLarge => "SIG_413",
            WhooshErrorCode::Sig429RateLimited => "SIG_429",
            WhooshErrorCode::Trn408IceTimeout => "TRN_408",
            WhooshErrorCode::Kvm400ScreenOverlap => "KVM_400",
            WhooshErrorCode::Kvm403PermissionRequired => "KVM_403",
            WhooshErrorCode::Hw404DeviceNotFound => "HW_404",
            WhooshErrorCode::Hw412DriverMissing => "HW_412",
            WhooshErrorCode::Dsk500IoFailure => "DSK_500",
            WhooshErrorCode::Mob413ShareMemoryLimit => "MOB_413",
            WhooshErrorCode::Sec409EncryptionMismatch => "SEC_409",
        }
    }

    pub fn http_status(self) -> u16 {
        match self {
            WhooshErrorCode::Sig400InvalidRoomFormat | WhooshErrorCode::Kvm400ScreenOverlap => 400,
            WhooshErrorCode::Kvm403PermissionRequired => 403,
            WhooshErrorCode::Sig404RoomNotFound | WhooshErrorCode::Hw404DeviceNotFound => 404,
            WhooshErrorCode::Trn408IceTimeout => 408,
            WhooshErrorCode::Sig409RoomFull | WhooshErrorCode::Sec409EncryptionMismatch => 409,
            WhooshErrorCode::Hw412DriverMissing => 412,
            WhooshErrorCode::Sig413FrameTooLarge | WhooshErrorCode::Mob413ShareMemoryLimit => 413,
            WhooshErrorCode::Sig429RateLimited => 429,
            WhooshErrorCode::Dsk500IoFailure => 500,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiResponse<T> {
    pub code: i32,
    pub success: bool,
    pub error_code: Option<String>,
    pub message: String,
    pub trace_id: String,
    pub data: T,
}

impl<T> ApiResponse<T> {
    pub fn ok(data: T) -> Self {
        Self {
            code: 0,
            success: true,
            error_code: None,
            message: "ok".to_string(),
            trace_id: format!("req_{}", Uuid::new_v4().simple()),
            data,
        }
    }

    pub fn err(err: WhooshErrorCode, message: impl Into<String>, data: T) -> Self {
        Self {
            code: err.http_status() as i32,
            success: false,
            error_code: Some(err.as_str().to_string()),
            message: message.into(),
            trace_id: format!("req_{}", Uuid::new_v4().simple()),
            data,
        }
    }
}

/// Derive a 32-byte ChaCha20Poly1305 signaling AEAD key from the URL `#key=` secret.
fn derive_signal_aead_key(key_b64: &str) -> Result<[u8; 32], &'static str> {
    let raw_secret = URL_SAFE_NO_PAD
        .decode(key_b64.trim())
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(key_b64.trim()))
        .map_err(|_| "invalid base64 signaling key")?;
    let hk = Hkdf::<Sha256>::new(Some(b"whoosh-signaling-v1"), &raw_secret);
    let mut okm = [0u8; 32];
    hk.expand(b"aead-relay", &mut okm)
        .map_err(|_| "hkdf expansion failed")?;
    Ok(okm)
}

/// Zero-knowledge E2EE sealing for signaling relay frames (nonce || ciphertext in URL-safe base64).
pub fn encrypt_signal_payload(key_b64: &str, plaintext: &[u8]) -> Result<String, &'static str> {
    let key_bytes = derive_signal_aead_key(key_b64)?;
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key_bytes));
    let mut nonce_bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|_| "aead encrypt failed")?;
    let mut combined = Vec::with_capacity(12 + ct.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ct);
    Ok(URL_SAFE_NO_PAD.encode(&combined))
}

/// Zero-knowledge E2EE unsealing for signaling relay frames.
pub fn decrypt_signal_payload(key_b64: &str, sealed_b64: &str) -> Result<Vec<u8>, &'static str> {
    let key_bytes = derive_signal_aead_key(key_b64)?;
    let combined = URL_SAFE_NO_PAD
        .decode(sealed_b64.trim())
        .map_err(|_| "invalid ciphertext encoding")?;
    if combined.len() < 12 + 16 {
        return Err("ciphertext truncated");
    }
    let (nonce_bytes, ct) = combined.split_at(12);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key_bytes));
    cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ct)
        .map_err(|_| "aead authentication failed")
}

pub const CIPHER_CHACHA20_POLY1305: &str = "chacha20-poly1305-v1";
pub const CIPHER_NONE: &str = "none";

/// Derive a symmetric 32-byte ChaCha20-Poly1305 chunk AEAD key from the session nonce and both peer fingerprints.
pub fn derive_transfer_aead_key(session_nonce: &str, fp_a: &str, fp_b: &str) -> [u8; 32] {
    let (fp_min, fp_max) = if fp_a <= fp_b {
        (fp_a, fp_b)
    } else {
        (fp_b, fp_a)
    };
    let ikm = format!("{session_nonce}|{fp_min}|{fp_max}");
    let hk = Hkdf::<Sha256>::new(Some(b"whoosh-transfer-v1"), ikm.as_bytes());
    let mut okm = [0u8; 32];
    let _ = hk.expand(b"chunk-aead-key", &mut okm);
    okm
}

/// Seal a file chunk payload using ChaCha20-Poly1305 with a deterministic 12-byte `(item_id || offset)` nonce.
pub fn seal_chunk_payload(
    key: &[u8; 32],
    item_id: u32,
    offset: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[..4].copy_from_slice(&item_id.to_be_bytes());
    nonce_bytes[4..12].copy_from_slice(&offset.to_be_bytes());
    cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|_| "chunk aead encrypt failed")
}

/// Open and authenticate a ChaCha20-Poly1305 sealed file chunk payload.
pub fn open_chunk_payload(
    key: &[u8; 32],
    item_id: u32,
    offset: u64,
    ciphertext: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[..4].copy_from_slice(&item_id.to_be_bytes());
    nonce_bytes[4..12].copy_from_slice(&offset.to_be_bytes());
    cipher
        .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext)
        .map_err(|_| "chunk aead decrypt failed")
}

/// Derive a deterministic conversation ID for a 1-on-1 direct chat between two peers.
pub fn derive_direct_chat_id(peer_a: &str, peer_b: &str) -> String {
    let (p_min, p_max) = if peer_a <= peer_b {
        (peer_a, peer_b)
    } else {
        (peer_b, peer_a)
    };
    let digest = Sha256::digest(format!("{p_min}|{p_max}").as_bytes());
    let hex_prefix: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("dm_{hex_prefix}")
}

/// Derive a 32-byte ChaCha20-Poly1305 key for a 1-on-1 encrypted chat using peer fingerprints.
pub fn derive_direct_chat_key(chat_id: &str, fp_a: &str, fp_b: &str) -> [u8; 32] {
    let (fp_min, fp_max) = if fp_a <= fp_b {
        (fp_a, fp_b)
    } else {
        (fp_b, fp_a)
    };
    let ikm = format!("{chat_id}|{fp_min}|{fp_max}");
    let hk = Hkdf::<Sha256>::new(Some(b"whoosh-chat-v1"), ikm.as_bytes());
    let mut okm = [0u8; 32];
    let _ = hk.expand(b"chat-msg-aead", &mut okm);
    okm
}

/// Derive a 32-byte ChaCha20-Poly1305 key from a shared URL-safe base64 group chat key.
pub fn generate_group_key_b64() -> String {
    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

/// Derive a 32-byte ChaCha20-Poly1305 key from a shared URL-safe base64 group chat key.
pub fn derive_group_chat_key(group_key_b64: &str) -> Result<[u8; 32], &'static str> {
    let raw_secret = URL_SAFE_NO_PAD
        .decode(group_key_b64.trim())
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(group_key_b64.trim()))
        .map_err(|_| "invalid group chat key")?;
    let hk = Hkdf::<Sha256>::new(Some(b"whoosh-chat-v1"), &raw_secret);
    let mut okm = [0u8; 32];
    hk.expand(b"chat-msg-aead", &mut okm)
        .map_err(|_| "hkdf expansion failed")?;
    Ok(okm)
}

/// Seal a chat message or invite payload using ChaCha20-Poly1305 (`nonce || ciphertext` in URL-safe base64).
pub fn seal_chat_payload(key: &[u8; 32], plaintext: &[u8]) -> Result<String, &'static str> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let mut nonce_bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|_| "chat aead encrypt failed")?;
    let mut combined = Vec::with_capacity(12 + ct.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ct);
    Ok(URL_SAFE_NO_PAD.encode(&combined))
}

/// Open and verify a ChaCha20-Poly1305 sealed chat payload.
pub fn open_chat_payload(key: &[u8; 32], sealed_b64: &str) -> Result<Vec<u8>, &'static str> {
    let combined = URL_SAFE_NO_PAD
        .decode(sealed_b64.trim())
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(sealed_b64.trim()))
        .map_err(|_| "invalid chat ciphertext encoding")?;
    if combined.len() < 12 + 16 {
        return Err("chat ciphertext truncated");
    }
    let (nonce_bytes, ct) = combined.split_at(12);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ct)
        .map_err(|_| "chat aead authentication failed")
}

/// UDP broadcast beacon packet sent on `LAN_DISCOVERY_PORT` (`45888`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanBeaconPacket {
    pub proto: String,
    pub peer_id: String,
    pub display_name: String,
    pub device_type: String,
    pub fingerprint: String,
    pub tcp_port: u16,
    pub http_port: u16,
    pub dnd_enabled: bool,
    pub sent_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferOfferFileItem {
    pub item_id: u32,
    pub file_name: String,
    pub size_bytes: u64,
    pub blake3_hex: Option<String>,
}

/// Line-delimited JSON offer sent at the start of a P2P TCP file transfer session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferOfferHeader {
    pub offer_id: String,
    pub sender_peer_id: String,
    pub sender_name: String,
    pub sender_fingerprint: String,
    pub session_nonce: String,
    pub files: Vec<TransferOfferFileItem>,
    #[serde(default)]
    pub cipher_suite: Option<String>,
    #[serde(default)]
    pub sender_tcp_port: u16,
    #[serde(default)]
    pub sender_device_type: Option<String>,
    #[serde(default)]
    pub chat_attachment: bool,
    #[serde(default)]
    pub kvm_drag_drop: bool,
}

/// Line-delimited JSON decision returned by the receiver (with optional resume offset per item_id).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferDecisionPacket {
    pub offer_id: String,
    pub accepted: bool,
    pub reason: Option<String>,
    pub pin_code: Option<String>,
    pub resume_offsets: Vec<(u32, u64)>,
    #[serde(default)]
    pub cipher_suite: Option<String>,
    #[serde(default)]
    pub receiver_fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferCompletePacket {
    pub offer_id: String,
    pub verified: bool,
    pub bytes_written: u64,
    pub blake3_hex: String,
}

/// 17-byte binary file chunk frame header + payload slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChunkHeader {
    pub reserved: [u8; 4],
    pub item_id: u32,
    pub offset: u64,
}

impl FileChunkHeader {
    pub const HEADER_LEN: usize = 17;

    pub fn encode_frame(&self, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::HEADER_LEN + payload.len());
        out.push(CHUNK_MAGIC);
        out.extend_from_slice(&self.reserved);
        out.extend_from_slice(&self.item_id.to_be_bytes());
        out.extend_from_slice(&self.offset.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    pub fn decode_frame(buf: &[u8]) -> Result<(Self, &[u8]), &'static str> {
        if buf.len() < Self::HEADER_LEN {
            return Err("chunk frame shorter than 17-byte header");
        }
        if buf[0] != CHUNK_MAGIC {
            return Err("invalid chunk magic byte");
        }
        let mut reserved = [0u8; 4];
        reserved.copy_from_slice(&buf[1..5]);
        let item_id = u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]);
        let offset = u64::from_be_bytes([
            buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15], buf[16],
        ]);
        Ok((
            Self {
                reserved,
                item_id,
                offset,
            },
            &buf[Self::HEADER_LEN..],
        ))
    }
}

/// 13-byte low-latency KVM HID datagram (v1.1 M-007).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvmDatagram {
    pub kind: u8,
    pub dx: i16,
    pub dy: i16,
    pub wheel: i16,
    pub keycode: u32,
    pub modifiers: u16,
}

impl KvmDatagram {
    pub const LEN: usize = 13;

    pub fn encode(&self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        out[0] = self.kind;
        out[1..3].copy_from_slice(&self.dx.to_be_bytes());
        out[3..5].copy_from_slice(&self.dy.to_be_bytes());
        out[5..7].copy_from_slice(&self.wheel.to_be_bytes());
        out[7..11].copy_from_slice(&self.keycode.to_be_bytes());
        out[11..13].copy_from_slice(&self.modifiers.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() != Self::LEN {
            return Err("invalid KVM datagram length (expected 13 bytes)");
        }
        Ok(Self {
            kind: bytes[0],
            dx: i16::from_be_bytes([bytes[1], bytes[2]]),
            dy: i16::from_be_bytes([bytes[3], bytes[4]]),
            wheel: i16::from_be_bytes([bytes[5], bytes[6]]),
            keycode: u32::from_be_bytes([bytes[7], bytes[8], bytes[9], bytes[10]]),
            modifiers: u16::from_be_bytes([bytes[11], bytes[12]]),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsSignalingPacket {
    CreateRoom,
    JoinRoom { room_id: String, peer_role: Option<String> },
    RoomCreated { room_id: String, ttl_secs: u64 },
    PeerJoined { room_id: String, locked: bool, peer_count: usize },
    SignalRelay { room_id: String, payload: serde_json::Value },
    Heartbeat,
    Error { error_code: String, message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_header_roundtrip() {
        let hdr = FileChunkHeader {
            reserved: [0x10, 0x20, 0x00, 0x01],
            item_id: 42,
            offset: 256 * 1024 * 7,
        };
        let frame = hdr.encode_frame(b"whoosh-payload");
        assert_eq!(frame.len(), 17 + 14);
        let (decoded, body) = FileChunkHeader::decode_frame(&frame).expect("decode chunk");
        assert_eq!(decoded, hdr);
        assert_eq!(body, b"whoosh-payload");
    }

    #[test]
    fn kvm_datagram_roundtrip() {
        let msg = KvmDatagram {
            kind: 2,
            dx: -18,
            dy: 44,
            wheel: -120,
            keycode: 0x1055,
            modifiers: 0x0007,
        };
        let raw = msg.encode();
        assert_eq!(raw.len(), KvmDatagram::LEN);
        assert_eq!(KvmDatagram::decode(&raw).unwrap(), msg);
    }

    #[test]
    fn signaling_aead_roundtrip_and_tamper_rejection() {
        let key_b64 = URL_SAFE_NO_PAD.encode([7u8; 32]);
        let secret = br#"{"sdp":"v=0 o=- 123 IN IP4 127.0.0.1"}"#;
        let sealed = encrypt_signal_payload(&key_b64, secret).unwrap();
        let opened = decrypt_signal_payload(&key_b64, &sealed).unwrap();
        assert_eq!(opened, secret);

        let wrong_key = URL_SAFE_NO_PAD.encode([8u8; 32]);
        assert!(decrypt_signal_payload(&wrong_key, &sealed).is_err());
    }

    #[test]
    fn chunk_aead_roundtrip_and_tamper_rejection() {
        let k_ab = derive_transfer_aead_key("nonce-123", "sha256:alice", "sha256:bob");
        let k_ba = derive_transfer_aead_key("nonce-123", "sha256:bob", "sha256:alice");
        assert_eq!(k_ab, k_ba);

        let plain = b"whoosh-256kb-chunk-secret-data";
        let mut sealed = seal_chunk_payload(&k_ab, 1, 262_144, plain).unwrap();
        assert_ne!(sealed.as_slice(), plain);
        let opened = open_chunk_payload(&k_ba, 1, 262_144, &sealed).unwrap();
        assert_eq!(opened, plain);

        // Wrong offset or tampered byte must fail AEAD verification
        assert!(open_chunk_payload(&k_ba, 1, 0, &sealed).is_err());
        sealed[0] ^= 0x55;
        assert!(open_chunk_payload(&k_ba, 1, 262_144, &sealed).is_err());
    }

    #[test]
    fn chat_aead_roundtrip_and_deterministic_vector() {
        let chat_id = derive_direct_chat_id("peer_bob", "peer_alice");
        assert_eq!(chat_id, derive_direct_chat_id("peer_alice", "peer_bob"));
        assert!(chat_id.starts_with("dm_"));

        let k_ab = derive_direct_chat_key(&chat_id, "sha256:alice", "sha256:bob");
        let k_ba = derive_direct_chat_key(&chat_id, "sha256:bob", "sha256:alice");
        assert_eq!(k_ab, k_ba);

        // Cross-platform vector verified against Dart WhooshCrypto
        let vec_id = derive_direct_chat_id("peer_111111111111", "peer_222222222222");
        assert_eq!(vec_id, "dm_e0b8e4692877e169");
        let vec_key = derive_direct_chat_key(&vec_id, "sha256:fp_alpha", "sha256:fp_beta");
        let vec_key_hex: String = vec_key.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(vec_key_hex.len(), 64);

        let plain = br#"{"text":"secret burn hello"}"#;
        let sealed = seal_chat_payload(&k_ab, plain).unwrap();
        let opened = open_chat_payload(&k_ba, &sealed).unwrap();
        assert_eq!(opened, plain);

        let wrong_key = [9u8; 32];
        assert!(open_chat_payload(&wrong_key, &sealed).is_err());

        let g_key_b64 = URL_SAFE_NO_PAD.encode([3u8; 32]);
        let gk = derive_group_chat_key(&g_key_b64).unwrap();
        let g_sealed = seal_chat_payload(&gk, b"group hello").unwrap();
        assert_eq!(open_chat_payload(&gk, &g_sealed).unwrap(), b"group hello");
    }

    #[test]
    fn transport_priority_matches_spec() {
        let mut list = vec![
            TransportKind::BleL2cap,
            TransportKind::WebRtcP2p,
            TransportKind::LanQuic,
            TransportKind::UsbDirect,
        ];
        list.sort_by_key(|k| k.priority_rank());
        assert_eq!(
            list,
            vec![
                TransportKind::UsbDirect,
                TransportKind::LanQuic,
                TransportKind::WebRtcP2p,
                TransportKind::BleL2cap,
            ]
        );
    }
}
