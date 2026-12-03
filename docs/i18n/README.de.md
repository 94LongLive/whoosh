[English](../../README.md) | [简体中文](README.zh-CN.md) | [日本語](README.ja.md) | [한국어](README.ko.md) | [Español](README.es.md) | **Deutsch** | [Français](README.fr.md)

# whoosh!

> Plattformübergreifendes P2P-Dateiübertragungs- und Multi-Device-Tool ohne zentrale Relay-Server (Protocol · Signaling · Web · Desktop).

`whoosh!` verbindet **installationsfreie Browser-QR-Übertragungen über Netzwerkgrenzen hinweg** mit **nativen Desktop-Clients für maximale LAN-Geschwindigkeit** – auf Basis eines erweiterbaren Transportkerns für Multi-Monitor-KVM und Offline-Verbindungen per USB oder Bluetooth.

---

## Repository-Struktur

Dieses Open-Source-Repository enthält das Kernprotokoll, den zustandslosen Signaling-Server, das Web-Portal und den Desktop-Client:

```text
whoosh/
├── crates/
│   ├── whoosh-protocol/   # Wire-Protokoll, 128-Bit-Room-IDs, HKDF / ChaCha20-Poly1305 Zero-Knowledge-Ableitung
│   ├── whoosh-core/       # Ed25519 TOFU-Vertrauensmodell, mDNS-Erkennung, 256KB-AEAD-Streaming & Fortsetzung
│   ├── whoosh-kvm/        # Latenzarmes Desktop-KVM & Drag-and-Drop über Bildschirmränder
│   └── whoosh-hwlink/     # USB- (ADB / usbmuxd) & Offline-Hardware-Erkennung
├── apps/
│   ├── signaling/         # Selbst-hostbarer zustandsloser WebSocket-Signaling-Server (Axum + Docker)
│   ├── web/               # whoosh! Web: React + WebRTC + Service Worker QR-Portal
│   └── desktop/           # whoosh! Desktop: Nativer Desktop-Client (macOS / Windows / Linux)
├── docs/                  # PRD, technische Spezifikationen, Design-System & mehrsprachige READMEs
└── scripts/               # Desktop-Build- und Paketierungsskripte
```

---

## Offizielle Mobile-Begleit-App (iOS & Android)

Um Nutzer vor nachgeahmten Klon-Apps in App Stores zu schützen, wird die **offizielle native Mobile-App (`whoosh-mobile`) in einem separaten privaten Repository gepflegt und exklusiv über den App Store und Google Play veröffentlicht**, vollständig kompatibel mit dem offenen `whoosh-protocol`:

- **100% Open-Source-Web-Alternative**: Jeder mobile Browser kann ohne App-Installation den QR-Code scannen und über `whoosh! Web` Ende-zu-Ende-verschlüsselte P2P-Transfers durchführen.
- **Offizielle Native App**: Bietet iOS Share Extension, Live Activity (Dynamic Island), Android Floating Island Quick-Drop und volle LAN-P2P-Geschwindigkeit.

---

## Schnellstart

### 1. Rust-Workspace-Tests ausführen
```bash
cargo test --workspace
```

### 2. Zero-Knowledge-Signaling-Server starten
```bash
cargo run -p whoosh-signaling
```
Oder per Docker starten:
```bash
docker compose up -d
```

### 3. Web-Portal starten (`apps/web`)
```bash
cd apps/web
npm install
npm run dev
```

### 4. Desktop-UI bauen (`apps/desktop`)
```bash
cd apps/desktop
npm install
npm run build
```

---

## Tastaturkürzel (Desktop & macOS)

| Aktion | macOS | Windows / Linux |
| :--- | :--- | :--- |
| App vollständig beenden | `Cmd + Q` | `Alt + F4` |
| Fenster schließen (in Menüleiste ausblenden) | `Cmd + W` | — |
| Minimieren / App ausblenden | `Cmd + M` / `Cmd + H` | — |
| Kopieren / Einfügen / Ausschneiden / Alles auswählen / Rückgängig | `Cmd + C / V / X / A / Z` | `Ctrl + C / V / X / A / Z` |
| Dateien senden | `Cmd + O` | `Ctrl + O` |
| QR-Kopplung & WebRTC | `Cmd + K` | `Ctrl + K` |
| Geräte & Verlauf aktualisieren | `Cmd + R` | `Ctrl + R` |
| Einstellungen öffnen | `Cmd + ,` | `Ctrl + ,` |
| Tabs wechseln (Home / QR / KVM / Direkt) | `Cmd + 1 / 2 / 3 / 4` | `Ctrl + 1 / 2 / 3 / 4` |
| Dialog schließen / Zur Startseite | `Esc` | `Esc` |

---

## Lizenz & Schutz von Marken und Grafiken

- **Quellcode**: Der gesamte Quellcode in diesem Repository steht unter der **[Apache License 2.0](../../LICENSE)** (siehe [`deny.toml`](../../deny.toml)).
- **Marken & Visuelle Assets**: Der Name `whoosh!`, Logos, App-Icons und alle originalen 3D-/Illustrationsgrafiken bleiben gemäß **[`LICENSE-ASSETS.md`](../../LICENSE-ASSETS.md)** geschützt (**All Rights Reserved**). Forks unter Apache-2.0 müssen geschützte Marken und Grafiken durch eigene ersetzen.
