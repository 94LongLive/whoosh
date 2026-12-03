# whoosh! - 免安装扫码透传网页 (whoosh! Web) 模块需求文档

> 所属主文档：[PRD.md](../PRD.md) | 模块编号：M-004 | 优先级：P0 | MVP：Y

---

## 1. 模块概述

### 1.1 需求描述
whoosh! Web 是本项目最具差异化的“零安装入口”：当用户面对未安装任何软件的临时电脑（同事电脑、会议室、公共机房）时，只需在浏览器打开网址，无需注册、无需插件，即刻生成携带防爆破 `Room ID` 与 `#key` 的二维码。手机扫码后通过 WebRTC `RTCDataChannel` 完成 P2P 直连，并针对不同浏览器内核实现差异化的**流式直写磁盘引擎**，解决传统 Web 传大文件导致浏览器内存崩溃（OOM）的行业痛点。

### 1.2 功能范围
- **包含**：开箱即用扫码配对工作台、浏览器差异化流式落盘（Chromium `File System Access API` + Safari/Firefox Service Worker `ReadableStream` + 旧浏览器 `>500 MB` 预警）、Store 无压缩 `.zip` 多文件流、拖拽与 `Ctrl/Cmd+V` 剪贴板互传、PWA 离线外壳、自定义信令与自定义 TURN 设置弹窗。
- **不包含**：局域网 mDNS 自动发现（受浏览器沙盒限制，不支持）、300s 磁盘断点续传（网页刷新即销毁会话）、桌面跨屏 KVM 与 USB/BLE 驱动。

---

## 2. 功能描述

### 2.1 功能清单

| # | 功能名称 | 描述 | 优先级 | MVP |
| :--- | :--- | :--- | :---: | :---: |
| F-401 | 零门槛扫码直连工作台 | 打开网页自动初始化房间二维码，也支持接收 `/join?r=...#key=...` 扫码直入 | P0 | Y |
| F-402 | 浏览器差异化流式写盘引擎 | Chromium 直写磁盘，Safari/Firefox 走 SW 流式下载，旧移动端大文件预警 | P0 | Y |
| F-403 | 多文件/文件夹流式 Store-ZIP | 向不支持目录 API 的浏览器发送多文件/文件夹时，流式打包为零压缩 `.zip` | P0 | Y |
| F-404 | 拖拽、选文件与全局粘贴发送 | 支持拖入文件/文件夹、文件选择器及 `Ctrl/Cmd+V` 粘贴文本/截图发送 | P0 | Y |
| F-405 | PWA 外壳与高级网络自定义 | 支持安装为轻量 PWA 桌面快捷方式，开放自定义信令 URL 与自定义 TURN 配置 | P1 | Y |

### 2.2 功能详情

#### F-401: 零门槛扫码直连工作台
**描述**：用户访问网页即默认生成临时二维码（Host 模式）；若手机或另一台电脑浏览器通过扫一扫打开带参 URL，则自动进入 Guest 扫码加入模式并立即发起 WebRTC 握手。
**用户故事：**
- **As a** 站在同事未装软件电脑旁的手机用户
- **I want** 打开浏览器输入简短域名立刻看到二维码，手机一扫就连通
- **So that** 十秒钟内把大文件传进同事电脑，完事关掉网页不留痕迹
**验收标准：**
- [ ] 功能：首屏 `< 1s` 自动连接默认信令服务器并展示包含 `#key` 的高容错二维码。
- [ ] 数据：网页仅将连接历史/自定义配置（不含 `#key` 与传输记录）保存在 `localStorage`；任何文件名与文件字节绝不发往信令服务器。
- [ ] 边界：当浏览器的 `window.isSecureContext` 为 `false`（非 HTTPS 且非 localhost）时，明确提示当前安全上下文限制导致流式 API / WebRTC 不可用。
- [ ] 错误：若 8000 ms 内 ICE 打洞未成功，弹出排障向导弹窗（`P-WEB-02`）提示切换同 Wi-Fi / 热点或配置自定义 TURN。
- [ ] UI 状态：连接成功后自动切换为双向互传拖放区，展示对端设备名称及加密状态锁标识。
**业务规则：**
- BR-401: 页面刷新或关闭标签页立即销毁当次会话密钥与传输队列，无任何静默后台滞留。

#### F-402: 浏览器差异化流式写盘引擎
**描述**：根据当前浏览器内核能力自动选择最优落盘策略，确保接收数 GB 视频时浏览器标签页不发生 OOM 崩溃。
**用户故事：**
- **As a** 用 Chrome/Safari 网页接收 4 GB 录像文件的用户
- **I want** 收到一块数据就立刻写入硬盘而不是全堆在浏览器内存里
- **So that** 传几 GB 文件浏览器也不会提示“内存不足页面崩溃”
**验收标准：**
- [ ] 功能：
  - **策略 A（Chromium 桌面版）**：检测到 `showSaveFilePicker` / `showDirectoryPicker` 可用时，提示用户点选保存位置（利用用户手势触发），直接获取 `FileSystemWritableFileStream` 按块写入磁盘；
  - **策略 B（Safari / Firefox）**：注册本地 Service Worker（`API-WEB-001`），通过 `MessageChannel` 将 `transfer.chunk` 实时喂给 `ReadableStream` 响应，交由浏览器原生下载管理器落盘；
  - **策略 C（不支持上述两者的旧版移动浏览器）**：在收到 Offer 时检测 `total_bytes > 524,288,000` (`500 MB`)，立即拦截并弹出内存溢出风险预警，建议用户改用原生 App 或更换桌面端 Chrome 浏览器。
- [ ] 数据：写入过程中保持内存缓冲区 `≤ 16 MB`，严格反向传导背压至 `RTCDataChannel`。
- [ ] 边界：Safari 对闲置超过 30 秒的 Service Worker 有休眠机制，大文件传输期间通过心跳 ping 维持 SW 活跃直至 `stream.close()`。
- [ ] 错误：若用户取消 `showSaveFilePicker` 文件保存授权弹窗，自动回复 `transfer.answer(reject)` 并告知发送方“接收方取消了保存”。
- [ ] UI 状态：在浏览器下载栏或页面任务抽屉 `P-WEB-03` 同步展示写入进度与“正在写入硬盘”标识。
**业务规则：**
- BR-402: 因浏览器安全策略要求 `showSaveFilePicker` 必须由真实用户点击手势触发，收到 Offer 后必须先由用户点击“选择保存位置并接收”按钮，不可绕过交互直接静默写盘。

#### F-403: 多文件/文件夹流式 Store-ZIP
**描述**：解决向 Safari/Firefox 等不支持 `showDirectoryPicker` 的浏览器发送包含几十个文件或嵌套文件夹时，网页连续弹几十次“是否允许下载多个文件”的极差体验。
**用户故事：**
- **As a** 用手机向同事 Mac Safari 网页发一个包含 50 张原图的相册目录的用户
- **I want** 网页端只触发一次流畅下载并完整保留文件夹结构
- **So that** 同事不用点 50 次“允许下载”
**验收标准：**
- [ ] 功能：当接收方为 Web 端且浏览器不支持 `showDirectoryPicker`（或用户选择单包保存）、且 `items.length >= 2` 或包含目录时，接收端边收边用 Store（Level 0 无压缩）流式生成标准 ZIP 格式流喂给 Service Worker（或直接写入单个 `.zip` 文件）。
- [ ] 数据：采用 ZIP64 格式头兼容总大小 `> 4 GB` 或单文件 `> 4 GB` 的现代压缩包。
- [ ] 边界：单文件传输（`items.length == 1` 且非目录）永远保持原文件后缀直接保存，绝不套壳 `.zip`。
- [ ] 错误：流式打包过程中若传输中断，立即向流控制器发送 `controller.error()` 中止损坏下载。
- [ ] UI 状态：下载文件名自动命名为 `whoosh-bundle-{YYYYMMDD-HHmm}.zip`。
**业务规则：**
- BR-403: ZIP 封装严格使用 `Store (Method 0)` 模式，仅拼接文件头与 CRC32，零 CPU 压缩开销不拖慢 P2P 传输速度。

#### F-404: 拖拽、选文件与全局粘贴发送
**描述**：提供极简顺手的发送方式，无需复杂按钮层级。
**用户故事：**
- **As a** 已经扫码连上手机的电脑网页用户
- **I want** 直接把桌面上的文件拖进浏览器窗口，或者直接 `Ctrl+V` 粘贴截图/文本发给手机
- **So that** 体验和原生客户端一样顺手
**验收标准：**
- [ ] 功能：整个连接成功的工作区作为全屏 Dropzone；支持 `webkitGetAsEntry()` 递归解析拖入的本地文件夹结构；支持监听全局 `paste` 事件提取文本与剪贴板图片（`image/png`）。
- [ ] 数据：提取文件 `name`、`size` 及相对路径后交由 `M-002` WebRTC 通道流式切片发送。
- [ ] 边界：拖拽大量小文件（如拖入含 `node_modules` 超过 `10,000` 个文件的目录）时，扫描阶段若超出上限立即弹窗预警建议先打包压缩后发送。
- [ ] 错误：浏览器读取无权限系统文件失败时，跳过或提示该文件不可读并说明原因。
- [ ] UI 状态：拖入文件悬停网页时出现高亮虚线边框与“松手即刻加密直传”动效。
**业务规则：**
- BR-404: 网页端已连入一对一安全房间后，点击发送区粘贴板或拖入即进入发送队列，无需对端再次扫码。

#### F-405: PWA 外壳与高级网络自定义
**描述**：允许高频用户将 whoosh! Web 安装到桌面 Dock，并允许有内网自建服务器的开源用户替换信令与自定义 TURN 服务。
**用户故事：**
- **As a** 在公司内部部署了私有信令和 `coturn` 服务的运维工程师
- **I want** 在网页设置里填上内网信令地址和我们的 TURN 凭证
- **So that** 跨公司内外网分支机构也能用浏览器网页 100% 稳定直传
**验收标准：**
- [ ] 功能：提供标准 `manifest.webmanifest` 与静态资源缓存，断外网时可秒开纯内网自托管网页外壳；右上角设置入口打开 `P-WEB-04` 支持填写自定义 `Signaling WS URL`、`STUN URL` 及可选 `TURN URL / Username / Credential`。
- [ ] 数据：配置保存于浏览器 `localStorage`，明文标注“仅保存在本机浏览器，不上传至任何服务器”。
- [ ] 边界：填入非法协议（非 `wss://` / `ws://` 或非 `turn:` / `turns:`）时前端表单即时拦截报错。
- [ ] 错误：自定义信令连接失败时提示“无法连入自定义信令地址，可一键恢复官方默认地址”。
- [ ] UI 状态：当配置了自定义 TURN 时，连接面板显示“已启用用户自定义 TURN 中继兜底”标记。
**业务规则：**
- BR-405: 官方默认预设列表中 `turnUrls` 必须为空数组 `[]`。

---

## 3. 交互设计

### 3.1 页面 / 视图清单

| 页面 ID | 页面名称 | 包含功能 | 入口 | 说明 |
| :---: | :--- | :--- | :--- | :--- |
| P-WEB-01 | 扫码透传主工作台 | F-401, F-404 | 根路径 `/` 或 `/join` | 未连接显示二维码；已连接切换为拖放区与双端状态头 |
| P-WEB-02 | 穿透超时与诊断引导弹窗 | F-401 | WebRTC 8000ms ICE 失败 | 提示切换同一 Wi-Fi / 手机热点重试或配置自定义 TURN |
| P-WEB-03 | 流式传输任务队列抽屉 | F-402, F-403 | 发起或收到传输时自动展开 | 展示当前发送/接收进度、速率、目录保存触发与历史 |
| P-WEB-04 | 网络与自定义服务器设置弹窗 | F-405 | 主工作台右上角齿轮图标 | 配置自定义信令、STUN 与可选自定义 TURN |

### 3.2 用户操作流程

```text
[打开 whoosh! Web (P-WEB-01)] → 自动建房渲染二维码
  → [对端扫码] → 隐藏二维码，进入 8s ICE 打洞
    ├─ 成功连通 → 切换为拖拽/粘贴/选文件工作台
    │    ├─ 发送：拖入文件/目录或 Ctrl+V → 流式切片发送 (P-WEB-03 展示进度)
    │    └─ 接收：弹出接收确认卡片 → 用户点击“选择位置并保存”
    │         ├─ Chromium → showSaveFilePicker / showDirectoryPicker 直写磁盘
    │         └─ Safari/Firefox → 触发 SW 流式下载 (多文件自动 Store-ZIP)
    └─ 8s 打洞超时 → 弹出 P-WEB-02 诊断向导（引导切同 Wi-Fi / 开热点 / 配置 TURN）
```

### 3.3 UI 状态矩阵

| 状态 | 触发条件 | 显示内容 | 用户可执行操作 |
| :--- | :--- | :--- | :--- |
| 等待扫码 | 网页初始态 | 二维码卡片 + 短连接状态 + 切换主题/语言/设置按钮 | 复制链接、刷新二维码、打开设置 |
| 打洞连接中 | 对端已扫码锁定房间 | “正在建立点对点加密直连…” + 8 秒倒计时进度环 | 取消并重置会话 |
| 已直连（空队列） | DataChannel Open | 大号拖放区（“拖入文件/文件夹，或直接 Ctrl+V 粘贴”）+ 对端信息头 | 选文件、选文件夹、发文本、断开连接 |
| 接收待确认 | 收到对端 `transfer.offer` | 文件名、大小、数量提示 + 浏览器兼容性警示（如旧浏览器 >500MB） | 选择保存位置并接收、拒绝 |
| 传输中 | 正在收发切片 | 实时速率（MB/s）、进度百分比、流式写盘徽标 | 取消传输 |
| 打洞失败 | ICE 8000ms 超时 | 清晰排查建议卡片（切同 Wi-Fi / 开热点 / 自定义 TURN） | 一键重试、打开网络设置 |

### 3.4 边界条件与异常处理

| # | 场景 | 触发条件 | 预期行为 | 用户提示 |
| :--- | :--- | :--- | :--- | :--- |
| E-401 | 旧移动浏览器（如微信/QQ 内置 WebView）接收 >500 MB 文件 | 无 File System Access 且无稳定 SW 流下载支持 | 阻止自动内存累积，弹出明确预警 | “当前内置浏览器不支持大文件流式存盘，继续可能导致闪退。建议改用 whoosh! App 或系统浏览器 Chrome/Safari 打开” |
| E-402 | Service Worker 写入被用户点击浏览器下载栏“取消” | 浏览器原生下载器中断流 | SW `cancel()` 回调通知主线程发送 `transfer.control(cancel)` | “保存已取消，传输已通知对方终止” |
| E-403 | 多文件拖入包含空文件（0 字节）或超深层目录 | `file.size === 0` | 直接触发元数据建档或写入 0 字节文件不卡死流调度 | 正常计入已完成文件数 |
| E-404 | 非 HTTPS 本地测试或反代配置错误 | `window.isSecureContext === false` | 禁用传输模块并展示全屏配置指引 | “浏览器要求在 HTTPS 安全环境下才能启用 P2P 加密直连” |

### 3.5 乐观更新策略
用户点选发送文本消息时，任务抽屉立即乐观渲染气泡态，待收到 `DataChannel` 底层发送 ACK（及对端 `item_ack`）后切换为“已送达”。

### 3.6 页面生命周期

| 生命周期阶段 | 触发时机 | 执行动作 | 说明 |
| :--- | :--- | :--- | :--- |
| 首次进入 | 页面挂载 | 检测浏览器流写盘能力等级（`fs_api` / `sw_stream` / `memory_fallback`）；注册 SW；连接信令 | — |
| 传输中防误关 | 有任务处于 `transferring` | 监听 `beforeunload` 事件弹出浏览器原生二次确认防误关标签页 | 避免手滑刷新丢失传输 |
| 页面销毁 | 关闭标签页 | 立即释放 `RTCPeerConnection`、关闭 `FileSystemWritableFileStream` 并清空内存中 `#key` | 无持久会话残留 |

---

## 4. 实体状态机

### 4.1 `WebPortalSession` 状态机

| 状态值 | 状态名 | 说明 |
| :--- | :--- | :--- |
| `initializing` | 初始化中 | 检测安全上下文、注册 SW、建立信令 WS |
| `qr_ready` | 二维码就绪 | 已获 `room_id` 并展示二维码等待扫码（或 Guest 刚打开链接准备加入） |
| `ice_connecting` | P2P 打洞中 | 房间已锁定，交换 SDP/ICE，8000ms 计时中 |
| `p2p_connected` | 已直连就绪 | `RTCDataChannel` 已打开，允许自由双向互传文件/文本 |
| `ice_failed` | 穿透受阻 | 8000ms 内未连通或 ICE 状态转入 `failed` |
| `disconnected` | 已断开 | 对端关闭网页或网络彻底断连 |

**状态流转图**

```text
[initializing] ──WS/SW 就绪──→ [qr_ready]
[qr_ready] ──对方加入 / 扫码加入──→ [ice_connecting]
[ice_connecting] ──DataChannel Open──→ [p2p_connected]
[ice_connecting] ──8s 超时 / failed──→ [ice_failed]
[ice_failed] ──点击重试 / 刷新──→ [initializing]
[p2p_connected] ──对端关闭 / 断开──→ [disconnected]
```

| 从 | 到 | 触发条件 | 守卫条件 | 副作用 |
| :--- | :--- | :--- | :--- | :--- |
| `initializing` | `qr_ready` | 收到 `room.created` 或解析完 `/join?r=...#key=...` | `isSecureContext == true` | 渲染二维码或自动发送 `room.join` |
| `qr_ready` | `ice_connecting` | 收到 `peer.joined` | `#key` 存在且有效 | 隐藏二维码，启动 8000ms ICE 计时器 |
| `ice_connecting` | `p2p_connected` | `RTCDataChannel.readyState === 'open'` | — | 取消 8s 计时器，关闭信令 WS，展开工作台 |
| `ice_connecting` | `ice_failed` | 8s 定时器到期或 `iceConnectionState === 'failed'` | 尚未进入 `p2p_connected` | 关闭 PC 并弹出 `P-WEB-02` 排障引导 |

---

## 5. 功能约束

### 5.1 权限约束
本模块无账号与付费分级；功能完全受浏览器安全策略约束：

| 功能 | 桌面 Chromium (Chrome/Edge) | Safari / Firefox | 旧版内置 WebView | 说明 |
| :--- | :---: | :---: | :---: | :--- |
| 扫码 WebRTC 互传 | ✓ | ✓ | 视 WebView 内核而定 | 需 HTTPS 安全上下文 |
| 直写磁盘 (`File System Access`) | ✓ | ✗ | ✗ | 需点击手势触发选择器 |
| SW 流式下载大文件 | ✓（备用） | ✓（主力） | ✗ | 拦截虚拟下载流实现边收边落盘 |
| 接收 `>500 MB` 单文件 | ✓（无上限） | ✓（SW 流无上限） | ⚠️ 弹出 OOM 预警 | 防止移动内置浏览器闪退 |

### 5.2 限流约束

| 操作 | 限制规则 | 维度 | 超限处理 |
| :--- | :--- | :--- | :--- |
| 发送队列背压水位 | `RTCDataChannel.bufferedAmount > 4 MB` 暂停读盘，`< 1 MB` 触发 `bufferedamountlow` 恢复 | 单 DataChannel | 异步阻塞 `File.slice()` 读取 |
| 单批拖入条目数 | 最多 `10,000` 个文件条目 | 单次 Offer | 提示先压缩后再发送 |

### 5.3 数据校验规则

| 字段 | 类型 | 必填 | 最小值/长度 | 最大值/长度 | 格式约束 | 错误提示 |
| :--- | :--- | :---: | :---: | :---: | :--- | :--- |
| `custom_signaling_url` | URL String | N | 6 | 256 | 必须以 `wss://` 或 `ws://`（仅限 localhost）开头 | 请输入有效的 WebSocket 地址 |
| `custom_turn_url` | URL String | N | 6 | 256 | 必须以 `turn:` 或 `turns:` 开头 | TURN 地址格式不正确 |

### 5.4 业务约束
- BC-401: Web 端静态构建产物必须纯静态可托管（支持 Cloudflare Pages / Vercel / Nginx / 内置进信令镜像），不依赖任何服务端渲染（SSR）后端。

---

## 6. API 规格

### 6.1 接口总览

| # | 接口名 | 方法 | 路径 / 通信通道 | 认证 | 说明 |
| :---: | :--- | :---: | :--- | :--- | :--- |
| API-WEB-001 | 创建流式下载虚拟路由 | GET (SW Intercept) | `/__whoosh_stream/{download_id}` | 同源 SW 会话 | Service Worker 拦截请求并返回 `ReadableStream` 下载响应 |
| API-WEB-002 | 推送文件块至下载流 | `MessageChannel` | `sw.stream.push` / `sw.stream.close` | 同源 `MessagePort` | 主线程向 SW 流写入二进制分块并接收背压信号 |
| API-WEB-003 | 读取与保存网络配置 | Local Storage API | `whoosh.web.net_config.v1` | 本地同源 | 存取自定义信令、STUN 及用户自备 TURN 参数 |

### 6.2 接口详情

#### API-WEB-001: 创建流式下载虚拟路由
**请求（隐藏 `<a>` 标签或 `iframe` 触发浏览器下载导航）**
```text
GET /__whoosh_stream/9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d
```
**Query 参数**
无（文件名、MIME、预计大小 `Content-Length` 提前通过 `MessageChannel` 预注册进 SW Map 表，避免 URL 长度限制及编码问题）。
**成功响应** `200 OK`
```text
Content-Type: application/octet-stream
Content-Disposition: attachment; filename*=UTF-8''example.mp4
Content-Length: 1073741824
Cache-Control: no-store
Body: <ReadableStream>
```
**错误响应**
| HTTP 状态 | 错误码 | 触发条件 |
| :---: | :--- | :--- |
| 404 | `WEB_404` | `download_id` 未提前注册或已过期失效 |

#### API-WEB-002: 推送文件块至下载流
**请求（主线程通过 `MessagePort` 发送 Transferable `ArrayBuffer`）**
```json
{
  "op": "chunk",
  "download_id": "9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d",
  "buffer": "<Transferred ArrayBuffer>"
}
```
（结束或中止时发送 `op: "close"` 或 `op: "abort"`）
**成功响应（SW 回传主线程背压反馈）**
```json
{
  "op": "pull_ack",
  "desired_size": 1048576
}
```
**错误响应**
| 状态 | 错误码 | 触发条件 |
| :--- | :--- | :--- |
| Abort | `WEB_499` | 用户在浏览器下载列表点击取消，SW 通知主线程终止传输 |

#### API-WEB-003: 读取与保存网络配置
**请求（前端本地配置接口数据结构）**
```json
{
  "signaling_url": "wss://sig.whoosh.example/v1/ws",
  "stun_urls": ["stun:stun.cloudflare.com:3478"],
  "custom_turn": {
    "url": "turns:turn.mycorp.com:5349",
    "username": "alice",
    "credential": "secret"
  }
}
```
**成功响应**
保存成功并返回规范化后的配置对象供 WebRTC 初始化读取。
**错误响应**
| 状态 | 错误码 | 触发条件 |
| :--- | :--- | :--- |
| Invalid | `WEB_400` | URL 协议头不符合校验规则 |

### 6.3 Webhook / 回调
无外部 Webhook；仅使用浏览器内部 `BroadcastChannel` 与 `MessageChannel` 完成 SW 与页面双向流控通信。

---

## 7. 数据模型

### 7.1 实体定义

| 字段名 | 类型 | 必填 | 唯一 | 默认值 | 说明 | 示例值 |
| :--- | :--- | :---: | :---: | :---: | :--- | :--- |
| `download_id` | UUID | Y | Y | 自动生成 | SW 流下载映射 ID | `"9b1deb4d..."` |
| `writer_mode` | Enum | Y | N | 自动探测 | `fs_access` \| `sw_stream` \| `memory_fallback` | `"fs_access"` |
| `zip_bundle_mode` | Boolean | Y | N | `false` | 是否启用多文件无压缩 Store-ZIP 流 | `true` |

### 7.2 实体关系

```text
WebPortalSession (1) ──────── (0..*) StreamDownloadSink (写入磁盘流或 SW 虚拟下载流)
```

### 7.3 本地存储

| 数据 | 存储方案 | 说明 | 缓存策略 |
| :--- | :--- | :--- | :--- |
| 用户网络偏好 | `localStorage` | 自定义信令/STUN/TURN 与语言主题 | 永久保留直到清除站点数据 |
| 传输中分片 | 零内存缓存（直写盘 / 直喂 SW 流） | 不存 IndexedDB 避免二次拷贝开销 | 随收随落盘 |

---

## 8. 错误码

### 8.1 本模块错误码

| 错误码 | 对应状态 | 含义 | 客户端处理建议 |
| :--- | :---: | :--- | :--- |
| `WEB_400` | 400 | 自定义信令/TURN 配置地址不合法 | 高亮标红错误输入框 |
| `WEB_403` | 403 | 非 HTTPS 环境或用户拒绝文件写入授权 | 引导使用 HTTPS 访问或重新授权保存位置 |
| `WEB_404` | 404 | SW 流路由注册超时或未命中 | 重新触发一次保存下载请求 |
| `WEB_499` | 499 | 用户在浏览器下载管理器主动取消下载 | 通知传输核心取消该发送任务 |

### 8.2 错误处理原则
- **优雅降级**：若 `ServiceWorker` 注册失败（例如 Firefox 隐私浏览模式禁用 SW），自动降级提示并发出 `>500 MB` 预警，保证小文件仍可正常收发。

---

## 9. 后台自治流程

| 任务名 | 触发方式 | 执行逻辑 | 失败处理 | 幂等保证 |
| :--- | :--- | :--- | :--- | :--- |
| `sw_keepalive_ping` | SW 流活跃期每 `20s` | 主线程通过 `MessagePort` 向 SW 发轻心跳，防止 Safari/Chrome 在大文件慢速传输期间休眠销毁 SW | 若端口断开立即尝试重连或标记流异常中止 | 仅在活跃下载数 `> 0` 时运行 |

---

## 10. 模块依赖

### 10.1 依赖的其他模块

| 依赖模块 | 依赖内容 | 接口约定 | 降级策略 |
| :--- | :--- | :--- | :--- |
| `M-001 零知识信令` | 创建房间、扫码接入、转发加密 SDP/ICE | `API-SIG-002` ~ `API-SIG-005` | 提示网络故障并支持切换自定义信令 |
| `M-002 P2P 传输核心` | 运行浏览器端 WebRTC 传输引擎与分块编解码 | `API-TRN-001` ~ `API-TRN-005` | — |

### 10.2 第三方服务依赖

| 服务 | 用途 | SDK / 协议 | 关键配置 | 不可用时降级 |
| :--- | :--- | :--- | :--- | :--- |
| 浏览器原生 WebRTC & File System API | P2P 建连与磁盘直写 | W3C 标准浏览器 API | 无需外部闭源 SDK | SW 流下载 / 内存模式降级 |

---

## 11. 性能与约束

| 指标 | 目标值 | 说明 |
| :--- | :--- | :--- |
| 首屏加载时间 | `< 1.0s`（静态包 Gzip `< 250 KB`） | 极简零臃肿依赖 |
| 标签页峰值内存 | `≤ 80 MB`（`fs_access` / `sw_stream` 模式传 10 GB 文件） | 严禁把完整文件数组拼入 JS 堆 |
| 离线支持 | 部分支持（PWA 外壳支持断网秒开展示，但跨端握手仍需连至局域网内自建信令） | — |

---

## 12. 开放问题

| # | 问题 | 状态 | 影响功能 | 决策截止日期 |
| :--- | :--- | :--- | :--- | :---: |
| 1 | 当多个连续单文件分别发往 Safari 时，是否默认合并为单个 Store-ZIP 流以避免浏览器拦截多文件弹窗？ | 建议合并（≥2 个文件即走 Store-ZIP） | F-403 | 2026-12-15 |

---

## 13. 推送通知规格

### 13.1 通知类型定义

| 通知类型 | 触发条件 | 标题模板 | 内容模板 | 点击跳转 | 静默推送 |
| :--- | :--- | :--- | :--- | :--- | :---: |
| 浏览器桌面通知（可选） | 标签页切在后台且接收完成（需用户主动授权 Notification API） | `whoosh! 网页版：文件已保存` | `已完成接收 {file_name}` | 聚焦当前浏览器标签页 | N |

### 13.2 推送配置规则

| 规则 | 说明 |
| :--- | :--- |
| 权限申请时机 | 绝不在首次打开网页时弹窗讨要通知权限；仅在用户第一次成功建立 P2P 连接后提供开关选项 |
