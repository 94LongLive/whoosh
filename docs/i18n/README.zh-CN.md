[English](../../README.md) | **简体中文** | [日本語](README.ja.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Deutsch](README.de.md) | [Français](README.fr.md)

# whoosh!

> 跨平台、零官方中继的 P2P 文件互传与多设备协同工具（Protocol · Signaling · Web · Desktop）。

`whoosh!` 打通了**「免安装电脑网页扫码跨网穿透直传」**与**「原生桌面客户端局域网满速互传」**，并通过可插拔的传输调度核心为桌面跨屏键鼠接力（KVM）与蓝牙/USB 离线直连提供统一底层能力。

---

## 仓库架构

本开源仓库包含核心协议、无状态信令服务、免安装 Web 门户及全平台桌面客户端：

```text
whoosh/
├── crates/
│   ├── whoosh-protocol/   # Wire 协议、128-bit Room ID、HKDF / ChaCha20-Poly1305 #key 零知识派生
│   ├── whoosh-core/       # Ed25519 TOFU 身份与信任管理、mDNS 发现、256KB AEAD 分块直传与断点续传
│   ├── whoosh-kvm/        # 跨平台低延迟桌面键鼠同步与边缘拖拽接力 (CoreGraphics / SendInput)
│   └── whoosh-hwlink/     # USB (ADB / usbmuxd) 与离线硬件直连探测
├── apps/
│   ├── signaling/         # 可自托管的无状态 WebSocket 零知识信令服务 (Axum + Docker)
│   ├── web/               # whoosh! Web：React + WebRTC + Service Worker 跨网扫码透传门户
│   └── desktop/           # whoosh! Desktop：原生桌面端 (macOS / Windows / Linux)
├── docs/                  # PRD、技术规格、设计文档与多语言 README
└── scripts/               # 桌面端打包构建脚本
```

---

## 官方移动端伴侣 App (iOS & Android)

为了保障应用商店分发合规与用户侧防套壳安全，**`whoosh!` 官方原生移动端 App（`whoosh-mobile`）以独立私有仓库维护并独家上架 App Store / Google Play**，与本开源仓库的 `whoosh-protocol` 完全互通：

- **100% 开源兜底路径**：手机浏览器无需安装任何 App，直接打开开源自托管或官方演示的 `whoosh! Web` 即可扫码实现跨网端到端加密直传。
- **官方原生移动端 App 体验**：提供 iOS 系统分享面板（Share Extension）一键直投、灵动岛（Live Activity）实时进度、Android 顶部悬浮岛一拖即发、相册原图直选以及局域网满速 P2P 直传。

---

## 快速开始

### 1. 运行全套 Rust 测试
```bash
cargo test --workspace
```

### 2. 启动零知识信令服务
```bash
cargo run -p whoosh-signaling
```
或使用容器一键部署：
```bash
docker compose up -d
```

### 3. 运行 Web 门户 (`apps/web`)
```bash
cd apps/web
npm install
npm run dev
```

### 4. 构建桌面端 (`apps/desktop`)
```bash
cd apps/desktop
npm install
npm run build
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
| 切换功能页（快传 / 扫码 / 跨屏 / 直连） | `Cmd + 1 / 2 / 3 / 4` | `Ctrl + 1 / 2 / 3 / 4` |
| 关闭弹窗 / 返回主页 | `Esc` | `Esc` |

---

## 开源协议与商标/资产声明

- **源代码协议**：本仓库全部源代码采用 **[Apache License 2.0](../../LICENSE)** 开源（仅依赖 MIT / Apache-2.0 / BSD / ISC 等宽松协议组件，详见 [`deny.toml`](../../deny.toml)）。
- **商标与视觉资产保留**：`whoosh!` 品牌名称、Logo、应用图标及原创 3D/插画视觉资产受 **[`LICENSE-ASSETS.md`](../../LICENSE-ASSETS.md)** 保护（**All Rights Reserved**）。欢迎基于 Apache-2.0 进行二次开发或自托管部署，但任何第三方修改版或上架应用商店的衍生应用必须移除并替换上述受保护的品牌标识与原创视觉资产。
