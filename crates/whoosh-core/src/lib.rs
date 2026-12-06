pub mod chat;
pub mod identity;
pub mod kvm;
pub mod lan_p2p;
pub mod store;

use rand::RngCore;
use whoosh_protocol::TransportKind;

pub use chat::{ChatAttachment, ChatConversation, ChatMember, ChatMessage, ChatProfile};

pub use identity::{default_inbox_dir, real_host_display_name, DeviceIdentity};
pub use kvm::{is_kvm_eligible_device_type, KvmActiveSession, KvmPeerProbe, KvmSessionOffer};
pub use lan_p2p::{
    beacon_from_mdns_properties, bind_dual_stack_tcp_listener, build_mdns_properties,
    derive_tofu_pin, format_host_port, format_speed_label, normalize_ip_addr, parse_host_port,
    parse_ip_literal, DesktopIncomingAlert, IncomingClipboardView, LanStreamStartOutcome,
    LiveDiscoveredPeer, OutgoingPairView, PendingTofuOfferView, WhooshCoreNode,
    WhooshProbePeerInfo, MDNS_SERVICE_TYPE,
};
pub use store::{
    now_millis, resolve_non_colliding_path, sanitize_filename, DesktopPrefs, PeerDevice,
    ResumeCheckpoint, TransferRecord, WhooshStore,
};

/// Generate a 22-character URL-safe 128-bit+ CSPRNG room ID (`BR-101`).
pub fn generate_room_id() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut entropy = [0u8; 22];
    rand::rngs::OsRng.fill_bytes(&mut entropy);
    entropy
        .iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect()
}

pub fn is_valid_room_id(room_id: &str) -> bool {
    let len = room_id.len();
    (16..=64).contains(&len)
        && room_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Select optimal transport channel according to `UsbDirect > LanQuic > WebRtcP2p > BleL2cap`.
pub fn select_best_transport(available: &[TransportKind]) -> Option<TransportKind> {
    available.iter().copied().min_by_key(|t| t.priority_rank())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use uuid::Uuid;
    use whoosh_protocol::{TransferStatus, TrustLevel};

    #[test]
    fn store_has_zero_seed_data_and_generates_real_ed25519_identity() {
        let store = WhooshStore::open(None).unwrap();
        assert!(store.list_trusted_peers().unwrap().is_empty());
        assert!(store.list_transfers().unwrap().is_empty());
        let id = store.get_identity().unwrap();
        assert!(id.peer_id.starts_with("peer_"));
        assert!(id.fingerprint.starts_with("sha256:"));
    }

    #[test]
    fn room_id_csprng_and_pin_symmetry() {
        let r1 = generate_room_id();
        let r2 = generate_room_id();
        assert_eq!(r1.len(), 22);
        assert_ne!(r1, r2);
        assert!(is_valid_room_id(&r1));

        let p_ab = derive_tofu_pin(b"tls-export-xyz", b"pk-alice", b"pk-bob");
        let p_ba = derive_tofu_pin(b"tls-export-xyz", b"pk-bob", b"pk-alice");
        assert_eq!(p_ab, p_ba);
    }

    #[test]
    fn safe_filename_and_collision_rename() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(r"..\secret\photo.heic"), "photo.heic");

        let tmp = std::env::temp_dir().join(format!("whoosh_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let first = resolve_non_colliding_path(&tmp, "report.pdf");
        std::fs::write(&first, b"1").unwrap();
        let second = resolve_non_colliding_path(&tmp, "../report.pdf");
        assert_eq!(second.file_name().unwrap().to_str().unwrap(), "report (1).pdf");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn real_tcp_chunked_transfer_verifies_blake3_and_writes_disk() {
        let tmp_inbox = std::env::temp_dir().join(format!("whoosh_inbox_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_inbox).unwrap();

        let rx_store = Arc::new(WhooshStore::open(None).unwrap());
        let mut rx_prefs = rx_store.get_prefs().unwrap();
        rx_prefs.save_dir = tmp_inbox.to_string_lossy().to_string();
        rx_store.save_prefs(&rx_prefs).unwrap();

        let tx_store = Arc::new(WhooshStore::open(None).unwrap());
        let tx_id = tx_store.get_identity().unwrap();

        // Pre-trust sender in receiver store for silent receive path
        rx_store
            .upsert_trusted_peer(&PeerDevice {
                peer_id: tx_id.peer_id.clone(),
                display_name: "Sender Test".into(),
                device_type: "desktop".into(),
                fingerprint: tx_id.fingerprint.clone(),
                transport: TransportKind::LanQuic,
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

        let rx_node = WhooshCoreNode::start(rx_store.clone(), 0, 0, false)
            .await
            .unwrap();
        let tx_node = WhooshCoreNode::start(tx_store.clone(), 0, 0, false)
            .await
            .unwrap();

        // > 512 KB payload to exercise multi-chunk 256 KB streaming + EOF
        let payload = vec![0x5Au8; 640 * 1024];
        let rx_addr: SocketAddr = format!("127.0.0.1:{}", rx_node.tcp_port).parse().unwrap();
        let rx_id = rx_store.get_identity().unwrap();

        let tx_rec = tx_node
            .send_bytes_to_addr(rx_addr, &rx_id.peer_id, "Receiver Test", "real_payload.bin", &payload)
            .await
            .unwrap();
        assert_eq!(tx_rec.status, TransferStatus::Completed);
        assert_eq!(tx_rec.file_size_bytes, payload.len() as u64);

        let rx_history = rx_store.list_transfers().unwrap();
        assert_eq!(rx_history.len(), 1);
        assert_eq!(rx_history[0].status, TransferStatus::Completed);
        let saved_bytes = std::fs::read(rx_history[0].saved_path.as_ref().unwrap()).unwrap();
        assert_eq!(saved_bytes, payload);

        std::fs::remove_dir_all(&tmp_inbox).unwrap();
    }

    #[tokio::test]
    async fn proactive_tofu_pair_and_multifile_batch_transfer() {
        let tmp_inbox = std::env::temp_dir().join(format!("whoosh_batch_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_inbox).unwrap();

        let rx_store = Arc::new(WhooshStore::open(None).unwrap());
        let mut rx_prefs = rx_store.get_prefs().unwrap();
        rx_prefs.save_dir = tmp_inbox.to_string_lossy().to_string();
        rx_store.save_prefs(&rx_prefs).unwrap();

        let tx_store = Arc::new(WhooshStore::open(None).unwrap());
        let rx_node = WhooshCoreNode::start(rx_store.clone(), 0, 0, false).await.unwrap();
        rx_node.require_accept_for_trusted.store(true, std::sync::atomic::Ordering::Relaxed);
        let tx_node = WhooshCoreNode::start(tx_store.clone(), 0, 0, false).await.unwrap();

        let rx_id = rx_store.get_identity().unwrap();
        rx_node.store.get_prefs().unwrap();
        tx_node.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: rx_id.peer_id.clone(),
                display_name: "Rx Batch Phone".into(),
                device_type: "mobile".into(),
                fingerprint: rx_id.fingerprint.clone(),
                tcp_port: rx_node.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        // 1. Proactive TOFU pairing (no files)
        let pair_view = tx_node.start_pair_verification(&rx_id.peer_id).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        let rx_pending = rx_node.list_pending_offers();
        assert_eq!(rx_pending.len(), 1);
        assert!(rx_pending[0].pair_only);
        assert_eq!(rx_pending[0].pin_digits, pair_view.pin_digits);
        assert!(rx_node.respond_to_offer(&rx_pending[0].offer_id, true, true));

        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let out_pairs = tx_node.list_outgoing_pairs();
        assert_eq!(out_pairs[0].status, "accepted");
        assert!(rx_store.list_transfers().unwrap().is_empty());

        // 2. Multi-file batch send requiring explicit receive confirm
        let tx_node_clone = tx_node.clone();
        let rx_peer_id = rx_id.peer_id.clone();
        let rx_addr: SocketAddr = format!("127.0.0.1:{}", rx_node.tcp_port).parse().unwrap();
        let send_task = tokio::spawn(async move {
            tx_node_clone
                .send_batch_bytes_to_addr(
                    rx_addr,
                    &rx_peer_id,
                    "Rx Batch Phone",
                    vec![
                        ("alpha.txt".into(), b"hello-alpha".to_vec()),
                        ("beta.bin".into(), vec![0x7Cu8; 300 * 1024]),
                    ],
                )
                .await
                .unwrap()
        });

        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        let rx_offers = rx_node.list_pending_offers();
        assert_eq!(rx_offers.len(), 1);
        assert!(!rx_offers[0].pair_only);
        assert!(rx_offers[0].already_trusted);
        assert!(rx_node.respond_to_offer(&rx_offers[0].offer_id, true, true));

        let sent = send_task.await.unwrap();
        assert_eq!(sent.len(), 2);
        let hist = rx_store.list_transfers().unwrap();
        assert_eq!(hist.len(), 2);

        std::fs::remove_dir_all(&tmp_inbox).unwrap();
    }

    #[test]
    fn mdns_properties_roundtrip_builds_valid_beacon() {
        let props = build_mdns_properties(
            "peer_abc123",
            "Mac Studio",
            "desktop",
            "sha256:deadbeef",
            8080,
            true,
        );
        let pkt = beacon_from_mdns_properties(&props, 53318).expect("valid beacon");
        assert_eq!(pkt.proto, "whoosh-lan-v1");
        assert_eq!(pkt.peer_id, "peer_abc123");
        assert_eq!(pkt.display_name, "Mac Studio");
        assert_eq!(pkt.device_type, "desktop");
        assert_eq!(pkt.fingerprint, "sha256:deadbeef");
        assert_eq!(pkt.tcp_port, 53318);
        assert_eq!(pkt.http_port, 8080);
        assert!(pkt.dnd_enabled);
        assert_eq!(MDNS_SERVICE_TYPE, "_whoosh._tcp.local.");
    }

    #[tokio::test]
    async fn tcp_transfer_resumes_from_checkpoint_after_interruption() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpStream;
        use whoosh_protocol::{
            FileChunkHeader, TransferDecisionPacket, TransferOfferFileItem, TransferOfferHeader,
            CHUNK_SIZE_BYTES,
        };

        let tmp_inbox = std::env::temp_dir().join(format!("whoosh_resume_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_inbox).unwrap();

        let rx_store = Arc::new(WhooshStore::open(None).unwrap());
        let mut rx_prefs = rx_store.get_prefs().unwrap();
        rx_prefs.save_dir = tmp_inbox.to_string_lossy().to_string();
        rx_store.save_prefs(&rx_prefs).unwrap();

        let tx_store = Arc::new(WhooshStore::open(None).unwrap());
        let tx_id = tx_store.get_identity().unwrap();

        rx_store
            .upsert_trusted_peer(&PeerDevice {
                peer_id: tx_id.peer_id.clone(),
                display_name: "Resume Sender".into(),
                device_type: "desktop".into(),
                fingerprint: tx_id.fingerprint.clone(),
                transport: TransportKind::LanQuic,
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

        let rx_node = WhooshCoreNode::start(rx_store.clone(), 0, 0, false).await.unwrap();
        let tx_node = WhooshCoreNode::start(tx_store.clone(), 0, 0, false).await.unwrap();
        let rx_addr: SocketAddr = format!("127.0.0.1:{}", rx_node.tcp_port).parse().unwrap();
        let rx_id = rx_store.get_identity().unwrap();

        let payload: Vec<u8> = (0..(3 * CHUNK_SIZE_BYTES))
            .map(|i| (i % 251) as u8)
            .collect();
        let digest_hex = blake3::hash(&payload).to_hex().to_string();
        let offer_id = format!("tx_resume_{}", Uuid::new_v4().simple());

        // Phase 1: send offer + only the first 256 KB chunk, then drop connection before EOF
        {
            let stream = TcpStream::connect(rx_addr).await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let offer = TransferOfferHeader {
                offer_id: offer_id.clone(),
                sender_peer_id: tx_id.peer_id.clone(),
                sender_name: "Resume Sender".into(),
                sender_fingerprint: tx_id.fingerprint.clone(),
                session_nonce: "nonce1".into(),
                files: vec![TransferOfferFileItem {
                    item_id: 1,
                    file_name: "resume_big.bin".into(),
                    size_bytes: payload.len() as u64,
                    blake3_hex: Some(digest_hex),
                }],
                cipher_suite: None,
                sender_tcp_port: 0,
                sender_device_type: None,
                chat_attachment: false,
                kvm_drag_drop: false,
            };
            let mut line = serde_json::to_vec(&offer).unwrap();
            line.push(b'\n');
            write_half.write_all(&line).await.unwrap();
            write_half.flush().await.unwrap();

            let mut dec_line = String::new();
            reader.read_line(&mut dec_line).await.unwrap();
            let dec: TransferDecisionPacket = serde_json::from_str(&dec_line).unwrap();
            assert!(dec.accepted);
            assert!(dec.resume_offsets.is_empty());

            let first_chunk = &payload[..CHUNK_SIZE_BYTES];
            let hdr = FileChunkHeader {
                reserved: [0, 0, 0, 1],
                item_id: 1,
                offset: 0,
            };
            let frame = hdr.encode_frame(first_chunk);
            write_half
                .write_all(&(frame.len() as u32).to_be_bytes())
                .await
                .unwrap();
            write_half.write_all(&frame).await.unwrap();
            write_half.flush().await.unwrap();
        }

        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let cp = rx_store
            .get_checkpoint(&offer_id, 1)
            .unwrap()
            .expect("resume checkpoint persisted");
        assert_eq!(cp.received_bytes, CHUNK_SIZE_BYTES as u64);
        let phase1_hist = rx_store.list_transfers().unwrap();
        assert_eq!(phase1_hist.len(), 1);
        assert_eq!(phase1_hist[0].transfer_id, offer_id);
        assert_eq!(phase1_hist[0].status, TransferStatus::Failed);
        assert!(!tmp_inbox.join("resume_big.bin").exists());

        // Phase 2: resume with the same offer_id and verify remaining chunks complete cleanly
        let recs = tx_node
            .send_batch_bytes_with_offer_id(
                rx_addr,
                &rx_id.peer_id,
                "Rx",
                offer_id.clone(),
                vec![("resume_big.bin".into(), payload.clone())],
            )
            .await
            .unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].status, TransferStatus::Completed);

        let rx_history = rx_store.list_transfers().unwrap();
        assert_eq!(rx_history.len(), 1);
        assert_eq!(rx_history[0].status, TransferStatus::Completed);
        let saved_bytes = std::fs::read(rx_history[0].saved_path.as_ref().unwrap()).unwrap();
        assert_eq!(saved_bytes, payload);
        assert!(rx_store.get_checkpoint(&offer_id, 1).unwrap().is_none());

        std::fs::remove_dir_all(&tmp_inbox).unwrap();
    }

    #[test]
    fn peer_remark_persists_across_store_queries() {
        let store = WhooshStore::open(None).unwrap();
        store
            .upsert_trusted_peer(&PeerDevice {
                peer_id: "peer_phone_1".into(),
                display_name: "iPhone".into(),
                device_type: "mobile".into(),
                fingerprint: "sha256:phone1".into(),
                transport: TransportKind::LanQuic,
                trust_level: TrustLevel::TrustedPermanent,
                network_hint: "trusted".into(),
                online: false,
                ip_addr: String::new(),
                tcp_port: 0,
                http_port: 0,
                accent_hex: "#F6BFD3".into(),
                badge_hex: "#EC6E9B".into(),
                remark: String::new(),
                error_message: String::new(),
            })
            .unwrap();
        let map = store.set_peer_remark("peer_phone_1", "我的主力机").unwrap();
        assert_eq!(map.get("peer_phone_1").map(String::as_str), Some("我的主力机"));
        let trusted = store.list_trusted_peers().unwrap();
        assert_eq!(trusted[0].remark, "我的主力机");
    }

    #[tokio::test]
    async fn encrypted_direct_group_chat_and_burn_after_reading() {
        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let s_c = Arc::new(WhooshStore::open(None).unwrap());

        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();
        let node_c = WhooshCoreNode::start(s_c.clone(), 0, 0, false).await.unwrap();

        let id_a = s_a.get_identity().unwrap();
        let id_b = s_b.get_identity().unwrap();
        let id_c = s_c.get_identity().unwrap();

        for (target, pid, name, fp, port) in [
            (&node_a, &id_b.peer_id, "Phone B", &id_b.fingerprint, node_b.tcp_port),
            (&node_a, &id_c.peer_id, "Tablet C", &id_c.fingerprint, node_c.tcp_port),
            (&node_b, &id_a.peer_id, "Mac A", &id_a.fingerprint, node_a.tcp_port),
            (&node_c, &id_a.peer_id, "Mac A", &id_a.fingerprint, node_a.tcp_port),
        ] {
            target.record_beacon(
                whoosh_protocol::LanBeaconPacket {
                    proto: "whoosh-lan-v1".into(),
                    peer_id: pid.clone(),
                    display_name: name.into(),
                    device_type: "mobile".into(),
                    fingerprint: fp.clone(),
                    tcp_port: port,
                    http_port: 0,
                    dnd_enabled: false,
                    sent_at_ms: now_millis(),
                },
                "127.0.0.1".into(),
            );
        }

        // 1. 1-on-1 encrypted chat + burn after reading
        let dm = node_a.create_or_open_direct_chat(&id_b.peer_id).unwrap();
        let sent_dm = node_a
            .send_chat_message(&dm.chat_id, "Top Secret DM", true, 5)
            .await
            .unwrap();
        assert!(sent_dm.encrypted);
        assert!(sent_dm.burn_after_read);

        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let b_msgs = s_b.list_chat_messages(Some(&dm.chat_id)).unwrap();
        assert_eq!(b_msgs.len(), 1);
        assert_eq!(b_msgs[0].text, "Top Secret DM");
        assert!(b_msgs[0].burn_after_read);
        assert!(!b_msgs[0].burned);

        // Manually burn via store and confirm text wiped
        s_b.burn_chat_message(&b_msgs[0].msg_id).unwrap();
        let b_after = s_b.get_chat_message(&b_msgs[0].msg_id).unwrap().unwrap();
        assert!(b_after.burned);
        assert!(b_after.text.is_empty());

        // 2. 3-node encrypted group chat
        let grp = node_a
            .create_group_chat("测试加密群", vec![id_b.peer_id.clone(), id_c.peer_id.clone()])
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let _ = node_a
            .send_chat_message(&grp.chat_id, "Group Secret!", false, 0)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(s_b.list_chat_messages(Some(&grp.chat_id)).unwrap()[0].text, "Group Secret!");
        assert_eq!(s_c.list_chat_messages(Some(&grp.chat_id)).unwrap()[0].text, "Group Secret!");

        // 3. Seen acknowledgement: B marks DM seen -> A's outgoing message gets read_at_ms
        let a_dm_before = s_a
            .get_chat_message(&sent_dm.msg_id)
            .unwrap()
            .unwrap();
        assert!(a_dm_before.read_at_ms.is_none());
        node_b.mark_chat_seen_and_ack(&dm.chat_id);
        let mut acked = false;
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            if s_a
                .get_chat_message(&sent_dm.msg_id)
                .unwrap()
                .unwrap()
                .read_at_ms
                .is_some()
            {
                acked = true;
                break;
            }
        }
        assert!(acked, "sender A should receive chat_seen_ack updating read_at_ms");
    }

    #[tokio::test]
    async fn usb_peer_auto_trusted_and_offline_chat_send_fails_cleanly() {
        let store = Arc::new(WhooshStore::open(None).unwrap());
        let node = WhooshCoreNode::start(store.clone(), 0, 0, false).await.unwrap();

        node.record_usb_peer(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: "peer_usb_iphone".into(),
                display_name: "USB iPhone".into(),
                device_type: "mobile".into(),
                fingerprint: "sha256:usbphone".into(),
                tcp_port: 49999,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        let online = node.list_online_peers();
        assert_eq!(online.len(), 1);
        assert_eq!(online[0].trust_level, TrustLevel::TrustedPermanent);
        assert_eq!(online[0].transport, TransportKind::UsbDirect);

        let dm = node.create_or_open_direct_chat("peer_usb_iphone").unwrap();
        // Simulate closing USB tunnel
        node.live_peers.remove("peer_usb_iphone");
        let send_err = node.send_chat_message(&dm.chat_id, "should fail", false, 0).await;
        assert_eq!(
            send_err.unwrap_err(),
            whoosh_protocol::WhooshErrorCode::Hw404DeviceNotFound
        );
    }

    #[tokio::test]
    async fn kvm_probe_arrange_confirm_reject_and_stop_lifecycle() {
        use std::sync::atomic::Ordering;

        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();

        let id_b = s_b.get_identity().unwrap();
        assert!(is_kvm_eligible_device_type("desktop"));
        assert!(!is_kvm_eligible_device_type("mobile"));

        // Register desktop peer B and an ineligible mobile peer on node A
        node_a.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: id_b.peer_id.clone(),
                display_name: "Studio B".into(),
                device_type: "desktop".into(),
                fingerprint: id_b.fingerprint.clone(),
                tcp_port: node_b.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );
        node_a.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: "peer_mobile_ignored".into(),
                display_name: "Phone Ignored".into(),
                device_type: "mobile".into(),
                fingerprint: "sha256:mob".into(),
                tcp_port: 55555,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        // 1. Probe while B's KVM service is OFF -> real latency, service disabled
        node_a.kvm_service_enabled.store(true, Ordering::Relaxed);
        let probes1 = node_a.probe_kvm_peers().await;
        assert_eq!(probes1.len(), 1);
        assert_eq!(probes1[0].peer_id, id_b.peer_id);
        assert!(probes1[0].reachable);
        assert!(probes1[0].latency_ms.is_some());
        assert!(!probes1[0].kvm_service_enabled);

        // 2. Request arrangement while B's service is OFF -> rejected cleanly
        let err = node_a
            .send_kvm_arrange_offer(&id_b.peer_id, "right".into(), vec![], true, 120)
            .await
            .unwrap_err();
        assert!(err.1.contains("对方尚未开启跨屏服务"));

        // 3. Turn ON B's KVM service -> probe reflects ready + UDP port
        node_b.kvm_service_enabled.store(true, Ordering::Relaxed);
        node_b.kvm_udp_port.store(49123, Ordering::Relaxed);
        let probes2 = node_a.probe_kvm_peers().await;
        assert!(probes2[0].kvm_service_enabled);
        assert_eq!(probes2[0].kvm_udp_port, 49123);

        // 4. Send arrangement offer -> B sees pending_incoming -> B rejects
        let pending = node_a
            .send_kvm_arrange_offer(&id_b.peer_id, "right".into(), vec![], true, 120)
            .await
            .unwrap();
        assert_eq!(pending.status, "pending_outgoing");
        let b_offer = node_b.kvm_pending_incoming.lock().unwrap().clone().unwrap();
        assert_eq!(b_offer.session_id, pending.session_id);

        let rej = node_b
            .respond_kvm_arrange_offer(&b_offer.session_id, false, Some("暂不方便".into()))
            .await
            .unwrap();
        assert!(rej.is_none());
        assert!(!node_b.kvm_active_gate.load(Ordering::Relaxed));
        let a_after_rej = node_a.kvm_session.lock().unwrap().clone().unwrap();
        assert_eq!(a_after_rej.status, "rejected");

        // 5. Re-send arrangement offer -> B accepts -> both active and gate open
        let pending2 = node_a
            .send_kvm_arrange_offer(&id_b.peer_id, "left".into(), vec![], true, 80)
            .await
            .unwrap();
        let b_active = node_b
            .respond_kvm_arrange_offer(&pending2.session_id, true, None)
            .await
            .unwrap()
            .expect("accepted session");
        assert_eq!(b_active.status, "active");
        assert!(node_b.kvm_active_gate.load(Ordering::Relaxed));
        let a_active = node_a.kvm_session.lock().unwrap().clone().unwrap();
        assert_eq!(a_active.status, "active");
        assert_eq!(a_active.peer_udp_port, 49123);

        // 6. Stop session from A -> both cleared and B's gate closed
        node_a.stop_kvm_session(Some("测试结束".into())).await;
        assert!(node_a.kvm_session.lock().unwrap().is_none());
        assert!(node_b.kvm_session.lock().unwrap().is_none());
        assert!(!node_b.kvm_active_gate.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn lan_discoverable_toggle_blocks_passive_beacons_but_allows_invited_peers() {
        let store = Arc::new(WhooshStore::open(None).unwrap());
        let node = WhooshCoreNode::start(store.clone(), 0, 0, false).await.unwrap();
        assert!(node.is_lan_discoverable());

        // Passive LAN beacon and direct invited peer both added while discoverable
        node.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: "peer_passive_1".into(),
                display_name: "Passive Peer".into(),
                device_type: "desktop".into(),
                fingerprint: "sha256:passive1".into(),
                tcp_port: 41001,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "192.168.1.20".into(),
        );
        node.record_direct_peer(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: "peer_invited_1".into(),
                display_name: "Invited Peer".into(),
                device_type: "desktop".into(),
                fingerprint: "sha256:invited1".into(),
                tcp_port: 41002,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "192.168.1.21".into(),
        );
        assert_eq!(node.list_online_peers().len(), 2);

        // Disable LAN discoverability -> passive peer evicted, invited peer preserved
        let mut prefs = store.get_prefs().unwrap();
        prefs.lan_discoverable = false;
        store.save_prefs(&prefs).unwrap();
        node.apply_lan_discoverable(false);

        let after_disable = node.list_online_peers();
        assert_eq!(after_disable.len(), 1);
        assert_eq!(after_disable[0].peer_id, "peer_invited_1");

        // New passive beacon while disabled is ignored, while new invited peer succeeds
        node.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: "peer_passive_2".into(),
                display_name: "Passive Peer 2".into(),
                device_type: "desktop".into(),
                fingerprint: "sha256:passive2".into(),
                tcp_port: 41003,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "192.168.1.22".into(),
        );
        node.record_direct_peer(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: "peer_invited_2".into(),
                display_name: "Invited Peer 2".into(),
                device_type: "mobile".into(),
                fingerprint: "sha256:invited2".into(),
                tcp_port: 41004,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "192.168.1.23".into(),
        );

        let ids: Vec<String> = node
            .list_online_peers()
            .into_iter()
            .map(|p| p.peer_id)
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&"peer_invited_1".to_string()));
        assert!(ids.contains(&"peer_invited_2".to_string()));
    }

    #[tokio::test]
    async fn kvm_drag_files_auto_accepts_during_active_session_without_tofu_prompt() {
        use std::sync::atomic::Ordering;

        let tmp_src = std::env::temp_dir().join(format!("whoosh_kvmdrag_src_{}", Uuid::new_v4()));
        let tmp_rx = std::env::temp_dir().join(format!("whoosh_kvmdrag_rx_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_src).unwrap();
        std::fs::create_dir_all(&tmp_rx).unwrap();

        let drag_file = tmp_src.join("drag_me.txt");
        std::fs::write(&drag_file, b"cross-screen-drag-payload-123").unwrap();

        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let mut prefs_b = s_b.get_prefs().unwrap();
        prefs_b.save_dir = tmp_rx.to_string_lossy().to_string();
        s_b.save_prefs(&prefs_b).unwrap();

        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();
        node_b.require_accept_for_trusted.store(true, Ordering::Relaxed);
        let id_b = s_b.get_identity().unwrap();

        node_a.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: id_b.peer_id.clone(),
                display_name: "Controlled B".into(),
                device_type: "desktop".into(),
                fingerprint: id_b.fingerprint.clone(),
                tcp_port: node_b.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        node_a.kvm_service_enabled.store(true, Ordering::Relaxed);
        node_b.kvm_service_enabled.store(true, Ordering::Relaxed);
        node_b.kvm_udp_port.store(49199, Ordering::Relaxed);

        let offer = node_a
            .send_kvm_arrange_offer(&id_b.peer_id, "left".into(), vec![], true, 80)
            .await
            .unwrap();
        let _ = node_b
            .respond_kvm_arrange_offer(&offer.session_id, true, None)
            .await
            .unwrap();

        let recs = node_a
            .send_kvm_drag_files_to_peer(&id_b.peer_id, vec![drag_file.clone()])
            .await
            .unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].status, TransferStatus::Completed);
        assert!(node_b.list_pending_offers().is_empty());

        let rx_hist = s_b.list_transfers().unwrap();
        assert_eq!(rx_hist.len(), 1);
        let written = std::fs::read(rx_hist[0].saved_path.as_ref().unwrap()).unwrap();
        assert_eq!(written, b"cross-screen-drag-payload-123");

        let _ = std::fs::remove_dir_all(&tmp_src);
        let _ = std::fs::remove_dir_all(&tmp_rx);
    }

    #[tokio::test]
    async fn kvm_drag_drop_commit_passes_coordinates_and_triggers_callback() {
        use std::sync::{atomic::Ordering, Mutex as StdMutex};

        let tmp_src = std::env::temp_dir().join(format!("whoosh_dropcoord_src_{}", Uuid::new_v4()));
        let tmp_rx = std::env::temp_dir().join(format!("whoosh_dropcoord_rx_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_src).unwrap();
        std::fs::create_dir_all(&tmp_rx).unwrap();

        let drag_file = tmp_src.join("coord_file.txt");
        std::fs::write(&drag_file, b"coord-payload").unwrap();

        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let mut prefs_b = s_b.get_prefs().unwrap();
        prefs_b.save_dir = tmp_rx.to_string_lossy().to_string();
        s_b.save_prefs(&prefs_b).unwrap();

        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();
        let id_b = s_b.get_identity().unwrap();

        let captured: Arc<StdMutex<Vec<(Vec<std::path::PathBuf>, Option<(i16, i16)>)>>> =
            Arc::new(StdMutex::new(Vec::new()));
        {
            let cap = captured.clone();
            let mut g = node_b.kvm_drop_trigger_fn.lock().unwrap();
            *g = Some(Arc::new(move |paths, norm| {
                cap.lock().unwrap().push((paths.to_vec(), norm));
            }));
        }

        node_a.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: id_b.peer_id.clone(),
                display_name: "Controlled B".into(),
                device_type: "desktop".into(),
                fingerprint: id_b.fingerprint.clone(),
                tcp_port: node_b.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );
        node_a.kvm_service_enabled.store(true, Ordering::Relaxed);
        node_b.kvm_service_enabled.store(true, Ordering::Relaxed);
        node_b.kvm_udp_port.store(49201, Ordering::Relaxed);

        let offer = node_a
            .send_kvm_arrange_offer(&id_b.peer_id, "right".into(), vec![], true, 80)
            .await
            .unwrap();
        let _ = node_b
            .respond_kvm_arrange_offer(&offer.session_id, true, None)
            .await
            .unwrap();

        // Case 1: file transfer finishes before commit arrives
        let _ = node_a
            .send_kvm_drag_files_to_peer(&id_b.peer_id, vec![drag_file.clone()])
            .await
            .unwrap();
        node_a.send_kvm_drag_drop_commit(&id_b.peer_id, 4321, 6789).await;
        {
            let calls = captured.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0.len(), 1);
            assert_eq!(calls[0].1, Some((4321, 6789)));
        }

        // Case 2: commit arms before file transfer completes
        node_a.send_kvm_drag_drop_commit(&id_b.peer_id, 1111, 2222).await;
        let _ = node_a
            .send_kvm_drag_files_to_peer(&id_b.peer_id, vec![drag_file])
            .await
            .unwrap();
        {
            let calls = captured.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[1].0.len(), 1);
            assert_eq!(calls[1].1, Some((1111, 2222)));
        }

        let _ = std::fs::remove_dir_all(&tmp_src);
        let _ = std::fs::remove_dir_all(&tmp_rx);
    }

    #[tokio::test]
    async fn lan_stream_offer_delivers_exact_size_prompt_immediately_and_verifies_chunks() {
        use std::sync::atomic::Ordering;

        let tmp_rx = std::env::temp_dir().join(format!("whoosh_stream_rx_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_rx).unwrap();

        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let mut prefs_b = s_b.get_prefs().unwrap();
        prefs_b.save_dir = tmp_rx.to_string_lossy().to_string();
        s_b.save_prefs(&prefs_b).unwrap();

        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();
        node_b.require_accept_for_trusted.store(true, Ordering::Relaxed);
        let id_b = s_b.get_identity().unwrap();

        node_a.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: id_b.peer_id.clone(),
                display_name: "Receiver B".into(),
                device_type: "desktop".into(),
                fingerprint: id_b.fingerprint.clone(),
                tcp_port: node_b.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        let total_size: u64 = 1024 * 1024 + 777;
        let payload: Vec<u8> = (0..total_size as usize).map(|i| (i % 251) as u8).collect();
        let expected_hash = blake3::hash(&payload).to_hex().to_string();

        let a_clone = node_a.clone();
        let b_peer_id = id_b.peer_id.clone();
        let start_task = tokio::spawn(async move {
            a_clone
                .start_lan_stream_offer(&b_peer_id, vec![("big_stream.bin".into(), total_size)], false)
                .await
                .unwrap()
        });

        let mut offer_id = None;
        for _ in 0..40 {
            let pending = node_b.list_pending_offers();
            if let Some(view) = pending.first() {
                assert_eq!(view.total_bytes, total_size);
                assert_eq!(view.files.len(), 1);
                assert_eq!(view.files[0].size_bytes, total_size);
                offer_id = Some(view.offer_id.clone());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        let oid = offer_id.expect("receiver should immediately prompt with exact declared file size");
        assert!(node_b.respond_to_offer(&oid, true, false));

        let stream_offer_id = match start_task.await.unwrap() {
            LanStreamStartOutcome::Accepted { offer_id, .. } => offer_id,
            LanStreamStartOutcome::Rejected(_) => panic!("expected accepted"),
        };

        for part in payload.chunks(300_000) {
            node_a
                .write_lan_stream_chunk(&stream_offer_id, 1, part)
                .await
                .unwrap();
        }
        let recs = node_a
            .finish_lan_stream_offer(&stream_offer_id)
            .await
            .unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].status, TransferStatus::Completed);
        assert_eq!(recs[0].file_size_bytes, total_size);
        assert_eq!(recs[0].blake3_hex.as_deref(), Some(expected_hash.as_str()));

        let rx_hist = s_b.list_transfers().unwrap();
        assert_eq!(rx_hist.len(), 1);
        assert_eq!(rx_hist[0].file_size_bytes, total_size);
        let written = std::fs::read(rx_hist[0].saved_path.as_ref().unwrap()).unwrap();
        assert_eq!(written.len(), total_size as usize);
        assert_eq!(blake3::hash(&written).to_hex().to_string(), expected_hash);

        let _ = std::fs::remove_dir_all(&tmp_rx);
    }

    #[tokio::test]
    async fn kvm_trusted_peer_auto_accepts_arrange_without_manual_confirmation() {
        use std::sync::atomic::Ordering;

        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();
        let id_a = s_a.get_identity().unwrap();
        let id_b = s_b.get_identity().unwrap();

        node_a.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: id_b.peer_id.clone(),
                display_name: "Controlled B".into(),
                device_type: "desktop".into(),
                fingerprint: id_b.fingerprint.clone(),
                tcp_port: node_b.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        node_a.kvm_service_enabled.store(true, Ordering::Relaxed);
        node_a.kvm_udp_port.store(49301, Ordering::Relaxed);
        node_b.kvm_service_enabled.store(true, Ordering::Relaxed);
        node_b.kvm_udp_port.store(49302, Ordering::Relaxed);

        // Trust controller A on controlled node B
        node_b.set_kvm_peer_trusted(&id_a.peer_id, true);
        assert!(node_b.is_kvm_peer_trusted(&id_a.peer_id));

        let session_a = node_a
            .send_kvm_arrange_offer(&id_b.peer_id, "right".into(), vec![], true, 80)
            .await
            .unwrap();
        assert_eq!(session_a.status, "active");
        assert_eq!(session_a.peer_udp_port, 49302);
        assert!(node_b.kvm_pending_incoming.lock().unwrap().is_none());
        let session_b = node_b.kvm_session.lock().unwrap().clone().unwrap();
        assert_eq!(session_b.status, "active");
        assert_eq!(session_b.role, "controlled");

        // Stop session, revoke trust, verify next offer requires manual confirmation
        let _ = node_a.stop_kvm_session(None).await;
        node_b.set_kvm_peer_trusted(&id_a.peer_id, false);
        assert!(!node_b.is_kvm_peer_trusted(&id_a.peer_id));

        let session_a2 = node_a
            .send_kvm_arrange_offer(&id_b.peer_id, "right".into(), vec![], true, 80)
            .await
            .unwrap();
        assert_eq!(session_a2.status, "pending_outgoing");
        assert!(node_b.kvm_pending_incoming.lock().unwrap().is_some());
    }

    #[test]
    fn ipv4_and_ipv6_host_port_helpers_and_mapped_normalization() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

        let mapped: IpAddr = "::ffff:192.168.1.25".parse().unwrap();
        assert_eq!(
            normalize_ip_addr(mapped),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 25))
        );

        assert_eq!(
            parse_ip_literal("2408:8207:1800::1"),
            Some(IpAddr::V6("2408:8207:1800::1".parse::<Ipv6Addr>().unwrap()))
        );
        assert_eq!(
            parse_ip_literal("[2408:8207:1800::1]"),
            Some(IpAddr::V6("2408:8207:1800::1".parse::<Ipv6Addr>().unwrap()))
        );
        assert_eq!(parse_ip_literal("0.0.0.0"), None);
        assert_eq!(parse_ip_literal("::"), None);

        let v6_sock = parse_host_port("2408:8207:1800::1", 45889).unwrap();
        assert!(v6_sock.is_ipv6());
        assert_eq!(v6_sock.port(), 45889);
        assert_eq!(
            parse_host_port("[2408:8207:1800::1]", 8080).unwrap(),
            v6_sock.ip().to_string().parse::<IpAddr>().map(|ip| SocketAddr::new(ip, 8080)).unwrap()
        );
        assert_eq!(format_host_port("2408:8207:1800::1", 8080), "[2408:8207:1800::1]:8080");
        assert_eq!(format_host_port("192.168.1.10", 45889), "192.168.1.10:45889");
    }

    #[tokio::test]
    async fn qr_usb_hello_and_incoming_transfer_or_chat_keep_peer_online() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use whoosh_protocol::encrypt_signal_payload;

        let tmp_rx = std::env::temp_dir().join(format!("whoosh_qr_online_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_rx).unwrap();

        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let mut p_a = s_a.get_prefs().unwrap();
        p_a.save_dir = tmp_rx.to_string_lossy().to_string();
        p_a.lan_discoverable = false;
        s_a.save_prefs(&p_a).unwrap();

        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let mut p_b = s_b.get_prefs().unwrap();
        p_b.lan_discoverable = false;
        s_b.save_prefs(&p_b).unwrap();

        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();
        let id_a = s_a.get_identity().unwrap();
        let id_b = s_b.get_identity().unwrap();

        // Register QR room key on Node A (32-byte key base64url)
        let room_id = "roomqr1234567890123456";
        let secret_key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        node_a.qr_room_keys.insert(room_id.into(), secret_key.into());
        let qr_proof = encrypt_signal_payload(secret_key, id_b.peer_id.as_bytes()).unwrap();

        // Simulate Node B dialing Node A's TCP listener with usb_hello + qr_proof
        let addr_a: SocketAddr = format!("127.0.0.1:{}", node_a.tcp_port).parse().unwrap();
        let stream = tokio::net::TcpStream::connect(addr_a).await.unwrap();
        let (r, mut w) = stream.into_split();
        let hello = serde_json::json!({
            "packet_kind": "usb_hello",
            "transport": "lan_quic",
            "peer_id": id_b.peer_id,
            "display_name": "Peer B QR",
            "device_type": "desktop",
            "fingerprint": id_b.fingerprint,
            "tcp_port": node_b.tcp_port,
            "http_port": 0,
            "lan_ip": "127.0.0.1",
            "room_id": room_id,
            "qr_proof": qr_proof,
        });
        let mut hello_bytes = serde_json::to_vec(&hello).unwrap();
        hello_bytes.push(b'\n');
        w.write_all(&hello_bytes).await.unwrap();
        w.flush().await.unwrap();

        let mut reader = BufReader::new(r);
        let mut ack_line = String::new();
        reader.read_line(&mut ack_line).await.unwrap();
        let ack: serde_json::Value = serde_json::from_str(&ack_line).unwrap();
        assert_eq!(ack["packet_kind"], "usb_hello_ack");
        assert_eq!(ack["qr_verified"], true);

        // First-time QR connection must show Node B online as Unverified (requiring manual PIN confirmation)
        let peers_on_a = node_a.list_online_peers();
        let b_on_a = peers_on_a
            .iter()
            .find(|p| p.peer_id == id_b.peer_id)
            .expect("Node A must list QR-connected Node B as online");
        assert_eq!(b_on_a.trust_level, TrustLevel::Unverified);
        assert_eq!(b_on_a.tcp_port, node_b.tcp_port);

        // Even if live_peers is cleared while trusted in DB, incoming transfer re-registers B as online on A
        s_a.upsert_trusted_peer(&PeerDevice {
            peer_id: id_b.peer_id.clone(),
            display_name: "Peer B QR".into(),
            device_type: "desktop".into(),
            fingerprint: id_b.fingerprint.clone(),
            transport: TransportKind::LanQuic,
            trust_level: TrustLevel::TrustedPermanent,
            network_hint: String::new(),
            online: false,
            ip_addr: String::new(),
            tcp_port: 0,
            http_port: 0,
            accent_hex: "#D0F0DC".into(),
            badge_hex: "#10B981".into(),
            remark: String::new(),
            error_message: String::new(),
        })
        .unwrap();
        node_a.live_peers.clear();
        node_b
            .send_bytes_to_addr(addr_a, &id_a.peer_id, "Node A", "hello_qr.txt", b"qr-payload")
            .await
            .unwrap();
        assert!(
            node_a.list_online_peers().iter().any(|p| p.peer_id == id_b.peer_id),
            "incoming transfer must re-register/keep sender online"
        );

        // Deleting peer removes it from both trusted_peers DB and live_peers
        assert!(node_a.delete_peer_record(&id_b.peer_id).unwrap());
        assert!(s_a.list_trusted_peers().unwrap().is_empty());
        assert!(!node_a.list_online_peers().iter().any(|p| p.peer_id == id_b.peer_id));

        let _ = std::fs::remove_dir_all(&tmp_rx);
    }

    #[tokio::test]
    async fn lan_stream_offer_preserves_started_at_ms_across_chunks() {
        let tmp_rx = std::env::temp_dir().join(format!("whoosh_timing_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_rx).unwrap();

        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let mut p_b = s_b.get_prefs().unwrap();
        p_b.save_dir = tmp_rx.to_string_lossy().to_string();
        s_b.save_prefs(&p_b).unwrap();

        let id_a = s_a.get_identity().unwrap();
        s_b.upsert_trusted_peer(&PeerDevice {
            peer_id: id_a.peer_id.clone(),
            display_name: "Tx A".into(),
            device_type: "desktop".into(),
            fingerprint: id_a.fingerprint.clone(),
            transport: TransportKind::LanQuic,
            trust_level: TrustLevel::TrustedPermanent,
            network_hint: String::new(),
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

        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();
        let id_b = s_b.get_identity().unwrap();
        node_a.record_direct_peer(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: id_b.peer_id.clone(),
                display_name: "Rx B".into(),
                device_type: "desktop".into(),
                fingerprint: id_b.fingerprint.clone(),
                tcp_port: node_b.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        let outcome = node_a
            .start_lan_stream_offer(&id_b.peer_id, vec![("timed.bin".into(), 2048)], false)
            .await
            .unwrap();
        let offer_id = match outcome {
            LanStreamStartOutcome::Accepted { offer_id, .. } => offer_id,
            LanStreamStartOutcome::Rejected(_) => panic!("expected accept"),
        };

        let initial_started = node_a
            .active_transfer
            .get(&offer_id)
            .expect("initial active_transfer entry present immediately")
            .created_at_ms;
        assert_eq!(node_a.active_transfer.get(&offer_id).unwrap().direction, "send");

        node_a
            .write_lan_stream_chunk(&offer_id, 1, &vec![1u8; 1024])
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let after_chunk1 = node_a.active_transfer.get(&offer_id).unwrap().created_at_ms;
        assert_eq!(after_chunk1, initial_started);

        node_a
            .write_lan_stream_chunk(&offer_id, 1, &vec![2u8; 1024])
            .await
            .unwrap();
        let after_chunk2 = node_a.active_transfer.get(&offer_id).unwrap().created_at_ms;
        assert_eq!(after_chunk2, initial_started);

        let done = node_a.finish_lan_stream_offer(&offer_id).await.unwrap();
        assert_eq!(done.len(), 1);
        assert!(node_a.active_transfer.get(&offer_id).is_none());

        let _ = std::fs::remove_dir_all(&tmp_rx);
    }

    #[tokio::test]
    async fn aborted_sender_stream_marks_receiver_failed_and_clears_active_transfer() {
        let tmp_rx = std::env::temp_dir().join(format!("whoosh_abort_rx_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_rx).unwrap();

        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let mut prefs_b = s_b.get_prefs().unwrap();
        prefs_b.save_dir = tmp_rx.to_string_lossy().to_string();
        s_b.save_prefs(&prefs_b).unwrap();

        let id_a = s_a.get_identity().unwrap();
        s_b.upsert_trusted_peer(&PeerDevice {
            peer_id: id_a.peer_id.clone(),
            display_name: "Sender A".into(),
            device_type: "desktop".into(),
            fingerprint: id_a.fingerprint.clone(),
            transport: TransportKind::LanQuic,
            trust_level: TrustLevel::TrustedPermanent,
            network_hint: String::new(),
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

        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();
        let id_b = s_b.get_identity().unwrap();
        node_a.record_direct_peer(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: id_b.peer_id.clone(),
                display_name: "Rx B".into(),
                device_type: "desktop".into(),
                fingerprint: id_b.fingerprint.clone(),
                tcp_port: node_b.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        let outcome = node_a
            .start_lan_stream_offer(&id_b.peer_id, vec![("aborted.bin".into(), 8192)], false)
            .await
            .unwrap();
        let offer_id = match outcome {
            LanStreamStartOutcome::Accepted { offer_id, .. } => offer_id,
            LanStreamStartOutcome::Rejected(_) => panic!("expected accept"),
        };

        node_a
            .write_lan_stream_chunk(&offer_id, 1, &vec![7u8; 1024])
            .await
            .unwrap();

        // Wait briefly until receiver has actually processed the 1024-byte chunk
        let mut saw_rx_active = false;
        for _ in 0..60 {
            if node_b
                .active_transfer
                .get(&offer_id)
                .map(|e| e.received_bytes >= 1024)
                .unwrap_or(false)
            {
                saw_rx_active = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(saw_rx_active, "receiver should track incoming active transfer bytes");

        // Abort on sender side (closes TCP write_half without EOF sentinel)
        node_a.abort_lan_stream_offer(&offer_id);
        assert!(node_a.active_transfer.get(&offer_id).is_none());

        // Receiver must exit active_transfer and record a Failed transfer in store
        let mut recorded_failed = false;
        for _ in 0..60 {
            let still_active = node_b.active_transfer.get(&offer_id).is_some();
            let list = s_b.list_transfers().unwrap();
            if !still_active
                && list
                    .iter()
                    .any(|t| t.transfer_id == offer_id && t.status == TransferStatus::Failed)
            {
                recorded_failed = true;
                let failed = list.iter().find(|t| t.transfer_id == offer_id).unwrap();
                assert_eq!(failed.progress_pct, 12);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert!(
            recorded_failed,
            "receiver must remove active_transfer and persist Failed record when sender aborts"
        );

        let _ = std::fs::remove_dir_all(&tmp_rx);
    }

    #[tokio::test]
    async fn corrupt_chunk_frame_clears_receiver_active_transfer_and_records_failed() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let tmp_rx = std::env::temp_dir().join(format!("whoosh_corrupt_rx_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_rx).unwrap();

        let s_a = Arc::new(WhooshStore::open(None).unwrap());
        let s_b = Arc::new(WhooshStore::open(None).unwrap());
        let mut prefs_b = s_b.get_prefs().unwrap();
        prefs_b.save_dir = tmp_rx.to_string_lossy().to_string();
        s_b.save_prefs(&prefs_b).unwrap();

        let id_a = s_a.get_identity().unwrap();
        s_b.upsert_trusted_peer(&PeerDevice {
            peer_id: id_a.peer_id.clone(),
            display_name: "Trusted Sender".into(),
            device_type: "desktop".into(),
            fingerprint: id_a.fingerprint.clone(),
            transport: TransportKind::LanQuic,
            trust_level: TrustLevel::TrustedPermanent,
            network_hint: String::new(),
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

        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", node_b.tcp_port))
            .await
            .unwrap();
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);

        let offer_id = format!("tx_corrupt_{}", Uuid::new_v4().simple());
        let offer = whoosh_protocol::TransferOfferHeader {
            offer_id: offer_id.clone(),
            sender_peer_id: id_a.peer_id.clone(),
            sender_name: "Trusted Sender".into(),
            sender_fingerprint: id_a.fingerprint.clone(),
            session_nonce: "nonce_corrupt".into(),
            files: vec![whoosh_protocol::TransferOfferFileItem {
                item_id: 1,
                file_name: "corrupt.bin".into(),
                size_bytes: 4096,
                blake3_hex: None,
            }],
            cipher_suite: None,
            sender_tcp_port: 0,
            sender_device_type: Some("desktop".into()),
            chat_attachment: false,
            kvm_drag_drop: false,
        };
        let mut line = serde_json::to_vec(&offer).unwrap();
        line.push(b'\n');
        w.write_all(&line).await.unwrap();
        w.flush().await.unwrap();

        let mut dec_line = String::new();
        reader.read_line(&mut dec_line).await.unwrap();

        // Send invalid chunk length prefix (0xFFFFFFFF) then close
        w.write_all(&0xFFFFFFFFu32.to_be_bytes()).await.unwrap();
        w.flush().await.unwrap();
        drop(w);

        let mut cleared_and_failed = false;
        for _ in 0..60 {
            let active = node_b.active_transfer.get(&offer_id).is_some();
            let list = s_b.list_transfers().unwrap();
            if !active
                && list
                    .iter()
                    .any(|t| t.transfer_id == offer_id && t.status == TransferStatus::Failed)
            {
                cleared_and_failed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert!(
            cleared_and_failed,
            "corrupt chunk frame must still clear active_transfer and persist Failed status"
        );

        let _ = std::fs::remove_dir_all(&tmp_rx);
    }

    #[tokio::test]
    async fn prefs_view_mode_chat_failed_status_and_pre_send_probe() {
        let tmp_dir = std::env::temp_dir().join(format!("whoosh_test_vm_fail_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let db_path = tmp_dir.join("state.sqlite3");

        let store = WhooshStore::open(Some(&db_path)).unwrap();
        let mut prefs = store.get_prefs().unwrap();
        assert_eq!(prefs.peer_view_mode, "grid");
        prefs.peer_view_mode = "list".into();
        store.save_prefs(&prefs).unwrap();
        drop(store);

        let store_reopened = Arc::new(WhooshStore::open(Some(&db_path)).unwrap());
        assert_eq!(store_reopened.get_prefs().unwrap().peer_view_mode, "list");

        let node = WhooshCoreNode::start(store_reopened.clone(), 0, 0, false).await.unwrap();

        // Bind & immediately drop a TCP listener to obtain a reliably closed ephemeral port
        let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead_listener.local_addr().unwrap().port();
        drop(dead_listener);

        let peer_id = format!("peer_offline_{}", Uuid::new_v4().simple());
        let peer_fp = format!("sha256:offline_{}", Uuid::new_v4().simple());
        node.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: peer_id.clone(),
                display_name: "Offline Phone".into(),
                device_type: "mobile".into(),
                fingerprint: peer_fp,
                tcp_port: dead_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );
        assert!(node.live_peers.contains_key(&peer_id));

        let conv = node.create_or_open_direct_chat(&peer_id).unwrap();

        let probe_err = node.verify_peer_online_for_send(&peer_id).await.unwrap_err();
        assert_eq!(probe_err, whoosh_protocol::WhooshErrorCode::Hw404DeviceNotFound);
        assert!(
            !node.live_peers.contains_key(&peer_id),
            "dead peer should be evicted from live_peers after pre-send probe fails"
        );

        let send_err = node
            .send_chat_message(&conv.chat_id, "hello offline".into(), false, 30)
            .await;
        assert!(send_err.is_err());

        let msgs = store_reopened.list_chat_messages(Some(&conv.chat_id)).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text, "hello offline");
        assert_eq!(msgs[0].send_status, "failed");

        store_reopened.delete_chat_message(&msgs[0].msg_id).unwrap();
        assert!(store_reopened.list_chat_messages(Some(&conv.chat_id)).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn clipboard_push_incoming_file_alert_and_notify_focus_prefs() {
        let tmp_a = std::env::temp_dir().join(format!("whoosh_test_cb_a_{}", Uuid::new_v4().simple()));
        let tmp_b = std::env::temp_dir().join(format!("whoosh_test_cb_b_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_a).unwrap();
        std::fs::create_dir_all(&tmp_b).unwrap();

        let s_a = Arc::new(WhooshStore::open(Some(&tmp_a.join("a.db"))).unwrap());
        let s_b = Arc::new(WhooshStore::open(Some(&tmp_b.join("b.db"))).unwrap());
        let mut prefs_b = s_b.get_prefs().unwrap();
        assert!(prefs_b.notify_on_incoming_file);
        assert!(prefs_b.auto_focus_on_incoming_file);
        prefs_b.notify_on_incoming_file = false;
        prefs_b.auto_focus_on_incoming_file = true;
        s_b.save_prefs(&prefs_b).unwrap();
        let reopened_prefs_b = s_b.get_prefs().unwrap();
        assert!(!reopened_prefs_b.notify_on_incoming_file);
        assert!(reopened_prefs_b.auto_focus_on_incoming_file);

        let id_a = s_a.get_identity().unwrap();
        let id_b = s_b.get_identity().unwrap();
        s_b.upsert_trusted_peer(&PeerDevice {
            peer_id: id_a.peer_id.clone(),
            display_name: "Sender Node A".into(),
            device_type: "desktop".into(),
            fingerprint: id_a.fingerprint.clone(),
            transport: TransportKind::LanQuic,
            trust_level: whoosh_protocol::TrustLevel::TrustedPermanent,
            network_hint: String::new(),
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
        let node_a = WhooshCoreNode::start(s_a.clone(), 0, 0, false).await.unwrap();
        let node_b = WhooshCoreNode::start(s_b.clone(), 0, 0, false).await.unwrap();

        let alerts: Arc<std::sync::Mutex<Vec<DesktopIncomingAlert>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let alerts_hook = alerts.clone();
        node_b.set_desktop_alert_hook(Arc::new(move |alert| {
            alerts_hook.lock().unwrap().push(alert);
        }));

        node_a.record_beacon(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: id_b.peer_id.clone(),
                display_name: "Receiver Desktop".into(),
                device_type: "desktop".into(),
                fingerprint: id_b.fingerprint.clone(),
                tcp_port: node_b.tcp_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );

        let sent_to = node_a
            .send_clipboard_text_to_peer(&id_b.peer_id, "hello desktop clipboard")
            .await
            .unwrap();
        assert_eq!(sent_to, "Receiver Desktop");

        let clips = node_b.list_incoming_clipboards();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].text, "hello desktop clipboard");
        assert!(
            s_b.list_transfers().unwrap().is_empty(),
            "clipboard push must not create clipboard_snippet.txt file transfer"
        );
        {
            let recorded = alerts.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert!(!recorded[0].is_file);
        }

        node_b.dismiss_incoming_clipboard(Some(&clips[0].clip_id));
        assert!(node_b.list_incoming_clipboards().is_empty());

        let sample_file = tmp_a.join("photo_clip.png");
        std::fs::write(&sample_file, b"PNGDATA").unwrap();
        let tx_recs = node_a
            .send_paths_to_peer(&id_b.peer_id, vec![sample_file])
            .await
            .unwrap();
        assert_eq!(tx_recs.len(), 1);
        assert_eq!(tx_recs[0].status, whoosh_protocol::TransferStatus::Completed);

        {
            let recorded = alerts.lock().unwrap();
            assert!(
                recorded.iter().any(|a| a.is_file && a.body.contains("photo_clip.png")),
                "incoming file offer must fire desktop_alert_hook with is_file = true"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp_a);
        let _ = std::fs::remove_dir_all(&tmp_b);
    }

    #[tokio::test]
    async fn qr_direct_peer_reconnects_automatically_after_disconnect() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let store_a = Arc::new(WhooshStore::open(None).unwrap());
        let node_a = WhooshCoreNode::start(store_a, 0, 0, false).await.unwrap();

        let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_port = mock_listener.local_addr().unwrap().port();
        let online_flag = Arc::new(AtomicBool::new(false));
        let remote_seen_hello = Arc::new(AtomicBool::new(false));

        let peer_b_id = format!("peer_mock_mob_{}", Uuid::new_v4().simple());
        let peer_b_fp = format!("sha256:mock_{}", Uuid::new_v4().simple());

        {
            let online = online_flag.clone();
            let seen_hello = remote_seen_hello.clone();
            let pid = peer_b_id.clone();
            let fp = peer_b_fp.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = mock_listener.accept().await {
                    if !online.load(Ordering::Relaxed) {
                        drop(stream);
                        continue;
                    }
                    let seen = seen_hello.clone();
                    let pid_c = pid.clone();
                    let fp_c = fp.clone();
                    tokio::spawn(async move {
                        let (r, mut w) = stream.into_split();
                        let mut reader = BufReader::new(r);
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                            let kind = v.get("packet_kind").and_then(|k| k.as_str()).unwrap_or("");
                            if kind == "whoosh_probe_ping" {
                                let pong = format!(
                                    "{{\"packet_kind\":\"whoosh_probe_pong\",\"peer_id\":\"{pid_c}\",\"tcp_port\":{mock_port}}}\n"
                                );
                                let _ = w.write_all(pong.as_bytes()).await;
                                let _ = w.flush().await;
                            } else if kind == "usb_hello" {
                                seen.store(true, Ordering::Relaxed);
                                let ack = format!(
                                    "{{\"packet_kind\":\"usb_hello_ack\",\"peer_id\":\"{pid_c}\",\"display_name\":\"Reconnected Phone\",\"device_type\":\"mobile\",\"fingerprint\":\"{fp_c}\",\"tcp_port\":{mock_port}}}\n"
                                );
                                let _ = w.write_all(ack.as_bytes()).await;
                                let _ = w.flush().await;
                                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                            }
                        }
                    });
                }
            });
        }

        // Initial QR direct connection puts peer B in live_peers & known_direct_peers
        node_a.record_direct_peer(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: peer_b_id.clone(),
                display_name: "Reconnected Phone".into(),
                device_type: "mobile".into(),
                fingerprint: peer_b_fp.clone(),
                tcp_port: mock_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );
        assert!(node_a.list_online_peers().iter().any(|p| p.peer_id == peer_b_id));

        // Peer goes offline (listener drops connections). Two failed probes move it offline.
        if let Some(mut e) = node_a.live_peers.get_mut(&peer_b_id) {
            e.last_seen = std::time::Instant::now() - std::time::Duration::from_secs(10);
        }
        node_a.run_reachability_probe_once().await;
        node_a.run_reachability_probe_once().await;
        assert!(
            !node_a.list_online_peers().iter().any(|p| p.peer_id == peer_b_id),
            "disconnected peer should be removed from online peers"
        );
        assert!(
            node_a
                .list_offline_known_peers()
                .iter()
                .any(|p| p.peer_id == peer_b_id && !p.online),
            "disconnected QR peer should remain visible in offline known list"
        );

        // Peer comes back online -> periodic probe brings it back online & connects usb_hello
        online_flag.store(true, Ordering::Relaxed);
        node_a.run_reachability_probe_once().await;
        assert!(
            node_a.list_online_peers().iter().any(|p| p.peer_id == peer_b_id),
            "restarted peer must come back online automatically without QR re-scan"
        );
        for _ in 0..20 {
            if remote_seen_hello.load(Ordering::Relaxed) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            remote_seen_hello.load(Ordering::Relaxed),
            "desktop must re-establish outbound usb_hello control stream when QR peer comes back online"
        );
    }

    #[tokio::test]
    async fn zombie_usb_tx_channel_reprobes_and_recovers_peer_without_clobbering_newer_channel() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let store = Arc::new(WhooshStore::open(None).unwrap());
        let node = WhooshCoreNode::start(store, 0, 0, false).await.unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer_port = listener.local_addr().unwrap().port();
        let peer_id = format!("peer_zombie_{}", Uuid::new_v4().simple());
        let peer_fp = format!("sha256:zombie_{}", Uuid::new_v4().simple());

        let hello_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_ping_pong = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let pid = peer_id.clone();
            let fp = peer_fp.clone();
            let h_cnt = hello_count.clone();
            let pong_flag = seen_ping_pong.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let pid_c = pid.clone();
                    let fp_c = fp.clone();
                    let hc = h_cnt.clone();
                    let pf = pong_flag.clone();
                    tokio::spawn(async move {
                        let (r, mut w) = stream.into_split();
                        let mut reader = BufReader::new(r);
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                            let kind = v.get("packet_kind").and_then(|k| k.as_str()).unwrap_or("");
                            if kind == "whoosh_probe_ping" {
                                let pong = format!(
                                    "{{\"packet_kind\":\"whoosh_probe_pong\",\"peer_id\":\"{pid_c}\",\"tcp_port\":{peer_port}}}\n"
                                );
                                let _ = w.write_all(pong.as_bytes()).await;
                                let _ = w.flush().await;
                            } else if kind == "usb_hello" {
                                hc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                let ack = format!(
                                    "{{\"packet_kind\":\"usb_hello_ack\",\"peer_id\":\"{pid_c}\",\"display_name\":\"Recovered Phone\",\"device_type\":\"mobile\",\"fingerprint\":\"{fp_c}\",\"tcp_port\":{peer_port}}}\n"
                                );
                                let _ = w.write_all(ack.as_bytes()).await;
                                let _ = w.flush().await;
                                let _ = w.write_all(b"{\"packet_kind\":\"usb_pong\"}\n").await;
                                let _ = w.flush().await;
                                pf.store(true, std::sync::atomic::Ordering::SeqCst);
                                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                            }
                        }
                    });
                }
            });
        }

        // Simulate an already-connected peer whose silent background socket went stale >12s ago
        node.record_direct_peer(
            whoosh_protocol::LanBeaconPacket {
                proto: "whoosh-lan-v1".into(),
                peer_id: peer_id.clone(),
                display_name: "Recovered Phone".into(),
                device_type: "mobile".into(),
                fingerprint: peer_fp,
                tcp_port: peer_port,
                http_port: 0,
                dnd_enabled: false,
                sent_at_ms: now_millis(),
            },
            "127.0.0.1".into(),
        );
        let (old_tx, mut old_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        node.usb_tx_channels.insert(peer_id.clone(), old_tx.clone());
        if let Some(mut entry) = node.live_peers.get_mut(&peer_id) {
            entry.last_seen = std::time::Instant::now() - std::time::Duration::from_secs(20);
        }

        node.run_reachability_probe_once().await;

        // Zombie channel receives usb_bye while a fresh channel replaces it
        let bye_msg = old_rx.try_recv().unwrap_or_default();
        assert!(bye_msg.contains("usb_bye"));
        for _ in 0..30 {
            if hello_count.load(std::sync::atomic::Ordering::SeqCst) >= 1
                && seen_ping_pong.load(std::sync::atomic::Ordering::SeqCst)
                && node
                    .usb_tx_channels
                    .get(&peer_id)
                    .map(|cur| !cur.value().same_channel(&old_tx))
                    .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(node.list_online_peers().iter().any(|p| p.peer_id == peer_id && p.online));
        assert!(
            node.usb_tx_channels
                .get(&peer_id)
                .map(|cur| !cur.value().same_channel(&old_tx))
                .unwrap_or(false),
            "fresh control channel must replace stale zombie channel"
        );
    }

    #[tokio::test]
    async fn outbound_lan_control_stream_handles_reverse_pull_file_transfer_from_mobile() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use whoosh_protocol::{
            derive_transfer_aead_key, seal_chunk_payload, FileChunkHeader,
            TransferDecisionPacket, TransferOfferFileItem, TransferOfferHeader,
            CIPHER_CHACHA20_POLY1305,
        };

        let tmp_rx = std::env::temp_dir().join(format!("whoosh_rev_pull_rx_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_rx).unwrap();

        let store = Arc::new(WhooshStore::open(None).unwrap());
        let mut prefs = store.get_prefs().unwrap();
        prefs.save_dir = tmp_rx.to_string_lossy().to_string();
        store.save_prefs(&prefs).unwrap();

        let mob_id = format!("peer_mob_rev_{}", Uuid::new_v4().simple());
        let mob_fp = format!("sha256:mob_rev_{}", Uuid::new_v4().simple());
        store
            .upsert_trusted_peer(&PeerDevice {
                peer_id: mob_id.clone(),
                display_name: "Reverse Mobile".into(),
                device_type: "mobile".into(),
                fingerprint: mob_fp.clone(),
                transport: TransportKind::LanQuic,
                trust_level: TrustLevel::TrustedPermanent,
                network_hint: String::new(),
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

        let node = WhooshCoreNode::start(store.clone(), 0, 0, false).await.unwrap();
        let mob_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mob_port = mob_listener.local_addr().unwrap().port();
        let mob_addr = mob_listener.local_addr().unwrap();

        let mob_id_srv = mob_id.clone();
        let mob_fp_srv = mob_fp.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            // 1. Accept outbound usb_hello from Desktop
            let (ctrl_stream, _) = mob_listener.accept().await.unwrap();
            let (ctrl_r, mut ctrl_w) = ctrl_stream.into_split();
            let mut ctrl_reader = BufReader::new(ctrl_r);
            let mut hello_line = String::new();
            ctrl_reader.read_line(&mut hello_line).await.unwrap();

            let ack = format!(
                "{{\"packet_kind\":\"usb_hello_ack\",\"peer_id\":\"{mob_id_srv}\",\"display_name\":\"Reverse Mobile\",\"device_type\":\"mobile\",\"fingerprint\":\"{mob_fp_srv}\",\"tcp_port\":{mob_port}}}\n"
            );
            ctrl_w.write_all(ack.as_bytes()).await.unwrap();
            ctrl_w.flush().await.unwrap();

            // 2. Request reverse pull stream from Desktop over the QR control tunnel
            let pull_id = "rev_qr_pull_1";
            let pull_req = format!("{{\"packet_kind\":\"usb_pull_request\",\"pull_id\":\"{pull_id}\"}}\n");
            ctrl_w.write_all(pull_req.as_bytes()).await.unwrap();
            ctrl_w.flush().await.unwrap();

            // 3. Accept Desktop's dialed reverse data socket and receive usb_pull_ready
            let (data_stream, _) = mob_listener.accept().await.unwrap();
            let (data_r, mut data_w) = data_stream.into_split();
            let mut data_reader = BufReader::new(data_r);
            let mut ready_line = String::new();
            data_reader.read_line(&mut ready_line).await.unwrap();
            let ready: serde_json::Value = serde_json::from_str(&ready_line).unwrap();
            assert_eq!(ready["packet_kind"], "usb_pull_ready");
            assert_eq!(ready["pull_id"], pull_id);

            // 4. Send real encrypted file offer + chunk + EOF back over the reverse pull socket
            let payload = b"reverse-qr-file-payload-from-mobile-to-desktop!";
            let nonce = "rev_qr_nonce_1";
            let offer = TransferOfferHeader {
                offer_id: "tx_rev_qr_1".into(),
                sender_peer_id: mob_id_srv.clone(),
                sender_name: "Reverse Mobile".into(),
                sender_fingerprint: mob_fp_srv.clone(),
                session_nonce: nonce.into(),
                files: vec![TransferOfferFileItem {
                    item_id: 1,
                    file_name: "rev_qr_book.txt".into(),
                    size_bytes: payload.len() as u64,
                    blake3_hex: None,
                }],
                cipher_suite: Some(CIPHER_CHACHA20_POLY1305.into()),
                sender_tcp_port: mob_port,
                sender_device_type: Some("mobile".into()),
                chat_attachment: false,
                kvm_drag_drop: false,
            };
            let mut offer_line = serde_json::to_vec(&offer).unwrap();
            offer_line.push(b'\n');
            data_w.write_all(&offer_line).await.unwrap();
            data_w.flush().await.unwrap();

            let mut dec_line = String::new();
            data_reader.read_line(&mut dec_line).await.unwrap();
            let dec: TransferDecisionPacket = serde_json::from_str(&dec_line).unwrap();
            assert!(dec.accepted);
            let rx_fp = dec.receiver_fingerprint.unwrap();
            let key = derive_transfer_aead_key(nonce, &mob_fp_srv, &rx_fp);

            let sealed = seal_chunk_payload(&key, 1, 0, payload).unwrap();
            let hdr = FileChunkHeader {
                reserved: [0, 0, 0, 1],
                item_id: 1,
                offset: 0,
            };
            let frame = hdr.encode_frame(&sealed);
            data_w.write_all(&(frame.len() as u32).to_be_bytes()).await.unwrap();
            data_w.write_all(&frame).await.unwrap();
            data_w.write_all(&0u32.to_be_bytes()).await.unwrap();
            data_w.flush().await.unwrap();

            let mut done_line = String::new();
            data_reader.read_line(&mut done_line).await.unwrap();
            let _ = done_tx.send(());
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        });

        node.establish_outbound_lan_control_stream(mob_addr, mob_id.clone())
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), done_rx)
            .await
            .unwrap()
            .unwrap();

        let history = store.list_transfers().unwrap();
        assert!(
            history.iter().any(|r| {
                r.file_name == "rev_qr_book.txt"
                    && r.status == TransferStatus::Completed
                    && r.saved_path.as_ref().map(|p| std::fs::read(p).unwrap() == b"reverse-qr-file-payload-from-mobile-to-desktop!").unwrap_or(false)
            }),
            "desktop must receive and write reverse-QR mobile file via usb_pull_request"
        );
        let _ = std::fs::remove_dir_all(&tmp_rx);
    }

    #[tokio::test]
    async fn receiver_completes_transfer_atomically_without_active_transfer_gap() {
        let store_rx = Arc::new(WhooshStore::open(None).unwrap());
        let id_rx = store_rx.get_identity().unwrap();
        let tmp_rx = std::env::temp_dir().join(format!("whoosh_rx_atomic_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_rx).unwrap();
        let mut prefs_rx = store_rx.get_prefs().unwrap();
        prefs_rx.save_dir = tmp_rx.to_string_lossy().to_string();
        store_rx.save_prefs(&prefs_rx).unwrap();
        let node_rx = WhooshCoreNode::start(store_rx.clone(), 0, 0, false).await.unwrap();
        node_rx
            .require_accept_for_trusted
            .store(false, std::sync::atomic::Ordering::Relaxed);

        let store_tx = Arc::new(WhooshStore::open(None).unwrap());
        let id_tx = store_tx.get_identity().unwrap();
        let node_tx = WhooshCoreNode::start(store_tx.clone(), 0, 0, false).await.unwrap();

        let _ = store_rx.upsert_trusted_peer(&PeerDevice {
            peer_id: id_tx.peer_id.clone(),
            display_name: "SenderNode".into(),
            device_type: "mobile".into(),
            fingerprint: id_tx.fingerprint.clone(),
            transport: TransportKind::LanQuic,
            trust_level: TrustLevel::TrustedPermanent,
            network_hint: "127.0.0.1".into(),
            online: true,
            ip_addr: "127.0.0.1".into(),
            tcp_port: node_tx.tcp_port,
            http_port: 0,
            accent_hex: "#D0F0DC".into(),
            badge_hex: "#10B981".into(),
            remark: String::new(),
            error_message: String::new(),
        });

        let payload = vec![0x5Au8; 640 * 1024];
        let addr_rx: SocketAddr = format!("127.0.0.1:{}", node_rx.tcp_port).parse().unwrap();
        let offer_id = format!("atomic_rx_{}", Uuid::new_v4().simple());
        let tx_res = node_tx
            .send_batch_bytes_with_offer_id(
                addr_rx,
                &id_rx.peer_id,
                "ReceiverNode",
                offer_id.clone(),
                vec![("atomic_payload.bin".into(), payload.clone())],
            )
            .await
            .unwrap();
        assert_eq!(tx_res.len(), 1);
        assert_eq!(tx_res[0].status, TransferStatus::Completed);

        // Once sender finishes after receiving complete ACK, receiver must have
        // zero active_transfer entries and Completed record + saved file in store.
        assert!(
            node_rx.active_transfer.get(&offer_id).is_none(),
            "receiver must clear active_transfer once completed"
        );
        let rx_history = store_rx.list_transfers().unwrap();
        let rec = rx_history
            .iter()
            .find(|r| r.transfer_id == offer_id)
            .expect("receiver history must already contain completed record immediately");
        assert_eq!(rec.status, TransferStatus::Completed);
        assert_eq!(rec.progress_pct, 100);
        let saved = rec.saved_path.as_ref().expect("saved_path must be set");
        assert_eq!(std::fs::read(saved).unwrap(), payload);

        let _ = std::fs::remove_dir_all(&tmp_rx);
    }
}
