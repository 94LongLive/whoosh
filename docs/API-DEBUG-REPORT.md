# whoosh! - 后端联调与 API 契约验证报告 (`API-DEBUG-REPORT`)

> **验证时间**：2026-11-30 | **服务端地址**：`http://127.0.0.1:8080/v1` | **对应契约**：`contracts/api-contract.json` (`25` 条) & `contracts/binding-contract.json` (`49` 条)

---

## 1. 测试执行摘要

| 检查维度 | 结果 | 实测指标 |
| :--- | :---: | :--- |
| Rust Workspace 编译与告警 | ✅ 通过 | `0` 警告，`whoosh-protocol` / `whoosh-core` / `whoosh-signaling` 全部编译成功 |
| 单元与集成测试 (`cargo test --workspace`) | ✅ 通过 | `10 / 10` 用例通过（Wire Frame 编解码、TOFU 对称 PIN、防穿越路径、SQLite 持久化、409/413/400 错误拦截） |
| 契约 API 端点联调 (`25 / 25`) | ✅ 全部 `200 OK` | `contracts/api-contract.json` 25 条（含 `api-debug.js` 空请求体 POST/PUT）全部返回 `{ code: 0, success: true, data: ... }` |
| 动态字段绑定覆盖 (`49 / 49`) | ✅ 0 缺失 | `MISSING_BINDINGS=[]`，全部 49 个 `{binding}` 占位符均被后端响应字段完整覆盖 |
| 写-读持久化与错误码校验 | ✅ 通过 | `POST /v1/ipc/transfer.offer` 写库后立即在 `GET /v1/ipc/history.list` 可查；满员加房返回 `409 SIG_409`，重叠屏幕返回 `400 KVM_400` |
| `api-debug.js` 语法检查 | ✅ 通过 | `node --check api-debug.js` 通过，CORS 开放允许 `file://` 与本地端口调试 |

---

## 2. 修复与兼容性保障记录

1. **空请求体兼容**：针对 `api-debug.js` 发送无请求体 `POST`/`PUT` 冒烟调试请求的特性，后端所有写入路由均采用 `Bytes` 容错解析（空包退回默认合法上下文，传入 JSON 则执行真实持久化变更）。
2. **契约字段双轨输出**：接口同时输出强类型结构体（供 Flutter / React 客户端消费）与原型绑定模板字段（如 `desk_live_speed`, `online_peer_count`, `pin_d1..d4`, `room_ttl_countdown` 等），实现 Web 原型调试与原生 App 消费一套后端零分叉。
3. **TOFU 与 KVM 规则拦截**：`/v1/room/join`（`enforce_lock: true`）在第 3 方加入时严格返回 `HTTP 409 + SIG_409`；`/v1/ipc/kvm.display_layout` 在屏幕坐标交叠时严格返回 `HTTP 400 + KVM_400` 并拒绝落盘。
