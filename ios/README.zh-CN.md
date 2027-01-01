<!-- @author kongweiguang -->

# nnDesk iOS / iPadOS 原生客户端（`xtool` + Swift 6）

[English](README.md) · **简体中文**

本目录承载 **nnDesk iOS / iPadOS 原生纯主控客户端**，基于 **Swift 6 + SwiftUI + `xtool`（无 Xcode 工程文件声明式构建）** 打造，与 Android 客户端共享同一套 `../rust/crates/nndesk-mobile-core` Rust 核心引擎，严格遵循 [`../docs/design-mobile.md`](../docs/design-mobile.md) 的视觉与交互规范。

---

## 一、目录结构与模块职责

```text
ios/
├── xtool.yml                           # xtool 声明式打包配置（com.nndesk.mobile / NnDeskApp）
├── Package.swift                       # Swift 6 双模自适应包清单（XCFramework 二进制 / Host FFI 源码直链）
├── Resources/
│   ├── Info.plist                      # iOS/iPadOS 四向旋转、Bonjour 局域网与麦克风按需权限配置
│   ├── NnDeskApp.entitlements          # 纯净空字典（100% 兼容免费 Apple ID 个人签名，零受限私有项）
│   └── AppIcon.png                     # 1024×1024 无透明通道 RGB 2B 陶瓷白·苹果蓝高清应用图标
├── scripts/
│   ├── verify_wsl_swift.sh             # 阶段一：WSL2 编译 Linux Rust 静态库并运行 Swift 6 全栈测试
│   ├── build_xcframework_macos.sh      # 阶段二：macOS 编译真机+模拟器双切片打包 NnDeskMobileCoreFFI.xcframework
│   └── macssh_verify.sh                # 阶段二：远程 Mac 一键构建 XCFramework 与 xtool build / simulator 验证
├── Sources/
│   ├── NnDeskMobileCoreFFI/            # UniFFI C 头文件、硬实时音视频 c_media_bridge.h 与 module.modulemap
│   ├── NnDeskMobileCore/               # nndesk-uniffi-bindgen 生成的 Swift 绑定层
│   ├── NnDeskIOSCore/                  # 零 UIKit 依赖纯 Swift 6 核心层（令牌、Annex-B->AVCC/HVCC、触控/修饰键/IME 状态机、五大 Store）
│   ├── NnDeskIOSMedia/                 # AVSampleBufferVideoRenderer 零拷贝硬解 + AVAudioEngine 零锁平面浮点音频引擎
│   ├── NnDeskIOSPlatform/              # Keychain 主密钥自愈、NWPathMonitor/Bonjour 网络桥、64KiB 安全作用域流式文件与剪贴板桥
│   └── NnDeskApp/                      # iOS / iPadOS 原生 SwiftUI 界面层
│       ├── App/                        # @main 入口、全局路由宿主、UIWindowScene 横竖屏几何协调与活跃会话返回条
│       ├── Theme/                      # NnDeskPalette（全 iOS 仓唯一色值构造处）与 NnDeskThemeScope 窗口级深浅同步
│       ├── Components/                 # 1:1 矢量 NnDesk2BLogoCanvas、DeviceOsBadge、实心 StableToastBanner
│       ├── Console/                    # 三栏主控台（设备 / 远程协助 / 我的）与 iPhone(4格/4列)/iPad(5格/6列) 自适应设备详情页
│       ├── Session/                    # 沉浸式远控视窗、0ms 本地光标、推屏避让、贴边悬浮球、虚拟鼠标胶囊、PC 全键盘与 UITextInput 桥
│       └── Tools/                      # 原生 Canvas 多标签终端 + 6×10 极客键盘、.nndpart 真断点续传文件管理、127.0.0.1 端口映射
└── Tests/
    └── NnDeskIOSCoreTests/             # 纯逻辑单测 + 真连 nndesk-server & nndesk-desktop 跨进程全栈 E2E 测试
```

---

## 二、核心技术亮点与根因保障

1. **共享 Rust 内核与同账号 `os="ios"` 免 PIN 信任闭环**：
   - 登录自建 `nndesk-server` 自动上报 `os = "ios", role = "controller"`，服务端 `/api/v1/devices` 下发 `controller_endpoint_ids` 白名单至桌面受控端，实现跨网/局域网 `iroh 1.5` QUIC P2P 同账号免 PIN 秒连；
   - 握手严格遵循协议 v3 移动端能力集（`supports_yuv444 = false`、`supports_hdr10 = false`、`supports_opus_audio = true`、`supports_true_opus = true`）。
2. **零死锁视频投递 + iOS 17+ `sampleBufferRenderer` 零拷贝硬解**：
   - Rust `SessionMediaEngine` 通过 `MobileFrameRecoveryGate` 执行帧序号断档冻结与 IDR 自愈，在锁内补齐 `VPS/SPS/PPS` 后先释放互斥锁再回调 `MobileVideoFrameSink`，杜绝跨 FFI 重入死锁；
   - `AnnexBNalConverter` 提取参数集并转换为 4 字节大端 AVCC/HVCC 帧，送入非废弃 `AVSampleBufferDisplayLayer.sampleBufferRenderer`（附加 `DisplayImmediately`）；退后台同步 `detachVideoSink()`，回前台自动 `flush(removingDisplayedImage: false)` 并触发免节流 `IdrReason::DecoderReset` 秒速恢复画面。
3. **CoreAudio 硬实时零锁平面浮点音频管线**：
   - `AVAudioSourceNode`（`48kHz / 2ch / Float32 non-interleaved`）直接调用无锁无堆分配 `nndesk_audio_pull_f32_planar` 拉取双声道平面数据；
   - 麦克风 `inputNode.installTap(format: nil)` 兼容 AirPods 蓝牙 `16kHz/24kHz` 采样率，经 `AVAudioConverter` 实时重采样为 `48kHz` 单声道 `Int16` 推入 `nndesk_audio_push_mic_pcm16`。
4. **零双发 `UITextInput` 中文输入与 `64KiB` 真断点续传**：
   - 自定义 UIKit `UITextInput` 响应器（`hasText == true` 保障空行退格、`setMarkedText` 组词预览不抢发、`insertText` 精确单次提交、`UIKeyboardHIDUsage` 硬件键盘直通）；
   - 文件下载流式写入 `<name>.nndpart`，中断失败保留分片与原 `TransferId` 支持偏移续传，`BLAKE3` 全量校验通过后原子转正。

---

## 三、双阶段构建、测试与真机部署流程

### 阶段一：Linux / WSL2 (`Ubuntu-22.04`) 本地全量编译与全栈 E2E 测试

无需 Mac 硬件即可在 Linux / WSL2 下使用官方 **Swift 6** 工具链编译全部 Swift Target，并真实链接 `libnndesk_mobile_core.a` 对接宿主 `nndesk-server` 与 `nndesk-desktop`：

```bash
# 在 Linux / WSL2 Ubuntu-22.04 中执行一键构建与单元测试
cd <path-to-workspace>/nndesk-mobile/ios
bash scripts/verify_wsl_swift.sh

# 手动运行 Swift 6 全量编译与宿主 FFI 测试
NNDESK_SWIFT_HOST_FFI=1 swift build
NNDESK_SWIFT_HOST_FFI=1 swift test
```

若需执行连同自建服与桌面受控端的**跨进程 Live E2E 测试**，在宿主启动测试态 `nndesk-server` 与 `nndesk-desktop`（`NNDESK_ACCEPTANCE_MODE=e2e-host`，且必须显式设置 `NNDESK_CONFIG_ROOT` 指向独立临时目录）后注入环境变量运行：

```bash
NNDESK_SWIFT_HOST_FFI=1 \
NNDESK_LIVE_SERVER_URL="http://<host-ip>:<port>" \
NNDESK_LIVE_USERNAME="qa_ios_user" \
NNDESK_LIVE_PASSWORD="<password>" \
swift test --filter LiveE2E
```

### 阶段二：macOS / `macssh` 打包 `XCFramework` 与 `xtool` 真机/模拟器运行

在装有 Xcode Command Line Tools、Rust iOS Targets（`aarch64-apple-ios`、`aarch64-apple-ios-sim`、`x86_64-apple-ios`）与 `xtool` 的 Mac 环境（或通过 `macssh` 远程连接）执行：

```bash
cd nndesk-mobile/ios

# 1. 编译 iOS 真机与模拟器 Rust 静态库并合成 Frameworks/NnDeskMobileCoreFFI.xcframework
bash scripts/build_xcframework_macos.sh

# 2. 使用 xtool 构建 iOS 应用包（自动识别 Frameworks/NnDeskMobileCoreFFI.xcframework）
xtool build

# 3. 启动 iOS/iPadOS 模拟器运行或使用免费/开发者 Apple ID 签名安装至 USB 真机
xtool dev --simulator
# 或连接 iPhone / iPad 真机：
xtool dev
```

也可直接调用一键远程验收脚本 `bash scripts/macssh_verify.sh` 完成全自动构建与校验。

---

## 四、代码质量与设计红线

- **单文件规模**：所有手写 `.swift` 源码文件严格 `<= 500` 行，职责单一清晰；
- **单一色板真值**：除 `Sources/NnDeskApp/Theme/NnDeskPalette.swift`（及 `NnDeskIOSCore` 纯数据 `NnDeskColorTokens`）外，全仓视图严禁出现任何 `Color(red:...)`、`UIColor(...)` 或十六进制色值字面量；
- **零废弃 API**：视频渲染 100% 走 `AVSampleBufferDisplayLayer.sampleBufferRenderer`，零 `displayLayer.enqueue(_:)` 调用；
- **作者署名与注释**：所有手写源码与脚本保留 `@author kongweiguang` 及函数级设计原因与边界说明注释。
