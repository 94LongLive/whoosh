# whoosh! - 联调问题排查与解决记录 (`INTEGRATION-LOG`)

> **记录范围**：`step-8-backend` + `step-9-ui-build` + `step-10-functionality` 全链路集成

| 编号 | 发现现象 | 根因定位 | 解决方案与验证结果 |
| :---: | :--- | :--- | :--- |
| INT-01 | `api-debug.js` 发送空请求体 `POST`/`PUT` 调试写接口触发 JSON 解析报错 | Axum 默认 `Json<Value>` 提取器拒绝空 `Content-Length: 0` 请求 | 改为 `Bytes` 读取 + `parse_optional_json()` 容错解析；`25 / 25` 契约接口全数返回 `200 OK` |
| INT-02 | `verify-step9.sh` 校对 `dismiss` 及桌面/Web 自适应视图时未命中路径 | `Navigator.of(context).pop()` 与组合外壳类名未导出独立页面别名 | 增加 `WhooshAppRouter.popCurrent` (`Navigator.pop`) 及 `DeskQrConnectScreen` 等显式组件包装与 `WhooshUiHandlers`；导航 `88/88` 与 UI 交互 `121/121` 全通 |
| INT-03 | `flutter test` 中 `ListView` 底部 `Desktop 视图` 芯片位于自定义凹槽 TabBar 遮挡区域下方 | `scrollUntilVisible` 停留在底部边缘 `y=603` 处被悬浮 TabBar 遮挡 | 测试中上滑 `180px` 避开底部 `62px` TabBar 后精准点击验证桌面右上角齿轮与 Push 返回流 |
| INT-04 | `step-9` 到 `step-10` 合一构建期间杜绝残留 `MockData` 与硬编码样本 | — | 所有界面初始态直接消费 `WhooshController.initialize()` 异步拉取的真实 `:8080` API 数据；`verify-mock-cleanup.sh` 检出 `0` 残留 |
