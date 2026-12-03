# whoosh! - UI 构建开发计划 (`step-9-ui-build` + `step-10-functionality` 合并执行)

> **视觉基准**：[design-system/whoosh/MASTER.md](../design-system/whoosh/MASTER.md) (`Hi-Fi v2.0 + CR-20261130-05`) | [UI-DESIGN-MAP.md](UI-DESIGN-MAP.md) | `contracts/*.json`
> **目标应用**：`apps/mobile`（Flutter 跨平台移动端与自适应路由工作台） + `apps/web`（React + Vite + TypeScript 免安装扫码透传单页工作台）

---

## 1. 技术栈与项目结构 (`apps/mobile`)

- **Flutter SDK** + **Material 3**（关闭默认 `BottomNavigationBar` 溢出高度问题，严格采用 `FLUTTER-PATTERNS.md` 自定义 `Stack` + `Positioned` 中心凹槽双 TabBar 与底部 `SafeArea` 避让）
- **纯 Dart 轻量网络层**（`dart:io` `HttpClient` + `WebSocket`，无需重量级第三方 Pod 插件，确保 iOS 26.3 / Android 双端 0 依赖冲突）
- **12 张高保真 3D / 折纸 / 二维码 PNG 视觉资产**：静态打包至 `apps/mobile/assets/images/*.png`，主控卡片、设备方卡、空态雷达、快递场景、TOFU 护盾 100% 复用设计系统成片
- **分层目录**：
  - `lib/theme/`：`app_colors.dart`（三套皮肤 `Periwinkle & Sakura` / `Tangerine & Cream` / `Night`）、`app_fonts.dart`（严格 `34/28/22/17/15/13/11` 7 级字体 + `tabularFigures`）、`app_spacing.dart`
  - `lib/models/`：`whoosh_models.dart`（强类型 Peer/Transfer/Prefs/KVM/HW 模型）
  - `lib/services/`：`whoosh_api_service.dart`（`WhooshService` 抽象接口 + `HttpWhooshService` 对接 `127.0.0.1:8080/v1` + `MethodChannel('app.whoosh/mobile_relay')` 原生桥）
  - `lib/viewmodels/`：`whoosh_controller.dart`（统一 `ChangeNotifier` 驱动 `PageUiState` 6 态与全端动作）
  - `lib/widgets/`：`animated_notched_tabbar.dart`、`cutout_peer_squircle.dart`、`live_transfer_sheet.dart`、`six_state_host.dart`
  - `lib/screens/`：`mob_home_screen.dart`、`mob_settings_history_screen.dart`、`mob_qr_scan_screen.dart`、`mob_tofu_sheet_screen.dart`、`mob_system_overlays.dart`（Android 悬浮岛 / iOS 灵动岛 / Share Sheet）、`adaptive_companion_screens.dart`（Desktop / Web 映射视图，含 Desktop 右上角设置与 Push 详情模式）
  - `lib/navigation/`：`app_router.dart`（覆盖 `navigation-contract.json` 全 18 个路由与滑动方向转场动画）

## 2. Web Portal (`apps/web`) 轻量单页工作台

- **Vite + React 19 + TypeScript**：零构建复杂度，还原 `web-index.html`、`web-ice-diag.html`、`web-transfer-drawer.html`、`web-net-settings.html` 与 `public/sw.js` Service Worker 流式落盘下载通道。
