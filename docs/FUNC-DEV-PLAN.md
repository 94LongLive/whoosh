# whoosh! - 功能逻辑与联调开发计划 (`FUNC-DEV-PLAN`)

> **目标**：零 `MockData`、零 `TODO: step-10` 残留；100% 对接 `whoosh-signaling` 真实 HTTP + WebSocket 服务，完整通过 `verify-step9.sh`、`verify-step10.sh`、`verify-mock-cleanup.sh` 全部自动化检查，并在 iOS 模拟器真机实测。

---

## 1. 数据流与状态管理闭环

1. **Bootstrap 启动流**：`WhooshController.initialize()` 启动时并发请求 `GET /v1/ipc/discovery.list_peers`、`GET /v1/ipc/history.list`、`GET /v1/ipc/hw.list_links`，并挂载离线降级状态提示（网络不可达时展示友好 `PageUiState.networkError` 与重试按钮）。
2. **即时发送与流式进度闭环**：点击附近 3D 设备方卡、`+` 悬浮发送钮或剪贴板快捷投送 → 调用 `POST /v1/ipc/transfer.offer` 或 `POST /v1/ipc/mobile/clipboard.send_current` → 更新活跃传输队列 & 上滑实时流式传输条 `LiveTransferSheet`，并同步推送 `POST /v1/ipc/mobile/live_activity.upsert`。
3. **TOFU 安全核对与持久化信任**：接收陌生设备 Offer → 打开 `MobTofuSheet`（动态展示后端返回的 4 位 `BLAKE3` 核对码）→ 勾选“信任此设备”点接收 → 调用 `POST /v1/ipc/transfer.answer` 写入后端 SQLite 并刷新已信任设备状态。
4. **桌面右上方设置入口 (`CR-20261130-05`)**：`DeskHomeScreen`、`DeskQrConnectScreen`、`DeskKvmRelayScreen`、`DeskHwDirectScreen` 顶栏右上角统一配置 `openDeskSettings` 齿轮按钮；`DeskSettingsScreen` 隐藏底部 Dock，提供左上角 `goBack` 返回与信任吊销。
5. **原生系统能力通道 (`MethodChannel`)**：iOS `AppDelegate.swift` 与 Android `MainActivity.kt` 注册 `app.whoosh/mobile_relay`，响应 `configureFloatingIsland`、`upsertLiveActivity`、`handoffShareItems`。
