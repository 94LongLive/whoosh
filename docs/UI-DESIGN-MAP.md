# whoosh! - UI 设计到开发映射表 (UI Design Map)

> **版本**：v1.0（2026-11-30） | **视觉基准**：[MASTER.md](../design-system/whoosh/MASTER.md) (`Hi-Fi v2.0`) | **契约目录**：`contracts/*.json`

---

## 1. 文档索引

- 需求主文档：[PRD.md](PRD.md)（功能模块拆解 `M-001` ~ `M-008`）
- 技术规格文档：[TECH-SPEC.md](TECH-SPEC.md)（API 约定、Wire 协议、Monorepo 架构与安全策略）
- UI 设计清单：[UI-DESIGN-CHECKLIST.md](UI-DESIGN-CHECKLIST.md)（18 页面、28 动效 `A-001`~`A-028`、59 交互 `I-001`~`I-057`）
- 设计系统规范：[MASTER.md](../design-system/whoosh/MASTER.md)（矢车菊蓝×柔樱粉默认皮肤 / 暖橙奶油 / 深邃夜色三套令牌及 12 项 3D 图像资产）
- 共享组件库：[_shared-components.html](../ui-prototype/_shared-components.html)（唯一 CSS 变量、极简 SVG 图标库、双端 Tab Bar 与转场规范复制源）
- 全端浏览中心：[_preview-hub.html](../ui-prototype/_preview-hub.html)

---

## 2. 页面映射（共 18 个核心页面）

### 2.1 Web 端免安装工作台 (`M-001, M-002, M-004` | 画框 `1180×760`)

| 页面 ID | 页面名 | 原型文件 | 导航模式 | 动效 | 交互 | 多入口与开发注意事项 |
| :---: | :--- | :--- | :--- | :--- | :--- | :--- |
| P-WEB-01 | 扫码透传主工作台 | `web-index.html` | `tab-root;tabbar:hidden;navbar:title` | `A-001, A-002, A-003` | `I-001 ~ I-009` | 多入口：`host-qr`（展示二维码+TTL）/ `guest-join`（8s ICE 握手卡）；二维码需在锁房瞬间防窥模糊；仅 `#key` 本地保存不上传 |
| P-WEB-02 | 穿透超时与诊断引导弹窗 | `web-ice-diag.html` | `modal;tabbar:hidden;navbar:cancel+title+save` | `A-004, A-005` | `I-010 ~ I-012` | 严格在 8000ms ICE 超时触发弹出，不屏蔽同一 Wi-Fi / 热点切换及跳转 `P-WEB-04` 配自定义 TURN |
| P-WEB-03 | 流式传输任务队列抽屉 | `web-transfer-drawer.html` | `modal;tabbar:hidden;navbar:cancel+title+save` | `A-006, A-007` | `I-013 ~ I-016` | Chromium 用 `showSaveFilePicker` 直写磁盘；Safari/Firefox 走 Service Worker `ReadableStream`；进度每 `150ms` 节流 |
| P-WEB-04 | 网络与自定义服务器设置弹窗 | `web-net-settings.html` | `modal;tabbar:hidden;navbar:cancel+title+save` | `A-008` | `I-017 ~ I-019` | 实时校验 `wss://` / `stun:` / `turn:` 前缀并持久化到 `whoosh.web.net_config.v1` |

### 2.2 Desktop 桌面客户端 (`M-002, M-003, M-005, M-007, M-008` | 画框 `1120×740`)

| 页面 ID | 页面名 | 原型文件 | 导航模式 | 动效 | 交互 | 多入口与开发注意事项 |
| :---: | :--- | :--- | :--- | :--- | :--- | :--- |
| P-DESK-01 | 设备发现与快传主窗口 | `desk-home.html` | `tab-root;tabbar:visible;navbar:large-title` | `A-009 ~ A-011` | `I-020 ~ I-025` | 底部共享 4 Tab 悬浮凹槽胶囊导航坞（Tab 0）+ 右上角设置齿轮；非对称 58%/42% 画布；支持系统拖入直传及右键跳信任管理 |
| P-DESK-02 | 扫码跨网连接视图 | `desk-qr-connect.html` | `tab-root;tabbar:visible;navbar:title` | `A-012` | `I-026, I-027` | 悬浮导航坞（Tab 1）+ 右上角设置齿轮；多入口：`dock`（生成二维码）/ `url-trigger`（自动切接入链接分段并预填） |
| P-DESK-03 | TOFU 核对码与接收确认弹窗 | `desk-tofu-confirm.html` | `modal;tabbar:hidden;navbar:cancel+title+save` | `A-013` | `I-028, I-029` | 多入口：`native-offer`（显示信任复选框，默认不勾）/ `web-offer`（隐藏信任复选框） |
| P-DESK-04 | 信任设备管理与常规设置页 | `desk-settings.html` | `push;tabbar:hidden;navbar:back+title` | `A-014` | `I-030 ~ I-032` | Push 二级设置页（隐藏 Dock，带左上角返回钮）；多入口：`top-right-gear`（定位顶部）/ `context-menu`（聚焦高亮信任列表）；含端口/防火墙自检 |
| P-DESK-05 | 系统托盘菜单与悬浮投送窗 | `desk-tray-popover.html` | `modal;tabbar:hidden;navbar:cancel+title+save` | `A-015` | `I-033, I-034` | 点击或拖拽文件悬停托盘弹出；无主窗也能直发；退出前需校验活跃队列 |
| P-DESK-06 | 多显示器拓扑编排与键鼠接力 (v1.1) | `desk-kvm-relay.html` | `tab-root;tabbar:visible;navbar:title` | `A-016, A-017` | `I-035 ~ I-037` | 悬浮导航坞（Tab 2）；保存前校验屏幕矩形不重叠；提供 `Ctrl+Alt+Shift+Esc` 紧急拉回光标说明 |
| P-DESK-07 | 蓝牙与 USB 硬件直连状态 (v1.2) | `desk-hw-direct.html` | `tab-root;tabbar:visible;navbar:title` | `A-018` | `I-038, I-039` | 悬浮导航坞（Tab 3）；专为无外网环境设计，覆盖 BLE L2CAP 发现与 USB `usbmuxd` / ADB 隧道升级 |

### 2.3 Mobile 移动客户端 (`M-001, M-002, M-003, M-006` | 画框 `393×852`)

| 页面 ID | 页面名 | 原型文件 | 导航模式 | 动效 | 交互 | 多入口与开发注意事项 |
| :---: | :--- | :--- | :--- | :--- | :--- | :--- |
| P-MOB-01 | 移动发现与传输主页 | `mob-home.html` | `tab-root;tabbar:visible;navbar:large-title` | `A-019, A-020` | `I-040 ~ I-045` | 底部中心凹槽双 Tab Bar（Tab 0）；三叠层构图；选设备/文件后直接弹出底部实时流式进度浮条 |
| P-MOB-02 | 扫码连接相机页 | `mob-qr-scan.html` | `fullscreen;tabbar:hidden;navbar:hidden` | `A-021, A-022` | `I-046, I-046b` | Fullscreen 模板（状态栏与 Home 指示条为绝对定位装饰层）；含闪光灯与剪贴板一键粘贴加入 |
| P-MOB-03 | Android 顶部悬浮岛热区视图 | `mob-android-island.html` | `modal;tabbar:hidden;navbar:cancel+title+save` | `A-023, A-024` | `I-047, I-048` | `SYSTEM_ALERT_WINDOW` 权限仅在开启时按需引导，缺权限时静默不打扰 |
| P-MOB-04 | iOS 灵动岛 Live Activity 视图 | `mob-ios-island.html` | `modal;tabbar:hidden;navbar:cancel+title+save` | `A-025` | `I-049, I-049b` | 严格节流 Live Activity 更新频率 `<= 2 次/秒`；支持 `whoosh://action/*` 深链回主 App |
| P-MOB-05 | 系统级分享扩展直投面板 | `mob-share-sheet.html` | `modal;tabbar:hidden;navbar:cancel+title+save` | `A-026` | `I-050, I-051` | iOS Share Extension 严格遵守 `<= 120 MB` 内存峰值限制，大文件经 App Group 移交主端 |
| P-MOB-06 | 移动传输历史与信任设置页 | `mob-settings-history.html` | `tab-root;tabbar:visible;navbar:large-title` | `A-027` | `I-052 ~ I-055` | 底部双 Tab Bar（Tab 1）；多入口：`tab-root`（保留上次分段）/ `anchor`（自动切设置并高亮对应行） |
| P-MOB-07 | 移动 TOFU 核对码接收确认弹窗 | `mob-tofu-sheet.html` | `modal;tabbar:hidden;navbar:cancel+title+save` | `A-028` | `I-056, I-057` | 多入口：`lan-offer`（展示信任开关）/ `web-offer`（隐藏信任开关并标“网页临时会话”） |

---

## 3. 全局设计元素

- **颜色与三套皮肤**：默认 **Periwinkle & Sakura**（`#638CEB` / `#F7C8DA` / `#FFFFFF` / `#1E2438`），同步内置 **Tangerine & Cream**（`#F15A24` / `#FDF3D7`）与 **Night**（`#141B2E` / `#749BFF`）。
- **字体层级**：严格限定 `34 / 28 / 22 / 17 / 15 / 13 / 11` 七级字号（标题 `Plus Jakarta Sans`、正文 `Nunito Sans`、数值速率 `Outfit` 强制 `tabular-nums`）。
- **图像资产规范 (`design-system/whoosh/assets/` → `ui-prototype/assets/`)**：共 **12 张** 3D/折纸/二维码 PNG 资产，严格遵守 Image-First 准则，仅将 19 枚 20-24px 系统线框图标纳入 `_shared-components.html` `[ICONS]`。

---

## 4. 动效与页面/Tab 转场参考

- **Tab 切换双重动画（Mobile 2-Tab & Desktop 5-Tab 悬浮导航坞）**：
  - 跨文件导航由 `@view-transition { navigation: auto; }` + `.tab-active-pill`（`240ms cubic-bezier(0.34, 1.35, 0.64, 1)` 水平弹性滑移）+ `tab-icon-pop`（`280ms`）+ `.device-content` 随 Tab 方向水平滑出/滑入淡入（`170ms` 出场 + `280ms` 入场）共同组成。
- **Push / Modal / Sheet 转场**：
  - Push/Fullscreen（如扫码相机页）采用 `scale(0.97)` 与 `translateY(36px→0)` 缩放淡入；Modal/Bottom Sheet 弹窗采用 `translateY(100%→0)` 上滑阻尼与 `scale(0.93→1.0)` 弹性弹出。
- **无障碍减动效**：所有文件均含 `@media (prefers-reduced-motion: reduce)` 强制降级。

---

## 5. 完成状态

- `_shared-components.html`：✅ 已完成
- 全部 **18 个 HTML 原型**：✅ 已生成并通过 8 项自动化质检（`node --check`、固定 `.device-frame` 高度、标准字号、共享 SVG 一致性、页面六态、接口八态、多入口属性、零调试噪音）
- `contracts/*.json`：✅ 已通过 `extract-contracts.js` 自动提取完成
- **下一步**：进入 **`step-8-backend`**（基于 `docs/TECH-SPEC.md` 实施 Rust 信令服务与本地核心接口，并在 HTML 原型上跑通真实数据联调）
