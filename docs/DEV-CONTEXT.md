# whoosh! - 前后端联调上下文 (`DEV-CONTEXT`)

> **版本**：v1.0（2026-11-30） | **适用阶段**：`step-8-backend` → `step-9-ui-build` → `step-10-functionality`

---

## 1. 服务基础信息与环境约定

| 环境 | API Base URL | WebSocket 信令地址 | 说明 |
| :--- | :--- | :--- | :--- |
| 本地开发 / Mac iOS 模拟器 / Flutter Test | `http://127.0.0.1:8080/v1` | `ws://127.0.0.1:8080/v1/ws` | `whoosh-signaling` 默认监听 `127.0.0.1:8080` |
| Android 模拟器 | `http://10.0.2.2:8080/v1` | `ws://10.0.2.2:8080/v1/ws` | Android AVD 环回映射宿主机 `127.0.0.1:8080` |
| 真机局域网调试 | `http://<LAN-IP>:8080/v1` | `ws://<LAN-IP>:8080/v1/ws` | 设置 `WHOOSH_BIND_ADDR=0.0.0.0:8080` |

## 2. 认证与零知识安全规则

- **无中心化账号/JWT**：遵循 `BR-101 ~ BR-105`，所有信令建房均无需登录。
- **房间密钥隔离**：E2EE 密钥仅保存在配对 URL 的 `#key=...` 片段中，服务端禁止在日志或数据库中记录任何 `#key`、文件内容或文件名。
- **TOFU 指纹与核对码**：原生设备首次建连通过 `BLAKE3(tls_export || pk_min || pk_max) % 10000` 生成 4 位核对码，勾选信任后才将设备指纹持久化至 `trusted_peers` 表。

## 3. 统一响应包格式 (`ApiResponse<T>`)

```json
{
  "code": 0,
  "success": true,
  "error_code": null,
  "message": "ok",
  "trace_id": "req_01hf...",
  "data": {}
}
```

错误时 HTTP 状态码（如 `400 / 404 / 409 / 413 / 429`）与 JSON 内 `error_code`（如 `"SIG_409"`, `"KVM_400"`, `"SIG_429"`）保持严格一致。

## 4. 关键状态机枚举

- **传输通道优先级**：`usb_direct > lan_quic > webrtc_p2p > ble_l2cap`
- **传输任务状态**：`pending | hashing | transferring | paused | completed | failed | rejected`
- **TOFU 信任状态**：`unverified | verified_session | trusted_permanent | revoked`

## 5. 开发约定

- 所有日期/时间戳统一采用 RFC3339 UTC 字符串或毫秒 Unix 时间戳（`i64`）。
- 速率与吞吐字段在桌面/移动端展示均带 `tabular-nums`，服务端同时返回精确数值 `speed_mbps: f64` 与格式化字符串 `desk_live_speed: "114.2 MB/s"`，兼容模板绑定与强类型客户端解析。

## 6. 后端实测记录（阶段二与全端真实化验收结果）

- **真实设备发现与 P2P 传输**：移除 SQLite 所有测试/种子数据；UDP `45888` 信标发现与 TCP `256 KB` 分块直传（`.whooshpart` 原子落盘 + `BLAKE3` 校验 + `300s` `resume_checkpoints`）全栈跑通。
- **零知识信号加密**：`whoosh-protocol`（Rust HKDF+ChaCha20Poly1305）与 `apps/web/src/crypto.ts`（WebCrypto HKDF+AES-GCM）均基于本地 `#key=` 实现信令 E2EE。
- **KVM 与硬件直连**：新增 `crates/whoosh-kvm`（真实显示器分辨率探测 + `KVM_400` 防重叠 + `120ms` 边缘防误触）与 `crates/whoosh-hwlink`（真实 `usbmuxd`/`ioreg`/`adb`/蓝牙状态探测）。
- **自动化验证**：`cargo test --workspace` **12 / 12** 通过，`flutter analyze` **0** 问题，`flutter test` **2 / 2** 通过，`verify-step10.sh` **180 / 180** 通过，`iPhone 17` Stage 1 空态与 Stage 2 实机发现 `MMac mini` 验收通过。详情见 [QA-REPORT.md](QA-REPORT.md)。
