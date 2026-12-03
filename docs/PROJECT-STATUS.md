# whoosh! - 项目状态档案 (PROJECT-STATUS)

> 本文件用于追踪 `whoosh!` 从需求收敛到全端开发落地的阶段状态、确认版需求交接包及各阶段核心产物路径。

## 1. 当前状态总览

- **当前已完成阶段**：全端零模拟数据真实功能开发完毕（`step-8` 零知识信令与 Core + `crates/whoosh-kvm` + `crates/whoosh-hwlink` + `apps/web` WebRTC + `apps/desktop` 独立桌面端）；移动端已按 Open-Core 策略从 Monorepo 抽离至独立私有仓库 `../whoosh-mobile`（原 `apps/mobile`）
- **正在等待**：已完成双仓 Git 初始化与协议分层（公共仓 `Apache-2.0` + `LICENSE-ASSETS.md` 资产保留；私有移动仓 `All Rights Reserved`），可直接推送至 GitHub 公/私仓库
- **视觉基线状态**：已落实 **Hi-Fi v2.0 + `CR-20261130-05`**（三叠层负边距圆角抽屉 + 挖孔 3D 设备方卡 + 底部实时流式进度浮条 + 双端 Tab 滑动高亮胶囊方向转场 + 桌面端设置收拢至右上角齿轮入口；共归档 **12 张**高保真 3D/折纸/二维码 PNG 资产）
- **统计摘要**：共 **18 个页面/视图**（Web `4` + Desktop `7` + Mobile `7`[已迁至 `../whoosh-mobile`]；MVP `16` + v1.1 `1` + v1.2 `1`）、**28 项动效** (`A-001`~`A-028`)、**59 条逐条交互规格** (`I-001`~`I-057`, 含 `I-046b`, `I-049b`)；`contracts/` 已自动提取 **25 条 API**、**88 条导航**、**227 条交互**、**49 条动态绑定**
- **输入基准**：需求交接包 v3 + `docs/PRD.md` + `docs/modules/*.md` + `docs/TECH-SPEC.md` + `docs/UI-DESIGN-CHECKLIST.md` + `design-system/whoosh/MASTER.md`
- **目标工作区**：`/Users/chenhui/Downloads/whoosh`（开源主仓） & `/Users/chenhui/Downloads/whoosh-mobile`（私有移动仓）
- **下一步建议**：在 `/Users/chenhui/Downloads/whoosh` 中可随时启动 `cargo run -p whoosh-signaling` 或 `apps/desktop`；移动端请在 `/Users/chenhui/Downloads/whoosh-mobile` 中运行与发版

---

## 2. 阶段推进记录

| 阶段 | 状态 | 完成日期 | 核心输出 |
| :--- | :--- | :--- | :--- |
| `step-1-discovery` | 已完成 | 2026-11-30 | 方向确认、技术背景基线、5 项高风险假设清零、需求交接包 v1 → 升级为 v2 |
| `step-2-prd-writer` | 已完成 | 2026-11-30 | `docs/PRD.md`、`docs/modules/m001-*.md` ~ `m008-*.md` |
| `step-3-tech-spec` | 已完成 | 2026-11-30 | `docs/TECH-SPEC.md`（技术栈、Monorepo 架构、Wire 协议、存储、CI/CD 与安全策略） |
| `step-4-onboarding-spec` | 不涉及（跳过） | — | 纯免费开源工具无付费转化/订阅墙 |
| `step-5-ui-checklist` | 已完成 | 2026-11-30 | `docs/UI-DESIGN-CHECKLIST.md`（18 页面、28 动效、59 交互规格、六态/八态矩阵与流转图） |
| `step-6-design-system` | 已完成 | 2026-11-30 | `design-system/whoosh/MASTER.md`（无边框不规则粉彩色块设计系统 + 59 条 Interaction Specs） |
| `step-7-html-prototype` | 已完成 | 2026-11-30 | `_shared-components.html`、18 页原型、`UI-DESIGN-MAP.md` 与 `contracts/*.json` |
| `step-8-backend` + `M-001~M-008` Rust Crates | 已完成 | 2026-12-03 | `whoosh-protocol`(HKDF/ChaCha20Poly1305 #key 与分块 AEAD)/`whoosh-core`(真实 Ed25519 + UDP:45888 + mDNS `_whoosh._tcp.local.` + TCP 256KB AEAD 加密流写盘与 300s `resume_checkpoints` 断点续传 + 零种子数据)/`whoosh-kvm`(UDP HID 13 字节中继 + macOS `CoreGraphics` / Windows `SendInput` 注入)/`whoosh-hwlink`(真实 ADB `forward` USB 隧道 + `usbmuxd` plist 协议探测)/`whoosh-signaling`，`cargo test` `21/21` |
| `step-9` + `step-10` 全端真实能力 (`Web/Desktop/Mobile`) | 已完成 | 2026-12-03 | `apps/web`(真实 QR+WebCrypto+WebRTC+SW)、`apps/desktop`(+`src-tauri` 支持 `.app`/便携包资源定位，已编译 `dist/macos/whoosh!.app`)、`apps/mobile`(原生 Document/PHPicker/CIDetector/AVCaptureSession 实时扫码与手电筒/Clipboard + Android `ACTION_SEND` Share Intent/前台服务 `WhooshRelayService`/顶部悬浮岛 + 纯 Dart `WhooshCrypto` ChaCha20-Poly1305 AEAD & 300s 续传 `LanP2pEngine`)，`flutter test` `6/6` |
| `CI/CD` 自动化流水线 | 已完成 | 2026-12-03 | `.github/workflows/ci.yml`（四路测试）+ `.github/workflows/release-desktop.yml` + `scripts/build-macos.sh` + `scripts/build-windows.ps1` |

---

## 3. 已生成文档清单

- [PROJECT-STATUS.md](PROJECT-STATUS.md) — 项目状态与交接包存档
- [PRD.md](PRD.md) — whoosh! 产品需求主文档
- [TECH-SPEC.md](TECH-SPEC.md) — whoosh! 技术规格文档
- [UI-DESIGN-CHECKLIST.md](UI-DESIGN-CHECKLIST.md) — whoosh! 全端 UI 设计清单
- [UI-DESIGN-MAP.md](UI-DESIGN-MAP.md) — whoosh! 全端 18 页设计与开发映射表
- [MASTER.md](../design-system/whoosh/MASTER.md) — whoosh! 无边框不规则色块设计系统规范
- [sample-showcase.html](preview/sample-showcase.html) — 无边框不规则色块三端交互预览页
- [M-001 零知识信令与防爆破配对](modules/m001-signaling-pairing.md)
- [M-002 多通道可插拔 P2P 传输核心](modules/m002-dual-engine-transport.md)
- [M-003 局域网发现与 TOFU 信任管理](modules/m003-lan-discovery-trust.md)
- [M-004 免安装扫码透传网页 (whoosh! Web)](modules/m004-web-portal.md)
- [M-005 桌面全平台客户端 (whoosh! Desktop)](modules/m005-desktop-client.md)
- [M-006 移动客户端与系统级接力 (whoosh! Mobile)](modules/m006-mobile-client-relay.md)
- [M-007 桌面跨屏键鼠与拖文件接力 (KVM Relay)](modules/m007-desktop-kvm-relay.md)
- [M-008 蓝牙与 USB 离线硬件直连](modules/m008-bluetooth-usb-direct.md)

---

## 4. 最新需求交接包存档

```markdown
## 需求交接包 v3

**产品定位**
- 应用名称：whoosh!（代码/仓库/协议小写标识：whoosh）
- 一句话描述：开源跨平台零中继 P2P 文件互传与多设备跨屏接力工具（覆盖免安装 Web 扫码透传、桌面三端、移动双端协同及后期蓝牙/USB 硬件直连）
- 目标平台：Web、Windows 10 (1809+)、macOS 13+、Linux (Ubuntu 22.04+ X11/Wayland)、Android 9.0+ (API 28+)、iOS 16.2+
- 目标用户：多设备跨生态办公人群、Mac/Win/Linux 多机用户、注重隐私与大文件传输的极客/开发者、无路由现场传输人员
- 商业模式：100% 免费开源（Apache-2.0 协议），无内购、无订阅、无广告、无官方 TURN 中继

**范围结论**
- MVP 模块（v1.0）：M-001 零知识信令与防爆破配对、M-002 多通道可插拔 P2P 传输核心、M-003 局域网发现与 TOFU 信任管理、M-004 免安装扫码透传网页、M-005 桌面全平台客户端、M-006 移动客户端与系统级接力
- Phase 2 模块（v1.1）：M-007 桌面跨屏键鼠与拖文件接力（KVM Relay）
- Phase 3 模块（v1.2）：M-008 蓝牙与 USB 离线硬件直连（BLE L2CAP CoC 近场发现/小数据直传 + USB usbmuxd / RNDIS / ADB 满速隧道）
- Out of Scope：官方托管 TURN 中继服务器、中心化账号系统与云端文件中转、电脑键鼠跨屏直接操控 iOS/Android 手机触控屏幕、iOS 锁屏无推送后台永久监听发现

**关键规则**
1. 可插拔传输调度：在 M-002 定义统一 TransportChannel 抽象，按优先级自动择优（USB Direct [v1.2] / LAN QUIC [v1.0] > WebRTC P2P [v1.0] > BLE L2CAP [v1.2]）。
2. 信令零知识防爆破：128-bit+ CSPRNG Room ID（22 位 URL-safe 字符串）+ URL #hash 密钥（不上传服务端）+ 满 2 人锁房 + IP 限流 + 300s 空闲过期。
3. WebRTC 无官方中继：ICE 超时 8000ms，失败引导切换同一 Wi-Fi / 热点重试；高级设置开放用户自定义 turn:// / turns:// 配置。
4. TOFU 信任分级：陌生设备每次必弹 4 位核对码确认；勾选信任绑定 Ed25519 公钥 SHA-256 指纹后自动静默接收，同名文件自动追加序号防覆盖。
5. 大文件流式读写：256KB 分块 + 4MB/1MB 发送缓冲区背压控制 + BLAKE3 校验 + 客户端 300s 断点续传；Chromium 走 File System Access API 直写磁盘，Safari/Firefox 走 Service Worker ReadableStream 下载，不支持流写盘的旧移动浏览器对 >500MB 文件提前预警。
6. 移动端系统接力：Android 提供可选前台保活服务 + 顶部类灵动岛悬浮窗拖拽投送 + Share Intent；iOS 提供 Share Extension（<=120MB 内存流式发送）+ Live Activity 灵动岛状态与进度联动 + 剪贴板快捷投送。
7. GPL 洁净室合规：所有模块采用 Apache-2.0，严禁复制 TwinDesk / PairDrop / Deskflow / lan-mouse / KDE Connect 等 GPL 项目代码，仅依赖 MIT / Apache-2.0 / BSD 许可库。

**技术背景**
- 技术栈：Monorepo（pnpm + Cargo + Flutter）| Web: React 19 + TS + Vite + Tailwind CSS | 信令与桌面核心: Rust (axum, Tauri v2, quinn, rustls, mdns-sd, blake3) | 移动端: Flutter + Swift + Kotlin
- 存储：本地 JSON 配置 + 系统安全凭据库（Keychain / Credential Manager / Keystore）
- 第三方服务：公共 STUN 节点（可配置替换）；无商业闭源 SDK
- 环境约束：Win 10+ / macOS 13+ / Ubuntu 22.04+ / Android API 28+ / iOS 16.2+；CI/CD 使用 GitHub Actions
- 订阅方案：不涉及

**待后续文档继承的约束**
- 命名约束：产品品牌统一命名 whoosh!，包/仓库/协议标识小写 whoosh，mDNS 服务类型 _whoosh._tcp.local.
- 端口约束：信令服务默认 8080，局域网 QUIC 首选 53318（冲突自动探测并经 mDNS 广播）
- 权限边界：macOS KVM 需辅助功能权限；Linux Wayland KVM 需 libei + xdg-desktop-portal；Android 顶部悬浮岛需 SYSTEM_ALERT_WINDOW；iOS Share Extension 内存上限 120MB；Windows/Linux USB 访问 Android/iOS 需提示驱动/usbmuxd 状态
```

---

## 5. 需求变更记录

| 日期 | 变更类型 | 变更描述 | 影响文档数 | 影响代码文件数 | 状态 |
| :--- | :--- | :--- | :---: | :---: | :--- |
| 2026-11-30 | 更名 + UI 布局优化 | 项目更名为 `whoosh!`（技术标识 `whoosh`）；彻底重构桌面非对称 56%/44% 画布、凹槽悬浮坞、270° 开口圆弧、错位双拼卡及移动端双机画廊 | 14 | 1（预览页） | ✅ 已完成 |
| 2026-11-30 | 高保真 UI 升级 | 融合第 2/3 张高保真参考图升级至 Hi-Fi v2.0，清除原型感并落盘三联高保真屏预览 | 2 | 1（预览页） | ✅ 已完成 |
| 2026-11-30 | 图像驱动与缺陷修复 | 生成 6 张高保真渲染 PNG 归档至 `assets/`，全面去 SVG 化（0 SVG 图标拼凑）并修复挖孔豆裁切与比例缺陷 | 2 | 1（预览页） | ✅ 已完成 |
| 2026-11-30 | 原型完备与交互升级 | 移除冗余三胶囊步进发送台，替换为实时流式传输进度条；补全 12 张 3D/二维码资产；全端 18 页加入滑动高亮胶囊 Tab 转场与页面过渡动画，迁移至 `~/Downloads/whoosh` | 3（`MASTER.md`, `UI-DESIGN-MAP.md`, `PROJECT-STATUS.md`） | 19（18 原型 + 共享组件） | ✅ 已完成 |
