use std::path::Path;

use serde::{Deserialize, Serialize};
use whoosh_protocol::WhooshErrorCode;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareLink {
    pub link_id: String,
    pub kind: String,
    pub peer_name: String,
    pub ready: bool,
    pub active: bool,
    pub bandwidth_label: String,
    pub status_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareProbeReport {
    pub usbmuxd_socket_present: bool,
    pub bluetooth_powered_on: bool,
    pub links: Vec<HardwareLink>,
}

/// Probe real physical USB (`usbmuxd` / Android `adb`) and system Bluetooth controller state.
/// Returns an empty `links` list when no physical device is plugged in or paired (zero fake links).
pub fn probe_physical_links(usb_tunnel_active: bool, ble_enabled: bool) -> HardwareProbeReport {
    let mut links = Vec::new();
    let usbmuxd_socket_present = Path::new("/var/run/usbmuxd").exists();
    let bluetooth_powered_on = detect_bluetooth_power();

    #[cfg(target_os = "macos")]
    {
        if usbmuxd_socket_present {
            let usb_devices = list_usbmuxd_usb_devices();
            if !usb_devices.is_empty() {
                for dev in usb_devices {
                    let short_sn: String = dev.serial_number.chars().take(8).collect();
                    links.push(HardwareLink {
                        link_id: format!("usbmux-{}-{}", dev.device_id, dev.serial_number),
                        kind: "usb_direct".into(),
                        peer_name: if short_sn.is_empty() {
                            format!("iPhone/iPad USB #{}", dev.device_id)
                        } else {
                            format!("iOS USB ({short_sn})")
                        },
                        ready: true,
                        active: usb_tunnel_active,
                        bandwidth_label: "USB 3.0 直连".into(),
                        status_text: if usb_tunnel_active {
                            "usbmuxd 直连隧道已激活".into()
                        } else {
                            "已检测到物理 iOS 有线设备".into()
                        },
                    });
                }
            } else if let Ok(out) = std::process::Command::new("ioreg")
                .args(["-p", "IOUSB", "-w0", "-l"])
                .output()
            {
                let text = String::from_utf8_lossy(&out.stdout);
                for candidate in ["iPhone", "iPad"] {
                    if text.contains(candidate) {
                        links.push(HardwareLink {
                            link_id: format!("usb-{}", candidate.to_lowercase()),
                            kind: "usb_direct".into(),
                            peer_name: format!("{candidate} (USB Direct)"),
                            ready: true,
                            active: usb_tunnel_active,
                            bandwidth_label: "USB 3.0 直连".into(),
                            status_text: if usb_tunnel_active {
                                "USB 直连隧道已激活".into()
                            } else {
                                "已检测到物理有线设备".into()
                            },
                        });
                    }
                }
            }
        }
    }

    if let Ok(out) = std::process::Command::new("adb").arg("devices").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines().skip(1) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 && parts[1] == "device" {
                    links.push(HardwareLink {
                        link_id: format!("adb-{}", parts[0]),
                        kind: "usb_direct".into(),
                        peer_name: format!("Android ({})", parts[0]),
                        ready: true,
                        active: usb_tunnel_active,
                        bandwidth_label: "ADB USB Direct".into(),
                        status_text: "Android USB 调试通道就绪".into(),
                    });
                }
            }
        }
    }

    if bluetooth_powered_on && ble_enabled {
        links.push(HardwareLink {
            link_id: "ble-local-adapter".into(),
            kind: "ble_l2cap".into(),
            peer_name: "本机蓝牙低功耗控制器".into(),
            ready: true,
            active: true,
            bandwidth_label: "BLE L2CAP CoC".into(),
            status_text: "蓝牙近场广播就绪，等待近场手机扫描".into(),
        });
    }

    HardwareProbeReport {
        usbmuxd_socket_present,
        bluetooth_powered_on,
        links,
    }
}

pub fn validate_usb_tunnel_activation(report: &HardwareProbeReport) -> Result<(), WhooshErrorCode> {
    let has_usb = report.links.iter().any(|l| l.kind == "usb_direct");
    if !has_usb {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbTunnelHandle {
    pub serial: String,
    pub local_port: u16,
    pub remote_port: u16,
    pub kind: String,
}

/// Build the exact `adb forward` command arguments used to bridge a physical Android USB tunnel.
pub fn build_adb_forward_args(serial: &str, local_port: u16, remote_port: u16) -> Vec<String> {
    vec![
        "-s".to_string(),
        serial.to_string(),
        "forward".to_string(),
        format!("tcp:{local_port}"),
        format!("tcp:{remote_port}"),
    ]
}

/// Establish a real `adb forward` TCP-over-USB tunnel to a connected Android device.
pub fn open_adb_forward_tunnel(
    serial: &str,
    local_port: u16,
    remote_port: u16,
) -> Result<UsbTunnelHandle, WhooshErrorCode> {
    if serial.trim().is_empty() || local_port == 0 || remote_port == 0 {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    let args = build_adb_forward_args(serial, local_port, remote_port);
    let out = std::process::Command::new("adb")
        .args(&args)
        .output()
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    if !out.status.success() {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    Ok(UsbTunnelHandle {
        serial: serial.to_string(),
        local_port,
        remote_port,
        kind: "adb_usb_forward".to_string(),
    })
}

/// Build the exact `adb reverse` command arguments so the Android phone reaches Desktop localhost ports over USB.
pub fn build_adb_reverse_args(serial: &str, remote_port: u16, local_port: u16) -> Vec<String> {
    vec![
        "-s".to_string(),
        serial.to_string(),
        "reverse".to_string(),
        format!("tcp:{remote_port}"),
        format!("tcp:{local_port}"),
    ]
}

/// Establish a real `adb reverse` tunnel so Android physical devices can reach Desktop signaling/TCP over USB.
pub fn open_adb_reverse_tunnel(
    serial: &str,
    remote_port: u16,
    local_port: u16,
) -> Result<(), WhooshErrorCode> {
    if serial.trim().is_empty() || remote_port == 0 || local_port == 0 {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    let args = build_adb_reverse_args(serial, remote_port, local_port);
    let out = std::process::Command::new("adb")
        .args(&args)
        .output()
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    if !out.status.success() {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    Ok(())
}

/// Remove a previously established `adb reverse` tunnel.
pub fn close_adb_reverse_tunnel(serial: &str, remote_port: u16) -> Result<(), WhooshErrorCode> {
    let out = std::process::Command::new("adb")
        .args(["-s", serial, "reverse", "--remove", &format!("tcp:{remote_port}")])
        .output()
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    if !out.status.success() {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    Ok(())
}

/// Tear down a previously created `adb forward` USB tunnel.
pub fn close_adb_forward_tunnel(local_port: u16) -> Result<(), WhooshErrorCode> {
    let out = std::process::Command::new("adb")
        .args(["forward", "--remove", &format!("tcp:{local_port}")])
        .output()
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    if !out.status.success() {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    Ok(())
}

/// Build a binary `usbmuxd` v1 XML-plist `ListDevices` request packet.
pub fn build_usbmuxd_list_devices_packet(tag: u32) -> Vec<u8> {
    const USBMUXD_PLIST_BODY: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>MessageType</key>
  <string>ListDevices</string>
  <key>ClientVersionString</key>
  <string>whoosh-hwlink</string>
  <key>ProgName</key>
  <string>whoosh</string>
</dict>
</plist>"#;
    let total_len = (16 + USBMUXD_PLIST_BODY.len()) as u32;
    let mut pkt = Vec::with_capacity(total_len as usize);
    pkt.extend_from_slice(&total_len.to_le_bytes());
    pkt.extend_from_slice(&1u32.to_le_bytes()); // version = 1
    pkt.extend_from_slice(&8u32.to_le_bytes()); // message = 8 (plist)
    pkt.extend_from_slice(&tag.to_le_bytes());
    pkt.extend_from_slice(USBMUXD_PLIST_BODY);
    pkt
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbmuxDevice {
    pub device_id: u32,
    pub serial_number: String,
    pub connection_type: String,
}

fn extract_plist_dict_tag(dict_xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let start = dict_xml.find(&needle)? + needle.len();
    let rest = dict_xml[start..].trim_start();
    for tag in ["string", "integer"] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        if let Some(after_open) = rest.strip_prefix(&open) {
            if let Some(end) = after_open.find(&close) {
                return Some(after_open[..end].trim().to_string());
            }
        }
    }
    None
}

/// Parse iOS devices connected via USB from usbmuxd `ListDevices` XML plist response.
pub fn parse_usbmuxd_devices_plist(xml: &str) -> Vec<UsbmuxDevice> {
    let mut out = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    let search_start = xml
        .find("<key>DeviceList</key>")
        .and_then(|pos| xml[pos..].find("<array>").map(|a| pos + a))
        .unwrap_or(0);
    let scope = &xml[search_start..];
    let mut cursor = 0;

    while let Some(rel_open) = scope[cursor..].find("<dict>") {
        let block_start = cursor + rel_open;
        let mut scan = block_start + "<dict>".len();
        let mut depth = 1usize;
        let mut block_end = None;
        while depth > 0 {
            let next_open = scope[scan..].find("<dict>").map(|i| scan + i);
            let next_close = scope[scan..].find("</dict>").map(|i| scan + i);
            match (next_open, next_close) {
                (Some(o), Some(c)) if o < c => {
                    depth += 1;
                    scan = o + "<dict>".len();
                }
                (_, Some(c)) => {
                    depth -= 1;
                    scan = c + "</dict>".len();
                    if depth == 0 {
                        block_end = Some(scan);
                        break;
                    }
                }
                _ => break,
            }
        }
        let Some(end_idx) = block_end else {
            break;
        };
        let block = &scope[block_start..end_idx];
        if let Some(id_str) = extract_plist_dict_tag(block, "DeviceID") {
            if let Ok(device_id) = id_str.parse::<u32>() {
                let conn = extract_plist_dict_tag(block, "ConnectionType")
                    .unwrap_or_else(|| "USB".to_string());
                if conn.eq_ignore_ascii_case("USB") && seen_ids.insert(device_id) {
                    let serial_number =
                        extract_plist_dict_tag(block, "SerialNumber").unwrap_or_default();
                    out.push(UsbmuxDevice {
                        device_id,
                        serial_number,
                        connection_type: conn,
                    });
                }
            }
        }
        cursor = end_idx;
    }
    out
}

/// Build a binary `usbmuxd` v1 XML-plist `Connect` packet targeting `port_host_order` on iOS.
pub fn build_usbmuxd_connect_packet(tag: u32, device_id: u32, port_host_order: u16) -> Vec<u8> {
    let port_net = u16::from_ne_bytes(port_host_order.to_be_bytes());
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n  \
<key>MessageType</key>\n  <string>Connect</string>\n  \
<key>ClientVersionString</key>\n  <string>whoosh-hwlink</string>\n  \
<key>ProgName</key>\n  <string>whoosh</string>\n  \
<key>DeviceID</key>\n  <integer>{device_id}</integer>\n  \
<key>PortNumber</key>\n  <integer>{port_net}</integer>\n\
</dict>\n</plist>"
    );
    let body_bytes = body.as_bytes();
    let total_len = (16 + body_bytes.len()) as u32;
    let mut pkt = Vec::with_capacity(total_len as usize);
    pkt.extend_from_slice(&total_len.to_le_bytes());
    pkt.extend_from_slice(&1u32.to_le_bytes());
    pkt.extend_from_slice(&8u32.to_le_bytes());
    pkt.extend_from_slice(&tag.to_le_bytes());
    pkt.extend_from_slice(body_bytes);
    pkt
}

/// Query attached USB iOS devices via `/var/run/usbmuxd`.
pub fn list_usbmuxd_usb_devices() -> Vec<UsbmuxDevice> {
    #[cfg(unix)]
    {
        if let Ok(xml) = query_usbmuxd_devices() {
            return parse_usbmuxd_devices_plist(&xml);
        }
    }
    Vec::new()
}

/// Open a direct tunneled stream to TCP port `remote_port` on iOS device `device_id` via `/var/run/usbmuxd`.
#[cfg(unix)]
pub fn connect_usbmuxd_tcp(
    device_id: u32,
    remote_port: u16,
) -> Result<std::os::unix::net::UnixStream, WhooshErrorCode> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let mut stream =
        UnixStream::connect("/var/run/usbmuxd").map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));

    let req = build_usbmuxd_connect_packet(2, device_id, remote_port);
    stream
        .write_all(&req)
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;

    let mut hdr = [0u8; 16];
    stream
        .read_exact(&mut hdr)
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    let total_len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
    if total_len < 16 || total_len > 1024 * 1024 {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    let mut body = vec![0u8; total_len - 16];
    stream
        .read_exact(&mut body)
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    let resp = String::from_utf8_lossy(&body);
    let ok = extract_plist_dict_tag(&resp, "Number")
        .map(|n| n == "0")
        .unwrap_or(false);
    if !ok {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

/// Query attached iOS USB devices directly over `/var/run/usbmuxd` UNIX domain socket.
#[cfg(unix)]
pub fn query_usbmuxd_devices() -> Result<String, WhooshErrorCode> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let mut stream =
        UnixStream::connect("/var/run/usbmuxd").map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));

    let req = build_usbmuxd_list_devices_packet(1);
    stream
        .write_all(&req)
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;

    let mut hdr = [0u8; 16];
    stream
        .read_exact(&mut hdr)
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    let total_len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
    if total_len < 16 || total_len > 1024 * 1024 {
        return Err(WhooshErrorCode::Hw404DeviceNotFound);
    }
    let mut body = vec![0u8; total_len - 16];
    stream
        .read_exact(&mut body)
        .map_err(|_| WhooshErrorCode::Hw404DeviceNotFound)?;
    Ok(String::from_utf8_lossy(&body).to_string())
}

fn detect_bluetooth_power() -> bool {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("defaults")
            .args([
                "read",
                "/Library/Preferences/com.apple.Bluetooth",
                "ControllerPowerState",
            ])
            .output()
        {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout).trim() == "1";
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_activation_rejects_when_no_cable_attached() {
        let empty_report = HardwareProbeReport {
            usbmuxd_socket_present: false,
            bluetooth_powered_on: false,
            links: vec![],
        };
        assert_eq!(
            validate_usb_tunnel_activation(&empty_report),
            Err(WhooshErrorCode::Hw404DeviceNotFound)
        );
    }

    #[test]
    fn adb_forward_args_and_missing_device_error() {
        let args = build_adb_forward_args("R58M12345AB", 53318, 53318);
        assert_eq!(
            args,
            vec!["-s", "R58M12345AB", "forward", "tcp:53318", "tcp:53318"]
        );
        assert_eq!(
            open_adb_forward_tunnel("", 53318, 53318),
            Err(WhooshErrorCode::Hw404DeviceNotFound)
        );
        assert_eq!(
            open_adb_forward_tunnel("nonexistent-serial-9999", 53318, 53318),
            Err(WhooshErrorCode::Hw404DeviceNotFound)
        );
    }

    #[test]
    fn usbmuxd_list_devices_packet_format_is_valid() {
        let pkt = build_usbmuxd_list_devices_packet(42);
        assert!(pkt.len() > 16);
        let len = u32::from_le_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]) as usize;
        let version = u32::from_le_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
        let msg = u32::from_le_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
        let tag = u32::from_le_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]);
        assert_eq!(len, pkt.len());
        assert_eq!(version, 1);
        assert_eq!(msg, 8);
        assert_eq!(tag, 42);
        let body = std::str::from_utf8(&pkt[16..]).unwrap();
        assert!(body.contains("<string>ListDevices</string>"));
    }

    #[test]
    fn usbmuxd_plist_parse_connect_packet_and_adb_reverse() {
        let sample = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>DeviceList</key><array>
<dict>
  <key>DeviceID</key><integer>7</integer>
  <key>Properties</key>
  <dict>
    <key>ConnectionType</key><string>USB</string>
    <key>DeviceID</key><integer>7</integer>
    <key>SerialNumber</key><string>00008130-ABC123</string>
  </dict>
</dict>
<dict>
  <key>DeviceID</key><integer>9</integer>
  <key>Properties</key>
  <dict>
    <key>ConnectionType</key><string>Network</string>
    <key>SerialNumber</key><string>WIFI-ONLY</string>
  </dict>
</dict>
</array></dict></plist>"#;
        let devs = parse_usbmuxd_devices_plist(sample);
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].device_id, 7);
        assert_eq!(devs[0].serial_number, "00008130-ABC123");

        let pkt = build_usbmuxd_connect_packet(9, 7, 45889);
        let body = std::str::from_utf8(&pkt[16..]).unwrap();
        assert!(body.contains("<string>Connect</string>"));
        assert!(body.contains("<integer>7</integer>"));
        let expected_port = u16::from_ne_bytes(45889u16.to_be_bytes());
        assert!(body.contains(&format!("<integer>{expected_port}</integer>")));

        let rev = build_adb_reverse_args("R58M12345AB", 8080, 8080);
        assert_eq!(
            rev,
            vec!["-s", "R58M12345AB", "reverse", "tcp:8080", "tcp:8080"]
        );
    }
}
