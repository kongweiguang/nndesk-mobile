<!-- @author kongweiguang -->

# NNDesk Mobile 移动端 UI/UX 与产品设计规范（单一定义源）

## 0. 定位、北极星与单一定义源

本文件是 **NNDesk Mobile**（Android Jetpack Compose 与 iOS / iPadOS 原生 SwiftUI + `xtool` 双平台客户端，共享 `nndesk-mobile-core` Rust 内核）的唯一公开视觉、触控交互与体验基线，与桌面端 [`../../nndesk/design.md`](../../nndesk/design.md) 保持 **1:1 品牌与语义令牌同源**，并针对手机/平板竖屏操控与横屏沉浸式远控进行原生触控重塑。

**设计北极星：让远端电脑桌面画面成为掌上屏幕的绝对主角；以极简清爽的移动端交互与原生级触控调校，在小屏上交付低延迟、精准跟手、不卡键的键鼠掌控感。**

核心产品基调：
- **品牌与色彩 1:1 同源**：严格复用桌面端 **2B 陶瓷白·苹果蓝** 品牌标识（`nnDesk`）与浅/深双套语义色板，跨端切换零割裂感。
- **纯主控端（Pure Controller）克制去噪**：移动端聚焦“用手机高效远控电脑、传文件、敲终端”。彻底剔除一切商业化噪音（VIP 徽章、云电脑排队、虚拟币、营销弹窗），且**绝不放置任何“允许他人控制本手机 / 本机被控凭证”的虚假卡片或无响应开关**。
- **触控精度与状态真实闭环**：每一个按钮热区、每一条手势曲线、每一次退后台 Surface 回收与失焦修饰键释放都必须有确定性闭环。

### 样式与工程模块落位契约（Android 端）

| 职责 | 唯一定义源（`com.nndesk.mobile.*`） | 强约束 |
| --- | --- | --- |
| 浅/深双套语义色板与终端 ANSI 16 色 | `theme/NnDeskPalette.kt` | 全工程唯一允许出现 `Color(0x...)` 字面量的文件，1:1 对齐桌面端 `palette.rs` |
| 主题解析、字号层级、圆角、间距与动效门禁 | `theme/NnDeskTheme.kt`、`theme/NnDeskMetrics.kt` | 统一提供 `NnDeskTheme.colors / typography / shapes / metrics / motionAllowed` |
| 跨页共享原子组件 | `ui/components/*` | 状态胶囊、原创几何 OS 图标、毛玻璃操作按钮、二次确认弹窗、无抖动顶部提示条 |
| 竖屏底部三栏主控台与设备详情 | `ui/console/*` | 「设备」列表 + 独立设备详情页（设备指挥卡、快捷工具与常用应用）、「远程协助」页、「我的」设置页 |
| 横屏沉浸式远控会话视窗 | `ui/session/*` | `SurfaceView` 零拷贝画布、三态手势引擎、0ms 本地光标、2B 图形悬浮球、控制中心抽屉、内置紧凑 PC 全键盘与视口自动避让 |
| 原生远程终端、文件传输与端口映射 | `ui/tools/*` | Compose `Canvas` 终端网格 + 内置极客全键盘、远端目录浏览器 + `64KiB` 真流式传输队列抽屉、`端口映射` 本地 TCP 隧道页 |

### 样式与工程模块落位契约（iOS / iPadOS 端）

| 职责 | 唯一定义源（`ios/Sources/*`） | 强约束 |
| --- | --- | --- |
| 纯数据色彩/度量令牌与跨平台核心状态机 | `NnDeskIOSCore/Tokens/*`、`NnDeskIOSCore/*` | 零 UIKit/SwiftUI 依赖，支持 WSL2 Swift 6 原生编译测试与 iOS 真机复用 |
| 唯一 SwiftUI/UIKit 色板映射与窗口明暗同步 | `NnDeskApp/Theme/NnDeskPalette.swift`、`NnDeskThemeScope.swift` | 全 iOS 仓唯一允许从 `NnDeskRgba` 构造 `SwiftUI.Color` / `UIColor` 的文件，同步 `UIWindowScene` 根治弹窗与状态栏串色 |
| 1:1 矢量品牌徽标与公共高质感组件 | `NnDeskApp/Components/*` | `128×128` 坐标系 `NnDesk2BLogoCanvas`、原创几何 `DeviceOsBadge`、实心防重影 `StableToastBanner` |
| 顶层入口、路由宿主与横竖屏几何协调 | `NnDeskApp/App/*` | 串联主控台、沉浸远控（含会话内 `380pt` 工具抽屉）与独立工具页，按偏好执行 `UIWindowScene.requestGeometryUpdate` |
| 三栏主控台与自适应设备详情页 | `NnDeskApp/Console/*` | 快捷工具两列，常用应用在紧凑与宽视口分别显示两列和三列 |
| 横屏沉浸远控视窗与零双发输入桥 | `NnDeskApp/Session/*`、`NnDeskIOSMedia/*` | `sampleBufferRenderer` 零拷贝硬解、`nndesk_audio_pull_f32_planar` 零锁平面音频、自定义 `UITextInput` 响应器与紧凑 PC 虚拟全键盘 |
| 原生远程终端、断点续传文件与端口映射 | `NnDeskApp/Tools/*`、`NnDeskIOSPlatform/*` | SwiftUI `Canvas` 多标签终端 + 6×10 极客键盘、`NSFileCoordinator` `64KiB` 流式传输与 `.nndpart` 断点续传、`SFSafariViewController` 预览 |

---

## 1. 移动端视觉与交互铁律

1. **横屏 95%+ 画面归属远端桌面**：连接桌面后默认切沉浸式横屏并隐藏系统状态栏/导航栏；取消常驻顶栏，所有控制项收拢进**贴边半透明可吸附悬浮球**与按需呼出的**毛玻璃控制中心抽屉**。
2. **竖屏主控首屏即工作区**：主控台页头压缩为单行 `56dp`，首屏直接呈现可立即发起远控的在线电脑卡片或口令连接框，不做首屏标语与卡片套卡片。
3. **48dp 触控底线与防误触**：主控台、设置页、抽屉菜单与文件列表中，一切独立可交互元素的最小触控热区不得小于 **`48dp × 48dp`**；横屏软键盘上方的紧凑快捷按键条单键宽度不小于 `44dp`、行高 `42dp`，杜绝手指误点相邻键。
4. **无抖动静默刷新**：刷新设备在线态、扫描局域网 mDNS、探测服务器延迟或切换卡片展开态时，严禁插入整页 Loading 遮罩或骨架屏挤走已有内容；采用局部旋转微图标与 `140ms` 平滑尺寸过渡。
5. **零双光标、零黑屏崩溃、零卡键**：
   - 鼠标指针模式下由本地 `Canvas` 0ms 叠加绘制远端光标形状与热点，绝不出现本地与远端双光标叠影；
   - `SurfaceView` 销毁时同步立即解绑底层 `AMediaCodec`，重回前台自动请求 IDR 关键帧恢复画面；
   - 任何失焦、退后台、弹抽屉、切观看模式或断线瞬间，强制清空本地粘滞键并下发 `releaseAllModifiers()`。

### 明确不做（Anti-Patterns）
- 严禁在 `ui/console/**`、`ui/session/**`、`ui/tools/**` 业务代码中硬编码任何 `Color(0x...)` 或 `Color.Red / Color.Blue`。
- 严禁在后台或切页时静默轮询读取系统剪贴板（避免触发 Android 12+ 系统剪贴板隐私提示条反复刷屏）；仅在用户点击「粘贴识别」或显式开启自动识别且输入框主动聚焦时单次读取。
- **系统状态栏与子窗口明暗动态同步**：在 `theme/NnDeskTheme.kt` 内按应用最终 `isDark` 同时更新 `WindowCompat.getInsetsController` 的 `isAppearanceLightStatusBars / isAppearanceLightNavigationBars = !isDark`（不主动 `show` 以兼容横屏沉浸隐藏态），并向子树提供修正 `UI_MODE_NIGHT_MASK` 后的 `LocalConfiguration`，确保手动切换浅/深主题或弹出 `ModalBottomSheet` 时状态栏时钟与电量图标始终清晰可读。
- **SAF 临时缓存零残留卫生**：`SafUriFileBridge` 转存至 `cacheDir/transfers/` 的上传/下载临时文件必须在任务完成、取消、失败或控制器关闭时立即删除，并在 App 冷启动异步清理遗留超过 1 小时的陈旧临时文件。
- 严禁把普通“刷新 / 复制 / 重命名”做成刺眼的实心蓝色按钮；实心 `accent` 主按钮仅用于当前视图唯一主操作（如「连接桌面」、「发起连接」、「上传手机文件」）。

---

## 2. 品牌、语义颜色与度量令牌表（1:1 对齐桌面端）

### 2.1 品牌标识（`nnDesk` · 2B 陶瓷白·苹果蓝）

- **品牌写法**：统一使用小 `nn` + 大 `D` 的 **`nnDesk`**。
- **应用图标与顶栏徽标**：直接同源复用桌面端矢量真值 [`../../nndesk/resources/icons/nndesk-logo.svg`](../../nndesk/resources/icons/nndesk-logo.svg)：
  - 陶瓷白超椭圆底（线性渐变 `#FFFFFF → #EEF2F8`，`1.5px` `#0F172A` 8% 透明度细描边）；
  - 主体苹果蓝立体几何 `2`（`#1E8BFF → #0056E0`）、底部天青承托横条（`#60B8FF → #93D2FF`）与右上灵动圆点（`#38BDF8 → #007AFF`）；
  - Android Launcher 自适应图标（Adaptive Icon）：前景层放置苹果蓝几何 `2` 与圆点安全区图形，背景层采用陶瓷白 `#F4F7FC`；主控台顶栏内嵌 `24dp` 圆角徽标，悬浮球内嵌简化高对比徽标。

### 2.2 浅/深双套语义颜色令牌（唯一字面量真值表）

以下色值与桌面端 `crates/nndesk-ui/src/theme/palette.rs` 逐项严格一致：

| 语义令牌名（Kotlin） | 浅色模式 (Light ARGB) | 深色模式 (Dark ARGB) | 语义职责 |
| --- | --- | --- | --- |
| `background` | `0xFFFFFFFF` (`#FFFFFF`) | `0xFF161920` (`#161920`) | 页面主背景（设备列表可搭配 `surfaceSubtle` 衬底增强卡片层次） |
| `sidebar` / `navBar` | `0xFFF5F6F8` (`#F5F6F8`) | `0xFF12151B` (`#12151B`) | 顶部栏、底部三栏 `NavigationBar` 承载底色 |
| `surface` | `0xFFFFFFFF` (`#FFFFFF`) | `0xFF1C2029` (`#1C2029`) | 设备卡片、连接卡、设置分组卡片、动作条底色 |
| `surfaceSubtle` | `0xFFF7F8FA` (`#F7F8FA`) | `0xFF181B23` (`#181B23`) | 输入框弱底、次级面板、未激活按键胶囊底色 |
| `hover` / `pressed` | `0xFFECEFF4` (`#ECEFF4`) | `0xFF252A36` (`#252A36`) | 触控按压涟漪底色、离线胶囊底色 |
| `selected` | `0xFFE6EBF4` (`#E6EBF4`) | `0xFF232D40` (`#232D40`) | 底部导航选中胶囊、当前屏幕/会话页签选中填充 |
| `foreground` | `0xFF14181F` (`#14181F`) | `0xFFEDF1F7` (`#EDF1F7`) | 一级标题、设备名、主正文 |
| `muted` | `0xFF5C6675` (`#5C6675`) | `0xFF9AA4B5` (`#9AA4B5`) | 次要说明文字、默认线性图标颜色 |
| `subtle` | `0xFF8A94A6` (`#8A94A6`) | `0xFF6C7588` (`#6C7588`) | 占位提示词、离线时间戳、弱元数据 |
| `border` | `0xFFE5E8EE` (`#E5E8EE`) | `0xFF262B36` (`#262B36`) | `1dp` 卡片外描边、列表细分隔线 |
| `borderStrong` | `0xFFD5DBE5` (`#D5DBE5`) | `0xFF343B4A` (`#343B4A`) | 输入框常态描边、次级轮廓按钮描边 |
| `accent` | `0xFF2563EB` (`#2563EB`) | `0xFF3B82F6` (`#3B82F6`) | 苹果蓝主强调色：主提交按钮、输入框聚焦描边、开关开启态、粘滞键锁定态 |
| `accentPressed` | `0xFF1D4ED8` (`#1D4ED8`) | `0xFF60A5FA` (`#60A5FA`) | 主色按钮按压态 |
| `accentSoft` | `0x1A2563EB` (`10% α`) | `0x293B82F6` (`16% α`) | `LAN 直连 / P2P` 轻徽标底色、单次粘滞键 `Latched` 高亮底色 |
| `primaryForeground` | `0xFFFFFFFF` (`#FFFFFF`) | `0xFFFFFFFF` (`#FFFFFF`) | 实心 `accent` / `danger` 按钮文字 |
| `success` | `0xFF167348` (`#167348`) | `0xFF22C55E` (`#22C55E`) | 直连信号满格、`BLAKE3 已校验` 文本与图标 |
| `successDot` | `0xFF22C55E` (`#22C55E`) | `0xFF22C55E` (`#22C55E`) | 在线状态圆点、mDNS 活跃绿点 |
| `successPillBg` | `0x1F167348`（12% α） | `0x2922C55E`（16% α） | 柔和 `● 在线` 状态胶囊底色 |
| `successPillBorder` | `0x39167348` | `0x4722C55E` | `● 在线` 状态胶囊细描边 |
| `warning` | `0xFFD97706` (`#D97706`) | `0xFFF59E0B` (`#F59E0B`) | `RELAY` 中继回退提示、弱网高延迟告警 |
| `danger` | `0xFFDC2626` (`#DC2626`) | `0xFFF87171` (`#F87171`) | `退出远控`、`删除设备`、认证失败与传输错误 |
| `dangerSoft` | `0x14DC2626` (`8% α`) | `0x1FF87171` (`12% α`) | 危险操作轻底色、错误提示条衬底 |
| `popupSurface` | `0xF5FFFFFF` (`96% α`) | `0xF51A1E27` (`96% α`) | 控制中心抽屉、底部弹窗、上下文菜单半透明表面 |
| `popupBorder` | `0xFFD5DBE5` (`#D5DBE5`) | `0xFF343B4A` (`#343B4A`) | 浮层与抽屉边缘描边 |
| `scrim` | `0x400F172A` (`25% α`) | `0x73000000` (`45% α`) | 模态抽屉与确认框背景遮罩 |
| `videoCanvasBackdrop` | `0xFF000000` (`#000000`) | `0xFF000000` (`#000000`) | 横屏远控会话 `SurfaceView` 纯黑衬底与 Letterbox 黑边底色 |
| `cursorFill` | `0xFFFFFFFF` (`#FFFFFF`) | `0xFFFFFFFF` (`#FFFFFF`) | 本地 0ms 叠加矢量光标主体高对比白填充 |
| `cursorStroke` | `0xFF0F172A` (`#0F172A`) | `0xFF0F172A` (`#0F172A`) | 本地 0ms 叠加矢量光标深色锐利外描边 |
| `hudSurface` | `0xC70A0C10` (`78% α`) | `0xC70A0C10` (`78% α`) | 横屏远控悬浮球、性能 HUD 微胶囊与底部组合键栏暗色玻璃底 |
| `hudBorder` | `0x24FFFFFF` (`14% α`) | `0x24FFFFFF` (`14% α`) | 横屏远控暗色浮层描边 |
| `hudForeground` | `0xFFF8FAFC` (`#F8FAFC`) | `0xFFF8FAFC` (`#F8FAFC`) | 横屏远控 HUD 与扩展键条前景字色 |
| `hudAccent` | `0xFF4ADE80` (`#4ADE80`) | `0xFF4ADE80` (`#4ADE80`) | 横屏 HUD 直连低延迟高亮指标色 |
| `osWindows` | `0xFF1D74F5` (`#1D74F5`) | `0xFF1D74F5` (`#1D74F5`) | 原创几何图标：Windows 蓝色四宫格窗口 |
| `osMacos` | `0xFF27272A` (`#27272A`) | `0xFF3F3F46` (`#3F3F46`) | 原创几何图标：macOS 极简显示器轮廓 |
| `osLinux` | `0xFFEA580C` (`#EA580C`) | `0xFFEA580C` (`#EA580C`) | 原创几何图标：Linux 暖橙终端符号 `>_` |
| `osOffline` | `0xFF9CA3AF` (`#9CA3AF`) | `0xFF6B7280` (`#6B7280`) | 离线设备图标降饱和灰 |

### 2.3 原生远程终端主题感知色板（对齐 `palette.rs`）

严禁终端画布写死纯黑背景导致浅色模式下突兀；终端网格统一读取主题色板：
- **基础终端表面**：
  - 浅色：`termBg = 0xFFFAFBFC`、`termFg = 0xFF1E293B`、`termCursor = 0xFF2563EB`、`termSelection = 0x2E2563EB`（18% α）
  - 深色：`termBg = 0xFF0F1218`、`termFg = 0xFFE2E8F0`、`termCursor = 0xFF60A5FA`、`termSelection = 0x473B82F6`（28% α）
- **ANSI 16 色索引表（`0..15`）**：
  - 浅色 `0..7`：`#1E293B`, `#DC2626`, `#15803D`, `#B45309`, `#1D4ED8`, `#7E22CE`, `#0E7490`, `#475569`
  - 浅色 `8..15`：`#64748B`, `#EF4444`, `#16A34A`, `#D97706`, `#2563EB`, `#9333EA`, `#0891B2`, `#0F172A`
  - 深色 `0..7`：`#1E2430`, `#F87171`, `#4ADE80`, `#FBBF24`, `#60A5FA`, `#C084FC`, `#22D3EE`, `#CBD5E1`
  - 深色 `8..15`：`#64748B`, `#FCA5A5`, `#86EFAC`, `#FDE047`, `#93C5FD`, `#D8B4FE`, `#67E8F9`, `#F8FAFC`
  - xterm `16..231`（6×6×6 立方体）与 `232..255`（24 级灰阶）统一在 `NnDeskPalette.resolveTerminalColor()` 内计算。

### 2.4 字号层级、圆角、触控尺寸与动效预算

- **字体栈**：普通 UI 采用系统默认无衬线体（Roboto / Noto Sans CJK SC）；`EndpointId`、`nnd1:` 票据、6 位验证码、网络延迟/帧率 HUD、文件速率与终端网格强制使用 `FontFamily.Monospace`（并开启 `fontFeatureSettings = "tnum"` 等宽数字防跳动）。
- **字号层级（`sp`）**：
  - `textMicro = 11.sp`（行高 `14.sp`）：底部导航栏标签、HUD 紧凑参数、粘滞键角标
  - `textXs = 12.sp`（行高 `16.sp`）：状态胶囊（`在线` / `LAN 直连`）、最后在线时间、文件大小与时间戳
  - `textSm = 13.sp`（行高 `18.sp`）：快捷工具标题、最近连接胶囊、终端会话页签、分段选择器
  - `textBody = 14.sp`（行高 `20.sp`）：表单输入、设置项标题、菜单行、按钮主文案
  - `textSubheading = 16.sp`（行高 `22.sp`，`FontWeight.SemiBold`）：设备卡片主机名、卡片分组标题、顶栏标题
  - `textTitle = 20.sp`（行高 `26.sp`，`FontWeight.SemiBold`）：一级区块大标题、登录卡主标题
- **圆角体系（同心圆角原则）**：
  - `radiusSm = 6.dp`（小标签、键盘单键圆角）
  - `radiusCtrl = 8.dp`（常规按钮、文本输入框、分段切换器）
  - `radiusCard = 12.dp`（设备卡片、远程协助连接卡、设置分组卡片）
  - `radiusSheet = 20.dp`（底部抽屉与横屏侧滑控制中心抽屉圆角）
  - `radiusPill = 999.dp`（状态胶囊、最近连接胶囊、贴边悬浮球）
- **触控热区与布局预算（`dp`）**：
  - **最小触控热区：`minTouchTarget = 48.dp`**（所有主控台按钮、图标入口、卡片更多菜单 `⋮`、快捷工具、开关行、文件行操作按钮均必须满足 `>= 48dp × 48dp` 触控边界）。
  - 主控台顶栏高度：`56.dp`；底部三栏导航高度：`64.dp`（叠加系统底部手势栏 `navigationBarsPadding()`）。
  - 页面水平安全内边距：`16.dp`（大屏/折叠屏展开态内容区水平居中，最大宽度约束 `600.dp`）；卡片间距：`12.dp`；分组间距：`16.dp`。
  - 横屏扩展快捷栏高度：`42.dp`（紧贴软键盘上方，单键视觉高 `34.dp`、最小宽 `44.dp`、键间距 `4.dp`，兼顾不遮挡远端画面与盲敲准确率）。
- **动效预算（`140ms` 铁律）**：
  - 全局标准过渡时长：`UI_TRANSITION_DURATION_MS = 140`（`FastOutSlowInEasing`，用于卡片手风琴展开、Tab 切换、抽屉滑入滑出、悬浮球松手贴边吸附、粘滞键状态切换）。
  - 悬浮球闲置半隐延迟：`3000ms` 无触碰后以 `140ms` 过渡将不透明度由 `0.92f` 降至 `0.42f` 并向贴边方向轻收 `10.dp`。
  - **减动效门禁**：同时尊重系统无障碍动画缩放（`ANIMATOR_DURATION_SCALE == 0f`）与应用设置「减少动态效果」，命中任一条件时所有过渡时长降为 `0ms`。

---

## 3. 竖屏底部三栏主控台规范（`ui/console/*`）

主控台默认竖屏（支持系统自动旋转适配折叠屏/平板），全屏开启 Edge-to-Edge 沉浸式边衬，底部固定三栏导航：**`设备` | `远程协助` | `我的`**。

```text
‹  设备详情                         ☆  ⋮
┌────────────────────────────────────┐
│ [OS] 家里电脑  ● 在线               │
│      Windows · 局域网发现           │
│ [ 连接桌面 ]      [ 观看模式 ]       │
└────────────────────────────────────┘
快捷工具
[ 文件传输  › ]       [ 远程终端  › ]
[ 端口映射  › ]       [ 电源与运维 › ]
常用应用                     刷新应用
[ 应用名称    ]       [ ＋ 添加应用  ]
```

### 3.1 Tab 1：「设备」列表页（`DevicesTabScreen`）与独立设备详情页（`DeviceDetailScreen`）

- **设备列表页（`DevicesTabScreen`）**：
  - 顶栏（`56.dp`）：左侧 `24.dp` 2B 徽标 + `nnDesk` 品牌字样；右侧 `[口令快连]` 与静默旋转 `[刷新]`；若存在活跃远控会话则紧贴展示 `正在远控 <设备名> · 点击返回画面 [断开]`。
  - 清爽展示 `role == Host` 受控电脑卡片（按 `已收藏 ★ → 在线 → 离线` 排序，手机主控节点绝不混入），并在列表下方顺滑衔接同 Wi-Fi 实时发现的 **`局域网已发现电脑`** 快捷卡片；空状态卡片视觉重心舒展，无顶部大片空白失衡。
  - 点击任意电脑卡片平滑进入全屏 **独立设备详情页（`DeviceDetailScreen`）**：
    1. 顶栏高 56，包含返回、`设备详情`、收藏与管理菜单。只有另一台设备的活跃会话才显示跨设备返回横幅。
    2. 设备指挥卡使用 `surface`、12 圆角与 1 像素密度单位的 `border`。正文使用 `surfaceSubtle`，顶栏底部以 `border` 分隔。设备名旁的 OS 图标、状态胶囊和远端工具共用可达性判定（发现在线或当前设备有本机会话）。元数据展示操作系统、来源、局域网地址或短节点 ID，以及已配置的 WoL。活跃会话在卡片底部显示阶段和端到端加密提示。在线胶囊使用透明绿底、细描边、绿点和 `success` 绿字，离线使用中性灰。
    3. 当前会话显示返回与断开，在线可连接或观看。离线且已配 WoL 可发送唤醒并修改配置，未配时显示禁用的离线按钮与配置入口。交互热区至少 48dp／pt。
    4. `快捷工具` 固定两列，分别进入文件传输、远程终端、端口映射及电源与运维。端口映射依赖在线客户端。运维抽屉支持锁屏、配置 WoL、离线时唤醒已配设备，重启与关机均需确认。远端拒绝凭据时，自动撤销该设备与端点此次提交的缓存值，下次操作重新请求输入。管理菜单也可主动清除凭据。
    5. `常用应用` 的水平微卡内含 32dp／pt 分类图标，在线运行项标绿点。手机两列，宽视口三列。刷新只在图标处显示进度并遵循减动效设置。满 8 项出现搜索，支持清空无匹配的查询。离线仍可添加和长按删除自定义路径，刷新错误可手动重试。

### 3.2 Tab 2：「远程协助」页（`RemoteAssistScreen`）

聚焦“最快速度连上一台不在设备簿里的电脑”，自上而下采用清爽三段式：

1. **焦点口令智能连接卡（`surface` 圆角卡）**：
   - 卡片标题行：`远控伙伴电脑` + 右侧轻量胶囊按钮 **`粘贴识别口令`**（高 `32.dp`，触控热区 `48.dp`）；
   - **单框粘贴智能拆填**：
     - 第 1 行输入框：占位提示 `粘贴完整分享口令 / nnd1:票据 / EndpointId`（带清空 `[×]`）；当用户点击「粘贴识别口令」或直接在框内粘贴整段文本（如微信发来的 `【nnDesk 远程协助】连接票据：nnd1:xxxx 验证码：847 291`）时，前端即时解析拆出 `nnd1:...` 票据填入第 1 框，并将 6 位数字验证码自动填入第 2 框，同时给出轻提示“已自动识别连接票据与验证码”；
     - 第 2 行输入框：占位提示 `6 位临时验证码 或 无人值守密码`（等宽字体展示，支持密码眼睛显隐切换）；
     - 底部全宽实心苹果蓝主按钮：**`发起连接 →`**（高 `48.dp`，凭证非空时可点；连接握手中原位切换为进度微环 + `正在建立连接… [取消]`，严禁全屏死锁无法取消）。
2. **最近连接快捷胶囊区**：
   - 仅在存在历史连接记录时展示；标题行 `最近连接` + 右侧 `清空`（二次确认）；
   - 胶囊流式排布（`FlowRow`），展示备注名或安全截断的等宽 ID（含收藏星标标识），单击一键回填上方输入框，胶囊右侧附独立关闭/更多操作支持“保存到设备列表”或“移除单条”。
3. **Wi-Fi 局域网附近电脑（mDNS 实时发现卡）**：
   - 标题行：`局域网附近设备` + 右侧 `LAN 自动发现` 状态标；
   - **省电与权限铁律**：仅在「远程协助」页面处于前台可见且本机已连接 Wi-Fi 时持有 `WifiManager.MulticastLock`，离开本 Tab 或应用退至后台立即释放组播锁；
   - 设备行（最小高 `56.dp`）：在线绿点 + 原创几何 OS 图标 + 电脑主机名 + `accentSoft` 蓝底轻标签 `LAN 直连` + 右侧轮廓按钮 `连接`；
   - 空状态：未连接 Wi-Fi 时安静提示“连接同一 Wi-Fi 后可自动发现局域网内的 nnDesk 电脑”；已连 Wi-Fi 暂未发现时安静提示“暂未发现同网段开启局域网发现的电脑”。

### 3.3 Tab 3：「我的」与设置页（`ProfileSettingsScreen`）

所有设置项实时持久化生效，绝不放置任何“敬请期待”或无效假开关：

1. **自建服务器与账号同步卡**：
   - **未登录态**：内联提供 `自建服务器地址` 输入框（带协议校验与右侧 `测试连通性` 按钮，异步实测展示如 `连通正常 · 18 ms` 或具体失败原因）、`用户名`、`密码` 输入框，主按钮 **`登录并同步电脑`** 与文本切换 **`注册新账号`**；卡片底部小字提示“不登录账号也可正常使用局域网直连与口令远程协助”。
   - **已登录态**：展示当前账号名、所连服务器地址、已同步受控电脑台数，提供 **`立即同步`** 与危险红 **`退出登录`**（二次确认提示“退出后将从服务端解绑本手机免密信任凭证”，确认后调用服务端 `DELETE` 接口闭环吊销）。
2. **远控与交互默认偏好分组**：
   - `外观主题`：`跟随系统 | 浅色 | 深色` 三段切换；
   - `减少动态效果`：开关（默认跟随系统减动效偏好）；
   - `默认操控模式`：`鼠标指针（推荐） | 触屏直点`；
   - `进入远控自动横屏`：开关（默认开启）；
   - `进入远控默认开启声音`：开关（默认开启）；
   - `粘贴板口令自动拆填`：开关（默认开启，仅在主动聚焦口令框或点击粘贴按钮时解析）。
3. **网络、安全与诊断分组**：
   - `中继传输策略`：`自动（P2P 直连优先） | 仅直连（禁用中继） | 强制加密中继` + 可选自定义 `iroh-relay` URL；
   - `本机主控节点标识`：等宽单行缩略显示本机 `EndpointId`，点击一键复制（用于服务端白名单排障核对）；
   - `导出诊断日志`：一键打包脱敏运行日志并调起系统原生分享面板；底部安静展示版本号（如 `nnDesk Mobile v0.1.0`）。

---

## 4. 横屏沉浸式远控会话窗规范（`ui/session/*`）

远控会话视窗聚焦移动端核心操控体验：全屏纯黑底 `#000000` 衬托远端桌面，零常驻顶栏遮挡，所有高频控制一触即达。

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│                                                      [P2P · 11ms · 60fps]    │ <- 可选穿透式微胶囊 HUD
│                                                                              │
│                         远端电脑桌面 SurfaceView 零拷贝硬解画布                 │
│                           （本地 0ms 光标层精准叠加渲染）                   ╭──┤
│                                                                           │2B│ <- 贴边半透明可吸附悬浮球
│                                                                           ╰──┤    (闲置 3s 降透轻收)
├──────────────────────────────────────────────────────────────────────────────┤
│ [Ctrl][Alt][Win][Shift] │ [Esc][Tab][←][↑][↓][→][Del] │ [C+C][C+V][A+Tab][⌄] │ <- 唤起键盘时紧贴 IME 顶缘 (42dp)
└──────────────────────────────────────────────────────────────────────────────┘
```

### 4.1 视口几何、`SurfaceView` 生命周期与无级缩放

- **横屏沉浸与挖孔避让**：进入会话自动请求 `SENSOR_LANDSCAPE` 并隐藏状态栏与导航栏（边缘内滑短暂唤出透明系统栏）；远端视频画布居中按原始宽高比等比缩放（`1.0x` 完整展示无裁切），悬浮球、HUD 与侧滑抽屉严格应用 `displayCutoutPadding()` 避开摄像头挖孔。
- **零黑屏硬解绑定契约**：
  - `surfaceCreated` / `surfaceChanged`：立即向 Rust 共享内核提交 `Surface` 启动 `AMediaCodec` 超低延迟硬解并触发关键帧请求；
  - `surfaceDestroyed`（锁屏、切后台、旋转重建）：**必须在回调返回前同步通知内核解绑释放 `ANativeWindow` 与解码器**，杜绝野指针崩溃；重回前台重建后自动请求 IDR 帧秒速恢复画面；
  - 帧流经 `MobileFrameRecoveryGate` 统一检测 `frame_seq` 断档，丢包或乱序导致参考链破损时立即冻结破损 P 帧并请求 IDR 自愈。
- **双指缩放与坐标反算精度**：
  - 支持 `1.0x – 4.0x` 以双指中心点为锚点的平滑捏合缩放与平移（平移严格夹紧在远端画面有效边界内，缩小回 `<= 1.02x` 时自动磁吸归位 `1.0x` 居中）；
  - 坐标映射统一经过 `RemoteViewportTransform`：扣除上下/左右 Letterbox 黑边后精确归一化至 `[0.0, 1.0]`，保证任意放大倍率下触屏直点与光标悬停位置 **100% 像素级对齐**。

### 4.2 三态操控引擎与手势映射矩阵（`TouchGestureEngine` + `CursorOverlay`）

| 用户动作 / 维度 | 鼠标指针模式（默认推荐） | 触屏直点模式（Touch Direct） | 观看模式（View-Only 防误触锁） |
| --- | --- | --- | --- |
| **本地光标显示** | **本地 `Canvas` 0ms 实时绘制**（支持箭头、I-Beam、手型、十字、双向调整及远端自定义 RGBA 光标位图，精确对齐热点偏移，无双光标） | 隐藏常驻鼠标指针（点击处可选展示 `140ms` 轻量触点涟漪） | 隐藏光标；悬浮球显示醒目小锁角标 |
| **单指滑动** | **相对位移 + 分段速度加速度曲线**：慢速 `<0.4dp/ms` 保持 `1:1` 像素级微调点小按钮；快速滑动平滑加速至 `2.8x` 轻松跨屏；画布放大且光标抵边时自动平滑推屏 | 在触点位置按下左键并跟随手指做绝对坐标连续拖拽 | 仅当画布放大（`>1.0x`）时平移查看画面；`1.0x` 下忽略且不发任何远端事件 |
| **单指轻点** | 在当前光标热点位置发送 **左键单击** | 将手指触点反算为远端绝对坐标并发送 **左键单击** | 完全屏蔽，**不弹报错打扰观看** |
| **单指双击** | 在当前光标位置发送 **左键双击** | 在触点绝对坐标发送 **左键双击** | 完全屏蔽 |
| **双击第二下按住滑动** | **左键按下拖拽（Tap-and-Hold Drag）**：触发轻触觉反馈，适合框选文件、拖窗口、选文字，松手立即释放左键 | 等同单指直接拖拽 | 完全屏蔽 |
| **右键单击** | **双指同时轻点** 或 **单指原地长按 `450ms`**（伴随明确 `LongPress` 震动反馈） | **单指原地长按 `450ms`**（伴随 `LongPress` 震动反馈，在触点处弹右键） | 完全屏蔽 |
| **双指同向滑动** | 在当前光标位置发送平滑 **垂直 / 水平鼠标滚轮** | 在双指中心点发送平滑 **鼠标滚轮** | 完全屏蔽滚轮注入 |
| **双指张合捏合** | `1.0x – 4.0x` 无级缩放远端画布视口 | `1.0x – 4.0x` 无级缩放远端画布视口 | `1.0x – 4.0x` 无级缩放远端画布视口 |
| **蓝牙/USB 物理键鼠** | 自动识别 `SOURCE_MOUSE` 与物理按键，直通硬件指针/左右中键/滚轮，收起软键盘 | 自动直通物理鼠标与键盘事件 | 物理键鼠同样被安全锁拦截，不发往远端 |

### 4.3 贴边半透明悬浮球（`FloatingControlBall`）与控制中心抽屉（`ControlCenterSheet`）

- **贴边悬浮球交互**：
  - 视觉尺寸 `44.dp × 44.dp`（触控热区 `48.dp × 48.dp`），采用 `hudSurface` 暗色玻璃圆底 + `1.dp hudBorder` 细亮边，中心展示 2B 徽标，右下角嵌 `8.dp` 实时链路状态圆点（`#22C55E` P2P 流畅 / `#F59E0B` 中继或弱网 / `#F87171` 重连中；观看模式下叠加小锁标）；
  - 支持沿屏幕两侧自由拖拽调节高度（持久化记忆用户习惯高度），松手 `140ms` 自动吸附至最近左/右边缘；无操作 `3000ms` 后自动降透至 `0.42f` 并向屏幕边缘半隐收起 `10.dp`，单击直接呼出控制中心抽屉。
- **毛玻璃控制中心抽屉（`ControlCenterSheet`）**：
  - 横屏从悬浮球所在侧（默认右侧）滑出宽 **`336.dp`**、圆角 `20.dp` 的高密度面板（`popupSurface` + `1.dp popupBorder`）；竖屏切换为底部 `ModalBottomSheet`（最大高 `82%` 屏高）。
  - 分区排布（整面板清爽紧凑，全部开关真实生效）：
    1. **连接头栏**：设备名称 + `P2P 直连` / `RELAY 中继` 胶囊 + 实时 `RTT ms · FPS · 分辨率` + 右侧危险红胶囊按钮 **`退出远控`**；
    2. **操控模式三选一分段条（`48.dp` 高）**：`鼠标指针` | `触屏直点` | `观看模式`；
    3. **高频工具五宫格（每格 `>=48dp` 热区）**：`软键盘` | `发送剪贴板` | `文件传输` | `远程终端` | `横竖屏切换`；
    4. **屏幕与显示适配**：
       - 多屏幕胶囊条：`显示屏 1` / `显示屏 2` / `+ 虚拟屏`（虚拟屏胶囊右侧带 `×` 一键销毁，退出会话时底层亦自动兜底回收）；
       - **`自适应手机屏幕比例`** 开关（开启后请求远端匹配当前手机横屏比例，关闭还原物理原始分辨率）+ 远端系统缩放快捷档（`100% / 125% / 150% / 200%`）；
    5. **画质与高刷帧率**：
       - 画质档位：`自动 | 原画 | 超清 | 流畅`；
       - 帧率档位：`30 | 60 | 90 | 120 fps`（读取本机屏幕真实最高支持刷新率动态展示，不虚标本机不支持的档位）；
       - `强制使用安全中转` 开关（跨网丢包时手动切中继）；
    6. **声音与隐私安全**：
       - `远端声音` 开关、`麦克风语音` 开关（动态申请 `RECORD_AUDIO` 权限，被拒时给出清晰中文指引，绝不闪退）；
       - `被控端静音运行`、`被控端防窥黑屏`、`结束远控后自动锁屏`；
       - 底部快捷指令：`发送 Ctrl+Alt+Del`、`显示性能悬浮窗 (HUD)`。

### 4.4 底部电脑组合键粘滞扩展栏（`ExtendedShortcutBar`）与防卡键闭环

- **触发与贴合位置**：当用户唤起系统输入法（IME）或开启固定快捷栏时，紧贴 `imePadding()` 顶缘展示高 **`42.dp`** 的暗色玻璃扩展栏（`hudSurface` 底 + 顶缘 `1.dp hudBorder`）。
- **键位排布（按移动端高频操作提炼）**：
  - **左侧粘滞修饰键区**：`Ctrl` | `Alt` | `Win`（连接 macOS 主机时显示 `Cmd`）| `Shift`
  - **中部高频控制与方向区**：`Esc` | `Tab` | `←` `↑` `↓` `→` | `Del` | `Enter`
  - **右侧横向滑动组合胶囊区**：`Ctrl+C` | `Ctrl+V` | `Ctrl+X` | `Ctrl+Z` | `Ctrl+A` | `Alt+Tab` | `F1`–`F12` | 最右端固定 `[收起 ⌄]`
- **修饰键三态粘滞规则**：
  1. **未激活（`Idle`）**：弱半透按键底，普通文字；
  2. **单次粘滞（`Latched`，单击触发）**：`accentSoft` 蓝透底 + `1.dp accent` 描边 + 右上蓝点；当用户敲击下一个普通键或点击远端桌面完成一次组合点击（如 `Ctrl + 左键`）后，**自动发送抬起并归位 `Idle`**；
  3. **常驻锁定（`Locked`，`300ms` 内双击触发）**：实心 `accent` 苹果蓝底 + 纯白文字 + 小锁微标，支持连续多次组合操作；再次单击立即发送抬起并归位 `Idle`。
- **零卡键绝对红线（Zero Stuck Keys）**：
  - 在 Composable `DisposableEffect` 销毁、Activity `ON_PAUSE` / `ON_STOP`、打开控制中心/文件传输浮层、切入观看模式、网络断线重连或前台服务 `onTaskRemoved` 任一路径触发时，**必须立即清空全部本地粘滞状态并调用 `bridge.releaseAllModifiers()`**。

---

## 5. 原生远程终端与流式双向文件传输规范（`ui/tools/*`）

两项生产力工具均支持 **双入口无缝复用**：既可从独立设备详情的「快捷工具」**免视频流轻量秒开**，也可在横屏远控桌面内通过「控制中心」随时呼出覆盖层。

### 5.1 原生高性能远程终端（`RemoteTerminalScreen`）

- **零 WebView 原生绘制**：基于 Compose `Canvas` 直接绘制 Rust `TerminalScreenGrid` 字符矩阵、前景色/背景色、粗体/下划线与闪烁块状/竖线光标，读取 §2.3 主题感知终端色板。
- **顶部紧凑多会话栏（`48.dp` 高）**：
  - `[← 返回]` + 中部可横向滚动的持久化会话标签（上限 **5 个命名会话**，展示如 `pwsh #1`、`bash #2`，支持单击秒切、长按重命名、点击 `×` 销毁会话；断线重连无缝回放服务端历史缓冲）+ `[+]` 新建会话按钮（可选默认 Shell / PowerShell / CMD）+ 右侧 `[粘贴]` 快捷按钮（`48.dp` 热区）。
- **移动端顺手交互**：
  - **动态 PTY `(cols, rows)` 自适应**：监听画布可视宽高（扣除软键盘 `imePadding()` 与快捷栏高度！）除以等宽字符单元像素尺寸，经 `120ms` 防抖自动通知远端 PTY `resize`，确保软键盘弹出时命令行提示符永远不被遮挡；
  - **双指捏合缩放字号**：`10.sp – 20.sp`（默认 `13.sp`），缩放中居中轻浮窗显示当前 `sp` 数值；
  - **滚屏与复制粘贴**：单指上下惯性滑动查看历史输出（离底超过 3 行时右下角浮现 `↓ 底部` 胶囊）；长按拖拽高亮字符选区并弹出 `[复制选中]` 胶囊；完美兼容手机中文输入法整句输入与语音转文字输入。
- **底部极客终端快捷栏（`TerminalShortcutBar`，高 `42.dp`，紧贴软键盘上方）**：
  - 左起依次排布：`Esc` | `Tab`（自动补全）| `Ctrl`（三态粘滞）| `Ctrl+C`（中断信号）| `Ctrl+D`（EOF）| `Ctrl+L`（清屏）| `↑` `↓`（历史命令翻阅）| `←` `→` | `/` `-` `|` `~` `_` `*` `&` `>` 常用极客符号 + 右端 `[键盘显隐]`。

### 5.2 流式双向文件浏览与传输（`FileTransferScreen` & `TransferQueueSheet`）

- **形态适配**：首页直入时采用全屏竖屏视图；横屏远控会话内呼出时采用右侧宽 **`380.dp`** 的半模态抽屉（左侧保留远端桌面实时画面，点击遮罩或返回键即可收起）。
- **远端电脑目录浏览器（`RemoteFileBrowser`）**：
  - **路径面包屑导航栏（`48.dp` 高）**：左侧 `[↑ 上级]` 按钮 + 中部可点击横向滚动面包屑（如 `盘符列表 › C: › Users › kong › Desktop`）+ 右侧 `[排序]`（文件夹始终置顶，支持按名称/大小/修改时间切换）与 `[↻ 刷新]`；
  - **文件列表行（最小高 `54.dp`）**：左侧类型几何图标（文件夹、图片、文档、代码、压缩包、音视频）+ 中部双行信息（第 1 行文件名采用中间省略保留后缀扩展名；第 2 行等宽展示大小与修改时间）+ 右侧 `48.dp` 下载/勾选操作区；支持单击文件下载至手机、长按进入多选批量下载模式。
- **底部双动作栏与实时传输队列抽屉（`TransferQueueSheet`）**：
  - **常驻底栏（`64.dp` + 安全距）**：左侧展示实时队列摘要胶囊（空闲时显示 `传输队列 (0)`，活跃时显示动态速率如 `↑↓ 2 项传输中 · 31.4 MB/s`，点击上拉展开 `TransferQueueSheet`）；右侧放置实心苹果蓝主按钮 **`+ 上传文件`**（调用系统 `OpenMultipleDocuments` 支持一次多选手机照片/视频/文档直传当前远端目录）。
  - **队列任务项与完整性背书**：
    - 每条任务清晰展示：`↑ 上传 / ↓ 下载` 方向徽标、文件名、平滑进度条（`accent` 色）、实时速率 `MB/s` 与 `已传 / 总计`；
    - 传输校验通过后右侧展示醒目绿色 **`✓ BLAKE3 已校验`** 徽标（下载完成项附 `[打开/分享]` 快捷入口）；
    - 网络中断或传输异常失败时保留同目录 `<filename>.nndpart` 已落盘分片与原 `TransferId`，点击「重试」自动从已落盘字节偏移发起真断点续传；仅当用户二次确认取消任务或点击「清空已完成/已取消」时立即清理 `.nndpart` 暂存文件。

### 5.3 本地 TCP 端口映射（`PortForwardScreen`）

- 支持从设备详情页 `快捷工具 → 端口映射` 全屏直入，或在远控会话内以 `380.dp` 右侧抽屉呼出。
- 内置 `Web 5173 / Web 8080 / Web 3000 / SSH 22 / RDP 3389 / MySQL 3306 / Redis 6379` 常用服务一键模板胶囊，对 `<1024` 特权端口（如 `22 → 10022`）及本地占用冲突自动推荐空闲端口，支持一键复制本地地址与一键调起手机浏览器预览远端 Web 页面。

---

## 6. 全链路异常与状态闭环矩阵（移动端专项）

| 场景 / 异常 | UI 展示位置与行为 | 必须保证的底层与体验闭环 | 严禁行为 |
| --- | --- | --- | --- |
| **多阶段建连握手中** | 发起按钮原位加载态或会话画布居中轻卡片 | 实时展示真实阶段（`寻址中 → P2P 打洞 → 身份鉴权 → 请求首帧`）及可立即响应的 **`[取消]`** 按钮 | 假百分比进度条、点击取消后后台仍残留协程或连接句柄 |
| **Wi-Fi ↔ 5G 移动切网** | 会话画布顶缘非阻塞胶囊横幅 | `NetworkChangeMonitor` 捕获网络切换立即调 `notifyNetworkChanged()`；画面保留最后一帧轻暗化并显示 `网络切换，正在重连… [立即重试] [退出]`，同时立即释放远端修饰键 | 直接闪退回首页、黑屏死等无提示或旧按键卡死在远端 |
| **手机锁屏 / Home 键退后台** | `RemoteSessionForegroundService` 常驻通知 + 恢复前台自愈 | 退后台瞬间 `surfaceDestroyed` 同步停硬解 + 释放修饰键；通知栏提供 `返回远控` 与 `立即断开`；用户划掉卡片触发 `onTaskRemoved` 时立即断开远端会话并回收虚拟屏 | 退后台触发 `Surface` 崩溃、划掉进程后被控电脑仍残留连接与虚拟屏 |
| **认证失败 / PIN 错误** | 口令卡片内联错误提示条（`dangerSoft` 底） | 明确中文原因（`验证码已过期或错误`、`对方未开启远程协助`、`连接频率受限`），保留已输入票据方便修改 PIN 重试 | 弹出裸英文堆栈码或后台死循环自动重连触发服务端封禁 |
| **权限按需申请被拒** | 触发点附近非阻塞提示条（如开启麦克风 / Android 13+ 通知权限） | 仅在用户主动点按对应功能时申请；被拒后功能优雅回退关闭态并给出“前往系统设置开启”入口，远控主流程不受任何影响 | 冷启动一上来连环弹窗索要录音/存储权限，或拒绝后闪退 |
| **同账号新设备接管会话** | 被控端与移动端展示带接管确认按钮的原生提示 | 通过 `FEAT_SAME_ACCOUNT_TAKEOVER` 协商并经用户确认后释放旧槽位、切换至新会话，原控制端明确提示已被同账号接管并停止后台重连 | 静默互踢、无限重连抢槽位或留下僵尸虚拟屏 |

---

## 7. 视觉与真机/模拟器验收清单（供 `@android-qa` 核验）

1. **零硬编码审计**：扫描 `ui/console/**`、`ui/session/**`、`ui/tools/**` 确认零 `Color(0x...)` 散落，浅色模式与深色模式切换时顶栏、卡片、快捷工具、连接框、控制中心抽屉、终端画布与文件传输列表对比度全部清晰达标。
2. **三栏主控台闭环**：`设备` 页不含手机自身节点、可从设备卡进入详情并使用快捷工具；`远程协助` 页支持 `nnd1:` 整段口令智能拆填且**无“手机被控”假卡片**；`我的` 页可真实连通自建 `nndesk-server` 登录/同步/吊销退出。
3. **横屏远控与系统韧性**：`SurfaceView` 硬解画面无黑屏、本地光标零双影、鼠标指针/触屏直点/观看模式三态切换准确、悬浮球可拖动贴边半隐、底部粘滞组合键好点不挡视线，且按 Home 键退后台再返回前台画面秒恢复、远端零卡键。

---

## 8. iOS / iPadOS 原生客户端（`xtool` 方案 B）架构与 Apple HIG 专项规范

iOS / iPadOS 客户端位于 [`../ios/`](../ios/)，与 Android 客户端共享同一套 `nndesk-mobile-core` Rust 核心库及 §2 语义设计令牌，采用 **`xtool`（声明式 SwiftPM 打包）+ WSL2 Swift 6 全栈测试先行 + `macssh` 真机/模拟器签名终验** 的现代无 Xcode 锁死工程体系。

### 8.1 `xtool` 双模工程架构与合规系统权限

1. **五层模块化拆分（单文件严格 `<= 500` 行）**：
   - `NnDeskMobileCoreFFI` & `NnDeskMobileCore`：UniFFI 生成的 Swift 绑定与实时音视频 C-ABI 伞头（`c_media_bridge.h`）；`Package.swift` 在存在 `Frameworks/NnDeskMobileCoreFFI.xcframework` 时自动走零 `unsafeFlags` 的 `.binaryTarget` 供 `xtool` 签名打包，在 WSL2 Linux 设置 `NNDESK_SWIFT_HOST_FFI=1` 时自动切换链接本地 `libnndesk_mobile_core.a` 执行真机级跨语言 E2E 联调；
   - `NnDeskIOSCore`：零 UIKit/SwiftUI 依赖的纯 Swift 6 核心层，承载色彩/度量令牌真值表、`AnnexBNalConverter`（H.264/HEVC `Annex-B -> AVCC/HVCC` 解析）、`SessionViewportMath`、7 态 `PointerGestureMachine`、`StickyModifierMachine`、`ImeInputArbiter` 与五大 `@MainActor` 状态容器（`ConsoleStore` / `RemoteSessionStore` / `TerminalStore` / `FileTransferStore` / `PortForwardStore`）；
   - `NnDeskIOSMedia` & `NnDeskIOSPlatform`：封装 `VideoToolbox` / `AVSampleBufferVideoRenderer` 硬解、`AVAudioEngine` 硬实时音频、Keychain 主密钥、Bonjour / `NWPathMonitor` 网络监测与安全作用域文件流；
   - `NnDeskApp`：原生 SwiftUI 界面层（`App/`、`Theme/`、`Components/`、`Console/`、`Session/`、`Tools/`），统一以 `#if canImport(SwiftUI) && canImport(UIKit)` 条件编译隔离，并在 `NnDeskIOSApp.swift` 保留精简 Linux 可执行编译桩确保 `swift build` 全量零错误通过。
2. **免费个人证书签名兼容与安全存储自愈**：
   - `Resources/NnDeskApp.entitlements` 保持纯净空字典，绝不声明免费 Apple Developer 个人账号禁止签名的受限私有项（如 `com.apple.developer.networking.multicast` 或未授权 `keychain-access-groups`）；局域网发现统一通过 `Info.plist` 的 `NSLocalNetworkUsageDescription` + `NSBonjourServices`（`_nndesk._tcp`、`_iroh._udp`）驱动 `NWBrowser`；
   - `KeychainMasterKeyProvider` 采用 `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` 硬件级保护，并结合应用沙盒首次安装标记文件识别“卸载重装后沙盒 Vault 已清空但旧 Keychain 条目残留”的生命周期场景，平滑轮换新主密钥，根绝重装后解密死锁。

### 8.2 Apple HIG 视觉映射与 iPhone / iPad 自适应布局

1. **唯一色板真值与 `UIWindowScene` 明暗同步（`Theme/`）**：
   - `NnDeskPalette.swift` 是全 iOS 仓**唯一**将 `NnDeskRgba` 转换为 `SwiftUI.Color` 与 `UIColor` 的文件，业务视图零 `Color(red:...)` / `UIColor(...)` / `#colorLiteral`；
   - `NnDeskThemeScope` 同时注入 SwiftUI `.preferredColorScheme` 并在主线程同步当前活跃 `UIWindowScene.windows` 的 `overrideUserInterfaceStyle`（`.unspecified` / `.light` / `.dark`），确保弹出原生 `.sheet`、`confirmationDialog`、`UIDocumentPicker` 或 `SFSafariViewController` 时状态栏图标与弹窗底色零串色隐身；同时联合读取 `@Environment(\.accessibilityReduceMotion)` 与应用内「减少动态效果」偏好控制 `140ms` 动画门禁。
2. **设备详情页视口自适应（`Console/DeviceDetailView.swift` & `QuickLaunchGridSection.swift`）**：
   - 详情页遵循 §3.1。横向常规尺寸类或宽度达到 560pt 时，常用应用为三列。凭据按设备记录和端点驻留当前账号的内存，匹配本机会话或同账号信任时可免输入。
3. **横屏沉浸视口、推屏避让与零双发中文输入（`Session/`）**：
   - 进入远控默认启用 `.persistentSystemOverlays(.hidden)` 自动隐去底部 Home Indicator、避让灵动岛安全区，并按偏好调用 `UIWindowScene.requestGeometryUpdate(.iOS(interfaceOrientations: .landscape))` 平滑切入横屏，退出会话恢复竖屏；
   - 上层独立 `.clipped()` 视口容器共置硬解视频层、0ms 本地矢量/RGBA 位图光标与触控手势层；呼出内置紧凑 PC 虚拟全键盘或系统输入法时，视口跟随当前光标热点自动推屏上移避让，且光标严格裁剪在视口内绝不穿透覆盖下方键盘；
   - 自定义 `UIControl: UIKeyInput, UITextInput` 输入桥：`hasText` 恒返回 `true` 确保空缓冲下退格键永不失效，`setMarkedText` 仅刷新拼音组词预览胶囊绝不提前发包，`insertText` 单次精确提交上屏文本，外接物理键盘通过 `pressesBegan` 按 `UIKeyboardHIDUsage` 直发 USB HID 键码。

### 8.3 零拷贝硬解视频、零锁平面音频与安全作用域断点续传

1. **锁外投递 + `sampleBufferRenderer` 零拷贝硬解**：
   - Rust `SessionMediaEngine` 经 `MobileFrameRecoveryGate` 执行帧序号断档冻结与 IDR 自愈，在锁内补齐 `VPS/SPS/PPS` 后先显式 `drop(guard)` 释放互斥锁，再在锁外通过 `MobileVideoFrameSink` 回调 Swift 高优串行队列，根绝跨 FFI 回调重入死锁与 QUIC 接收泵反压；
   - Swift `AnnexBNalConverter` 解析参数集构建 `CMVideoFormatDescription` 并将 NAL 封装为 4 字节大端 AVCC/HVCC `CMSampleBuffer`（完整保留 `00 00 03` 防竞争字节），统一送入 iOS 17+ 非废弃 **`AVSampleBufferDisplayLayer.sampleBufferRenderer`**（附加 `kCMSampleAttachmentKey_DisplayImmediately = kCFBooleanTrue`，全仓零废弃 `layer.enqueue` 调用）；
   - 监听 `willResignActive` / `didEnterBackground` 同步 `detachVideoSink()` 停喂；`didBecomeActive` 若检测 `status == .failed || requiresFlushToResumeDecoding`，先 `flush(removingDisplayedImage: false)` 再 `attachVideoSink()` 触发 Rust 免节流 `IdrReason::DecoderReset`，彻底消除切后台返回黑屏（`kVTInvalidSessionErr -12903`）。
2. **CoreAudio 硬实时零锁平面浮点音频**：
   - 播放链路：`AVAudioSourceNode` 固定 `48kHz / 2ch / Float32 non-interleaved` 渲染回调直接调用零 `Mutex`、零堆分配 C-ABI `nndesk_audio_pull_f32_planar` 填充左右声道平面指针；销毁会话时严格先停 `AVAudioEngine` 并移除节点，再调用 `nndesk_audio_release_handle` 杜绝并发悬垂指针；
   - 对讲链路：`inputNode.installTap(format: nil)` 动态适配蓝牙耳机（AirPods `16kHz/24kHz`）原生硬件输入格式，经 `AVAudioConverter` 实时重采样为 `48kHz` 单声道 `Int16` 后推入 `nndesk_audio_push_mic_pcm16`。
3. **安全作用域 `64KiB` 流式读写与原 `TransferId` 断点续传**：
   - 通过 `startAccessingSecurityScopedResource` 与 `NSFileCoordinator` 兼容“文件”App 本地目录及 iCloud Drive 按需下载，全程以 `64KiB` 分块流式传输；
   - 下载写入 `<filename>.nndpart` 临时文件，异常中断时保留已落盘数据与原 `TransferId` 供一键断点续传，整文件 `BLAKE3` 校验一致后原子转正，确保大文件弱网传输既不爆内存也不重头再来。
