[English](../../README.md) | **简体中文** | [日本語](README.ja.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Deutsch](README.de.md) | [Français](README.fr.md)

<p align="center">
  <img src="../../apps/desktop/src-tauri/icons/icon.png" alt="whoosh! 图标" width="96" height="96" />
</p>

<h1 align="center">whoosh!</h1>

<p align="center">
  <strong>跨平台、零官方中继的 P2P 高速文件互传、端到端加密聊天、智能剪贴板与多屏 KVM 协作工具。</strong>
</p>

<p align="center">
  <img alt="License: Apache-2.0" src="https://img.shields.io/badge/License-Apache--2.0-6C5CE7?style=flat-square" />
  <img alt="Platforms" src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows%20%7C%20Linux%20%7C%20Web-3B82F6?style=flat-square" />
  <img alt="Crypto" src="https://img.shields.io/badge/Crypto-ChaCha20--Poly1305%20%7C%20Ed25519%20%7C%20BLAKE3-10B981?style=flat-square" />
  <img alt="Zero Relay" src="https://img.shields.io/badge/Zero--Knowledge-无云端文件中转-F59E0B?style=flat-square" />
</p>

`whoosh!` 打通了**「免安装网页扫码跨网穿透直传」**与**「原生毛玻璃桌面客户端局域网满速互传」**，基于 `Tauri/Wry + Rust + React` 构建统一桌面工作台，原生集成跨屏键鼠接力（KVM）、端到端加密聊天、智能剪贴板识别以及 USB 有线（`usbmuxd` / `ADB`）离线高速隧道。

---

## 核心功能矩阵

### 1. 局域网 / 跨网满速 P2P 文件与文件夹直传
- **256 KB 分块流式 AEAD 加密传输**：局域网 TCP 流采用 256 KB 分片，支持 `ChaCha20-Poly1305` 逐片加密与 `BLAKE3` 实时校验，文件全程不经过第三方服务器。
- **批量队列与断点续传**：支持多文件、整个文件夹拖拽或选择发送；传输中断后自动记录 `.whooshpart` 分片进度（`resume_checkpoints`），下次重连自动断点续传。
- **双端加密一致性校验与发前探测**：发送前自动校验目标设备实时在线状态，并检查发送端与接收端「文件发送加密」开关是否一致，防止加密状态错配导致的隐性损坏。
- **实时悬浮进度条与系统桌面通知**：支持独立的实时发送/接收进度页（含百分比、字节计数、实时速率、已用时长与预计剩余时间 ETA），支持退回主页后顶部悬浮继续传输，并可配置收到文件时自动弹窗通知与窗口自动置顶。

### 2. 加密多 IP 二维码配对 & 手动 IP 探测确认连接
- **零明文 IP 加密二维码载荷**：二维码链接（`whoosh://pair?r=...&ep=...#key=...`）自动收集本机多网卡局域网 IPv4、全局 IPv6、STUN 公网 IPv4 以及可选手动公网 IP，使用临时密钥加密封装，不暴露明文网络地址。
- **多候选地址自动优选测速**：接入外部配对链接时自动解密候选列表，按同网段优先顺序逐个并发/顺序测速直连，自动锁定最优物理通道。
- **手动输入 IP 探测与确认弹窗**：支持直接在扫码框输入 `IPv4`、`IPv6`、`IP:端口` 或 `[IPv6]:端口`，先安全探测对端设备名称、唯一 ID 与安全指纹并弹出确认对话框，核对后再建立持久化双向隧道。
- **反向局域网控制流与掉线自动恢复**：在复杂 NAT / 跨子网场景下自动建立持久双向控制隧道，后台定时健康探测，设备重新上线后自动恢复在线可通讯状态，无需反复扫码。

### 3. 端到端加密聊天（1v1 单聊 & 多人群组）
- **加密私聊与多人协作群**：与任意已信任设备开启点对点加密单聊，或拉起多台设备加入端到端加密群聊；支持自定义聊天昵称、头像、Emoji 表情与对话左滑清理。
- **发送成功 / 已读回执 / 失败重发**：完整展示消息「发送中 / 发送失败（支持点击重试）/ 已送达（✓）/ 对方已读（✓✓）」状态。
- **阅后即焚（阅读自焚）**：支持按会话开启定时自焚倒计时，到期后自动擦除界面内容与本地持久化密文。
- **聊天内直发文件附件**：支持直接在聊天窗口发送文档、图片与文件夹，接收后支持 Markdown/文本在线预览及一键「定位所在目录」。

### 4. 智能剪贴板投送（文本展示 / 文件直传）
- **自动识别剪贴板内容类型**：发送系统剪贴板文本时，接收方以毛玻璃弹窗展示完整正文，并提供便捷的**复制**与**关闭**按钮；若剪贴板内为本地文件或截图图片，则自动转为真实文件直传，避免误将文件路径/文件当成 `.txt` 发送。

### 5. 跨屏多显示器 KVM 键鼠接力 & 边缘拖放
- **可视化屏幕拓扑编排**：自由拖拽排列本机与周边桌面设备的相对屏幕方位（上 / 下 / 左 / 右接壤边缘）。
- **超低延迟 UDP HID 跨屏控制**：鼠标滑过屏幕边缘即可无缝切入目标电脑控制光标与键盘输入（macOS `CoreGraphics` / Windows `SendInput`），内置紧急热键一键强制收回控制权。
- **跨屏边缘拖放文件（Edge Drag-and-Drop）**：按住文件拖过屏幕接壤边缘即可直接投递至目标电脑当前光标窗口并自动衔接粘贴。

### 6. 离线 USB 有线直连 & 免安装 Web 门户
- **免驱动有线硬件隧道（`whoosh-hwlink`）**：插上数据线即可自动识别 iOS（`usbmuxd`）与 Android（`ADB`）设备建立高速有线直连，无 Wi-Fi / 无路由器环境下同样高速互传。
- **`whoosh! Web` 零安装浏览器端**：对端设备未安装客户端时，直接使用手机/电脑浏览器扫桌面端二维码即可通过端到端加密 WebRTC DataChannel 与 Service Worker 流式下载互传文件。

### 7. Ed25519 TOFU 安全模型与设备管理
- **非对称加密身份标识**：每台设备本地生成 Ed25519 公私钥与 SHA-256 指纹（`peer_id`），支持自定义设备备注名（主界面与单聊同步显示）、宫格/列表视图记忆、局域网可发现开关、免打扰开关、吊销信任与彻底删除设备。
- **4 位安全核对码（SAS）**：陌生设备首次交互强制弹出由会话随机数与双方指纹共同派生的 4 位核对码，核对一致后可选择永久信任。

---

## 系统架构

```mermaid
flowchart LR
    subgraph Desktop["whoosh! 桌面端 (Tauri / Axum / Core)"]
        UI["React 毛玻璃界面"]
        API["Axum 本地 IPC (:8080)"]
        Core["whoosh-core (mDNS / UDP 45888 / TCP AEAD 分块直传)"]
        KVM["whoosh-kvm (跨屏 HID 接力 & 边缘拖放)"]
        HW["whoosh-hwlink (usbmuxd / ADB 隧道)"]
        UI <--> API
        API <--> Core
        API <--> KVM
        API <--> HW
    end

    Signaling["whoosh-signaling (零知识 WebSocket / ICE 信令)"]
    Web["whoosh! Web (免安装浏览器 WebRTC 门户)"]
    Mobile["官方移动端 App (iOS / Android)"]

    Core <-->|"AEAD 加密直连 + 反向控制隧道"| Mobile
    HW <-->|"USB 有线直连隧道"| Mobile
    UI <-->|"SDP / ICE + #key 端到端加密"| Signaling
    Signaling <-->|"无状态零知识透传"| Web
    UI <-->|"WebRTC DataChannel"| Web
```

## 仓库架构

```text
whoosh/
├── crates/
│   ├── whoosh-protocol/   # Wire 协议、128-bit Room ID、HKDF / ChaCha20-Poly1305 #key 零知识派生
│   ├── whoosh-core/       # Ed25519 TOFU 身份与 SQLite 存储、mDNS/UDP 发现、256KB AEAD 分块直传与断点续传、加密聊天
│   ├── whoosh-kvm/        # 跨平台低延迟桌面键鼠同步与边缘拖拽接力 (CoreGraphics / SendInput)
│   └── whoosh-hwlink/     # USB (ADB / usbmuxd) 离线硬件链路发现与端口转发
├── apps/
│   ├── signaling/         # 可自托管的无状态 WebSocket 零知识信令服务与桌面端 IPC 引擎 (Axum + Docker)
│   ├── web/               # whoosh! Web：React + WebRTC + Service Worker 跨网扫码透传门户
│   └── desktop/           # whoosh! Desktop：原生毛玻璃桌面端 (macOS / Windows / Linux)
├── docs/                  # 技术文档与多语言 README
└── scripts/               # 前后端全量一致性编译与桌面应用打包脚本
```

---

## 官方移动端伴侣 App (iOS & Android)

为了保障应用商店分发合规与用户侧防套壳安全，**`whoosh!` 官方原生移动端 App（`whoosh-mobile`）以独立私有仓库维护并面向 iOS / Android 分发**，与本开源仓库的 `whoosh-protocol` 协议 100% 互通：

- **100% 开源兜底路径**：手机浏览器无需安装任何 App，直接打开开源自托管的 `whoosh! Web` 即可扫码实现跨网端到端加密直传。
- **官方原生移动端 App 体验**：提供应用首次启动即主动申请本地网络权限与发现预热、加密多 IP 二维码扫码与手动 IP 探测确认连接、长按设备面板改名/删设备管理、灵动岛（ActivityKit）与系统通知、Android 悬浮岛一拖即发、系统分享面板（Share Extension）直投、端到端加密聊天及局域网满速直传。

---

## 快速开始与编译打包

### 1. 运行全套 Rust 工作区测试
```bash
cargo test --workspace
```

### 2. 一键全量编译与打包（推荐，防前后端不一致）
使用内置统一脚本可自动清理并编译 `apps/desktop` 与 `apps/web` 前端产物、编译全套 Rust Release 二进制并刷新桌面原生安装包：

- **macOS（生成 `dist/macos/whoosh!.app`）**：
```bash
./scripts/build-all.sh
```
- **Windows**：
```powershell
.\scripts\build-all.ps1
```

### 3. 自托管零知识信令服务
```bash
cargo run -p whoosh-signaling
```
或使用 Docker Compose 一键部署：
```bash
docker compose up -d
```

### 4. 单独调试 Web / 桌面前端
```bash
# 运行 Web 门户 (apps/web)
cd apps/web && npm install && npm run dev

# 编译桌面端前端 (apps/desktop)
cd apps/desktop && npm install && npm run build
```

---

## 桌面端与 macOS 快捷键

| 操作 | macOS | Windows / Linux |
| :--- | :--- | :--- |
| 彻底退出应用 | `Cmd + Q` | `Alt + F4` |
| 关闭窗口（隐藏至菜单栏/托盘，点 Dock 恢复） | `Cmd + W` | — |
| 最小化 / 隐藏应用 | `Cmd + M` / `Cmd + H` | — |
| 复制 / 粘贴 / 剪切 / 全选 / 撤销 | `Cmd + C / V / X / A / Z` | `Ctrl + C / V / X / A / Z` |
| 选取文件直发 | `Cmd + O` | `Ctrl + O` |
| 打开扫码 / WebRTC 配对 | `Cmd + K` | `Ctrl + K` |
| 刷新在线设备与传输记录 | `Cmd + R` | `Ctrl + R` |
| 打开本机设置 | `Cmd + ,` | `Ctrl + ,` |
| 切换功能页（快传 / 扫码 / 跨屏 / 聊天） | `Cmd + 1 / 2 / 3 / 4` | `Ctrl + 1 / 2 / 3 / 4` |
| 关闭弹窗 / 返回主页 | `Esc` | `Esc` |

---

## 开源协议与商标/资产声明

- **源代码协议**：本仓库全部源代码采用 **[Apache License 2.0](../../LICENSE)** 开源（仅依赖 MIT / Apache-2.0 / BSD / ISC 等宽松协议组件，详见 [`deny.toml`](../../deny.toml)）。
- **商标与视觉资产保留**：`whoosh!` 品牌名称、Logo、应用图标及原创 3D/插画视觉资产受 **[`LICENSE-ASSETS.md`](../../LICENSE-ASSETS.md)** 保护（**All Rights Reserved**）。欢迎基于 Apache-2.0 进行二次开发或自托管部署，但任何第三方修改版或上架应用商店的衍生应用必须移除并替换上述受保护的品牌标识与原创视觉资产。
