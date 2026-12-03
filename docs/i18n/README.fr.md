[English](../../README.md) | [简体中文](README.zh-CN.md) | [日本語](README.ja.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Deutsch](README.de.md) | **Français**

# whoosh!

> Outil multiplateforme de transfert de fichiers P2P sans relais officiel et de collaboration multi-appareils (Protocol · Signaling · Web · Desktop).

`whoosh!` associe le **transfert P2P inter-réseaux sans installation via QR code dans le navigateur** au **transfert LAN natif à pleine vitesse sur ordinateur**, grâce à un cœur modulaire prenant également en charge le partage clavier/souris multi-écrans (KVM) et la connexion directe hors ligne USB/Bluetooth.

---

## Architecture du Dépôt

Ce dépôt open source contient le protocole central, le serveur de signalisation sans état, le portail web et l'application de bureau :

```text
whoosh/
├── crates/
│   ├── whoosh-protocol/   # Protocole réseau, Room ID 128 bits, dérivation zéro-connaissance HKDF / ChaCha20-Poly1305
│   ├── whoosh-core/       # Identité et confiance TOFU Ed25519, découverte mDNS, flux AEAD 256 Ko et reprise
│   ├── whoosh-kvm/        # Relais KVM faible latence et glisser-déposer inter-écrans (CoreGraphics / SendInput)
│   └── whoosh-hwlink/     # Détection USB (ADB / usbmuxd) et liaisons matérielles hors ligne
├── apps/
│   ├── signaling/         # Serveur de signalisation WebSocket auto-hébergeable (Axum + Docker)
│   ├── web/               # whoosh! Web : portail QR React + WebRTC + Service Worker
│   └── desktop/           # whoosh! Desktop : client natif multiplateforme (macOS / Windows / Linux)
├── docs/                  # PRD, spécifications techniques, système de design et README multilingues
└── scripts/               # Scripts de packaging bureau
```

---

## Application Mobile Compagnon Officielle (iOS & Android)

Afin de protéger les utilisateurs contre les clones frauduleux sur les boutiques d'applications, **l'application mobile native officielle (`whoosh-mobile`) est maintenue dans un dépôt privé distinct et distribuée exclusivement sur l'App Store et Google Play**, tout en étant 100% interopérable avec `whoosh-protocol` :

- **Alternative Web 100% Open Source** : Tout navigateur mobile peut scanner le QR code et utiliser `whoosh! Web` pour des transferts P2P chiffrés de bout en bout sans rien installer.
- **Expérience Mobile Native Officielle** : Extension de partage iOS en un geste, suivi en temps réel sur Dynamic Island (Live Activity), îlot flottant Android et transfert LAN pleine vitesse.

---

## Démarrage Rapide

### 1. Lancer les Tests Rust
```bash
cargo test --workspace
```

### 2. Démarrer le Serveur de Signalisation
```bash
cargo run -p whoosh-signaling
```
Ou déployer avec Docker :
```bash
docker compose up -d
```

### 3. Lancer le Portail Web (`apps/web`)
```bash
cd apps/web
npm install
npm run dev
```

### 4. Compiler l'Interface Bureau (`apps/desktop`)
```bash
cd apps/desktop
npm install
npm run build
```

---

## Raccourcis Clavier (Bureau & macOS)

| Action | macOS | Windows / Linux |
| :--- | :--- | :--- |
| Quitter l'application | `Cmd + Q` | `Alt + F4` |
| Fermer la fenêtre (masquer dans la barre de menus) | `Cmd + W` | — |
| Réduire / Masquer l'application | `Cmd + M` / `Cmd + H` | — |
| Copier / Coller / Couper / Tout sélectionner / Annuler | `Cmd + C / V / X / A / Z` | `Ctrl + C / V / X / A / Z` |
| Envoyer des fichiers | `Cmd + O` | `Ctrl + O` |
| Appairage QR & WebRTC | `Cmd + K` | `Ctrl + K` |
| Actualiser appareils et historique | `Cmd + R` | `Ctrl + R` |
| Ouvrir les Paramètres | `Cmd + ,` | `Ctrl + ,` |
| Changer d'onglet (Accueil / QR / KVM / Direct) | `Cmd + 1 / 2 / 3 / 4` | `Ctrl + 1 / 2 / 3 / 4` |
| Fermer la fenêtre modale / Retour à l'accueil | `Esc` | `Esc` |

---

## Licence et Réserve sur la Marque et les Visuels

- **Code Source** : L'ensemble du code source de ce dépôt est distribué sous licence **[Apache License 2.0](../../LICENSE)** (voir [`deny.toml`](../../deny.toml)).
- **Marques et Ressources Visuelles** : Le nom `whoosh!`, les logos, les icônes d'application et les illustrations/rendus 3D originaux sont **Tous Droits Réservés** selon **[`LICENSE-ASSETS.md`](../../LICENSE-ASSETS.md)**. Les forks sous Apache-2.0 doivent remplacer les marques et visuels protégés par leurs propres créations.
