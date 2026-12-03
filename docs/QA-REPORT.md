# whoosh! - 全端质量保证与验收报告 (`QA-REPORT`)

> **报告日期**：2026-11-30 | **基线版本**：Hi-Fi v2.0 + `CR-20261130-05`

---

## 1. 全维度验证汇总

| 验证项目 | 执行命令 / 脚本 | 实测结果 |
| :--- | :--- | :--- |
| Rust Workspace 单测与集成测试 (`6` crates) | `cargo test --workspace` | ✅ `21 / 21` 通过，`0` 编译警告（含真实 640KB TCP BLAKE3 传盘、768KB 中断断点续传、ChaCha20-Poly1305 分块 AEAD 加密协商、mDNS `_whoosh._tcp.local.` TXT 属性往返、KVM UDP 13 字节 HID 中继与 OS 注入、ADB USB 隧道与 `usbmuxd` plist 探测、#key AEAD、WebSocket 信号防回声、纯 TOFU 核对码与多文件批量传输） |
| HTTP API 契约检查 | `contracts/api-contract.json` + `api-debug.js` | ✅ `25 / 25` 通、`49 / 49` 绑定覆盖 |
| Web 工作台构建 (`M-004`) | `cd apps/web && npm run build` | ✅ `tsc && vite build` 零错误（含待发文件清单删减、WebRTC 接收确认与顶部悬浮进度条） |
| Desktop 桌面端构建 (`M-005`) | `cd apps/desktop && npm run build` | ✅ `tsc && vite build` 零错误（含 4 位 PIN 核对码弹窗、待发文件清单与实时接收进度页/顶部挂起条） |
| Flutter 静态分析 | `cd apps/mobile && flutter analyze` | ✅ `No issues found!` |
| Flutter 单元与 P2P/UX 回路测试 | `cd apps/mobile && flutter test` | ✅ `6 / 6` 通过（含 FIPS 180-4 SHA-256、RFC 8439 ChaCha20-Poly1305 向量、分块 AEAD 加密 600KB 多块 TCP 互传、零假数据冷启及三大交互流端到端 Widget 测试） |
| Step-9 UI 与导航契约检查 | `navigation-contract.json` + UI `action-contract.json` | ✅ 导航 `88 / 88`、UI 交互 `121 / 121` |
| Step-10 功能与数据绑定检查 | `verify-step10.sh` | ✅ API `25 / 25`、逻辑交互 `106 / 106`、数据绑定 `49 / 49`（共 `180 / 180`） |
| MockData / 测试种子数据清理检查 | `verify-mock-cleanup.sh` + 源码全扫描 | ✅ `0` 处 `MockData`/`TODO` 残留，`ZERO_FAKE_DATA_MATCHES` |

## 2. 真机 / iOS 模拟器两阶段端到端验收

- **目标设备**：`iPhone 17` (`8E69C281-110A-4FA3-A09E-D2B2521EF0ED`, iOS 26.3 Simulator)
- **Stage 1（无后端无对端冷启验收）**：
  - 清理缓存后首次构建启动，首页真实展示本机设备名与真实 IP（`iPhone 17 · 198.18.0.1`）、`在线设备 0`、`实测峰值 0.0 MB/s`、真实空态发现雷达与系统剪贴板空态检测，确认零假设备与零假传输进度。
- **Stage 2（宿主机 Rust 节点跨端发现联调）**：
  - 启动宿主机 `whoosh-signaling` 后，宿主机 `discovery.list_peers` 自动发现 `iPhone 17`（`peer_edefcb669f3c`），同时 `iPhone 17` 模拟器自动刷新上线 `MMac mini` 3D 方卡（`在线设备 1`，自动切换剪贴板目标为 `MMac mini`）。
- **收尾清理**：结束后台节点并执行 `cargo clean`、`flutter clean` 及删除 `apps/web/node_modules`、`apps/web/dist`、`apps/desktop/node_modules`、`apps/desktop/dist` 与临时 `data` 目录。

## 3. 原生桌面窗口与 Web ↔ Desktop 实时 WebRTC 联调验收

- **原生 OS 窗口改造 (`whoosh-desktop`)**：
  - 将 `apps/desktop/src-tauri` 从纯本地 HTTP 静态页容器升级为真实跨平台桌面窗口应用（`tao 0.38` + `wry 0.58` + `tray-icon 0.27` + `rfd 0.18`），主线程创建 `1120×740`（标题 `"whoosh!"`）原生 OS 窗口与系统托盘菜单，后台线程同时内置启动 `whoosh-signaling` (`0.0.0.0:8080`) 与桌面端静态资源/系统文件选择器服务 (`127.0.0.1:14200`)。
  - macOS `System Events` 实测检测到真实桌面窗口：`whoosh!` (`1120×768`)，`/v1/health` 返回 `status: ok`。
- **WebRTC 通信链路修复**：
  - **WebSocket 防自回声**：`apps/signaling/src/app.rs` 为每条 WS 连接分配 `NEXT_WS_CONN_ID` 并在 `relay_tx` 广播通道按 `from_id != conn_id` 过滤，新增单测 `ws_signaling_filters_self_echo_and_delivers_peer_joined_once`（`13 / 13` 全量通过）。
  - **ICE Candidate 队列与桌面端互通**：`apps/web` 与 `apps/desktop` 均加入 `remoteDescription` 就绪前的 ICE candidate 队列缓冲；桌面端完整接入 `#key` WebCrypto AES-GCM 信令加密、`RTCPeerConnection`、`RTCDataChannel('whoosh-data')`，并支持 `POST /v1/ipc/webrtc.save_received` 自动写盘与 `/v1/ipc/native.reveal_path` 访达定位。
- **实时跨端双向通信实测 (`http://127.0.0.1:5173` ↔ `http://127.0.0.1:14200`)**：
  - Web 创建带 `#key` 的配对房间，Desktop 扫码页粘贴链接接入后，两端均进入 `WebRTC DataChannel 已就绪` 状态。
  - Web 发送 `"Hello Desktop from Web!"` -> Desktop 实时收文区立即显示；Desktop 发送 `"Hello Web from Desktop!"` -> Web 收文区立即显示。
  - 缓存清理：保留 `apps/web/dist` 与 `apps/desktop/dist` 轻量前端构建产物以便 `cargo run -p whoosh-desktop` 开箱即用，执行 `cargo clean` 并移除 `node_modules` 与临时测试库。

## 4. 交互优化升级与三大流程全端验收（2026-12-01）

1. **首次点击未核对设备弹出 4 位核对码（不弹选文件）**：
   - Rust Core (`derive_tofu_pin`) 与 Dart `LanP2pEngine.computePinDigits` 统一对称核对码算法并支持 `files: []` 纯核对码握手（`/v1/ipc/trust.request_pair`、`trust.confirm_local_pair`）。
   - Desktop 实测点击局域网未信任设备卡片 `iPhone 17 · 需核对码` 直接弹出 `desk-tofu-modal` 显示 4 位核对码（`4 7 8 7`），未触发文件选择器。
   - Flutter Widget 测试与真机模拟器验证点击未信任设备进入 `MobTofuSheetScreen` 且文件挑选器调用次数 `0`。
2. **选完文件先进入可增删的待发文件列表页面**：
   - Web、Desktop 均在选取文件后进入「待发送文件清单」(`web-staged-list` / `desk-staged-list`)，支持继续添加文件、逐条移除及多文件批量发送；Mobile 进入 `MobStagedFilesScreen`。
   - 浏览器实测一次选取 `draft_remove.txt`（`980 B`）与 `stream_payload.bin`（`10.00 MB`），移除前者后仅留 `stream_payload.bin` 点击「确认发送」成功发起传输。
5. **接收后自动进实时接收界面，返回不中断且挂起在顶部通知进度条**：
   - 放开 Axum `/ipc/webrtc.save_received` 与 `/ipc/transfer.offer` 默认 2MB Body 限制（`DefaultBodyLimit::disable()`），确保大文件分块直传后顺利写盘与写入 SQLite 历史。
   - Desktop 点击「接收」立即跳转 `desk-receive-screen` 显示 `70% · 7.00 MB / 10.00 MB · 14.1 MB/s`，传输中途点击「← 返回」返回主页后，顶部 `#d0f0dc` 通知条 `desk-top-receive-bar` 自动挂起实时进度并最终显示 `✓ 接收完成 · stream_payload.bin 100% · 13.8 MB/s`，`传输记录 (1)` 完整落库且零 HTTP / 控制台错误。
   - iOS 模拟器 `iPhone 17` (`app.whoosh.whooshMobile`) 已同步安装最新调试包验证运行。

## 5. v1.0 传输可靠性与工程化补全验收（2026-12-03）

1. **300s 断点续传 (`whoosh-core`)**：
   - `WhooshCoreNode` 接收端落盘时按 `offer_id + item_id` 持久化 SQLite `resume_checkpoints`，断线重启或重连时校验本地 `.whooshpart` 文件长度并重算前置 BLAKE3 哈希，在 `TransferDecisionPacket.resume_offsets` 回传偏移量，发送端跳过已传字节并清理完成后的 checkpoint；集成测试 `tcp_transfer_resumes_from_checkpoint_after_interruption` 验证 768 KB 中断续传完整一致。
2. **真实 mDNS 广播与发现 (`_whoosh._tcp.local.`)**：
   - `WhooshCoreNode` 启动 `mdns_sd::ServiceDaemon` 注册本机 `_whoosh._tcp.local.` 服务并监听 `ServiceResolved` 事件自动入表 `live_peers`，与 UDP 45888 双路并行发现；单测 `mdns_properties_roundtrip_builds_valid_beacon` 通过。
3. **Android 原生 Share Intent 接收与 CI 流水线**：
   - `AndroidManifest.xml` 与 `MainActivity.kt` 补齐 `ACTION_SEND` / `ACTION_SEND_MULTIPLE`、`onNewIntent` 热更新及 `EXTRA_TEXT` 暂存，声明网络/多播/前台服务/悬浮窗权限。
   - 新增 `.github/workflows/ci.yml`（覆盖 `cargo test --workspace`、`apps/web`、`apps/desktop`、`flutter analyze && flutter test`），YAML 校验通过；`cargo test --workspace` `16 / 16`、`flutter analyze` 零问题、`flutter test` `3 / 3` 通过。

## 6. 局域网分块 AEAD 加密、KVM UDP 中继与 ADB USB 隧道验收（2026-12-03）

1. **局域网分块 ChaCha20-Poly1305 AEAD 加密传输 (`whoosh-protocol` + `whoosh-core`)**：
   - 新增 `derive_transfer_aead_key`、`seal_chunk_payload`、`open_chunk_payload`，通过 `TransferOfferHeader.cipher_suite` 与 `TransferDecisionPacket`（`cipher_suite` + `receiver_fingerprint`）自动协商 `chacha20-poly1305-v1`，对未携带 `cipher_suite` 的旧端保持明文向后兼容；新增 `chunk_aead_roundtrip_and_tamper_rejection` 验证密文防篡改。
2. **KVM 跨机 UDP 事件中继 (`whoosh-kvm`)**：
   - 新增 `KvmInputSink`、`RecordingInputSink`、`OsInputSink`、`KvmRelayServer` 与 `KvmRelayClient`，基于 UDP 传输 13 字节 `KvmDatagram`（鼠标移动、滚轮、按键与 `0xFF` 紧急释放）；新增异步环回测试 `kvm_udp_relay_delivers_hid_datagrams_and_panic_release` 通过。
3. **ADB USB 物理隧道建连 (`whoosh-hwlink` + `whoosh-signaling`)**：
   - 新增 `open_adb_forward_tunnel`、`close_adb_forward_tunnel` 与 `build_adb_forward_args`，在 `/ipc/hw.open_usb_tunnel` 检测到真实 Android ADB 设备时自动调用 `adb -s <serial> forward tcp:53318 tcp:<core.tcp_port>`；新增单测 `adb_forward_args_and_missing_device_error` 通过，`cargo test --workspace` 全量 `19 / 19` 通过。

## 7. 移动端 AEAD 加密、断点续传、实时扫码与 Android 悬浮服务验收（2026-12-03）

1. **纯 Dart `WhooshCrypto` + `LanP2pEngine` 分块 AEAD 与 300s 续传**：
   - 新增 `apps/mobile/lib/services/whoosh_crypto.dart`（SHA-256 / HKDF-SHA256 / RFC 8439 ChaCha20-Poly1305），并在 `LanP2pEngine` 接入 `chacha20-poly1305-v1` 分块加密协商与 300s `.whooshpart` 断点续传；新增 `whoosh_crypto_test.dart`，`flutter test` 全量 `6 / 6` 通过。
2. **iOS 原生实时摄像头扫码与手电筒 (`AppDelegate.swift` + `Info.plist`)**：
   - 新增 `QrCameraScannerViewController`（`AVCaptureSession` + `AVCaptureMetadataOutput` `.qr` 实时扫描）、`setDeviceTorch` 及 `NSCameraUsageDescription` 权限声明，并在 `MobQrScanScreen` 增加「打开摄像头实时扫码」入口。
3. **Android 前台保活服务与顶部悬浮投送岛 (`WhooshRelayService.kt` + `MainActivity.kt`)**：
   - 新增 `WhooshRelayService`（低优先级持久化前台通知）与 `WindowManager` 顶部胶囊悬浮岛控制，支持 `SYSTEM_ALERT_WINDOW` 权限检查与引导跳转。

## 8. OS 级 HID 注入、`usbmuxd` 探测与 macOS / Windows 桌面构建打包（2026-12-03）

1. **OS 级 KVM HID 事件注入 (`whoosh-kvm`)**：
   - `OsInputSink` 接入 macOS `CoreGraphics`（`CGEventCreateMouseEvent` / `CGEventCreateScrollWheelEvent` / `CGEventCreateKeyboardEvent` / `CGEventPost`）与 Windows `user32::SendInput` 原生事件注入；新增 `os_input_sink_tracks_applied_and_panic_counts` 单测通过。
2. **`usbmuxd` 协议探测 (`whoosh-hwlink`)**：
   - 新增 `build_usbmuxd_list_devices_packet` 与 `query_usbmuxd_devices`（直连 `/var/run/usbmuxd` 发送 v1 Plist `ListDevices` 查询）；新增 `usbmuxd_list_devices_packet_format_is_valid` 单测通过，`cargo test --workspace` 全量 `21 / 21` 通过。
3. **macOS Release 打包与 Windows 构建配置**：
   - 升级 `apps/desktop/src-tauri/src/main.rs` 的 `resolve_dist_dir()` 自动识别 macOS `.app/Contents/Resources/dist` 与 Windows 同级 `dist/` 目录。
   - 新增 `scripts/build-macos.sh`、`scripts/build-windows.ps1` 与 `.github/workflows/release-desktop.yml`；实机执行 `bash scripts/build-macos.sh` 成功生成并签名 `dist/macos/whoosh!.app`。
