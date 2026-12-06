**English** | [简体中文](docs/i18n/README.zh-CN.md) | [日本語](docs/i18n/README.ja.md) | [한국어](docs/i18n/README.ko.md) | [Español](docs/i18n/README.es.md) | [Deutsch](docs/i18n/README.de.md) | [Français](docs/i18n/README.fr.md)

<p align="center">
  <img src="apps/desktop/src-tauri/icons/icon.png" alt="whoosh! icon" width="96" height="96" />
</p>

<h1 align="center">whoosh!</h1>

<p align="center">
  <strong>Cross-platform, zero-relay P2P file transfer, encrypted chat, smart clipboard, and desktop KVM collaboration suite.</strong>
</p>

<p align="center">
  <img alt="License: Apache-2.0" src="https://img.shields.io/badge/License-Apache--2.0-6C5CE7?style=flat-square" />
  <img alt="Platforms" src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows%20%7C%20Linux%20%7C%20Web-3B82F6?style=flat-square" />
  <img alt="Crypto" src="https://img.shields.io/badge/Crypto-ChaCha20--Poly1305%20%7C%20Ed25519%20%7C%20BLAKE3-10B981?style=flat-square" />
  <img alt="Zero Relay" src="https://img.shields.io/badge/Zero--Knowledge-No%20Cloud%20File%20Relay-F59E0B?style=flat-square" />
</p>

`whoosh!` unifies **zero-install browser QR cross-network WebRTC P2P transfers** and **full-speed native LAN desktop transfers** inside a clean frosted-glass desktop app (`Tauri/Wry + Rust + React`), backed by a pluggable transport engine supporting cross-screen KVM keyboard/mouse control, encrypted chat, smart clipboard sharing, and wired USB (`usbmuxd` / `ADB`) tunnels.

---

## Core Capabilities

### 1. High-Speed Encrypted P2P File & Folder Transfer
- **256 KB Streaming AEAD Chunks**: Native LAN TCP streams split payloads into 256 KB frames with per-chunk `ChaCha20-Poly1305` encryption, streaming `BLAKE3` integrity checks, and zero third-party cloud storage.
- **Folder Batching & Resume Checkpoints**: Stage multiple files or entire folders via picker or drag-and-drop; interrupted transfers resume automatically from `.whooshpart` byte checkpoints (`resume_checkpoints`).
- **Mutual Encryption Guard & Pre-Send Online Check**: Automatically probes peer reachability before sending and verifies that both sender and receiver share matching encryption preferences (`encrypt_file_transfer`) before streaming bytes.
- **Live Suspended Progress & Desktop Alerts**: Tracks percentage, transferred/total bytes, real-time speed (`MB/s`), elapsed time, and ETA in a dedicated progress view or top suspended bar, with optional desktop notifications and auto window focus on incoming files.

### 2. Encrypted Multi-IP QR Pairing & Manual IP Probe
- **Zero-Plaintext-IP QR Bundles**: Pairing QR codes (`whoosh://pair?r=...&ep=...#key=...`) encrypt local LAN IPv4, global IPv6, STUN public IPv4, and optional manual public IP hints using an ephemeral secret key.
- **Automatic Sequential Candidate Probing**: Scanned devices automatically prioritize same-subnet interfaces and probe every encrypted endpoint until the fastest reachable path succeeds.
- **Manual IP Direct Confirmation**: Paste/type an `IPv4`, `IPv6`, or `IP:port` directly into the pairing input to probe peer identity (`display_name`, `peer_id`, `fingerprint`, trust state) in a confirmation modal before establishing the link.
- **Reverse-LAN Control & Auto-Recovery**: Establishes persistent bidirectional control tunnels across NAT/subnets and runs periodic reachability probes so previously paired devices recover online status automatically without re-scanning.

### 3. End-to-End Encrypted Chat & Burn-After-Reading
- **1-on-1 Direct & Multi-Device Group Rooms**: Start encrypted direct rooms from any trusted device or create multi-peer encrypted groups with customizable nicknames and avatars.
- **Message Delivery & Read Receipts**: Tracks real sending failure states (`retry`), delivered checkmarks (`✓`), and mutual read receipts (`✓✓`).
- **Burn-After-Reading Mode**: Toggle timed self-destruct timers per conversation; secret messages wipe both UI state and local database storage after countdown expiry.
- **Inline File Attachments**: Send files/documents directly inside chat with image/Markdown/text preview and one-click folder reveal.

### 4. Smart Clipboard Push
- **Text & File Auto-Detection**: When pushing clipboard content to a paired peer, plain text renders in a clean modal with **Copy** and **Close** buttons, while copied local files or images automatically stream as native file transfers instead of `.txt` wrappers.

### 5. Cross-Screen Desktop KVM & Edge Drag-and-Drop
- **Multi-Display Arrangement Topology**: Configure virtual screen edges between paired desktops in a visual display canvas.
- **Low-Latency UDP HID Relay**: Seamlessly move mouse cursors and type across screens using native OS input APIs (`CoreGraphics` on macOS, `SendInput` on Windows), complete with an emergency panic release hotkey.
- **Cursor-Edge File Drag-and-Drop**: Drag files past a configured screen edge to drop them directly into the target desktop's active window/cursor target.

### 6. Offline USB Direct & Zero-Install Web Portal
- **Wired USB Tunnels (`whoosh-hwlink`)**: Auto-detect connected iOS (`usbmuxd`) and Android (`ADB`) devices over USB cable for driverless high-speed wired transfers even with Wi-Fi disabled.
- **`whoosh! Web` Browser Fallback**: Anyone without the native app can scan the QR code in any modern browser to exchange files and clipboard text over end-to-end encrypted WebRTC DataChannels + Service Worker streaming downloads.

### 7. Ed25519 TOFU Security & Device Management
- **Cryptographic Identity & Remarks**: Every node holds a persistent Ed25519 keypair and SHA-256 fingerprint (`peer_id`); assign custom remarks synced across home cards and chat rooms, switch persistently between Grid/List views, or toggle LAN discoverability & Do Not Disturb (`DND`) at any time.
- **4-Digit SAS Verification**: First-time connections display symmetric 4-digit verification codes derived from room nonces and both fingerprints before trusting permanently.

---

## System Architecture

```mermaid
flowchart LR
    subgraph Desktop["whoosh! Desktop (Tauri / Axum / Core)"]
        UI["React Glass UI"]
        API["Axum Local IPC (:8080)"]
        Core["whoosh-core (mDNS / UDP 45888 / TCP AEAD Stream)"]
        KVM["whoosh-kvm (HID Relay & Edge Drop)"]
        HW["whoosh-hwlink (usbmuxd / ADB)"]
        UI <--> API
        API <--> Core
        API <--> KVM
        API <--> HW
    end

    Signaling["whoosh-signaling (Zero-Knowledge WebSocket / ICE Relay)"]
    Web["whoosh! Web (Browser WebRTC Portal)"]
    Mobile["Official Mobile App (iOS / Android)"]

    Core <-->|"Encrypted TCP + Reverse-LAN Tunnel"| Mobile
    HW <-->|"USB Wired Tunnel"| Mobile
    UI <-->|"SDP / ICE + #key E2EE"| Signaling
    Signaling <-->|"Zero-Knowledge Relay"| Web
    UI <-->|"WebRTC DataChannel"| Web
```

## Repository Structure

```text
whoosh/
├── crates/
│   ├── whoosh-protocol/   # Wire packets, 128-bit Room IDs, HKDF / ChaCha20-Poly1305 #key zero-knowledge derivation
│   ├── whoosh-core/       # Ed25519 TOFU identity & SQLite store, mDNS/UDP discovery, 256KB AEAD chunked transfer & resume, E2EE chat
│   ├── whoosh-kvm/        # Cross-platform low-latency desktop KVM & edge drag-and-drop relay (CoreGraphics / SendInput)
│   └── whoosh-hwlink/     # USB (ADB / usbmuxd) offline hardware link discovery & port forwarding
├── apps/
│   ├── signaling/         # Self-hostable stateless WebSocket zero-knowledge signaling server & desktop IPC API (Axum + Docker)
│   ├── web/               # whoosh! Web: React + WebRTC + Service Worker cross-network QR transfer portal
│   └── desktop/           # whoosh! Desktop: Tauri/Wry + Rust frosted-glass desktop app (macOS / Windows / Linux)
├── docs/                  # Architecture & localized READMEs
└── scripts/               # Unified frontend + Rust + native app packaging scripts
```

---

## Official Mobile Companion App (iOS & Android)

To protect users from re-skinned store clones and ensure platform store compliance, the **official native mobile app (`whoosh-mobile`) is maintained in a separate private repository and distributed for iOS & Android**, 100% wire-compatible with open-source `whoosh-protocol`:

- **100% Open-Source Web Fallback**: Any mobile browser can scan the desktop QR code to open `whoosh! Web` for end-to-end encrypted P2P file and clipboard transfers with zero app installation required.
- **Native Mobile Companion Experience**: Unlocks one-tap LAN & encrypted multi-IP QR pairing, manual IP confirmation connect, background keepalive / Dynamic Island live progress (`ActivityKit`), system Share Extension direct send, smart clipboard file/text detection, encrypted DM/group chat, and long-press device management.

---

## Quick Start & Build

### 1. Run All Rust Workspace Tests
```bash
cargo test --workspace
```

### 2. Full Desktop Build & Native App Packaging (Recommended)
To prevent frontend/backend mismatches, use the unified build script which compiles both `apps/desktop` and `apps/web`, builds the full Rust workspace in release mode, syncs fresh static assets, and packages the native app bundle:

- **macOS (`dist/macos/whoosh!.app`)**:
```bash
./scripts/build-all.sh
```
- **Windows**:
```powershell
.\scripts\build-all.ps1
```

### 3. Self-Host the Zero-Knowledge Signaling Server
```bash
cargo run -p whoosh-signaling
```
Or deploy with Docker:
```bash
docker compose up -d
```

### 4. Develop Frontends Separately
```bash
# Web Portal (apps/web)
cd apps/web && npm install && npm run dev

# Desktop UI (apps/desktop)
cd apps/desktop && npm install && npm run build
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
| Switch Tabs (Home / QR / KVM / Chat) | `Cmd + 1 / 2 / 3 / 4` | `Ctrl + 1 / 2 / 3 / 4` |
| Dismiss Modal / Back to Home | `Esc` | `Esc` |

---

## License & Brand/Asset Reservation

- **Source Code**: All source code in this repository is licensed under the **[Apache License 2.0](LICENSE)** (permissive dependencies only; see [`deny.toml`](deny.toml)).
- **Trademarks & Visual Assets**: The `whoosh!` brand name, logo, app icons, and original 3D/illustration assets (`apps/*/public/assets/`, `apps/desktop/src-tauri/icons/`) are **All Rights Reserved** under **[`LICENSE-ASSETS.md`](LICENSE-ASSETS.md)**. Forks and derivative works are welcome under Apache-2.0, provided you replace all protected branding and original visual assets with your own.
