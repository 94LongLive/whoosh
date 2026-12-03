# whoosh! - 设计系统到代码 Token 映射表 (`DESIGN-TOKEN-MAP`)

| 语义 Token | CSS 变量 (`_shared-components.html`) | Flutter 实现 (`AppColors` / `AppFonts` / `AppSpacing`) | Web 实现 (`styles.css`) |
| :--- | :--- | :--- | :--- |
| 背景画布 | `--color-bg-canvas: #FFFFFF` | `AppColors.canvas` (`Color(0xFFFFFFFF)` / Night `0xFF141B2E`) | `var(--color-bg-canvas)` |
| 软抽屉层 | `--color-bg-soft: #F3F5FA` | `AppColors.soft` (`Color(0xFFF3F5FA)`) | `var(--color-bg-soft)` |
| 叠层色带 | `--color-bg-band: #E4E8FC` | `AppColors.band` (`Color(0xFFE4E8FC)`) | `var(--color-bg-band)` |
| 主强调色 | `--color-accent-primary: #638CEB` | `AppColors.accentPrimary` (`Color(0xFF638CEB)` / Orange `0xFFF15A24`) | `var(--color-accent-primary)` |
| 主柔粉辅助 | `--color-pastel-pink: #F7C8DA` | `AppColors.pastelPink` (`Color(0xFFF7C8DA)`) | `var(--color-pastel-pink)` |
| 深邃墨水字 | `--color-text-primary: #1E2438` | `AppColors.textPrimary` (`Color(0xFF1E2438)`) | `var(--color-text-primary)` |
| 次级灰蓝字 | `--color-text-secondary: #6E7790` | `AppColors.textSecondary` (`Color(0xFF6E7790)`) | `var(--color-text-secondary)` |
| 深邃胶囊按钮 | `--color-cta-deep: #1E2438` | `AppColors.ctaDeep` (`Color(0xFF1E2438)`) | `var(--color-cta-deep)` |
| 7 级字体体系 | `34 / 28 / 22 / 17 / 15 / 13 / 11` | `AppFonts.hero` .. `AppFonts.micro` + `tabularFigures` | CSS class + `--font-size-*` |
| 大圆角叠层 | `28px / 30px / 9999px` | `AppSpacing.drawerRadius (30.0)` / `pillRadius (9999.0)` | `border-radius: 30px` |
| 挖孔状态豆 | `10px / 14px dot + 3px bg halo` | `CutoutPeerSquircle` Stack + `BoxDecoration(border: width 3)` | `.squircle-shell .cutout-dot` |
