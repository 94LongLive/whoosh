use ed25519_dalek::{SigningKey, VerifyingKey};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceIdentity {
    pub peer_id: String,
    pub public_key_hex: String,
    pub secret_key_hex: String,
    pub fingerprint: String,
}

impl DeviceIdentity {
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        Self::from_seed(seed)
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        let signing = SigningKey::from_bytes(&seed);
        let verifying: VerifyingKey = signing.verifying_key();
        let pub_bytes = verifying.to_bytes();
        let digest = Sha256::digest(pub_bytes);
        let fp_hex = hex::encode(&digest[..12]);
        Self {
            peer_id: format!("peer_{}", &fp_hex[..12]),
            public_key_hex: hex::encode(pub_bytes),
            secret_key_hex: hex::encode(seed),
            fingerprint: format!("sha256:{fp_hex}"),
        }
    }
}

/// Detect the real local machine hostname for zero-seed device presentation.
pub fn real_host_display_name() -> String {
    if let Ok(name) = std::env::var("WHOOSH_DEVICE_NAME") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(out) = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    if let Ok(out) = std::process::Command::new("hostname").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout)
                .trim()
                .trim_end_matches(".local")
                .to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "Whoosh Host".to_string())
}

/// Resolve the real user inbox directory (`$HOME/Downloads/whoosh-inbox`) and ensure it exists.
pub fn default_inbox_dir() -> std::path::PathBuf {
    if let Ok(custom) = std::env::var("WHOOSH_INBOX_DIR") {
        let p = std::path::PathBuf::from(custom);
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    let dir = std::path::PathBuf::from(home)
        .join("Downloads")
        .join("whoosh-inbox");
    let _ = std::fs::create_dir_all(&dir);
    dir
}
