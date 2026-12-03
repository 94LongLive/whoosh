**English** | [简体中文](docs/i18n/README.zh-CN.md) | [日本語](docs/i18n/README.ja.md) | [한국어](docs/i18n/README.ko.md) | [Español](docs/i18n/README.es.md) | [Deutsch](docs/i18n/README.de.md) | [Français](docs/i18n/README.fr.md)

# whoosh!

> Cross-platform, zero-relay P2P file transfer and multi-device collaboration tool (Protocol · Signaling · Web · Desktop).

`whoosh!` bridges **zero-install browser QR cross-network P2P transfer** and **native full-speed LAN client transfer**, powered by a pluggable transport core that also supports desktop multi-monitor KVM keyboard/mouse relay and offline USB/Bluetooth direct links.

---

## Repository Architecture

This open-source repository contains the core protocol, stateless signaling server, zero-install web portal, and cross-platform desktop client:

```text
whoosh/
├── crates/
│   ├── whoosh-protocol/   # Wire protocol, 128-bit Room IDs, HKDF / ChaCha20-Poly1305 #key zero-knowledge derivation
│   ├── whoosh-core/       # Ed25519 TOFU identity & trust, mDNS discovery, 256KB AEAD chunked transfer & resume
│   ├── whoosh-kvm/        # Cross-platform low-latency desktop KVM & edge drag-and-drop relay (CoreGraphics / SendInput)
│   └── whoosh-hwlink/     # USB (ADB / usbmuxd) & offline hardware link discovery
├── apps/
│   ├── signaling/         # Self-hostable stateless WebSocket zero-knowledge signaling server (Axum + Docker)
│   ├── web/               # whoosh! Web: React + WebRTC + Service Worker cross-network QR transfer portal
│   └── desktop/           # whoosh! Desktop: Tauri/Wry + Rust cross-platform desktop app (macOS / Windows / Linux)
├── docs/                  # PRD, technical specs, design docs & localized READMEs
└── scripts/               # Desktop packaging scripts
```

---

## Official Mobile Companion App (iOS & Android)

To protect users from re-skinned store clones and ensure app store compliance, the **official native mobile app (`whoosh-mobile`) is maintained in a separate private repository and distributed exclusively on the App Store & Google Play**, fully interoperable with the open-source `whoosh-protocol`:

- **100% Open-Source Web Fallback**: Any mobile browser can scan the QR code and open the open-source `whoosh! Web` portal for end-to-end encrypted P2P transfers with zero app installation required.
- **Official Mobile App Experience**: Unlocks iOS Share Extension one-tap sending, Live Activity (Dynamic Island) live progress, Android floating island quick drop, direct photo library access, and full-speed LAN P2P transfer.

---

## Quick Start

### 1. Run Rust Workspace Tests
```bash
cargo test --workspace
```

### 2. Start the Zero-Knowledge Signaling Server
```bash
cargo run -p whoosh-signaling
```
Or deploy with Docker:
```bash
docker compose up -d
```

### 3. Run the Web Portal (`apps/web`)
```bash
cd apps/web
npm install
npm run dev
```

### 4. Build the Desktop UI (`apps/desktop`)
```bash
cd apps/desktop
npm install
npm run build
```

---

## Desktop & macOS Keyboard Shortcuts

| Action | macOS | Windows / Linux |
| :--- | :--- | :--- |
| Quit Application | `Cmd + Q` | `Alt + F4` |
| Close Window (Hide to Menu Bar / Tray) | `Cmd + W` | — |
| Minimize Window | `Cmd + M` | — |
| Hide Window | `Cmd + H` | — |
| Copy / Paste / Cut / Select All / Undo | `Cmd + C / V / X / A / Z` | `Ctrl + C / V / X / A / Z` |
| Send Files | `Cmd + O` | `Ctrl + O` |
| QR Pairing & WebRTC | `Cmd + K` | `Ctrl + K` |
| Refresh Peers & History | `Cmd + R` | `Ctrl + R` |
| Open Settings | `Cmd + ,` | `Ctrl + ,` |
| Switch Tabs (Home / QR / KVM / Direct) | `Cmd + 1 / 2 / 3 / 4` | `Ctrl + 1 / 2 / 3 / 4` |
| Dismiss Modal / Back to Home | `Esc` | `Esc` |

---

## License & Brand/Asset Reservation

- **Source Code**: All source code in this repository is licensed under the **[Apache License 2.0](LICENSE)** (permissive dependencies only; see [`deny.toml`](deny.toml)).
- **Trademarks & Visual Assets**: The `whoosh!` brand name, logo, app icons, and original 3D/illustration assets (`apps/*/public/assets/`, `design-system/`, `ui-prototype/assets/`) are **All Rights Reserved** under **[`LICENSE-ASSETS.md`](LICENSE-ASSETS.md)**. Forks and derivative works are welcome under Apache-2.0, provided you replace all protected branding and original visual assets with your own.
