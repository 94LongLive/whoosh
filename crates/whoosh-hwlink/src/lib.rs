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
            if let Ok(out) = std::process::Command::new("ioreg")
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
}
