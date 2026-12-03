# whoosh! - 技术规格文档（Tech Spec）

> 所属需求基线：[PRD.md](PRD.md) | 项目状态：[PROJECT-STATUS.md](PROJECT-STATUS.md) | 许可证：`Apache-2.0` | 版本：v1.0（2026-11-30）

---

## 1. 技术概览

### 1.1 多端客户端技术栈

| 端别 | 层级 | 技术选型 | 版本约束 | 选择理由 |
| :--- | :--- | :--- | :--- | :--- |
| **Web 端 (whoosh! Web)** | 开发语言 | TypeScript | `5.6+` | 严格类型校验信令与分块协议帧，零运行时开销 |
| **Web 端 (whoosh! Web)** | UI 框架 & 状态 | React + Vite + Tailwind CSS + Zustand | React `19.x` / Vite `6.x` / Tailwind `4.x` | 首屏体积轻量（Gzip `< 250 KB`），UI 组件包可直接被桌面端复用 |
| **Web 端 (whoosh! Web)** | 密码学/协议内核 | `whoosh-wasm` (`wasm-bindgen`) + 原生 `RTCPeerConnection` | Wasm32 | 与 Rust 客户端复用同一套 `BLAKE3`、AEAD 信令加解密与帧编解码 |
| **桌面端 (Win/macOS/Linux)** | 壳层与原生核心 | Rust + Tauri v2 | Rust `1.85+` / Tauri `2.x` | 安装包 `< 15 MB`、托盘常驻内存 `< 45 MB`，系统底层直接执行异步 IO |
| **桌面端 (Win/macOS/Linux)** | 桌面 UI 层 | 共享 `packages/ui-shared` (React 19) | 与 Web 同源 | 统一设计系统、交互状态机与多语言文案 |
| **移动端 (Android/iOS)** | 主应用框架 | Flutter (Dart) + `flutter_rust_bridge` v2 | Flutter `3.27+` / Dart `3.6+` | 双端共享 UI 与状态，底层网络/加密直连静态编译的 `whoosh-core` |
| **移动端 (Android 原生扩展)** | 悬浮岛与分享 | Kotlin (`WindowManager` + `ForegroundService`) | Android SDK 35 (兼容 API 28+) | 实现全局顶部类灵动岛悬浮拖拽热区与 `ACTION_SEND` 系统分享直投 |
| **移动端 (iOS 原生扩展)** | 灵动岛与分享扩展 | Swift (`ActivityKit` + SwiftUI + C-FFI `whoosh-core`) | Xcode `16+` / Swift `6.0` | `Share Extension` 绕过 Flutter 引擎直连 Rust 静态库，严守 `≤ 120 MB` 内存红线 |
| **Monorepo 包管理** | 统一工作区 | `pnpm` Workspace + `Cargo` Workspace + `Flutter Pub` | `pnpm 9+` | 统一多语言依赖锁与跨端代码共享 |

### 1.2 信令服务端技术栈（替代默认重型后端说明）

> **架构偏差说明（不使用默认 Java + Spring Boot + MySQL + 服务端磁盘方案的原因）**：
> `step-3-tech-spec` 默认后端栈面向需要账号、持久化业务库和服务端文件托管的常规应用；而 **whoosh! 的核心产品原则为“100% 端到端零中继 P2P 直传、去账号化、零官方 TURN 带宽成本、服务端不落盘任何用户数据或隐私日志”**。引入 JVM 与 MySQL 不仅造成不必要的高内存占用和部署门槛，更违背“无状态零知识信令”定位。因此 whoosh! 后端采用 **极简纯内存无状态 Rust (`axum`) 信令微内核**（单静态二进制文件，Docker 镜像 `< 20 MB`，1C512M VPS 可承载 `≥ 50,000` 瞬态房间），并与多端共享 `whoosh-protocol` Crate 保证协议零漂移。

| 层级 | 技术选型 | 版本约束 | 说明 |
| :--- | :--- | :--- | :--- |
| 开发语言 | Rust | `1.85+` | 零 GC 抖动，与 `whoosh-protocol` 共享类型定义 |
| Web / WS 框架 | `axum` + `tokio` + `tokio-tungstenite` | `axum 0.8` / `tokio 1.43+` | 高并发异步 WebSocket 房间路由与优雅停机排空 |
| 内存状态存储 | `dashmap` | `6.x` | 无锁并发房间路由表（仅存瞬态会话，`300s` 自动过期清理，**无数据库**） |
| 限流防御 | `governor` | `0.8+` | 基于源 IP 的令牌桶建房限流与防枚举冷却 |
| 文件存储 | **不涉及（服务端零存储）** | — | 文件数据流仅在端到端 QUIC / WebRTC / USB / BLE 直传，绝不经过服务端 |
| 容器与构建 | Cargo + Multi-stage Docker (`distroless`) | — | 一键自托管部署 |

### 1.3 目标运行与开发环境

| 项目 | 要求 |
| :--- | :--- |
| 最低目标系统 | Windows 10 (1809, Build 17763+) x64/ARM64；macOS 13.0+ (Universal)；Ubuntu 22.04+ (glibc 2.35+, X11 & Wayland)；Android 9.0 (API 28+)；iOS 16.2+；Chrome 100+ / Edge 100+ / Safari 16+ / Firefox 105+ |
| 本地开发工具链 | Rustup (`1.85+`)、Node.js `22 LTS` + `pnpm 9+`、Flutter `3.27+`、Xcode `16+` (macOS/iOS 构建)、Android Studio / NDK `r27`、Docker Buildx |
| 构建与发布系统 | GitHub Actions（多 OS Runner 矩阵构建 + `cargo-deny` 许可证门禁） |

### 1.4 第三方依赖与开源许可证合规表

> **GPL 洁净室合规声明**：由于同类开源项目（`PairDrop`、`TwinDesk`、`Deskflow`、`lan-mouse`、`KDE Connect`）多采用 GPL 传染性协议，whoosh! **严格限定所有依赖必须为 `MIT` / `Apache-2.0` / `BSD` / `ISC` / `CC0` 等宽松协议**，严禁任何 GPL/AGPL 组件进入依赖树。

| 库名 | 所属端 | 用途 | 集成方式 | 开源许可证 | 必要性 |
| :--- | :--- | :--- | :--- | :---: | :---: |
| `tokio` / `axum` | 服务端 & Rust 核心 | 异步运行时与信令 HTTP/WebSocket 服务 | Cargo | `MIT` | 必需 |
| `dashmap` / `governor` | 信令服务端 | 内存并发房间映射与 IP 防爆破令牌桶限流 | Cargo | `MIT` | 必需 |
| `quinn` + `rustls` + `rcgen` | 核心引擎 (`M-002`) | 局域网 QUIC/TLS 1.3 满速引擎与设备自签证书 | Cargo | `MIT / Apache-2.0 / ISC` | 必需 |
| `webrtc` (`webrtc-rs`) | 核心引擎 (桌面/移动) | 原生端跨网 P2P `RTCDataChannel` 与 STUN/自定义 TURN | Cargo | `MIT / Apache-2.0` | 必需 |
| `mdns-sd` | 发现模块 (`M-003`) | `_whoosh._tcp.local.` 跨网卡多播广播与监听 | Cargo | `MIT / Apache-2.0` | 必需 |
| `ed25519-dalek` / `x25519-dalek` | 安全认证 (`M-003`) | 设备长期身份签名与密钥交换 | Cargo | `BSD-3-Clause` | 必需 |
| `chacha20poly1305` / `hkdf` / `zeroize` | 密码学 (`M-001/M-003`) | 信令负载 AEAD 加密、PIN 派生与内存密钥擦除 | Cargo | `Apache-2.0 / MIT` | 必需 |
| `blake3` | 传输校验 (`M-002`) | 流式整文件及断点采样极速哈希校验 | Cargo (SIMD/WASM) | `CC0-1.0 / Apache-2.0` | 必需 |
| `rusqlite` (`bundled`) | 客户端核心 | 本地传输历史索引与 300s 断点状态表 | Cargo | `MIT` | 必需 |
| `keyring` | 桌面端 (`M-003/M-005`) | 对接 Win Credential / macOS Keychain / Linux Secret Service | Cargo | `MIT / Apache-2.0` | 必需 |
| `tauri` v2 (+ tray/dialog/autostart) | 桌面端 (`M-005`) | 桌面原生容器、托盘常驻、系统通知与文件拖拽 | Cargo + pnpm | `MIT / Apache-2.0` | 必需 |
| `ashpd` + `reis` *(v1.1)* | KVM 模块 (`M-007`) | Linux Wayland `xdg-desktop-portal` 与 `libei` 输入接力 | Cargo | `MIT` | v1.1 必需 |
| `nusb` + `btleplug` *(v1.2)* | 硬件直连 (`M-008`) | 纯 Rust USB 通信（无 LGPL `libusb` 依赖）与 BLE L2CAP | Cargo | `MIT / Apache-2.0 / BSD` | v1.2 必需 |
| `react` / `zustand` / `qrcode` / `i18next` | Web & 桌面 UI | 响应式组件、二维码生成、双语国际化 | pnpm | `MIT` | 必需 |
| `flutter_rust_bridge` v2 | 移动端 (`M-006`) | Dart 与 `whoosh-core` 零拷贝异步 FFI 桥接 | Pub + Cargo | `MIT` | 必需 |
| `mobile_scanner` | 移动端 (`M-006`) | 相机高速扫码识别 `room_id` 与 `#key` | Pub | `BSD-3-Clause` | 必需 |

> **埋点后置声明**：遵循 `step-3-tech-spec` 规范，**本阶段不生成 `docs/ANALYTICS-SPEC.md`，也不引入 Mixpanel / Firebase / Singular 等任何埋点或统计 SDK**。作为注重零追踪隐私的开源工具，whoosh! 默认零遥测；若后续确有匿名统计需求，须在 UI 与核心路径稳定后由 `step-analytics-integration` 单独规划与集成。

---

## 2. 架构设计

### 2.1 Monorepo 仓库目录结构

```text
whoosh/
├── Cargo.toml                  # Rust Workspace (resolver = "2")
├── deny.toml                   # cargo-deny 许可证审计策略 (显式禁止 GPL/AGPL)
├── pnpm-workspace.yaml         # 前端 Workspace
├── crates/
│   ├── whoosh-protocol/         # 协议常量、信令帧、Wire 二进制帧编解码、错误码字典 (M-001/M-002/M-007)
│   ├── whoosh-core/             # TransportChannel 调度器、QUIC/WebRTC 引擎、mDNS、TOFU、SQLite、断点续传
│   ├── whoosh-wasm/             # 供 whoosh! Web 调用的 Wasm 编译包 (BLAKE3、HKDF/AEAD、二进制帧解析)
│   ├── whoosh-kvm/              # [v1.1] Win/macOS/Linux X11&Wayland 跨屏键鼠捕获注入 & Virtual Drag Proxy
│   └── whoosh-hwlink/           # [v1.2] USB (usbmuxd / RNDIS / 内嵌 ADB) & BLE L2CAP CoC 适配器
├── packages/
│   └── ui-shared/              # React 19 共享组件库、Tailwind Design Tokens、二维码/队列/设置视图
├── apps/
│   ├── signaling/              # 轻量无状态 WebSocket 信令服务端 (axum + Dockerfile)
│   ├── web/                    # 免安装扫码透传网页 (Vite + PWA + Service Worker 流式下载)
│   ├── desktop/                # Tauri v2 全平台桌面端 (Windows / macOS / Linux)
│   └── mobile/                 # Flutter 移动主端 + android/(Kotlin 悬浮岛) + ios/(Swift 灵动岛 & Share Extension)
└── docs/                       # PRD、TECH-SPEC 与后续设计契约文档
```

### 2.2 多端分层架构与 FFI 边界

#### 2.2.1 全局分层协作架构

```text
┌───────────────────────────┐   ┌───────────────────────────────┐   ┌──────────────────────────────────┐
│     whoosh! Web (Browser)   │   │    whoosh! Desktop (Tauri v2)   │   │    whoosh! Mobile (Flutter + OS)   │
│  React UI + SW Stream API │   │  React UI-Shared (WebView)    │   │  Flutter UI  │ iOS Share Ext     │
│  WebRTC + whoosh-wasm      │   │        ↕ Tauri IPC            │   │    ↕ FRB v2  │ (SwiftUI + C-FFI) │
└─────────────┬─────────────┘   └──────────────┬────────────────┘   └───────┬──────┴─────────┬─────────┘
              │                                │                            │                │
              │                                ▼                            ▼                ▼
              │                 ┌─────────────────────────────────────────────────────────────┐
              │                 │               whoosh-core (Rust 统一业务与传输内核)            │
              │                 │  • M-003: mDNS (_whoosh._tcp.local.) + Ed25519 TOFU + Keyring │
              │                 │  • M-002: TransportScheduler + 256KB Backpressure + BLAKE3   │
              │                 │  • M-007 [v1.1]: whoosh-kvm  │  M-008 [v1.2]: whoosh-hwlink    │
              │                 └──────┬─────────────────────────────┬────────────────────────┘
              │                        │ QUIC / TLS 1.3 (53318)      │ WebRTC DataChannel
              ▼                        ▼                             ▼
┌──────────────────────────────────────┴─────────────────────────────┴────────────────────────┐
│              P2P 数据面：直接点对点加密透传（局域网 QUIC / 跨网 WebRTC / 后期 USB & BLE）       │
└──────────────────────────────────────┬─────────────────────────────┬────────────────────────┘
                                       │ 仅交换 AEAD 加密后的 SDP/ICE  │
                                       ▼                             ▼
                         ┌───────────────────────────────────────────────────────┐
                         │  apps/signaling (M-001 零知识信令服务, :8080/v1/ws)    │
                         │  纯内存 DashMap 房间锁 (2人即锁) + 不接触 #key 与文件  │
                         └───────────────────────────────────────────────────────┘
```

#### 2.2.2 可插拔 `TransportChannel` 统一核心接口（Rust Trait）

```rust
pub enum ChannelKind {
    UsbDirect = 100,   // v1.2 M-008: 最高优先级（usbmuxd / RNDIS / ADB）
    LanQuic   = 80,    // v1.0 M-002: 局域网 UDP QUIC（UDP 阻断时回退同端口 TLS-over-TCP）
    WebRtcP2p = 50,    // v1.0 M-002: Web 端或跨网 STUN / 用户自定义 TURN
    BleL2cap  = 20,    // v1.2 M-008: 无路由无数据线近场兜底
}

#[async_trait]
pub trait TransportChannel: Send + Sync {
    fn kind(&self) -> ChannelKind;
    fn peer_fingerprint(&self) -> Option<&[u8; 32]>;
    async fn send_control(&self, frame: &[u8]) -> Result<(), TransportError>;
    async fn recv_control(&self) -> Result<Vec<u8>, TransportError>;
    /// 发送 256 KB 分块并内建背压等待（缓冲 >= 4 MB 挂起，<= 1 MB 唤醒）
    async fn send_chunk(&self, item_id: u32, offset: u64, data: &[u8]) -> Result<(), TransportError>;
    async fn recv_chunk(&self) -> Result<DataChunk, TransportError>;
    async fn close(&self) -> Result<(), TransportError>;
}
```

> **iOS Share Extension 内存红线架构设计**：iOS 系统限制 Share Extension 内存上限为 `120 MB`。`apps/mobile/ios/ShareExtension` **不加载 Flutter 引擎**，而是使用纯 SwiftUI 轻量面板直接链接由 `whoosh-core` 导出的 C-FFI 静态库（`libwhoosh_share_ffi.a`），通过共享 **App Group** 容器读取本机私钥和 `trusted_peers.json`，利用 `NSFileHandle` 按 `256 KB` 流式切分读取并直推 QUIC/WebRTC 通道，确保扩展进程峰值内存严格控制在 `< 45 MB`。

### 2.3 模块职责与 PRD 映射表

| 模块编号 | 模块名称 | 核心代码归属 | 对应 PRD 功能编号 | 阶段 |
| :---: | :--- | :--- | :--- | :---: |
| M-001 | 零知识信令与防爆破配对 | `apps/signaling`, `crates/whoosh-protocol`, `crates/whoosh-wasm` | F-101 ~ F-105 | MVP |
| M-002 | 多通道可插拔 P2P 传输核心 | `crates/whoosh-core::transport`, `crates/whoosh-core::transfer` | F-201 ~ F-207 | MVP |
| M-003 | 局域网发现与 TOFU 信任管理 | `crates/whoosh-core::discovery`, `crates/whoosh-core::trust` | F-301 ~ F-304 | MVP |
| M-004 | 免安装扫码透传网页 | `apps/web`, `packages/ui-shared`, `crates/whoosh-wasm` | F-401 ~ F-405 | MVP |
| M-005 | 桌面全平台客户端 | `apps/desktop`, `packages/ui-shared` | F-501 ~ F-505 | MVP |
| M-006 | 移动客户端与系统级接力 | `apps/mobile` (Flutter + Kotlin + Swift) | F-601 ~ F-605 | MVP |
| M-007 | 桌面跨屏键鼠与拖文件接力 | `crates/whoosh-kvm`, `apps/desktop` | F-701 ~ F-705 | v1.1 |
| M-008 | 蓝牙与 USB 离线硬件直连 | `crates/whoosh-hwlink`, `apps/desktop`, `apps/mobile` | F-801 ~ F-804 | v1.2 |

### 2.4 核心端到端数据流

**流 1：Web 免安装跨网扫码透传与流式落盘（M-001 + M-002 + M-004）**

```text
[电脑浏览器 P-WEB-01]                              [信令 :8080]                 [手机扫码端]
   ├─ 本地生成 256-bit #key
   ├─ WS room.create ──────────────────────────► 分配 128-bit room_id
   ├─ 渲染二维码: ?r={room_id}#key={key}
   │                                                                   ◄─── 扫描二维码解析 r 与 #key
   │                                             room.join (满2人锁房) ◄─── 连入 WS 携带 r（不传 #key）
   ├─ 双方 HKDF(#key) 派生 ChaCha20-Poly1305
   ├─ signal.relay (加密 SDP/ICE) ◄────────────► 盲转密文 ◄───────────────► 发送加密 Answer/ICE
   ├─ WebRTC ICE 8000ms 内直连成功（关掉 WS）
   │
   │  ◄══════════ RTCDataChannel (DTLS 加密, 256KB 分块, 4MB/1MB 背压) ═══════════
   ├─ Chromium: FileSystemWritableFileStream 直写硬盘
   └─ Safari/Firefox: MessageChannel ─► SW /__whoosh_stream/{id} ─► ReadableStream (多文件 Store-ZIP)
```

**流 2：局域网 mDNS 自动发现、TOFU 认证与 QUIC 满速直传（M-002 + M-003）**

```text
[发送端] ──mDNS _whoosh._tcp.local. 发现 (IP, port=53318, short_fp)──► [接收端]
   ├─ 建立 QUIC + TLS 1.3 连接，互相发送 Ed25519 TLS-Exporter 签名 (API-DSC-002)
   ├─ 比对 trusted_peers.json：
   │     ├─ 已信任且 auto_accept=true ─► 跳过弹窗，直接响应 accept
   │     └─ 陌生设备 ─► 双方派生一致 4 位核对码 ─► 弹窗 (P-DESK-03) 确认及勾选信任
   └─ Control Stream 协商 Offer/Answer ─► 多 Data Stream 并发 256KB 分块 + BLAKE3 ─► .whooshpart 原子落盘
```

**流 3：[v1.1] 桌面跨屏键鼠接力与边缘拖文件（M-007）**

```text
[主控电脑 A: whoosh-kvm]                                    [受控电脑 B: whoosh-kvm]
   ├─ 全局 Hook 捕获光标抵近拓扑边缘 > 80ms
   ├─ 若未拖文件: 隐形锁定本机光标 ─► QUIC Datagram 13B 输入帧 (<5ms) ──► 注入系统光标/按键
   └─ 若正拖磁盘文件:
        ├─ 取消电脑 A 本地拖拽 ─► 发送 kvm.drag_handoff(start, items) ──► 边缘创建 Virtual Drag Proxy
        └─ 用户在电脑 B 桌面/文件夹松手 ─► 销毁幽灵图标 ─► 立即拉起 M-002 QUIC 拉取落盘
```

---

## 3. 数据存储方案

### 3.1 客户端本地存储矩阵

| 数据类型 | 桌面端存储位置 | 移动端存储位置 | Web 端存储位置 | 安全与清理策略 |
| :--- | :--- | :--- | :--- | :--- |
| 本机 `Ed25519` 私钥 | OS Keychain / Win Credential Manager / Secret Service | Android Keystore / iOS App Group Keychain | **不生成长期私钥**（仅内存会话 `#key`） | 私钥永不出硬件/凭据库；iOS 主 App 与 Share Ext 共享 |
| 信任设备指纹表 | `AppConfig/whoosh/trusted_peers.json` | `AppSupport/trusted_peers.json` (iOS App Group) | 不适用 | 吊销信任立即删除对应指纹记录 |
| 应用偏好与开关 | `AppConfig/whoosh/settings.json` | `SharedPreferences` / App Group `UserDefaults` | `localStorage` (`whoosh.web.net_config.v1`) | 仅存配置，不存 `#key` 与文件 |
| 传输历史 & 断点索引 | `AppData/whoosh/history.db` (SQLite WAL) | `AppSupport/history.db` (SQLite WAL) | **不持久化**（内存队列） | 历史默认上限 500 条；断点记录 300s 过期清理 |
| v1.1 KVM 显示器拓扑 | `AppConfig/whoosh/kvm_layout.json` | 不涉及 | 不涉及 | 仅保存逻辑矩形坐标与已信任设备 FP |

**本地 SQLite 核心表结构 (`history.db`, WAL 模式)**：

```sql
CREATE TABLE IF NOT EXISTS transfer_history (
    transfer_id     TEXT PRIMARY KEY,
    direction       TEXT NOT NULL CHECK(direction IN ('send', 'receive')),
    peer_fp         TEXT,
    peer_name       TEXT NOT NULL,
    channel_kind    TEXT NOT NULL,          -- lan_quic | webrtc | usb | ble
    summary_name    TEXT NOT NULL,
    item_count      INTEGER NOT NULL DEFAULT 1,
    total_bytes     INTEGER NOT NULL,
    status          TEXT NOT NULL,          -- completed | failed | cancelled
    save_root_path  TEXT,
    created_at      INTEGER NOT NULL,
    finished_at     INTEGER
);
CREATE INDEX IF NOT EXISTS idx_history_created ON transfer_history(created_at DESC);

CREATE TABLE IF NOT EXISTS resume_checkpoints (
    transfer_id     TEXT NOT NULL,
    item_id         INTEGER NOT NULL,
    relative_path   TEXT NOT NULL,
    part_file_path  TEXT NOT NULL,
    total_size      INTEGER NOT NULL,
    acked_offset    INTEGER NOT NULL DEFAULT 0,
    sample_blake3   TEXT NOT NULL,
    expires_at      INTEGER NOT NULL,       -- unix_ts + 300s
    PRIMARY KEY (transfer_id, item_id)
);
```

### 3.2 服务端存储说明

- **零数据库**：`apps/signaling` 不连接 MySQL、PostgreSQL 或外部 Redis；不存放任何持久化磁盘文件。
- **瞬态内存路由表**：使用 `DashMap<String, SignalingRoom>`（键为 22 位 CSPRNG `room_id`），每个房间占用 `< 2 KB` 内存。房间满 2 人即锁定并在 P2P 连通关闭后立即释放；未配对房间由每 `30s` 运行一次的协程在 `300s` 到期后强制移除。

### 3.3 接收文件流式落盘与防冲突约定

1. **原生客户端原子写盘**：
   - 接收前先校验目标磁盘剩余空间 `>= total_bytes + 50 MB`；
   - 文件边收边按 `offset` 顺序写入同级临时文件 `{target_name}.whooshpart`，并同步喂给增量 `BLAKE3` 状态机；
   - 收到 `item_eof` 且整文件 `BLAKE3` 一致后，检查目标路径冲突（若已存在同名文件，则循环递增值重命名为 `{stem} ({n}).{ext}`），随后执行原子 `rename`；
   - 校验失败或用户取消时立刻 `unlink` 删除 `.whooshpart` 临时文件。
2. **Web 端差异化落盘**：
   - 单文件且支持 `File System Access API` 的 Chromium 桌面端：经用户点击触发 `showSaveFilePicker`，边收边写入 `FileSystemWritableFileStream`；
   - Safari / Firefox 或未授权目录写入的多文件/文件夹场景：主线程通过 `MessageChannel` 向 Service Worker `/__whoosh_stream/{download_id}` 推流；若 `items.length >= 2` 或含目录，在接收流组装器中按 **ZIP64 `Store (Method 0)`** 实时拼接输出 `whoosh-bundle-{YYYYMMDD-HHmm}.zip`（零 CPU 压缩损耗）。

---

## 4. API 与通信协议设计

### 4.1 全局通信与协议约定

| 协议层 | 规范约定 |
| :--- | :--- |
| 信令服务地址 | 默认端点 `wss://{host}/v1/ws`（端口 `8080`），WebSocket 子协议 `whoosh-sig-v1`；健康探针 `GET /v1/health` |
| 局域网发现与直连 | mDNS 类型 `_whoosh._tcp.local.`；QUIC (TLS 1.3) 首选绑定 UDP `53318`，占用则高位动态分配并经 mDNS TXT 广播；若 UDP 被防火墙隔离，支持在同端口 `53318` 启用 `TLS-over-TCP` 兼容回退 |
| 分块与流控常量 | 数据块固定上限 `262,144 Bytes` (`256 KB`)；发送缓冲高水位 `4 MB` 暂停读盘、低水位 `1 MB` 恢复读盘；WebRTC ICE 连通超时 `8000 ms`；客户端断连续传窗口 `300s` |
| 时间与编码规范 | 协议内部时间戳采用 Unix 秒级整数 (`i64`)；IPC 与配置接口返回日期字符串使用 ISO 8601 (`yyyy-MM-dd'T'HH:mm:ssZ`)；所有路径分隔符在协议层统一标准化为 `/` |

### 4.2 统一 IPC / REST 响应与分页封装

1. **信令 REST 健康探针与本地 IPC 通用包装**：
   - REST `/v1/health` 与客户端 Tauri / Flutter Platform Channel 统一采用结构化信封，以稳定错误码表区分业务失败与成功（`success: true` 等价于正常业务返回，失败附带模块前缀错误码如 `SIG_409`、`TRN_504`、`DSK_403`）。
   - 本地 Tauri Invoke / Flutter Channel 失败返回标准错误对象：

```json
{
  "success": false,
  "error_code": "TRN_504",
  "message": "WebRTC ICE connection timed out after 8000ms",
  "data": null
}
```

2. **本地历史记录分页格式**（用于 `API-DSK-005` 等列表查询，与模块文档保持一致）：

```json
{
  "success": true,
  "items": [],
  "pagination": {
    "page": 1,
    "limit": 30,
    "total": 128,
    "has_more": true
  }
}
```

### 4.3 P2P 二进制线缆协议（Wire Protocol）规范

1. **Control Stream（双向可靠流）**：采用 `[4-byte u32 BE length][UTF-8 JSON payload]` 分帧，承载 `trust.handshake`、`transfer.offer`、`transfer.answer`、`transfer.resume_query`、`transfer.control` 及 v1.1 `kvm.*` 控制指令。
2. **Data Stream（数据块流）**：为避免 256 KB 数据块经 Base64 膨胀 33% 及 JSON 拷贝开销，所有文件切片直接采用 **17 字节紧凑二进制帧头**：

```text
 0                   1                   2                   3
 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
| magic (0x01)  |          transfer_hash_prefix (4B) ...        |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
| ...prefix(1B) |              item_id (u32 BE) ...             |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
| ...item_id    |               offset (u64 BE) ...             |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                      ... offset (8B total)                    |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                 raw_chunk_payload (1 .. 262,144 Bytes)        |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
```

3. **[v1.1] KVM Input Stream（QUIC Unreliable Datagram / 高优流）**：固定 **13 字节紧凑帧**，满足 `< 5 ms` 延迟目标：
   - `seq (u32 BE, 4B)` + `event_kind (u8, 1B: 1=move, 2=btn, 3=scroll, 4=key)` + `arg1 (i32 BE, 4B)` + `arg2 (i32 BE, 4B)`。

### 4.4 全模块接口索引与全局错误码字典

#### 4.4.1 全模块接口总览（共 31 个接口，完整映射至各模块子文档）

| 模块 | 接口编号列表 | 传输介质 | 详规文档 |
| :--- | :--- | :--- | :--- |
| **M-001** | `API-SIG-001` (`/v1/health`), `API-SIG-002` (`/v1/ws`), `API-SIG-003` (`room.create`), `API-SIG-004` (`room.join`), `API-SIG-005` (`signal.relay`) | HTTPS + WSS | [m001](modules/m001-signaling-pairing.md) |
| **M-002** | `API-TRN-001` (`transfer.offer`), `API-TRN-002` (`transfer.answer`), `API-TRN-003` (`transfer.chunk`), `API-TRN-004` (`transfer.resume_query`), `API-TRN-005` (`transfer.control`) | QUIC / WebRTC / USB / BLE | [m002](modules/m002-dual-engine-transport.md) |
| **M-003** | `API-DSC-001` (`discovery.list_peers`), `API-DSC-002` (`trust.handshake`), `API-DSC-003` (`trust.add_peer`), `API-DSC-004` (`trust.revoke_peer`) | IPC + TLS Control | [m003](modules/m003-lan-discovery-trust.md) |
| **M-004** | `API-WEB-001` (SW `/__whoosh_stream/{download_id}`), `API-WEB-002` (`MessageChannel chunk.push`), `API-WEB-003` (`whoosh.web.net_config.v1`) | Browser SW + Storage | [m004](modules/m004-web-portal.md) |
| **M-005** | `API-DSK-001` (`cmd_start_file_send`), `API-DSK-002` (`cmd_respond_incoming_offer`), `API-DSK-003` (`cmd_scan_or_join_room`), `API-DSK-004` (`cmd_update_desktop_prefs`), `API-DSK-005` (`cmd_get_transfer_history`) | Tauri v2 Invoke IPC | [m005](modules/m005-desktop-client.md) |
| **M-006** | `API-MOB-001` (`mobile/floating_island.configure`), `API-MOB-002` (`mobile/live_activity.upsert`), `API-MOB-003` (`mobile/share_extension.stream_handoff`), `API-MOB-004` (`mobile/clipboard.send_current`) | Flutter MethodChannel & App Group | [m006](modules/m006-mobile-client-relay.md) |
| **M-007** | `API-KVM-001` (`kvm.display_layout`), `API-KVM-002` (`kvm.cursor_enter/leave`), `API-KVM-003` (`kvm.input_event`), `API-KVM-004` (`kvm.drag_handoff`) | QUIC Control & Datagram | [m007](modules/m007-desktop-kvm-relay.md) |
| **M-008** | `API-HW-001` (`hw.list_links`), `API-HW-002` (`hw.open_usb_tunnel`), `API-HW-003` (`hw.ble_advertise_scan`) | Rust Internal IPC | [m008](modules/m008-bluetooth-usb-direct.md) |

#### 4.4.2 全局错误码体系（与各模块 §8 一一对应）

| 错误码前缀 | 涵盖错误码 | 归属模块 | 通用语义与客户端默认动作 |
| :--- | :--- | :---: | :--- |
| `SIG_*` | `SIG_400`, `SIG_403`, `SIG_404`, `SIG_409`, `SIG_413`, `SIG_429`, `SIG_503` | M-001 | 信令建房、满员锁房、防枚举限流与密文包校验错误；提示刷码或退避等待 |
| `TRN_*` | `TRN_400`, `TRN_404`, `TRN_410`, `TRN_422`, `TRN_429`, `TRN_504`, `TRN_507` | M-002 | 路径安全拦截、续传失效、`BLAKE3` 坏包清理、8s ICE 超时、空间不足 |
| `DSC_*` | `DSC_400`, `DSC_401`, `DSC_403`, `DSC_404` | M-003 | Ed25519 TLS-Exporter 验签失败防 MITM (`DSC_401`)、本地网络权限缺失 |
| `WEB_*` | `WEB_400`, `WEB_403`, `WEB_404`, `WEB_499` | M-004 | Web 配置非法、非 HTTPS 上下文、SW 路由失效与浏览器下载取消 |
| `DSK_*` | `DSK_400`, `DSK_403`, `DSK_404` | M-005 | 桌面路径不可读/目录不可写、设备离线或历史源文件被外部移除 |
| `MOB_*` | `MOB_403`, `MOB_404`, `MOB_507` | M-006 | 悬浮窗/灵动岛/相机权限拒绝、剪贴板空、iOS 扩展 120 MB 安全保护中止 |
| `KVM_*` | `KVM_400`, `KVM_403`, `KVM_422`, `KVM_504` | M-007 | 拓扑重叠、缺乏辅助功能/Wayland Portal 授权、500ms 心跳超时逃生 |
| `HW_*` | `HW_403`, `HW_404`, `HW_503`, `HW_504` | M-008 | 缺手机 USB 信任/蓝牙权限、拔线中断、缺 `usbmuxd` 服务、L2CAP 超时 |

---

## 5. CI/CD 与部署

### 5.1 多端构建与质量门禁流水线（GitHub Actions）

| 端别 | 检查阶段 | 单元测试 / 集成测试 | 构建与产物交付 |
| :--- | :--- | :--- | :--- |
| **全仓合规门禁** | `cargo deny check licenses` + `pnpm licenses` | 阻断任何 `GPL` / `AGPL` 传染性依赖合入 | PR 必过门禁 |
| **Rust 核心 & 信令** | `cargo fmt --check` + `cargo clippy -- -D warnings` | `cargo test --workspace`（含端到端 QUIC 回环/断点/BLAKE3 压测） | Docker 多架构镜像 (`linux/amd64`, `linux/arm64`) |
| **Web 端 (`apps/web`)** | `eslint` + `tsc --noEmit` | `vitest` + Playwright WebRTC/SW 流式落盘冒烟测试 | 静态构建产物 (`dist/`) 上传 Cloudflare Pages / Release |
| **桌面端 (`apps/desktop`)** | Tauri 构建检查 + Rust 核心测试 | 桌面 IPC 集成测试 | Win (`.msi`/`.exe`)、macOS Universal (`.dmg`)、Linux (`.AppImage`/`.deb`) |
| **移动端 (`apps/mobile`)** | `flutter analyze` + `ktlint` + `swiftlint` | `flutter test` + Rust FFI 跨语言桥接测试 | Android (`.apk`/`.aab`)、iOS (`.ipa` + TestFlight) |

### 5.2 环境配置与信令自托管部署

| 环境 | 用途 | 客户端构建配置 | 信令服务配置 |
| :--- | :--- | :--- | :--- |
| Development | 本地联调 | `.env.local` (`ws://127.0.0.1:8080/v1/ws`) | `RUST_LOG=debug`, `WHOOSH_PORT=8080` |
| Staging | 预发布多端互通测试 | `.env.staging` (`wss://sig-staging...`) | Docker Staging 容器 + 公共 STUN |
| Production | 正式公开发行版 | `.env.production` (支持用户在 UI 运行时热覆盖) | `gcr.io/distroless/static-debian12` 静态二进制镜像 |

**自托管信令服务环境变量约定 (`docker-compose.yml`)**：
- `WHOOSH_PORT=8080`（监听端口）
- `WHOOSH_MAX_ROOMS=100000`（内存房间硬上限）
- `WHOOSH_ROOM_IDLE_TTL_SEC=300`（未配对自动清理时长）
- `WHOOSH_RATE_LIMIT_CREATE_PER_MIN=20`（单 IP 建房限制）
- `WHOOSH_TRUST_PROXY_HEADERS=false`（处于 Nginx/Caddy/Cloudflare 反代后置为 `true` 读取真实源 IP）

---

## 6. 安全策略

1. **零知识信令防爆破设计**：
   - `room_id` 使用 `OsRng`（CSPRNG）生成 128-bit 随机数编码为 22 位 URL-safe 字符串（暴力空间 $2^{128}$），配合 10 次失败/分 IP 冷却 300s 彻底杜绝枚举；
   - 256-bit 会话种子置于 URL Fragment `#key=<...>`，浏览器绝不发给 HTTP/WS 服务端；
   - 双方在客户端通过 `HKDF-SHA256(ikm = key_bytes, info = b"whoosh-sig-aead-v1")` 派生对称密钥，使用 `ChaCha20-Poly1305` 加密每条 SDP/ICE 帧（绑定递增 `seq` 作 AAD 防重放），P2P 建连完成后调用 `zeroize` 擦除内存密钥。
2. **TOFU 密钥绑定与 4 位防中间人核对码**：
   - TLS 1.3 握手后导出 32 字节会话密钥材料：`tls_export = exporter("EXPORTER-whoosh-tofu-v1", 32)`；
   - 将双方 `Ed25519` 公钥按字典序拼接并计算 `BLAKE3(tls_export || pk_min || pk_max)`，取前 4 字节大端无符号整数对 `10000` 取模格式化为 4 位数字（如 `0482`），作为双方 `API-DSC-002` 弹窗的人工比对核对码，且强制验证双方对 `tls_export` 的 `Ed25519` 签名，彻底阻断中间人篡改公钥。
3. **文件系统与系统越权防护**：
   - 严格校验 `relative_path`：拆分路径组件拒绝任何 `..`、`.`、根前缀 `/`、Windows 盘符 `:`、空字节及控制字符，落盘前通过 `canonicalize` 校验最终路径严格位于目标接收根目录之下；
   - 陌生设备投送默认**禁止免确认写入磁盘**、**禁止自动覆盖系统剪贴板**、**禁止发起 KVM 键鼠接力**；
   - KVM 模块内置 `500ms` 心跳看门狗与硬件逃生热键（`Ctrl+Alt+Shift+Esc`），任意异常优先释放所有修饰键 (`Ctrl`/`Alt`/`Shift`/`Meta`) 并立即归还本地光标控制权。
4. **隐私与日志脱敏**：
   - 服务端与客户端运行日志严禁打印 `#key`、完整文件路径、剪贴板文本及未脱敏公网 IP。

---

## 7. 开放技术问题

| # | 问题 | 影响范围 | 推荐默认方案 | 状态 |
| :---: | :--- | :--- | :--- | :---: |
| 1 | 当企业/校园局域网路由器彻底丢弃 UDP 流量（导致 mDNS 正常但 QUIC 建连超时）时，是否在同一端口 `53318` 自动启用 `TLS-over-TCP` 局域网通道回退？ | `M-002`, `M-005`, `M-006` | `[推荐]` 在 `LanQuicTransport` 探测 `1500ms` 无 UDP 回包时自动无缝降级为同端口 `TLS-over-TCP` 直连，保持 100% 局域网互通。 | 待原型实测确认 |
| 2 | 开源桌面端（Windows `.msi` / macOS `.dmg`）的代码签名成本问题：在社区发布阶段如何避免系统拦截“未识别开发者”？ | `M-005` (CI/CD) | `[推荐]` Windows 申请 **SignPath.io** 免费开源代码签名；macOS 在具备组织证书前于 README 提供明确说明并尽早接入 GitHub Actions Apple Developer 公证流水线。 | 待发布前落实 |
| 3 | Linux Wayland 下非 GNOME/KDE 桌面（如部分旧版 wlroots 合成器）缺失 `InputCapture` Portal 时，如何优雅提示降级？ | `M-007` (v1.1) | `[推荐]` 运行时查询 `org.freedesktop.portal.Desktop` 接口能力，不支持时在 `P-DESK-06` 禁用跨屏开关并提示支持列表，**绝不引入需要 `root` 提权的 `/dev/uinput` 方案**。 | v1.1 阶段验证 |
| 4 | Android 端在无 ADB 调试模式下触发 RNDIS/NCM USB 共享，各厂商 ROM 子网网段差异较大，如何精准识别“这是直连手机而不是外接网卡”？ | `M-008` (v1.2) | `[推荐]` 枚举桌面新增物理接口 IP 并在子网网关尝试探测 whoosh! 握手端口，同时内嵌基于纯 Rust `nusb` 的轻量免配置 ADB 通道作并行备选。 | v1.2 阶段验证 |

<!-- CHANGE LOG -->
<!-- [2026-11-30] 变更：项目名称由 Shuas 更名为 whoosh!（技术标识符小写 whoosh） | 影响：Crate、端口、mDNS、WASM 与 URL Scheme 命名 | 来源：CR-20261130-01 -->
