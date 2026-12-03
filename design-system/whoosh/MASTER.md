# whoosh! Design System (High-Fidelity v2.0)

> **上游清单**：[UI-DESIGN-CHECKLIST.md](../../docs/UI-DESIGN-CHECKLIST.md)
> **视觉参考基准**：融合三组高保真 UI 设计图（三叠层负边距圆角咬合抽屉 + 反向内凹圆角底座 + 三联纯白跑道胶囊柱 + 右上角白边挖孔 3D 方卡 + 立体折纸光影主视觉 + 垂直贯穿流式时间轴插画）
> **版本**：v2.0 High-Fidelity（2026-11-30） | **协议兼容**：`Apache-2.0`（零硬边框、零 Emoji、零工程原型调试字样）

---

## External Design Search Record

### 1. 三组参考图高保真视觉基因融合分析

- **图 1（前序粉彩倾斜风）**：确立无硬边框纯色面块、柔和粉彩语义与高对比深色墨水原则。
- **图 2（活力柿橙 × 暖奶油高保真交互图）**：
  - **反向内凹底座 + 三联纯白跑道胶囊柱**：底部柿橙色块左上大圆角外凸、右上角平滑内凹，内部等距悬浮三枚纯白胶囊（文件数 `+`/`-` 步进柱、预计耗时柱、体积+深色圆形 `SEND` 主触发钮）；
  - **垂直流式时间轴 + 底部主题插画**：纯白内凹抽屉中用细线串联三段式节点与发光箭头实心圆，底部配合多色矢量投递场景插画，彻底消除空白卡片的单调感。
- **图 3（矢车菊蓝 × 柔樱粉三联高保真立体风）**：
  - **三叠层负边距圆角抽屉**：顶部 3D 立体摄影/折纸主视觉 → 中层主色统计胶囊垫横幅（`border-radius: 34px 34px 0 0; margin-top: -28px`）→ 底层纯白圆角内容列表，层次饱满立体；
  - **挖孔状态豆 3D 方卡（Cutout-Badge Squircle）**：`24px` 圆角柔和色块内嵌渐变压光立体设备/折纸模型，右上角压一颗带 `3px` 纯白描边外环的圆形状态豆；
  - **彩色分类胶囊签 + 58px 立体微缩图列表 + 折纸海报头**：建立真正商业级成品 App 的精致感。

### 2. `ui-ux-pro-max` 检索与校准摘要

- 已执行 7 次本地检索（`--design-system`, `--domain style/typography/color/ux`, `--stack html-tailwind/flutter`）；
- **高保真九维人工校准矩阵**：

| 维度 | `ui-ux-pro-max` 输出 | 高保真参考图分析 | 最终采用 | 理由 |
| :--- | :--- | :--- | :--- | :--- |
| **设计模式** | Hero + Features + CTA | 三叠层圆角抽屉 + 三联跑道操控柱 + 垂直时间轴 | **Hi-Fi Layered Organic UI** | 消除后台表格与扁平原型线条，建立商业成品级纵深层次 |
| **风格** | Claymorphism / Organic | 零硬描边、负边距大圆角咬合、反向内凹底座、3D 折纸光影 | **Borderless Hi-Fi Layered** | 彻底拒绝线框/拉伸扁平波浪与调试字样 |
| **主色系** | 天空蓝 / 深藏青 | 矢车菊蓝 `#638CEB` + 柔樱粉 `#F7C8DA`（及可选柿橙 `#F15A24` + 奶油 `#FDF3D7`） | **Periwinkle & Sakura（默认）+ Tangerine & Cream（切换）** | 高保真光影表现力极佳，同时保留暗夜深色模式 |
| **辅色/语义** | 薄荷 / 琥珀 / 珊瑚 | 薰衣草紫 `#C5D2FC`、樱粉 `#FBD2E0`、奶油黄 `#FCE68A`、冰薄荷 `#BCEEE3` | **全彩粉彩软垫 + 挖孔状态豆** | 用色块软垫替代廉价文字标签 |
| **字体配对** | `Plus Jakarta Sans` + `Nunito Sans` | 圆润现代几何体 + 高可读紧凑数字 | **`Plus Jakarta Sans` + `Nunito Sans` + `Outfit` (`tabular-nums`)** | 兼顾中文 `PingFang SC` 与数字节奏 |
| **图形质感** | SVG 禁止 Emoji | 多层渐变 3D 立体微缩图、折纸海报、精细投送插画 | **多层渐变矢量 3D 物件 + 精细场景插画** | 杜绝单薄空心 1px 大线框图标 |
| **动效时长** | 150-300ms 过渡 | 抽屉滑入、胶囊弹压、时间轴节点逐级点亮 | **150-300ms 弹簧阻尼 + `prefers-reduced-motion`** | 兼顾跟手与流畅 |
| **调用状态** | 成功调用 7 次 CLI 检索 | 3 组高保真参考图已完成深度校准 | **100% 参考图视觉优先融合** | — |
| **反模式** | 禁 Emoji、禁低对比、禁无进度 | 严禁原型调试编码(`P-DESK`)裸露、禁扁平灰条占位 | **强制高保真零原型感规则** | 确保每屏像真实上架应用 |

---

## Brand Principles

1. **Zero Prototype Artifacts（零原型感铁律）**：界面文案、卡片与状态栏必须像正式上架产品（如 `9:41`、真实文件名、友好设备名、自然状态描述）；严禁出现 `P-WEB-01`、`v1.1`、端口 `:53318` 等开发调试代号裸露在主视觉中。
2. **Triple-Stacked Depth（三叠层负边距咬合立体感）**：使用 `border-radius: 34px 34px 0 0` 与 `-26px ~ -28px` 负边距向上层层包裹，搭配柔和漫反射大阴影替代生硬 `1px` 边框。
3. **Sculpted 3D Micro-Graphics（立体光影微缩物件）**：设备卡、文件列表项与头部视觉区一律使用多色渐变矢量 3D 物件（立体设备、立体折纸、斜影罐装/文件夹造型）与场景插画。
4. **High-Contrast Editorial Ink（高对比深墨文字）**：粉彩与奶油色块之上始终搭配 `#1E2438`（矢车菊蓝主题）或 `#4E261E`（暖橙奶油主题）深色文字；主色横幅上配纯白文字与 `rgba(255,255,255,0.22)` 半透明磨砂图标垫。

---

## Color System

### 1. Theme A：Periwinkle & Sakura（矢车菊蓝 × 柔樱粉 — 默认高保真基准）

| Token | 色值 | 用途 | 对比度参考 |
| :--- | :--- | :--- | :---: |
| `--bg-stage-backdrop` | `#CDD9F8` | 展示画布柔和外围氛围底（配极细点阵装饰） | — |
| `--bg-canvas` | `#FFFFFF` | 底层抽屉与主内容纯白画布 | `15.4:1` (配 `--ink-primary`) |
| `--bg-soft-pill` | `#F3F5FA` | 无边框胶囊搜索框、浅灰辅助圆钮 | `13.8:1` |
| `--accent-primary` | `#638CEB` | 主色矢车菊蓝：中层叠压统计横幅、高亮时间轴节点、分类激活胶囊、CTA 按钮 | `4.6:1` (白字大/粗体) |
| `--accent-soft` | `#C5D2FC` | 薰衣草浅蓝：立体设备方卡软垫、折纸主色面 | `10.1:1` |
| `--pastel-sakura` | `#F7C8DA` | 柔樱粉：顶部海报背景面、移动设备软垫、折纸撞色面 | `10.4:1` |
| `--pastel-butter` | `#FCE68A` | 暖奶油黄：陌生待核对卡软垫、文件分类标签 | `12.6:1` |
| `--pastel-mint` | `#BCEEE3` | 冰薄荷绿：已信任设备与 BLAKE3 完成态 | `12.0:1` |
| `--ink-primary` | `#1E2438` | 主标题、设备名、文件大小 | — |
| `--ink-secondary` | `#6E7790` | 副标题、时间、速率次要说明 | `4.6:1` |

### 2. Theme B：Tangerine & Cream（活力柿橙 × 暖杏奶油 — 高对比暖调可选）

| Token | 色值 | 用途 |
| :--- | :--- | :--- |
| `--bg-stage-backdrop` | `#FFD45E` | 暖阳光黄展示氛围底 |
| `--bg-canvas` | `#FFFFFF` | 底部时间轴纯白抽屉 |
| `--bg-cream` | `#FDF3D7` | 暖杏奶油主色块背景（详情页上半屏） |
| `--bg-cream-banner` | `#FBF0B9` | 中层暖黄人物/设备信息条 |
| `--accent-primary` | `#F15A24` | 活力柿子橙：品牌头、反向内凹操控底座、活动时间轴箭头圆钮 |
| `--cta-espresso` | `#4E261E` | 深可可棕：圆形实心 `SEND` 主触发钮、主标题墨水 |
| `--ink-secondary` | `#8C6B62` | 暖棕副文本 |

### 3. Dark Mode（深邃夜色高保真适配）

| Token | 色值 | 说明 |
| :--- | :--- | :--- |
| `--bg-canvas` | `#121829` | 深海夜蓝纯面画布 |
| `--bg-soft-pill` | `#1C253D` | 暗调无框胶囊底 |
| `--accent-primary` | `#749BFF` | 提亮矢车菊蓝确保暗底高辨识度 |
| `--pastel-soft-cards` | `#232D4B` / `#3B2838` / `#3B3420` | 低饱和丝绒彩色软垫 |
| `--ink-primary` | `#F4F7FF` | 纯净冷白主字 |

---

## Typography

- **标题字体**：`"Plus Jakarta Sans", "PingFang SC", -apple-system, BlinkMacSystemFont, sans-serif`
- **正文字体**：`"Nunito Sans", "PingFang SC", -apple-system, BlinkMacSystemFont, sans-serif`
- **数字字体**：`"Outfit", "SF Mono", ui-monospace, monospace`（全数字强制 `tabular-nums`）
- **标准字号层级**：`34px`（大数值/主标） / `28px`（海报标题） / `22px`（页面大问候 `Hey, Studio`） / `17px`（区块标题） / `15px`（列表主名/按钮） / `13px`（副标题/描述） / `11px`（时间/胶囊标签）

---

## Spacing

严格基于 **4px 倍数网格**：`4 / 8 / 12 / 16 / 20 / 24 / 32 / 40 / 48px`。
- 三叠层抽屉水平内边距：移动端 `20px`，桌面端 `28px~32px`；
- 负边距重叠深度：`-24px` 至 `-28px`（为上层圆弧留足文字安全内边距 `padding-bottom: 40px`）。

---

## Radius

| 组件 | 圆角规范 | 说明 |
| :--- | :---: | :--- |
| 外部设备与窗体视口 | `38px` (移动) / `30px` (桌面) | 高保真圆润外框 |
| 叠层抽屉顶角 | `34px 34px 0 0` | 三叠层向上咬合 |
| 3D 方卡软垫 / 文件微缩底垫 | `22px` ~ `24px` | 无边框圆角正方形 |
| 反向内凹底座 | 左上 `42px`，右上精确正圆内凹 `42px` | 搭配 `radial-gradient` 内凹角标 |
| 三联跑道胶囊 & 分类胶囊签 | `9999px` | 饱满纯白跑道形状 |
| 核心长按钮 | `14px` ~ `9999px` | 随主题风格适配胶囊或圆角矩形 |

---

## Shadows

| Token | CSS 值 | 适用元素 |
| :--- | :--- | :--- |
| `--shadow-mockup` | `0 32px 64px -18px rgba(30, 36, 56, 0.22)` | 展示级高保真屏幕/桌面窗口外投影 |
| `--shadow-squircle` | `0 12px 24px -8px rgba(99, 140, 235, 0.22)` | 3D 设备方卡软垫与文件微缩垫 |
| `--shadow-pill-deck` | `0 10px 24px -6px rgba(30, 36, 56, 0.10)` | 三联纯白跑道胶囊悬浮投影 |
| `--shadow-timeline-node` | `0 8px 18px -4px rgba(241, 90, 36, 0.40)` | 活跃传输时间轴发光箭头圆钮 |

---

## Component Specs

> **Image-First & Minimal-SVG Policy（图像优先与极简 SVG 准则）**：
> - **禁用手写复杂 SVG 插画**：严禁使用手写多边形/渐变 SVG 拼凑 3D 设备模型、折纸海报、人物头像或场景插画；所有主视觉、设备方卡、媒体缩略图与底图插画必须引用 `design-system/whoosh/assets/` 下的高保真渲染 PNG 资产（或 WebP 内联资产）。
> - **极简控制图标**：基础方向箭头（`←` / `→`）、加减步进（`+` / `−`）、更多（`•••`）、信号柱与电池图标优先使用纯 CSS 几何或高颜值排版符号；仅在必须使用标准系统功能矢量时允许极简 `16px / 20px / 24px / 28px / 32px` 单色图标。严禁使用 Emoji。

### 已归档高保真视觉资产清单（`design-system/whoosh/assets/`）

| 文件名 | 尺寸 | 采样边缘底色 | 用途 |
| :--- | :---: | :---: | :--- |
| `hero-origami-glide.png` | `800×480` | `#ABB7DE` | 桌面横幅 & 网页斜向撞色折纸海报主图 |
| `hero-floating-capsules.png` | `560×380` | `#F2BBD3` | 移动端相册原图、分享扩展与实时传输抽屉 3D 静物配图 |
| `peer-macbook-3d.png` | `280×280` | `#C8D6FC` | 3D 挖孔方卡：Studio Mac 设备渲染图 |
| `peer-iphone-3d.png` | `280×280` | `#F6BFD3` | 3D 挖孔方卡：iPhone 16 设备渲染图 |
| `peer-pc-3d.png` | `280×280` | `#F5DE83` | 3D 挖孔方卡：Win11 工作站设备渲染图 |
| `scene-paper-delivery.png` | `560×320` | `#FFFFFF` | 时间轴与流式传输队列底部纯白零接缝纸飞机投递插画 |
| `icon-clipboard-3d.png` | `280×280` | `#C7D4FC` | 移动首页“一键发送剪贴板” 3D 立体微缩图 |
| `scene-radar-empty-3d.png` | `480×320` | `#F7F7F9` | 移动端/桌面端空设备雷达扫描待机 3D 折纸插画 |
| `icon-shield-tofu-3d.png` | `280×280` | `#CAF0E5` | TOFU 安全核对码确认弹窗（P-DESK-03 / P-MOB-07）3D 护盾渲染图 |
| `scene-kvm-monitors-3d.png` | `480×300` | `#E4E8FC` | 桌面跨屏键鼠接力编排页（P-DESK-06）3D 双屏拓扑插画 |
| `scene-usb-ble-3d.png` | `480×300` | `#E7E8F7` | 蓝牙与 USB 硬件直连状态页（P-DESK-07）3D 线缆与信标插画 |
| `qr-whoosh-styled.png` | `360×360` | `#FFFFFF` | Web 扫码工作台与桌面扫码连接圆点风高精度二维码 PNG |

1. **三叠层圆角咬合抽屉（Triple-Stacked Overlapping Sheets）**：
   - 上层：`3D 折纸/静物视觉图` 或 `品牌色顶栏`（底部 `pb-10`）；
   - 中层：`border-radius: 34px 34px 0 0; margin-top: -28px; pb-11`，内部放双列毛玻璃圆角图标垫（`40×40px, rgba(255,255,255,0.24), radius: 14px`）+ 白字粗体速率/数量统计；
   - 下层：`border-radius: 34px 34px 0 0; margin-top: -26px; background: var(--bg-canvas)` 承载分类胶囊签、文件列表或时间轴。
2. **底部实时流式传输条 / 进度抽屉（Live Streaming Progress Sheet）**：
   - 点选附近设备或调用原生相册/文件选择器选定文件后直接上滑浮现（取消无意义的 `+1/-1` 文件数量步进柱），展示真实选中文件摘要（文件名与体积）、实时吞吐速率（`MB/s · 256 KB 分块流写盘`）、微光扫描进度条、暂停/取消钮及 `BLAKE3` 校验完成反馈。
3. **双层防裁切挖孔状态豆 3D 设备方卡（Anti-Clipped Cutout-Badge 3D Squircle）**：
   - **DOM 硬性结构（防止圆点被圆角削掉一半）**：外层 `div` 设 `relative`（**严禁设 `overflow-hidden`**）用于定位右上角完整 `14×14px` 状态豆（`box-shadow: 0 0 0 3px var(--bg-canvas)`）；内层子 `div` 设 `rounded-[22px] overflow-hidden` 专门裁切 `<img>` 圆角，且容器底色匹配图片采样边缘 Hex。
4. **垂直流式传输时间轴 + 纯白融合场景插画（Vertical Timeline + Seamless Artwork）**：
   - `1.5px` 竖线穿起 3 个阶段点：已完成小实点、进行中 `38px` 主色发光右箭头实心圆、待完成浅灰点；底部压纯白背景 `scene-paper-delivery.png` 纸飞机投递插画。
5. **高保真折纸光影海报头（Paper-Folding Graphical Hero）**：
   - 直接以 `hero-origami-glide.png` 作为斜向蓝粉折纸背景主视觉，左侧负空间叠放纯白大号排版标题。

---

## Interaction Specs

> 完整覆盖 `docs/UI-DESIGN-CHECKLIST.md` 全部 **59 条** 交互 ID（`I-001` ~ `I-057`, 含 `I-046b`, `I-049b`）。
> *注：本开源产品无商业付费引导，`Step 4.1b Hook 页 Widget 推导` 不涉及。*

### 通用交互样式

| 交互类型 | CSS 属性 | 值 | 说明 |
| :--- | :--- | :--- | :--- |
| 胶囊/按钮按压 | `transform` | `scale(0.96)` | 120ms `ease-out` 弹性按压 |
| 3D 方卡悬停 | `transform` / `box-shadow` | `translateY(-4px)` / 投影深化 | 拖拽悬停时放大 `1.04` 并显虚线框 |
| 叠层抽屉上拉 | `transform` | `translateY(0)` | 280ms `cubic-bezier(0.22,1,0.36,1)` |
| 胶囊输入聚焦 | `box-shadow` | `0 0 0 3px rgba(99,140,235,0.28)` | 柔光聚焦环 |
| 开关切换 | `transition` | `all 200ms ease-in-out` | 滑块平顺过渡 |

### 逐条交互实现参数

| 交互 ID | 元素选择器示意 | CSS 动画 / 样式反馈 | JS 行为 | 状态管理 |
| :---: | :--- | :--- | :--- | :--- |
| I-001 | `.web-copy-link-btn` | `:active { transform: scale(0.96); transition: 120ms }` | `copyPairingUrl()` 写入剪贴板，切成功图标 2s | `boolean: isLinkCopied` |
| I-002 | `.web-refresh-qr-btn` | `svg { transition: transform 300ms ease }` + `.qr-card` 渐显 | `refreshRoom()` 销毁旧房调 `API-SIG-003` 重建 | `string: roomId`, `number: ttlSec` |
| I-003 | `.web-settings-trigger` | `:hover svg { transform: rotate(45deg); transition: 150ms }` | `openModal('P-WEB-04')` 打开叠层网络设置窗 | `boolean: isNetModalOpen` |
| I-004 | `.theme-lang-toggle` | `transition: background-color 220ms, color 220ms` | 切换高保真皮肤（矢车菊/暖橙/深色）与语言 | `enum: theme`, `enum: locale` |
| I-005 | `.web-dropzone-area` | `.drag-active { transform: scale(1.02); background: var(--accent-soft) }` | `onDrop` 解析文件目录树调用 `API-TRN-001` 发送 | `boolean: isDraggingOver` |
| I-006 | `.web-pick-files-btn` | `:active { transform: scale(0.96); transition: 120ms }` | 触发文件选择器并展开叠层任务抽屉 `P-WEB-03` | `TransferItem[]: queue` |
| I-007 | `.web-clip-send-bar` | 气泡 `@keyframes slideUpFade { from{opacity:0;transform:translateY(8px)} } 180ms` | 捕获文本或 `paste` 截图经 DataChannel 发出 | `string: draftText` |
| I-008 | `.web-queue-pill` | `:hover { transform: translateY(-2px); transition: 150ms }` | 滑出高保真任务队列抽屉 `P-WEB-03` | `boolean: isDrawerOpen` |
| I-009 | `.web-disconnect-btn` | 叠层切换 `opacity 0→1 250ms` | 关闭 `RTCPeerConnection` 重置回折纸扫码页 | `enum: webSessionState` |
| I-010 | `.ice-retry-btn` | 内联 SVG 旋转器 `@keyframes spin` | 关闭 `P-WEB-02` 重启 8000ms ICE 收集 | `number: iceCountdownMs` |
| I-011 | `.ice-config-turn-btn` | 弹窗交叉 `scale(0.94→1) 220ms` | 关闭 `P-WEB-02` 打开 `P-WEB-04` 并聚焦 TURN | `string: activeFocusField` |
| I-012 | `.ice-modal-close` | `scale(1→0.94); opacity:0 180ms` | 销毁超时会话并重置 `P-WEB-01` 新二维码 | `boolean: isDiagOpen` |
| I-013 | `.drawer-accept-save-btn` | 时间轴发光节点脉冲 + 流光条 `1200ms` | 手势触发 `showSaveFilePicker` / `API-WEB-001` | `enum: writerMode` |
| I-014 | `.drawer-reject-btn` | 卡片 `opacity: 0.6; transition: 180ms` | 发送 `transfer.answer(reject)` 标记拒绝 | `enum: taskStatus` |
| I-015 | `.drawer-cancel-task-btn` | 时间轴节点转珊瑚红 `150ms` | 乐观标记取消并发送 `transfer.control(cancel)` | `enum: taskStatus` |
| I-016 | `.drawer-footer-actions` | 行淡出 `opacity:0 240ms`，抽屉滑出 | 复制收到文本、清理已完成项或收起抽屉 | `TransferItem[]: history` |
| I-017 | `.net-modal-input` | `:focus-visible { box-shadow: 0 0 0 3px rgba(99,140,235,0.3) }` | 实时正则校验 `wss://` / `turn:` 前缀合法性 | `Record<string, string>: formErrors` |
| I-018 | `.net-save-reset-btn` | `:active { transform: scale(0.96) }` + Toast 淡入 | 写入 `API-WEB-003` 并重连信令 | `NetConfig: webNetConfig` |
| I-019 | `.net-modal-cancel` | 遮罩 `opacity:0 180ms` | 丢弃未保存表单状态关闭弹窗 | `boolean: isNetModalOpen` |
| I-020 | `.desk-pill-nav-item` | 激活项主色胶囊填充 + 白字高亮 `180ms` | 切换桌面四大根视图并保留右侧三联胶囊控制座 | `enum: activeDeskTab` |
| I-021 | `.desk-squircle-card` | `:active { transform: scale(0.97) 120ms }` | 选定接收设备并高亮右侧 `SEND` 胶囊柱 | `string: selectedPeerFp` |
| I-022 | `.desk-squircle-card` | `.drop-hover { transform: translateY(-4px) scale(1.04) }` | Tauri `onFileDrop` 捕获路径立即发往目标设备 | `string[]: pendingDropPaths` |
| I-023 | `.desk-squircle-card` | 右上角状态豆脉冲提示 + 右键菜单淡入 `150ms` | 悬停显现快捷钮，右键触发管理信任跳 `P-DESK-04` | `string: contextMenuPeerFp` |
| I-024 | `.desk-topbar-controls` | 刷新图标旋转 `360deg`；DND 胶囊切暗色图标 | 2s 节流重扫 mDNS / 切换 DND / 展开历史 | `boolean: dndEnabled` |
| I-025 | `.desk-file-media-row` | 行微抬升 `translateY(-2px) 150ms` | 调用 `API-DSK-005` 定位文件夹，或控制传输 | `HistoryRecord[]: items` |
| I-026 | `.desk-qr-segmented` | 纯白分段滑块 `transform: translateX(...) 220ms` | 切换 `generate_qr` 与 `join_url` 双模式 | `enum: qrTabMode` |
| I-027 | `.desk-qr-connect-btn` | 输入框聚焦光环；按钮内联微 Spinner | 校验链接 `#key` 后调用 `API-DSK-003` 建连 | `string: externalPairingUrl` |
| I-028 | `.tofu-trust-toggle` | 开关滑块 `200ms` 滑动变色 | 切换是否持久化对端 `Ed25519` 指纹（默认 `false`） | `boolean: trustThisPeer` |
| I-029 | `.tofu-decision-btns` | 叠层弹窗 `scale(1→0.95); opacity:0 180ms` | 调用 `API-DSK-002` 发送接收决策或换目录 | `string: activeOfferId` |
| I-030 | `.settings-trusted-row` | 吊销行 `height→0; opacity→0; transition: 240ms` | 编辑备注、切换免确认开关，或二次确认吊销 | `TrustedPeer[]: peers` |
| I-031 | `.settings-general-form` | “已保存”冰薄荷小徽章淡入淡出 `1.5s` | 选目录、改名、切换开机自启调 `API-DSK-004` | `DesktopPrefs: prefs` |
| I-032 | `.settings-fw-check-btn` | 检测旋转 `600ms` 后展开彩色诊断条 | 探测 `53318` / `5353` 端口绑定并渲染引导 | `FirewallDiag: diagResult` |
| I-033 | `.tray-device-pill` | 悬停软垫底色加深 `120ms` | 托盘菜单点击或拖入文件直发对端，不弹主窗 | `PeerSummary[]: recentPeers` |
| I-034 | `.tray-system-actions` | 按钮微按压 `scale(0.96)` | 唤醒 `P-DESK-01`、切 DND、开目录或二次确认退出 | `DesktopDaemonState` |
| I-035 | `.kvm-master-switch` | 滑块 `200ms`，屏幕边缘连线点亮主色 | 启停本地输入 Hook / Portal 会话与剪贴板同步 | `boolean: kvmEnabled` |
| I-036 | `.kvm-screen-block` | 拖动时软垫投影加深，贴边瞬间磁吸 `150ms` | 校验无几何重叠后广播 `API-KVM-001` 更新拓扑 | `ScreenNode[]: layoutNodes` |
| I-037 | `.kvm-toolbar-controls` | 识别时目标块主色脉冲 `1500ms` | 闪烁识别物理屏、修改阈值滑块与键映射 | `number: edgeDwellMs` |
| I-038 | `.hw-link-toggles` | 探测状态豆柔和呼吸 `1400ms` | 调 `API-HW-003` 启停 BLE 广播及 USB 优先升级 | `boolean: bleAdvertising` |
| I-039 | `.hw-action-btns` | 刷新图标旋转 `500ms`，硬件状态卡刷新 | 调 `API-HW-001` / `API-HW-002` 重扫驱动与激活隧道 | `HardwareLink[]: links` |
| I-040 | `.mob-dock-tab` | 图标微弹跳 `0.9→1.05→1.0 180ms` | 切换移动端核心视图（发现/列表/进度时间轴） | `enum: activeMobTab` |
| I-041 | `.mob-qr-entry-btn` | 按钮 `scale(0.95)`，相机页向上推入 `250ms` | 全屏打开 `P-MOB-02` | `boolean: isScannerOpen` |
| I-042 | `.mob-clipboard-hero-btn` | `scale(0.96→1)` + Haptic + 发送飞出动效 | 主动读剪贴板调 `API-MOB-004` 直投默认目标 | `string: defaultTargetFp` |
| I-043 | `.mob-media-file-btns` | 列表卡片按压 `scale(0.96)`，底部流式传输条 `translateY(100%→0) 280ms` 上滑 | 直接唤醒系统相册/文件管理器，选定文件后启动流式实时传输进度条 | `TransferTask[]: tasks` |
| I-044 | `.mob-peer-scroll` | 阻尼下拉拉伸 + 顶部雷达旋转回弹 `450ms` | 触发 mDNS 强制重新探测周边设备 | `boolean: isRefreshing` |
| I-045 | `.mob-squircle-card` | 点击 `scale(0.96)`；长按 Haptic + 投影放大 | 点击切换选中设备；长按弹菜单设默认或管理信任 | `string: longPressedFp` |
| I-046 | `.mob-scanner-top-bar` | 悬浮圆钮 `scale(0.95)`；取景框聚拢变冰薄荷 `200ms` | 返回上一页，或切换相机闪光灯补光 | `boolean: isTorchOn` |
| I-046b | `.mob-scanner-paste-btn` | `scale(0.96) 120ms` | 主动读剪贴板 whoosh! 链接并解析 `#key` 直连网页 | `string: pastedRoomUrl` |
| I-047 | `.android-island-dropzone` | 胶囊水滴弹性展开 `280ms`，绿勾填充 | 监听 `ACTION_DROP` 获取 URI 并直发默认电脑 | `enum: MobileRelayIndicator` |
| I-048 | `.android-island-pill` | 展开浮板 `250ms`；长按跟随手指位移 | 点击弹出快捷板；长按拖动避让顶部位置 | `Point: islandOffset` |
| I-049 | `.ios-live-activity` | 弹簧插值形变 `210→266px, radius 9999→24px 350ms` | 长按/点击灵动岛展开目标电脑、速率与进度大卡片 | `boolean: isIslandExpanded` |
| I-049b | `.ios-la-quick-actions` | 按钮轻按高亮 `120ms` | 通过 `whoosh://action/send-clipboard` 唤起主端 | `string: deepLinkAction` |
| I-050 | `.share-sheet-device-row` | 行背景亮起软垫色 + 右侧进度圆环填充 | Share Extension 调 `API-MOB-003` 流式发出后收起 | `enum: shareTaskState` |
| I-051 | `.share-sheet-footer-btns` | 半屏面板向下平滑退出 `translateY(100%) 220ms` | 取消返回第三方 App，或经 App Group 移交大任务 | `boolean: handedOffToMain` |
| I-052 | `.mob-sub-segmented` | 分类胶囊切换高亮 + 定位行脉冲 `320ms` | 切换分类过滤 (`all`/`media`/`folders`) 或清空历史 | `enum: mobSettingsSubTab` |
| I-053 | `.mob-history-media-row` | 左滑露底无框珊瑚粉“删除”块，带回弹 | 点击系统预览已收文件；左滑移除历史记录索引 | `HistoryRecord[]: mobHistory` |
| I-054 | `.mob-island-pref-switches` | 开关滑块 `200ms` + 缺权限标奶油黄引导条 | 调 `API-MOB-001`/`002` 配置双岛及设默认目标 | `MobilePrefs: mobPrefs` |
| I-055 | `.mob-trusted-swipe-row` | 左滑露底珊瑚粉“取消信任”，行折叠 `240ms` | 吊销该信任设备 `Ed25519` 指纹 | `TrustedPeer[]: mobTrusted` |
| I-056 | `.mob-tofu-trust-switch` | 开关滑块平滑过渡 `200ms` | 切换是否持久化信任（跨网 Web 入口隐藏此行） | `boolean: mobTrustChecked` |
| I-057 | `.mob-tofu-actions` | Bottom Sheet 下滑退出 `220ms` + Haptic 震动 | 回复 `transfer.answer` 同意/拒绝并同步时间轴 | `boolean: isTofuSheetOpen` |

---

## Motion

- **基础曲线**：`cubic-bezier(0.22, 1, 0.36, 1)`，时长严格限定在 `150ms ~ 300ms`；
- **Tab 滑动胶囊与方向转场**：跨文件 View Transitions (`@view-transition { navigation: auto }`) + 滑动胶囊指示器 (`200ms cubic-bezier(0.34, 1.35, 0.64, 1)`) + 图标弹性微跳 (`tab-icon-pop`) + `.device-content` 随 Tab 索引方向水平滑入淡入 (`280ms`)；Push / Fullscreen 向上微弹入，Modal / Bottom Sheet 垂直上滑与缩放阻尼转场；
- **系统双岛形变**：`cubic-bezier(0.34, 1.4, 0.64, 1)`，时长 `280ms ~ 350ms`；
- **无障碍减动效**：全局 `@media (prefers-reduced-motion: reduce)` 强制禁用位移动画与循环脉冲。

---

## Page Patterns

1. **Mobile 移动端（Flutter + Kotlin + SwiftUI）**：
   - 采用三叠层负边距圆角咬合布局（`ClipRRect` + 负 `Transform.translate` / `Stack` 叠压）实现商业级高保真质感；
   - 点击设备或媒体/文件入口后直接上滑**实时流式传输条（Live Streaming Progress Sheet）**，配合垂直时间轴与快递场景插画；
   - 底部中心凹槽双 Tab 切换采用滑动高亮胶囊与水平方向转场动画。
2. **Desktop 桌面端（Tauri v2 + React）**：
   - 顶部紧凑高保真导航条（右上角统一收拢设置齿轮入口 `open-desk-settings`） + 左侧折纸立体横幅与 3D 挖孔状态豆方卡工作区 + 右侧垂直流式传输时间轴抽屉 + 底部悬浮凹槽 4 Tab 胶囊导航坞（快传 / 扫码 / `+` / 跨屏 / 直连）。`desk-settings.html` 作为 Push 详情页独立展开，含左上角返回按钮并隐藏 Dock。
3. **Web 网页端（React + Tailwind）**：
   - 参照高保真折纸立体海报构图，将二维码、#key 零知识状态与流式落盘进度自然融入叠层大圆角抽屉，零调试噪音。

<!-- CHANGE LOG -->
<!-- [2026-11-30] 变更：融合第 2/3 张高保真参考图升级至 Hi-Fi v2.0（三叠层负边距咬合抽屉、反向内凹底座、三联纯白跑道胶囊柱、挖孔 3D 方卡、垂直时间轴与折纸立体光影，全面消除原型感） | 影响：全设计系统文档 | 来源：CR-20261130-02 -->
<!-- [2026-11-30] 变更：落地 Image-First & Minimal-SVG Policy（生成并归档 6 张高保真渲染图至 design-system/whoosh/assets/），并修复挖孔圆点裁切、两段式反向内凹高度及皮肤对比度缺陷 | 影响：Component Specs、图片资产清单 | 来源：CR-20261130-03 -->
<!-- [2026-11-30] 变更：移除冗余“三胶囊数量步进发送台”，替换为实时流式传输进度抽屉；新增 Tab 滑动高亮胶囊与页面切换方向动画规范；补全 12 张 PNG 视觉资产（TOFU 护盾/KVM 双屏/USB-BLE/圆点二维码） | 影响：Component Specs、Motion、Page Patterns、I-043 | 来源：CR-20261130-04 -->
<!-- [2026-11-30] 变更：桌面端设置从底部 Dock 移出，改为各桌面根页面右上角圆形设置齿轮入口；desk-settings.html 改为带左上角返回键且隐藏 Dock 的 Push 设置页 | 影响：Page Patterns、Desktop Navigation | 来源：CR-20261130-05 -->
