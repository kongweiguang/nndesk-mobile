//! 主控台（设备簿、远程协助拆填、最近连接、自建服账号与偏好设置）UniFFI 跨语言 DTO 定义。
//!
//! @author kongweiguang

use nndesk_application::ports::{
    storage::{AppSettings, ThemePreference},
    transport::RelayPolicy,
};
use nndesk_domain::{
    AccessMode, ChromaSubsampling, ColorDepth, CursorMode, Device, DeviceDiscoverySource,
    DeviceInfoItem, DeviceInfoKind, DeviceOs, DeviceStatus, QualityPreset, StreamProfile,
    VideoCodecKind,
};

/// 移动端硬件安全密钥库主密钥封装桥接接口（由 Android Keystore 或 iOS Keychain 实现并注入 Rust `EncryptedSecretVault`）。
#[uniffi::export(with_foreign)]
pub trait MobileMasterKeyProvider: Send + Sync {
    /// 读取经宿主安全密钥库解封后的 32 字节 Vault 主密钥；首次启动未初始化时返回 `None`。
    fn load_master_key(&self) -> Option<Vec<u8>>;

    /// 使用宿主安全密钥库加密持久化 32 字节 Vault 主密钥。
    fn store_master_key(&self, key: Vec<u8>);

    /// 清除已持久化的封装主密钥。
    fn delete_master_key(&self);
}

/// 初始化 `MobileCoreRuntime` 所需的宿主目录与本机标识配置。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileRuntimeConfig {
    /// 应用私有持久化根目录（Android `filesDir` / iOS Application Support 目录）。
    pub files_dir: String,
    /// 应用私有临时缓存目录（Android `cacheDir` / iOS Caches 目录）。
    pub cache_dir: String,
    /// 本机可读展示名称（例如 `"iPhone 16 Pro"` / `"Pixel 8"`），留空时自动回退为 `"nnDesk iOS"` 或 `"nnDesk Android"`。
    pub device_name: String,
    /// 可选主控操作系统标识（`"ios"` 或 `"android"`）；为 `None` 时按编译目标推导（宿主机默认 `"ios"`）。
    #[uniffi(default = None)]
    pub client_os: Option<String>,
}

/// 解析规范化后的移动端主控平台标识（仅返回服务端接受的 `"ios"` 或 `"android"`）：
/// 显式指定优先；为 `None` 时按 `cfg!(target_os = "ios") -> "ios"`、`cfg!(target_os = "android") -> "android"`，其余回退 `"ios"`。
pub fn resolve_mobile_client_os(client_os: Option<&str>) -> &'static str {
    if let Some(raw) = client_os.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.eq_ignore_ascii_case("android") {
            return "android";
        }
        if raw.eq_ignore_ascii_case("ios") || raw.eq_ignore_ascii_case("ipados") {
            return "ios";
        }
    }
    if cfg!(target_os = "ios") {
        "ios"
    } else if cfg!(target_os = "android") {
        "android"
    } else {
        "ios"
    }
}

/// 返回指定移动端主控平台的默认可读设备名称（`"ios"` 对应 `"nnDesk iOS"`，`"android"` 对应 `"nnDesk Android"`）。
pub fn default_mobile_device_name(client_os: &str) -> &'static str {
    if client_os.eq_ignore_ascii_case("android") {
        "nnDesk Android"
    } else {
        "nnDesk iOS"
    }
}

/// 远端受控主机操作系统枚举（供 UI 绘制原创几何 OS 图标与适配修饰键映射）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileDeviceOs {
    Windows,
    MacOs,
    Linux,
    #[default]
    Unknown,
}

impl From<DeviceOs> for MobileDeviceOs {
    /// 从领域层 `DeviceOs` 映射为移动端展示枚举。
    fn from(value: DeviceOs) -> Self {
        match value {
            DeviceOs::Windows => Self::Windows,
            DeviceOs::MacOs => Self::MacOs,
            DeviceOs::Linux => Self::Linux,
            DeviceOs::Unknown => Self::Unknown,
        }
    }
}

impl From<MobileDeviceOs> for DeviceOs {
    /// 将移动端展示枚举还原为领域层 `DeviceOs`。
    fn from(value: MobileDeviceOs) -> Self {
        match value {
            MobileDeviceOs::Windows => Self::Windows,
            MobileDeviceOs::MacOs => Self::MacOs,
            MobileDeviceOs::Linux => Self::Linux,
            MobileDeviceOs::Unknown => Self::Unknown,
        }
    }
}

/// 远端主机实时在线状态。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileDeviceStatus {
    Online,
    #[default]
    Offline,
    Busy,
}

impl From<DeviceStatus> for MobileDeviceStatus {
    /// 从领域层 `DeviceStatus` 转换。
    fn from(value: DeviceStatus) -> Self {
        match value {
            DeviceStatus::Online => Self::Online,
            DeviceStatus::Offline => Self::Offline,
            DeviceStatus::Busy => Self::Busy,
        }
    }
}

/// 设备发现或同步来源分类。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileDiscoverySource {
    #[default]
    Saved,
    LanMdns,
    QuickAssist,
}

impl From<DeviceDiscoverySource> for MobileDiscoverySource {
    /// 从领域层发现来源转换。
    fn from(value: DeviceDiscoverySource) -> Self {
        match value {
            DeviceDiscoverySource::Saved => Self::Saved,
            DeviceDiscoverySource::LanMdns => Self::LanMdns,
            DeviceDiscoverySource::QuickAssist => Self::QuickAssist,
        }
    }
}

/// 底部主控台「设备」与「局域网发现」统一卡片视图模型。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileDeviceItem {
    pub device_id: String,
    pub name: String,
    pub endpoint_id: String,
    pub short_endpoint_id: String,
    pub os: MobileDeviceOs,
    pub status: MobileDeviceStatus,
    pub discovery_source: MobileDiscoverySource,
    /// 显式账号关联归属；与免密信任标记独立，旧版只读账号主机也能准确识别。
    pub account_owned: bool,
    pub favorite: bool,
    pub lan_addresses: Vec<String>,
    pub relay_url: Option<String>,
    pub has_wol: bool,
    pub wol_mac: Option<String>,
    pub wol_broadcast: Option<String>,
    pub wol_port: Option<i32>,
    pub same_account_trusted: bool,
    pub last_seen_unix_secs: Option<i64>,
}

impl MobileDeviceItem {
    /// 从领域 `Device` 聚合与账号层附加上下文构造移动端只读卡片 DTO。
    pub fn from_domain(
        device: &Device,
        relay_url: Option<String>,
        same_account_trusted: bool,
        account_owned: bool,
    ) -> Self {
        let (has_wol, wol_mac, wol_broadcast, wol_port) = match &device.wol {
            Some(cfg) => (
                true,
                Some(cfg.mac_address.to_string()),
                Some(cfg.broadcast_addr.clone()),
                Some(i32::from(cfg.port)),
            ),
            None => (false, None, None, None),
        };
        Self {
            device_id: device.id.to_string(),
            name: device.name.clone(),
            endpoint_id: device.endpoint_id.as_str().to_owned(),
            short_endpoint_id: device.endpoint_id.short_label(),
            os: MobileDeviceOs::from(device.os),
            status: MobileDeviceStatus::from(device.status),
            discovery_source: MobileDiscoverySource::from(device.discovery_source),
            account_owned,
            favorite: device.favorite,
            lan_addresses: device.lan_addresses.clone(),
            relay_url,
            has_wol,
            wol_mac,
            wol_broadcast,
            wol_port,
            same_account_trusted,
            last_seen_unix_secs: device.last_seen_at.map(|ts| ts.timestamp()),
        }
    }
}

/// 异步设备目录单次往返快照：同时返回可交互设备列表与“更多”只读投影，
/// 供 Android / iOS 在主线程外通过 `load_device_snapshot_async` 无阻塞加载。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileDeviceSnapshotDto {
    pub devices: Vec<MobileDeviceItem>,
    pub more_devices: Vec<MobileDeviceInfoItem>,
}

/// “更多”页只读设备类别，刻意不携带设备主键、连接或修改能力。
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum MobileDeviceInfoKind {
    LocalHost,
    LocalController,
    MobileController,
    DesktopController,
    BrowserController,
    UnknownController,
}

impl From<DeviceInfoKind> for MobileDeviceInfoKind {
    /// 将领域只读类别无障碍映射为跨语言展示枚举。
    fn from(value: DeviceInfoKind) -> Self {
        match value {
            DeviceInfoKind::LocalHost => Self::LocalHost,
            DeviceInfoKind::LocalController => Self::LocalController,
            DeviceInfoKind::MobileController => Self::MobileController,
            DeviceInfoKind::DesktopController => Self::DesktopController,
            DeviceInfoKind::BrowserController => Self::BrowserController,
            DeviceInfoKind::UnknownController => Self::UnknownController,
        }
    }
}

/// “更多”页只读设备条目；不含 `device_id`，也不提供连接或修改入口。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileDeviceInfoItem {
    pub endpoint_id: String,
    pub name: String,
    pub kind: MobileDeviceInfoKind,
    pub platform: String,
    pub online: Option<bool>,
    pub last_seen_unix_secs: Option<i64>,
    pub relay_url: Option<String>,
    pub direct_addrs: Vec<String>,
    pub is_local: bool,
}

impl From<DeviceInfoItem> for MobileDeviceInfoItem {
    /// 将应用层只读投影转换为 UniFFI 记录，时间转换为秒级时间戳。
    fn from(value: DeviceInfoItem) -> Self {
        Self {
            endpoint_id: value.endpoint_id.as_str().to_owned(),
            name: value.name,
            kind: MobileDeviceInfoKind::from(value.kind),
            platform: value.platform,
            online: value.online,
            last_seen_unix_secs: value.last_seen_at.map(|at| at.timestamp()),
            relay_url: value.relay_url,
            direct_addrs: value.direct_addrs,
            is_local: value.is_local,
        }
    }
}

/// 「远程协助」单框输入或剪贴板文本智能拆填结果。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileParsedAssistInput {
    pub valid: bool,
    pub normalized_ticket: Option<String>,
    pub endpoint_id: Option<String>,
    pub device_name: Option<String>,
    pub os: MobileDeviceOs,
    pub direct_addrs: Vec<String>,
    pub relay_url: Option<String>,
    pub extracted_pin: Option<String>,
    pub error_message: Option<String>,
}

/// 「远程协助」最近连接胶囊记录。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileRecentPeer {
    pub endpoint_id: String,
    pub short_endpoint_id: String,
    pub display_name: String,
    pub ticket_or_id: String,
    pub os: MobileDeviceOs,
    pub starred: bool,
    pub last_connected_unix_secs: i64,
}

/// 自建 `nndesk-server` 连通性与内嵌中继探测结果。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileServerProbe {
    pub latency_ms: i32,
    pub server_version: String,
    pub registration_mode: String,
    pub relay_status: String,
    pub relay_url: Option<String>,
    pub relay_quic_port: Option<i32>,
}

/// 当前自建服务器账号登录与设备同步状态快照。
#[derive(Clone, Debug, Default, Eq, PartialEq, uniffi::Record)]
pub struct MobileAccountSnapshot {
    pub signed_in: bool,
    pub username: Option<String>,
    pub server_url: String,
    pub sync_summary: String,
    pub synced_host_count: i32,
    pub last_synced_unix_secs: Option<i64>,
    pub advertised_relay_url: Option<String>,
    pub relay_quic_port: Option<i32>,
}

/// 登出三段结果：本地清理、远端免密解绑与令牌注销分别返回，失败不得被丢弃或假报成功。
#[derive(Clone, Debug, Default, Eq, PartialEq, uniffi::Record)]
pub struct MobileLogoutResult {
    pub local_cleared: bool,
    pub local_error: Option<String>,
    pub remote_unbind_attempted: bool,
    pub remote_unbind_succeeded: bool,
    pub remote_unbind_error: Option<String>,
    pub token_logout_attempted: bool,
    pub token_logout_succeeded: bool,
    pub token_logout_error: Option<String>,
}

/// 移动端外观主题偏好。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileThemeMode {
    Light,
    Dark,
    #[default]
    System,
}

/// 移动端中继寻址策略。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileRelayMode {
    #[default]
    DefaultPublic,
    CustomServer,
    DirectOnly,
}

/// 远控会话四态操控模式（指针触控板 / 直接触屏 / 触控滚动 / 只读观看）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileInteractionMode {
    #[default]
    MousePointer,
    DirectTouch,
    TouchScroll,
    ViewOnly,
}

/// 移动端画质档位（强制协商 YUV420 + 8-bit SDR 以保证全机型 `AMediaCodec` 硬解零黑屏）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum MobileQualityPreset {
    #[default]
    Auto,
    Ultra,
    High,
    Smooth,
}

impl MobileQualityPreset {
    /// 将移动端画质档位与目标帧率转换为严格符合移动硬解基线（HEVC 优先、YUV420、8-bit）的 `StreamProfile`。
    pub fn into_stream_profile(
        self,
        target_fps: u16,
        audio_enabled: bool,
        clipboard_sync: bool,
    ) -> StreamProfile {
        self.into_stream_profile_with_preferred_codec(
            target_fps,
            audio_enabled,
            clipboard_sync,
            VideoCodecKind::Hevc,
        )
    }

    /// 允许指定首选编码器的档位转换入口：设备不支持 HEVC 或会话已锁定 H.264 时不得回飘回 HEVC。
    pub fn into_stream_profile_with_preferred_codec(
        self,
        target_fps: u16,
        audio_enabled: bool,
        clipboard_sync: bool,
        preferred_codec: VideoCodecKind,
    ) -> StreamProfile {
        let clamped_fps = target_fps.clamp(15, 120);
        let (quality_preset, min_kbps, max_kbps) = match self {
            Self::Auto => (QualityPreset::Balanced, 1_500, 20_000),
            Self::Ultra => (QualityPreset::Balanced, 4_000, 45_000),
            Self::High => (QualityPreset::Balanced, 2_500, 25_000),
            Self::Smooth => (QualityPreset::LowLatencyGame, 800, 8_000),
        };
        let bitrate_mode = match self {
            Self::Auto => nndesk_domain::BitrateMode::Auto,
            Self::Ultra | Self::High | Self::Smooth => nndesk_domain::BitrateMode::Preset,
        };
        StreamProfile {
            quality_preset,
            bitrate_mode,
            target_fps: clamped_fps,
            min_bitrate_kbps: min_kbps,
            max_bitrate_kbps: max_kbps,
            preferred_codec,
            chroma: ChromaSubsampling::Yuv420,
            color_depth: ColorDepth::Bit8,
            cursor_mode: CursorMode::DesktopLocal,
            audio_enabled,
            clipboard_sync,
        }
    }
}

/// 「我的」页面全部真实可持久化偏好设置（底层落盘至 `settings.toml` + `mobile_prefs.json`）。
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileSettings {
    pub device_name: String,
    pub theme_mode: MobileThemeMode,
    pub default_interaction_mode: MobileInteractionMode,
    pub default_quality_preset: MobileQualityPreset,
    pub default_target_fps: i32,
    pub default_landscape: bool,
    pub audio_enabled: bool,
    pub clipboard_sync_enabled: bool,
    pub auto_read_clipboard_assist: bool,
    pub relay_mode: MobileRelayMode,
    pub custom_relay_urls: Vec<String>,
}

impl MobileSettings {
    /// 合并到共享基础设施层 `AppSettings`，按平台回退默认设备名并强制关闭移动端被控入站开关（`allow_incoming = false`）。
    pub fn apply_to_app_settings(&self, base: &mut AppSettings, client_os: &str) {
        let clean_name = self.device_name.trim();
        base.device_name = if clean_name.is_empty() {
            default_mobile_device_name(client_os).to_owned()
        } else {
            clean_name.chars().take(64).collect()
        };
        base.theme = match self.theme_mode {
            MobileThemeMode::Light => ThemePreference::Light,
            MobileThemeMode::Dark => ThemePreference::Dark,
            MobileThemeMode::System => ThemePreference::System,
        };
        base.relay_policy = match self.relay_mode {
            MobileRelayMode::DefaultPublic => RelayPolicy::DefaultN0,
            MobileRelayMode::DirectOnly => RelayPolicy::Disabled,
            MobileRelayMode::CustomServer => {
                let urls: Vec<String> = self
                    .custom_relay_urls
                    .iter()
                    .map(|u| u.trim().to_owned())
                    .filter(|u| !u.is_empty())
                    .collect();
                if urls.is_empty() {
                    RelayPolicy::DefaultN0
                } else {
                    RelayPolicy::Custom(urls)
                }
            }
        };
        base.default_profile = self.default_quality_preset.into_stream_profile(
            self.default_target_fps.clamp(15, 120) as u16,
            self.audio_enabled,
            self.clipboard_sync_enabled,
        );
        base.launch_on_startup = false;
        base.access_policy.allow_incoming = false;
        base.access_policy.allow_unattended = false;
        base.access_policy.default_access_mode = AccessMode::ViewOnly;
    }
}
