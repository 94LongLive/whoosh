[English](../../README.md) | [简体中文](README.zh-CN.md) | **日本語** | [한국어](README.ko.md) | [Español](README.es.md) | [Deutsch](README.de.md) | [Français](README.fr.md)

# whoosh!

> クロスプラットフォーム対応・公式リレー不要の P2P ファイル転送＆マルチデバイス連携ツール（Protocol · Signaling · Web · Desktop）。

`whoosh!` は**「アプリ不要のブラウザ QR スキャンによるネットワーク越え P2P 転送」**と**「ネイティブデスクトップクライアントによる LAN フルスピード転送」**をシームレスに結びつけ、KVM キーボード/マウス共有および USB/Bluetooth オフライン直結にも対応する拡張可能な転送コアを備えています。

---

## リポジトリ構成

このオープンソースリポジトリには、コアプロトコル、ステートレスなシグナリングサーバー、Web ポータル、デスクトップクライアントが含まれています：

```text
whoosh/
├── crates/
│   ├── whoosh-protocol/   # Wire プロトコル、128-bit Room ID、HKDF / ChaCha20-Poly1305 #key ゼロ知識鍵導出
│   ├── whoosh-core/       # Ed25519 TOFU デバイス認証、mDNS 検出、256KB AEAD チャンク転送・レジューム
│   ├── whoosh-kvm/        # 低遅延デスクトップ KVM ＆ エッジドラッグ連携 (CoreGraphics / SendInput)
│   └── whoosh-hwlink/     # USB (ADB / usbmuxd) ・オフラインハードウェア直結検出
├── apps/
│   ├── signaling/         # セルフホスト可能なステートレス WebSocket シグナリングサーバー (Axum + Docker)
│   ├── web/               # whoosh! Web：React + WebRTC + Service Worker クロスネット QR 転送ポータル
│   └── desktop/           # whoosh! Desktop：クロスプラットフォームデスクトップアプリ (macOS / Windows / Linux)
├── docs/                  # PRD、技術仕様、設計ドキュメント、多言語 README
└── scripts/               # デスクトップパッケージングスクリプト
```

---

## 公式モバイルコンパニオンアプリ (iOS & Android)

ストア上の悪質なクローンアプリを防ぎ品質を保つため、**公式モバイルアプリ（`whoosh-mobile`）は独立したプライベートリポジトリで管理され、App Store / Google Play にて独占配信されています**。オープンソースの `whoosh-protocol` と完全互換です：

- **100% オープンソースの Web フォールバック**：専用アプリを入れなくても、スマホのブラウザで QR コードを読み取るだけで、エンドツーエンド暗号化された P2P 転送を即座に利用できます。
- **公式ネイティブアプリの体験**：iOS 共有シートからのワンタップ送信、Live Activity（Dynamic Island）での進捗表示、Android フローティングアイランドへのドラッグ送信、LAN フルスピード P2P 転送に対応します。

---

## クイックスタート

### 1. Rust ワークスペーステストの実行
```bash
cargo test --workspace
```

### 2. ゼロ知識シグナリングサーバーの起動
```bash
cargo run -p whoosh-signaling
```
または Docker でデプロイ：
```bash
docker compose up -d
```

### 3. Web ポータルの起動 (`apps/web`)
```bash
cd apps/web
npm install
npm run dev
```

### 4. デスクトップ UI のビルド (`apps/desktop`)
```bash
cd apps/desktop
npm install
npm run build
```

---

## デスクトップ ＆ macOS キーボードショートカット

| 操作 | macOS | Windows / Linux |
| :--- | :--- | :--- |
| アプリを終了 | `Cmd + Q` | `Alt + F4` |
| ウィンドウを閉じる（メニューバーへ格納・Dock から再表示） | `Cmd + W` | — |
| 最小化 / アプリを隠す | `Cmd + M` / `Cmd + H` | — |
| コピー / ペースト / カット / すべて選択 / 取り消す | `Cmd + C / V / X / A / Z` | `Ctrl + C / V / X / A / Z` |
| ファイルを選択して送信 | `Cmd + O` | `Ctrl + O` |
| QR ペアリング ＆ WebRTC | `Cmd + K` | `Ctrl + K` |
| デバイスと履歴を更新 | `Cmd + R` | `Ctrl + R` |
| 設定を開く | `Cmd + ,` | `Ctrl + ,` |
| タブ切り替え（ホーム / QR / KVM / 直結） | `Cmd + 1 / 2 / 3 / 4` | `Ctrl + 1 / 2 / 3 / 4` |
| モーダルを閉じる / ホームへ戻る | `Esc` | `Esc` |

---

## ライセンスとブランド・アセットの権利留保

- **ソースコード**：本リポジトリのソースコードは **[Apache License 2.0](../../LICENSE)** の下で公開されています（依存関係ポリシーは [`deny.toml`](../../deny.toml) を参照）。
- **商標およびビジュアルアセット**：`whoosh!` の名称、ロゴ、アプリアイコン、オリジナルの 3D/イラスト素材は **[`LICENSE-ASSETS.md`](../../LICENSE-ASSETS.md)** により **All Rights Reserved** として保護されています。フォークや派生物を作成する場合は、保護された商標およびオリジナル画像を独自の素材に置き換えてください。
