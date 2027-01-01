<!-- @author kongweiguang -->

<div align="center">
  <img src="ios/Resources/AppIcon.png" width="76" height="76" alt="nnDesk Mobile logo" />
  <h1>nnDesk Mobile</h1>
  <p><strong>Official Native Mobile Remote Desktop Client for <a href="https://github.com/kongweiguang/nndesk">nnDesk</a> (Android / iOS)</strong></p>
  <p>Shared Rust + Iroh 1.5 P2P core · Native hardware decoding · Immersive touch control &amp; built-in toolbox</p>
  <p><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></p>
  <p>
    <a href="#screenshots">Screenshots</a> ·
    <a href="#core-capabilities">Core Capabilities</a> ·
    <a href="#project-structure">Project Structure</a> ·
    <a href="#platform-support">Platforms</a> ·
    <a href="#quick-start">Quick Start</a> ·
    <a href="#ecosystem">Ecosystem</a> ·
    <a href="docs/design-mobile.md">Design Spec</a>
  </p>
</div>

![nnDesk Mobile landscape remote desktop session: live 1080p HEVC hardware-decoded viewport over LAN P2P (59 fps) and floating Control Center sheet](docs/assets/readme/session-control-center.png)

**nnDesk Mobile** is the official native mobile client for the open-source remote desktop application [**nnDesk**](https://github.com/kongweiguang/nndesk). Built with **Jetpack Compose** on Android and **Swift 6 + SwiftUI** on iOS / iPadOS, both platforms share a single Rust runtime (`nndesk-mobile-core`).

Designed as a **controller-only client**, nnDesk Mobile focuses on controlling desktops from phones and tablets, transferring files, running remote terminals, and managing local TCP port forwarding. Connect directly over LAN via mDNS or Quick Assist tickets without an account, or sign in to a self-hosted [**nnDesk Server**](https://github.com/kongweiguang/nndesk-server) to sync your desktop inventory and establish passwordless same-account connections.

<sub>Captured from native nnDesk Mobile running on Android (Pixel 8, API 35) connected live to nnDesk Desktop over Iroh 1.5 P2P.</sub>

## Screenshots

<table>
  <tr>
    <td align="center" width="33%">
      <img src="docs/assets/readme/device-detail.png" alt="Device Detail with Apple HIG command card, 2x2 quick tools, and frequent apps" /><br />
      <sub><b>Device Detail</b></sub>
    </td>
    <td align="center" width="33%">
      <img src="docs/assets/readme/quick-assist.png" alt="Quick Assist ticket parser and LAN mDNS discovery" /><br />
      <sub><b>Quick Assist &amp; LAN Discovery</b></sub>
    </td>
    <td align="center" width="33%">
      <img src="docs/assets/readme/devices.png" alt="My Devices online list" /><br />
      <sub><b>Devices Console</b></sub>
    </td>
  </tr>
</table>

<details>
<summary>View more screenshots (Built-In PC Virtual Keyboard / Remote Terminal &amp; Geek Keyboard / Network &amp; Link Diagnostics)</summary>

<br />

![nnDesk Mobile built-in compact PC virtual full keyboard with viewport avoidance and 3ms LAN P2P stream](docs/assets/readme/session-keyboard.png)

![nnDesk Mobile native multi-tab Remote Terminal with shortcut bar and built-in 6x10 geek keyboard](docs/assets/readme/remote-terminal.png)

<p align="center">
  <img src="docs/assets/readme/link-diagnosis.png" width="320" alt="nnDesk Mobile Network & Link Diagnostics with plain-language NAT analysis and Clash/Surge/Sing-box rule export" />
</p>

</details>

## Core Capabilities

- **Shared Rust + Iroh 1.5 Core &amp; Traversal V3**: Reuses `nnDesk` wire protocol (v3), 4-plane QUIC multiplexing, **Traversal V3** + `nat_discovery` (v2), and end-to-end TLS 1.3 encryption with **50ms telemetry keepalive &amp; median RTT** and mobile resource limits, exposed to Android and iOS through a UniFFI control plane and zero-copy C / JNI media bridges.
- **Native Hardware Decoding, Low-Latency Audio &amp; Seamless Roaming**: Android decodes directly to `SurfaceView` via NDK `AMediaCodec` (with a **4-tier decoder fallback &amp; black-screen watchdog**); iOS renders zero-copy via `AVSampleBufferDisplayLayer.sampleBufferRenderer`. Both platforms share `MobileFrameRecoveryGate` sequence-gap freeze &amp; IDR self-healing to prevent broken P-frame artifacts, lock-free pure Rust Opus audio playback and microphone intercom, **seamless auto-reconnect across Wi-Fi ↔ 5G switches**, and background IDR gating to eliminate wake-up storms.
- **Exclusive Virtual Displays, Foldable Auto-Resize &amp; Touch Ergonomics**: Automatically switches to a landscape immersive viewport on connect with **Windows exclusive virtual display mode** (Android &amp; iOS controls), **foldable screen auto-resize**, and **macOS in-place resize**. Includes persistent 4-state touch interaction (pointer, direct touch, single-finger scroll, read-only), Snug two-finger inertia physics, 0ms local cursor overlay, dockable floating Control Center ball, plain-language 8-branch link diagnostics, compact built-in PC full keyboard, and hardware keyboard support (with zero double-emit `UITextInput` handling on iOS and automatic modifier release on focus loss).
- **Built-In Remote Toolbox &amp; Unified Console**: Shares the same Apple HIG Device Command Card and 2×2 Quick Tools layout as nnDesk Desktop and Web, adding a **read-only More device view &amp; info page**, server-first device editing (rename, favorite, WoL port, delete), and foreground periodic sync. Integrates a native multi-tab remote terminal (with a 6×10 geek keyboard and Emoji/application cursor support), `64 KiB` streaming file transfer with `.nndpart` resumable downloads and `BLAKE3` verification, local `127.0.0.1` TCP port forwarding, power &amp; maintenance actions, pinyin-searchable frequent apps, and `ViewOnly` read-only mode.
- **Zero-Account Direct Connect, Same-Account Takeover &amp; In-App Updates**: Works out of the box via LAN mDNS discovery and `3+3` assist tickets, or signs in to a self-hosted `nnDesk Server` as `role = "controller"` with **same-account session takeover confirmation UI (Android &amp; iOS)**, instant cold-start vault hydration, and automatic trust + token revocation on sign-out. Android releases include **in-app GitHub Release update checking with SHA-256 verified installation**, R8 shrinking, and per-ABI split APKs.

## Project Structure

| Directory | Role &amp; Stack |
| --- | --- |
| `rust/` | Shared Rust workspace (Edition `2024` / Rust `1.100.0`) containing `nndesk-mobile-core` and `uniffi-bindgen` |
| `android/` | Android client (Kotlin + Jetpack Compose + Material 3, `minSdk 28` / `targetSdk 35`) integrating Rust via JNI / NDK and UniFFI Kotlin bindings |
| `ios/` | iOS / iPadOS client (Swift 6 + SwiftUI + SwiftPM / `xtool`, `iOS 17+`) layered into `NnDeskIOSCore`, `NnDeskIOSMedia`, `NnDeskIOSPlatform`, and `NnDeskApp` (see [ios/README.md](ios/README.md)) |
| `docs/design-mobile.md` | Single-source mobile UI / UX and brand token specification aligned with nnDesk Desktop |

## Platform Support

| Platform | Minimum OS | Architecture &amp; Runtime |
| --- | --- | --- |
| **Android** | Android 9 (API 28) | `arm64-v8a` / `x86_64`, Jetpack Compose + NDK `AMediaCodec` |
| **iOS / iPadOS** | iOS 17 / iPadOS 17 | Device `arm64` &amp; universal simulator (`XCFramework`), SwiftUI + `AVSampleBufferVideoRenderer` + `xtool` |

## Quick Start

### 1. Prepare Sibling Repositories

`rust/Cargo.toml` reuses shared desktop crates via relative paths (`../../nndesk/crates/*`). Clone `nndesk` and `nndesk-mobile` side by side under the same parent directory:

```bash
mkdir nndesk-workspace && cd nndesk-workspace
git clone https://github.com/kongweiguang/nndesk.git
git clone https://github.com/kongweiguang/nndesk-mobile.git
```

### 2. Verify Shared Rust Core

Install the Rust toolchain pinned in [rust/rust-toolchain.toml](rust/rust-toolchain.toml) (`1.100.0`):

```bash
cd nndesk-mobile/rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### 3. Build Android Client

Ensure JDK 17 and Android SDK / NDK are installed, with cross-compiled `libnndesk_mobile_core.so` and UniFFI Kotlin bindings placed in `rust/bindings/jniLibs` and `rust/bindings/kotlin`:

```bash
cd nndesk-mobile/android
./gradlew :app:compileDebugKotlin :app:testDebugUnitTest :app:assembleDebug
```

On Windows PowerShell, use `.\gradlew.bat`.

### 4. Build &amp; Verify iOS Client

On macOS, build device and simulator slices and package `ios/Frameworks/NnDeskMobileCoreFFI.xcframework` (for Xcode or `xtool`):

```bash
cd nndesk-mobile
./ios/scripts/build_xcframework_macos.sh --release
```

On Linux or WSL2, verify Swift 6 compilation and core tests using host FFI mode:

```bash
cd nndesk-mobile
./ios/scripts/verify_wsl_swift.sh
```

For full iOS architecture, `xtool` workflows, and live E2E test instructions, see [ios/README.md](ios/README.md).

## Ecosystem

| Repository | Description |
| --- | --- |
| [**kongweiguang/nndesk**](https://github.com/kongweiguang/nndesk) | Desktop client (controller + host) and headless service `nndesk-host` (Windows / macOS / Linux) |
| [**kongweiguang/nndesk-web**](https://github.com/kongweiguang/nndesk-web) | Official zero-install browser controller (pure Rust/WASM + WebRTC P2P + WebCodecs hardware decode) |
| [**kongweiguang/nndesk-mobile**](https://github.com/kongweiguang/nndesk-mobile) | Official native mobile controller client for Android (Jetpack Compose) &amp; iOS / iPadOS (SwiftUI) |
| [**kongweiguang/nndesk-server**](https://github.com/kongweiguang/nndesk-server) | Single-binary self-hosted server with SQLite account/device sync, embedded Iroh 1.5 relay, UDP QAD &amp; `/web` hosting |

## License

nnDesk Mobile is licensed under **GPL-3.0-or-later**. See [LICENSE](LICENSE), [docs/design-mobile.md](docs/design-mobile.md), [nnDesk](https://github.com/kongweiguang/nndesk), [nnDesk Web](https://github.com/kongweiguang/nndesk-web), and [nnDesk Server](https://github.com/kongweiguang/nndesk-server).
