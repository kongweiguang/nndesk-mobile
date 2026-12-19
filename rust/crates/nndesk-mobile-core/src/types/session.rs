//! 远程桌面会话、多显示器拓扑、0ms 本地光标、实时遥测与 HID 键鼠枚举 UniFFI 契约。
//!
//! @author kongweiguang

use nndesk_domain::{AccessMode, SessionPhase, TransportPathKind, VideoCodecKind};
use nndesk_protocol::{
    AuthMethod, CursorShapeUpdate, DisplayDescriptor, HostPlatformCapabilities, MouseButton,
    RemotePowerAction,
};

use crate::types::console::{MobileDeviceOs, MobileInteractionMode, MobileQualityPreset};

/// 远控会话实时事件回调接口（由 Kotlin 会话控制器实现，Rust 后台泵线程在状态变化时推送）。
#[uniffi::export(with_foreign)]
pub trait MobileSessionListener: Send + Sync {
    /// 会话阶段、协商分辨率、显示器列表或实时网络遥测更新。
    fn on_session_snapshot_changed(&self, snapshot: MobileSessionSnapshot);

    /// 视频流分辨率切换通知（供 `VideoSurfaceCanvas` 更新黑边视口比例）。
    fn on_video_size_changed(&self, display_id: i32, width: i32, height: i32);

    /// 远端硬件光标形状与热点更新（供本地 Compose `Canvas` 0ms 叠加绘制）。
    fn on_cursor_updated(&self, cursor: MobileCursorSnapshot);

    /// 收到被控端同步发来的纯文本剪贴板。
    fn on_remote_clipboard_text(&self, text: String);

    /// 被控端针对静音、隐私黑屏、虚拟屏或电源指令的执行回执。
    fn on_system_control_ack(&self, action: String, accepted: bool, detail: Option<String>);

    /// 非致命运行期告警或连接错误提示。
    fn on_session_error(&self, message: String);
}

/// 发起远控会话或轻量工具连接时的鉴权凭据类型。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileAuthKind {
    /// 6 位临时协助 PIN。
    #[default]
    TemporaryPin,
    /// 无人值守访问密码。
    UnattendedPassword,
    /// 同账号或已配对受信任节点公钥免密接入。
    TrustedPeer,
}

impl From<MobileAuthKind> for AuthMethod {
    /// 映射为协议层 `AuthMethod`。
    fn from(value: MobileAuthKind) -> Self {
        match value {
            MobileAuthKind::TemporaryPin => Self::TemporaryPin,
            MobileAuthKind::UnattendedPassword => Self::UnattendedPassword,
            MobileAuthKind::TrustedPeer => Self::TrustedPeerKey,
        }
    }
}

/// 将移动端鉴权类型与用户输入凭据规范化为与被控端 `DefaultHostAuthVerifier` 100% 对齐的线缆证明密钥字节：
/// - `TrustedPeer`：固定返回 `b"trusted-peer"`（严格对齐 `nndesk_application::host::auth` 挑战响应固定上下文）；
/// - `TemporaryPin`：自动剔除用户粘贴或手输时混入的空格与连字符（如 `"847 291"` / `"847-291"` -> `"847291"`）；
/// - `UnattendedPassword`：原样保留 UTF-8 密码字节。
pub fn resolve_auth_wire_credential(kind: MobileAuthKind, raw_credential: &str) -> Vec<u8> {
    match kind {
        MobileAuthKind::TrustedPeer => b"trusted-peer".to_vec(),
        MobileAuthKind::TemporaryPin => raw_credential
            .trim()
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect::<String>()
            .into_bytes(),
        MobileAuthKind::UnattendedPassword => raw_credential.as_bytes().to_vec(),
    }
}

/// 6 位纯数字凭据在临时 PIN 鉴权被拒后是否应以无人值守密码重试，并返回备选鉴权类型。
///
/// 设计原因：手机端按凭据外形把 6 位纯数字归为 `TemporaryPin`（Android `resolveAuthKind`），
/// 但 6 位纯数字也可能是被控端设置的无人值守密码。与桌面主控端 6 位数字回退保持一致的
/// 兜底策略：仅当当前类型为 `TemporaryPin` 且规范化后的凭据恰为 6 位 ASCII 数字时，返回
/// `UnattendedPassword` 供上层在被控端返回 `AuthFailed` 后以同一串重试一次；其余返回 `None`。
pub fn fallback_auth_kind_after_pin_failure(
    kind: MobileAuthKind,
    raw_credential: &str,
) -> Option<MobileAuthKind> {
    if !matches!(kind, MobileAuthKind::TemporaryPin) {
        return None;
    }
    let wire = resolve_auth_wire_credential(kind, raw_credential);
    (wire.len() == 6 && wire.iter().all(|b| b.is_ascii_digit()))
        .then_some(MobileAuthKind::UnattendedPassword)
}

/// 建立沉浸式远程桌面会话的请求参数。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileConnectRequest {
    /// `nnd1:` 分享票据或目标主机 `endpoint_id`。
    pub ticket_or_endpoint: String,
    /// 可选关联的本地设备簿 UUID（从设备列表发起时传入）。
    pub device_id: Option<String>,
    /// 附加直连候选地址（如局域网或云端同步地址）。
    pub direct_addrs: Vec<String>,
    /// 附加中继 URL 提示。
    pub relay_url: Option<String>,
    /// 鉴权方式。
    pub auth_kind: MobileAuthKind,
    /// PIN 码或无人值守密码明文（`TrustedPeer` 时可传空串）。
    pub credential: String,
    /// 初始操控模式（`ViewOnly` 时握手即请求只读观看模式）。
    pub initial_interaction_mode: MobileInteractionMode,
    /// 初始画质档位。
    pub quality_preset: MobileQualityPreset,
    /// 初始目标帧率（30 / 60 / 90 / 120）。
    pub target_fps: i32,
    /// 是否默认开启远端系统声音播放。
    pub audio_enabled: bool,
    /// 本机屏幕最高支持的刷新率（供握手 `CodecCapabilities.max_fps` 如实上报）。
    pub max_screen_fps: i32,
}

/// 打开远程终端或双向文件传输的目标寻址描述（自动优先复用同节点活跃远控会话连接）。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileToolTarget {
    /// 若在活跃远控会话抽屉内打开，传入 `session.nativeHandle()` 直接零握手复用该会话连接。
    pub active_session_handle: Option<i64>,
    /// 目标 `nnd1:` 票据或 `endpoint_id`。
    pub ticket_or_endpoint: String,
    /// 可选本地设备簿 UUID。
    pub device_id: Option<String>,
    /// 可选直连地址提示。
    pub direct_addrs: Vec<String>,
    /// 可选中继地址提示。
    pub relay_url: Option<String>,
    /// 免视频直连时的鉴权方式（同账号电脑传 `TrustedPeer`）。
    pub auth_kind: MobileAuthKind,
    /// 免视频直连时的 PIN 或密码。
    pub credential: String,
}

/// 远控会话生命周期阶段。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileSessionPhase {
    #[default]
    Idle,
    Connecting,
    Authenticating,
    Negotiating,
    Streaming,
    Reconnecting,
    Disconnecting,
    Closed,
    Failed,
}

impl From<SessionPhase> for MobileSessionPhase {
    /// 从领域层 `SessionPhase` 映射。
    fn from(value: SessionPhase) -> Self {
        match value {
            SessionPhase::Idle => Self::Idle,
            SessionPhase::ResolvingPeer | SessionPhase::ConnectingTransport => Self::Connecting,
            SessionPhase::Authenticating => Self::Authenticating,
            SessionPhase::NegotiatingStream => Self::Negotiating,
            SessionPhase::Streaming => Self::Streaming,
            SessionPhase::Reconnecting { .. } => Self::Reconnecting,
            SessionPhase::Disconnecting => Self::Disconnecting,
            SessionPhase::Closed => Self::Closed,
            SessionPhase::Failed => Self::Failed,
        }
    }
}

/// 当前连接实际网络路径类型（供悬浮球微胶囊展示 `P2P / Relay`）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileTransportPath {
    #[default]
    Connecting,
    DirectLan,
    DirectWan,
    Relay,
}

impl From<TransportPathKind> for MobileTransportPath {
    /// 从领域层 `TransportPathKind` 映射。
    fn from(value: TransportPathKind) -> Self {
        match value {
            TransportPathKind::Connecting => Self::Connecting,
            TransportPathKind::DirectLan => Self::DirectLan,
            TransportPathKind::DirectWan => Self::DirectWan,
            TransportPathKind::Relay => Self::Relay,
        }
    }
}

/// 远端物理或虚拟显示器信息。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileDisplayItem {
    pub id: i32,
    pub name: String,
    pub model_name: Option<String>,
    pub width: i32,
    pub height: i32,
    pub refresh_hz: i32,
    pub is_primary: bool,
    pub is_virtual: bool,
    pub dpi_scale_percent: i32,
}

/// 将底层操作系统原始显示器设备名（如 Windows GDI `\\.\DISPLAY1`）清洗为人性化可读名称。
///
/// 设计原因与约束：
/// - Windows 枚举物理屏常返回 `\\.\DISPLAY1` 或 `DISPLAY2`，直接暴露给移动端抽屉既生硬又挤占宽度；
/// - 统一在跨语言 `MobileDisplayItem::from` 入口转换为 `显示器 1`（保留可能附带的括号型号后缀），
///   使 Android 与 iOS 控制中心零重复代码共享美观一致的屏幕标题；
/// - macOS / Linux 已具可读性的名称（如 `Built-in Retina Display`）原样保留。
pub fn format_humane_display_name(raw_name: &str, id: u16, is_virtual: bool) -> String {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return if is_virtual {
            format!("虚拟显示器 {}", u32::from(id) + 1)
        } else {
            format!("显示器 {}", u32::from(id) + 1)
        };
    }
    let stripped = trimmed
        .strip_prefix(r"\\.\")
        .or_else(|| trimmed.strip_prefix("//./"))
        .unwrap_or(trimmed);
    if stripped
        .as_bytes()
        .get(..7)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"DISPLAY"))
    {
        let after = &stripped[7..];
        let digit_len = after.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_len > 0 {
            let num = &after[..digit_len];
            let tail = after[digit_len..].trim();
            let prefix = if is_virtual {
                "虚拟显示器"
            } else {
                "显示器"
            };
            return if tail.is_empty() {
                format!("{prefix} {num}")
            } else {
                format!("{prefix} {num} {tail}")
            };
        }
    }
    trimmed.to_owned()
}

impl From<&DisplayDescriptor> for MobileDisplayItem {
    /// 从协议层 `DisplayDescriptor` 转换，自动清洗 Windows GDI 设备路径前缀。
    fn from(d: &DisplayDescriptor) -> Self {
        Self {
            id: i32::from(d.id),
            name: format_humane_display_name(&d.name, d.id, d.is_virtual),
            model_name: d.model_name.clone(),
            width: d.width as i32,
            height: d.height as i32,
            refresh_hz: i32::from(d.refresh_hz),
            is_primary: d.is_primary,
            is_virtual: d.is_virtual,
            dpi_scale_percent: i32::from(d.effective_dpi_scale_percent()),
        }
    }
}

/// 被控端平台能力开关快照，驱动控制中心精确启用/置灰各功能项。
#[derive(Clone, Debug, Default, Eq, PartialEq, uniffi::Record)]
pub struct MobileHostCapabilities {
    pub supports_privacy_screen: bool,
    pub supports_host_mute: bool,
    pub supports_virtual_display: bool,
    pub supports_ctrl_alt_del: bool,
    pub supports_system_audio: bool,
    pub supports_clipboard: bool,
    pub supports_mic_passthrough: bool,
    pub supports_display_scale_switch: bool,
    pub supports_remote_terminal: bool,
    pub missing_permissions: Vec<String>,
    /// 被控端是否已通过 v3 `PeerCapabilitiesExt` 宣告支持免驱动「单窗就地自适应」（`FEAT_MOBILE_VIEWPORT_FIT`）。
    #[uniffi(default = false)]
    pub supports_mobile_viewport_fit: bool,
}

impl From<&HostPlatformCapabilities> for MobileHostCapabilities {
    /// 从协议层 `HostPlatformCapabilities` 转换（v3 扩展能力位由会话快照按 `PeerCapabilitiesExt` 合并注入）。
    fn from(c: &HostPlatformCapabilities) -> Self {
        Self {
            supports_privacy_screen: c.supports_privacy_screen,
            supports_host_mute: c.supports_host_mute,
            supports_virtual_display: c.supports_virtual_display,
            supports_ctrl_alt_del: c.supports_ctrl_alt_del,
            supports_system_audio: c.supports_system_audio,
            supports_clipboard: c.supports_clipboard,
            supports_mic_passthrough: c.supports_mic_passthrough,
            supports_display_scale_switch: c.supports_display_scale_switch,
            supports_remote_terminal: c.supports_remote_terminal,
            missing_permissions: c.missing_permissions.clone(),
            supports_mobile_viewport_fit: false,
        }
    }
}

/// 端到端实时网络与硬解性能遥测。
#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct MobileTelemetry {
    pub path_kind: MobileTransportPath,
    pub rtt_ms: i32,
    pub fps: f32,
    pub bitrate_kbps: i32,
    pub encode_ms: f32,
    pub decode_ms: f32,
    pub frame_delay_ms: f32,
    pub packet_loss_pct: f32,
    pub codec_name: String,
    pub hw_accelerated: bool,
    /// 当前活跃路径的对端 IP 或中继主机名。
    #[uniffi(default = None)]
    pub remote_addr: Option<String>,
    /// 与当前活跃路径作用域匹配的手机本机出口 IP。
    #[uniffi(default = None)]
    pub local_addr: Option<String>,
    /// 相邻 RTT 样本一阶差分抖动（ms）。
    #[uniffi(default = 0)]
    pub jitter_ms: i32,
    /// 手机上行实测发送码率（kbps）。
    #[uniffi(default = 0)]
    pub tx_bitrate_kbps: i32,
    /// 被控端真实硬件编码状态（旧版对端未上报时为 `None`）。
    #[uniffi(default = None)]
    pub host_hw_encode: Option<bool>,
    /// 被控端屏幕采集后端名称（如 `DXGI` / `WGC` / `SCK`）。
    #[uniffi(default = None)]
    pub capture_backend: Option<String>,
}

/// 远控会话完整响应式快照（供 UI 控制中心、悬浮球与画布统一订阅）。
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MobileSessionSnapshot {
    pub session_id: String,
    pub phase: MobileSessionPhase,
    pub reconnect_attempt: i32,
    pub target_endpoint: String,
    pub remote_host_name: String,
    pub remote_os: MobileDeviceOs,
    pub granted_full_control: bool,
    pub interaction_mode: MobileInteractionMode,
    pub quality_preset: MobileQualityPreset,
    pub target_fps: i32,
    pub video_width: i32,
    pub video_height: i32,
    pub active_display_id: i32,
    pub displays: Vec<MobileDisplayItem>,
    pub adaptive_display_enabled: bool,
    pub adaptive_virtual_display_id: Option<i32>,
    pub force_relay: bool,
    pub local_audio_muted: bool,
    pub mic_passthrough_enabled: bool,
    pub host_audio_muted: bool,
    pub privacy_curtain_enabled: bool,
    pub auto_lock_on_disconnect: bool,
    pub capabilities: MobileHostCapabilities,
    pub telemetry: MobileTelemetry,
    pub adjustment_reasons: Vec<String>,
    pub last_error: Option<String>,
    /// 原物理屏免驱动「单窗就地自适应」用户开关状态。
    #[uniffi(default = false)]
    pub mobile_window_fit_enabled: bool,
    /// 被控端当前是否正对活动窗口生效几何适配。
    #[uniffi(default = false)]
    pub mobile_window_fit_active: bool,
    /// 宿主机前是否有人手动拖拽了窗口（已自动让出控制权）。
    #[uniffi(default = false)]
    pub mobile_window_fit_user_overridden: bool,
    /// 被控端回传的窗口适配状态说明或未授权辅助功能提示。
    #[uniffi(default = None)]
    pub mobile_window_fit_detail: Option<String>,
    /// 当前累计注入的远端字号缩放步数（`0` 表示 `100%`）。
    #[uniffi(default = 0)]
    pub remote_font_zoom_steps: i32,
}

/// 远端硬件光标位图快照（RGBA8888 字节数组，供 Compose 0ms 绘制）。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileCursorSnapshot {
    pub shape_id: i64,
    pub visible: bool,
    pub width: i32,
    pub height: i32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub rgba_pixels: Vec<u8>,
}

impl MobileCursorSnapshot {
    /// 返回不绘制任何叠加光标的快照。嵌入视频、远端隐藏及重连复位共用此值，
    /// 避免新增 UniFFI 字段的同时让 `shape_id == 0` 重新触发回退箭头。
    pub fn hidden() -> Self {
        Self::empty(false)
    }

    /// 返回尚无位图时使用的本地矢量回退快照；仅在未嵌入且未被远端隐藏时使用。
    pub fn fallback() -> Self {
        Self::empty(true)
    }

    /// 空位图只保留可见性语义，确保隐藏时不会残留旧纹理或热点。
    fn empty(visible: bool) -> Self {
        Self {
            shape_id: 0,
            visible,
            width: 0,
            height: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba_pixels: Vec::new(),
        }
    }
}

impl From<CursorShapeUpdate> for MobileCursorSnapshot {
    /// 从协议层 `CursorShapeUpdate` 转换。
    fn from(c: CursorShapeUpdate) -> Self {
        Self {
            shape_id: c.shape_id as i64,
            visible: c.visible,
            width: i32::from(c.width),
            height: i32::from(c.height),
            hotspot_x: i32::from(c.hotspot_x),
            hotspot_y: i32::from(c.hotspot_y),
            rgba_pixels: c.rgba_pixels,
        }
    }
}

/// 鼠标按键枚举。
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum MobileMouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl From<MobileMouseButton> for MouseButton {
    /// 映射为协议层 `MouseButton`。
    fn from(value: MobileMouseButton) -> Self {
        match value {
            MobileMouseButton::Left => Self::Left,
            MobileMouseButton::Right => Self::Right,
            MobileMouseButton::Middle => Self::Middle,
            MobileMouseButton::Back => Self::Back,
            MobileMouseButton::Forward => Self::Forward,
        }
    }
}

/// 远端电源与安全组合键动作。
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum MobilePowerAction {
    LockScreen,
    SendCtrlAltDel,
    SignOut,
    Restart,
    Shutdown,
}

impl From<MobilePowerAction> for RemotePowerAction {
    /// 映射为协议层 `RemotePowerAction`。
    fn from(value: MobilePowerAction) -> Self {
        match value {
            MobilePowerAction::LockScreen => Self::LockScreen,
            MobilePowerAction::SendCtrlAltDel => Self::SendCtrlAltDel,
            MobilePowerAction::SignOut => Self::SignOut,
            MobilePowerAction::Restart => Self::Restart,
            MobilePowerAction::Shutdown => Self::Shutdown,
        }
    }
}

/// 可打印 ASCII 字符到 USB HID Usage + Shift 修饰位的映射结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileAsciiHidCombo {
    pub hid_usage: i32,
    pub with_shift: bool,
}

/// 移动端跨语言视频编码格式枚举（供 iOS `VideoToolbox` 等宿主硬件解码器识别）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileVideoCodec {
    #[default]
    H264,
    Hevc,
    Av1,
}

impl From<VideoCodecKind> for MobileVideoCodec {
    /// 从领域层 `VideoCodecKind` 映射为移动端跨语言编码枚举。
    fn from(value: VideoCodecKind) -> Self {
        match value {
            VideoCodecKind::H264 => Self::H264,
            VideoCodecKind::Hevc => Self::Hevc,
            VideoCodecKind::Av1 => Self::Av1,
        }
    }
}

impl From<MobileVideoCodec> for VideoCodecKind {
    /// 将移动端跨语言编码枚举还原为领域层 `VideoCodecKind`。
    fn from(value: MobileVideoCodec) -> Self {
        match value {
            MobileVideoCodec::H264 => Self::H264,
            MobileVideoCodec::Hevc => Self::Hevc,
            MobileVideoCodec::Av1 => Self::Av1,
        }
    }
}

/// 经 Rust `ParameterSetCache` 补齐 `VPS/SPS/PPS` 后的完整 Annex-B 视频帧载荷。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileEncodedVideoFrame {
    pub codec: MobileVideoCodec,
    pub width: u32,
    pub height: u32,
    pub is_keyframe: bool,
    pub timestamp_us: u64,
    pub annex_b_data: Vec<u8>,
    /// 渲染回执所需的线缆帧身份；代次防止旧渲染器在重连后推进新光标状态。
    pub display_id: i32,
    pub frame_seq: u64,
    pub connection_generation: u64,
}

/// 宿主硬件视频解码帧接收回调接口（由 Swift 渲染引擎实现，Rust 严格在释放互斥锁后调用以根除重入死锁）。
#[uniffi::export(with_foreign)]
pub trait MobileVideoFrameSink: Send + Sync {
    /// 投递一帧已通过首帧关键帧门控且关键帧前置完整 `VPS/SPS/PPS` 的 Annex-B 视频数据。
    fn on_video_frame(&self, frame: MobileEncodedVideoFrame);
}

/// 将视频编码器枚举格式化为紧凑 HUD 标签。
pub(crate) fn format_codec_label(codec: Option<VideoCodecKind>) -> String {
    match codec {
        Some(VideoCodecKind::Hevc) => "HEVC".to_owned(),
        Some(VideoCodecKind::H264) => "H.264".to_owned(),
        Some(VideoCodecKind::Av1) => "AV1".to_owned(),
        None => "--".to_owned(),
    }
}

/// 判断授权模式是否具备完整键鼠控制权。
pub(crate) fn is_full_control(mode: AccessMode) -> bool {
    mode == AccessMode::FullControl
}
