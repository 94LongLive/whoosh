# whoosh! - 后端开发计划 (`step-8-backend`)

> **上游基线**：[TECH-SPEC.md](TECH-SPEC.md) | [UI-DESIGN-MAP.md](UI-DESIGN-MAP.md) | `contracts/api-contract.json`
> **开发范式**：Rust Cargo Workspace + TDD（`whoosh-protocol` → `whoosh-core` → `whoosh-signaling`）+ `curl` 与 `api-debug.js` 契约全量验证
> **创建日期**：2026-11-30

---

## 1. 模块范围与架构切分

| Crate / App | 职责边界 | 核心能力与合规约束 |
| :--- | :--- | :--- |
| `crates/whoosh-protocol` | 零依赖（除 serde/blake3）跨端二进制帧与信令消息契约 | 17B 文件分块头（`0x01 + prefix + u32 item_id + u64 offset`）、13B KVM 数据报、`ApiResponse<T>` 统一信封、全套错误码枚举 `SIG_*/TRN_*/DSC_*/WEB_*/KVM_*/HW_*/DSK_*/MOB_*` |
| `crates/whoosh-core` | 多通道可插拔内核、TOFU 安全、SQLite 持久化、KVM 与硬件直连状态机 | `USB > LAN QUIC > WebRTC > BLE` 调度排序；`BLAKE3(tls_export \|\| pk_min \|\| pk_max) % 10000` 4 位核对码；`.whooshpart` 安全路径防穿越落盘；`rusqlite` 历史与信任持久化；KVM 屏幕不重叠校验 (`KVM_400`) |
| `apps/signaling` | `axum` 零知识 WebSocket 信令服务端 + 桌面端本地 IPC 伴随服务网桥 (`:8080`) | 纯内存 `DashMap` 房间（22 位 CSPRNG `room_id`、2 人锁房 `SIG_409`、32KB 帧上限 `SIG_413`、20次/分建房限流 `SIG_429`、300s 过期清理）；CORS 开放；提供全部 25 条 `api-contract.json` HTTP 端点 |

---

## 2. API 端点映射清单（覆盖 `contracts/api-contract.json` 25 条契约）

所有端点挂载在 `/v1` 前缀下，同时支持标准 JSON 请求体与空请求体（兼容 `api-debug.js` 零参数冒烟）：

1. `GET /v1/health` — 健康检查与纯内存活跃房间计数
2. `GET /v1/ws` — 零知识房间 WebSocket 信令通道
3. `POST /v1/room.create` — Web/Desktop 创建 128-bit 安全房间（20次/分 IP 限流）
4. `POST /v1/room/join` — 扫码或链接加入房间（满 2 人锁房返回 `SIG_409`）
5. `POST /v1/signal.relay` — HTTP 降级/ICE 诊断中继投递
6. `GET /v1/ipc/discovery.list_peers` — 获取局域网 mDNS/BLE 在线设备列表与 TOFU 信任状态
7. `GET /v1/ipc/cmd_get_transfer_history` — 桌面端实时传输流与近期记录
8. `GET /v1/ipc/history.list` — 移动端分组传输历史（今日/近 7 天）与信任统计
9. `GET /v1/ipc/hw.list_links` — BLE L2CAP 与 USB 有线物理链路列表
10. `POST /v1/ipc/hw.open_usb_tunnel` — 激活 `usbmuxd` / ADB / RNDIS 高速直连隧道
11. `POST /v1/ipc/kvm.display_layout` — 校验并保存 2D 多显示器相对坐标与剪贴板/防误触配置
12. `POST /v1/ipc/cmd_scan_or_join_room` — 桌面/移动出码或解析外部配对链接建连
13. `POST /v1/ipc/cmd_update_desktop_prefs` — 更新桌面显示名、默认保存目录与自启动偏好
14. `POST /v1/ipc/trust.revoke_peer` — 吊销已信任设备的永久公钥绑定
15. `POST /v1/ipc/cmd_respond_incoming_offer` — 桌面端 TOFU 接收/拒收及绑定永久信任响应
16. `POST /v1/ipc/transfer.offer` — 发起直传 Offer 并触发实时传输任务
17. `POST /v1/ipc/transfer.answer` — 移动端 TOFU 核对码接收确认/拒收
18. `POST /v1/ipc/mobile/floating_island.configure` — Android 悬浮岛灵敏度与热区配置
19. `POST /v1/ipc/mobile/clipboard.send_current` — 移动端一键发送当前剪贴板内容
20. `POST /v1/ipc/mobile/live_activity.upsert` — iOS 灵动岛 ActivityKit 状态同步
21. `POST /v1/ipc/mobile/share_extension.stream_handoff` — iOS Share Extension 流式移交主端
22. `PUT /v1/local/whoosh.web.net_config.v1` — 保存网页端自定义 STUN/TURN 与信令地址配置
23. `GET /v1/__whoosh_stream/status` — 查询 Service Worker ReadableStream 落盘流状态

---

## 3. TDD 与验收标准

1. **单元测试**：`whoosh-protocol`（二进制编解码、错误码映射）+ `whoosh-core`（TOFU PIN 对称性、路径防穿越、文件重命名、KVM 几何不重叠、SQLite CRUD 事务）全部通过。
2. **集成测试**：`apps/signaling` 测试 ROOM 限流 `429`、满 2 人锁房 `409`、>32KB 信令拒收 `413` 与全部 REST/IPC 端点 `200 OK`。
3. **`curl` 与 `api-debug.js` 联调**：本地 `:8080` 常驻验证 18 个 HTML 原型页面绑定无报错、写入操作真实持久落盘、`SIG_*` 业务错误码可控触发。
