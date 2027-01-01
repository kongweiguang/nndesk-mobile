//! NDK `AMediaCodec` + `ANativeWindow` 零拷贝硬解引擎与跨平台可测参数策略：
//! - 四档确定性解码器降级阶梯（标准低延迟 -> 最小安全配置 -> 显式软件解码器 -> 会话级 HEVC 降级 H.264）；
//! - 零输出卡死看门狗（首帧渲染前持续计数并触发分级自愈），避免 `queueInputBuffer` 受理后永久黑屏；
//! - 严格保证 `attach_surface` / `detach_surface` 并发安全：`detach_surface` 在互斥锁保护下先 `stop` 并销毁
//!   `AMediaCodec`，再释放 `ANativeWindow` 引用，杜绝锁屏/退后台 `surfaceDestroyed` 悬垂指针崩溃或死锁。
//!
//! @author kongweiguang

use std::{
    sync::{OnceLock, RwLock},
    time::{Duration, Instant},
};

use nndesk_domain::VideoCodecKind;
use nndesk_media::codec::annex_b::ParameterSetCache;
use nndesk_protocol::IdrReason;
use serde::{Deserialize, Serialize};

/// 标准 Android 11+ 低延迟硬解键名。
pub const KEY_LOW_LATENCY: &str = "low-latency";
/// 实时线程调度优先级键名（`0` = Realtime）。
pub const KEY_PRIORITY: &str = "priority";
/// 最高硬件工作频率提示键名。
pub const KEY_OPERATING_RATE: &str = "operating-rate";
/// 高通骁龙硬件解码器零帧延迟扩展键。
pub const KEY_QTI_LOW_LATENCY: &str = "vendor.qti-ext-dec-low-latency.enable";
/// WebRTC 通用硬件低延迟扩展键（部分骁龙/三星 Exynos 固件识别）。
pub const KEY_RTC_LOW_LATENCY: &str = "vendor.rtc-ext-dec-low-latency.enable";
/// 联发科天玑硬件解码器低延迟扩展键。
pub const KEY_MTK_LOW_LATENCY: &str = "vendor.mtk-ext-dec-low-latency.enable";
/// 单帧最大输入缓冲区提示（4 MiB，足以容纳 4K IDR 关键帧）。
pub const KEY_MAX_INPUT_SIZE: &str = "max-input-size";
const DEFAULT_MAX_INPUT_BYTES: i32 = 4 * 1024 * 1024;

/// 看门狗周期巡检定频（Android 视频泵在静止桌面期也按此节拍排空延迟输出并检查卡死）。
pub const WATCHDOG_TICK_INTERVAL: Duration = Duration::from_millis(250);
/// 首帧渲染前累计送入解码器的输入包数量阈值。
pub const DECODER_STALL_MIN_QUEUED_INPUTS: u32 = 8;
/// 达到输入数量阈值后触发自动升级恢复的最短耗时。
pub const DECODER_STALL_INPUT_WINDOW: Duration = Duration::from_millis(1_500);
/// 收到有效 IDR 输入后仍未出帧时触发自动升级恢复的兜底时限。
pub const DECODER_STALL_IDR_DEADLINE: Duration = Duration::from_millis(2_500);
/// 连接且 Surface 活跃但持续无画面时向 UI 暴露可操作告警的时限。
pub const DECODER_STALL_WARNING_AFTER: Duration = Duration::from_millis(6_000);
/// 首帧未出时重试 `RequestIdr` 的初始退避间隔。
pub const BOOTSTRAP_IDR_RETRY_INITIAL: Duration = Duration::from_millis(350);
/// 首帧未出时重试 `RequestIdr` 的最大退避间隔。
pub const BOOTSTRAP_IDR_RETRY_MAX: Duration = Duration::from_millis(2_000);

/// 四档确定性 Android 解码器降级阶梯。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DecoderFallbackTier {
    /// Tier 0：默认 MIME / 首选硬件解码器 + 标准 `low-latency=1`。
    #[default]
    StandardLowLatency,
    /// Tier 1：仅 `mime + width + height + csd-*` 的严格最小安全配置，剔除所有扩展键。
    MinimalSafeConfig,
    /// Tier 2：按名称显式打开 Android 软件解码器，并使用最小安全配置。
    ExplicitSoftwareCodec,
    /// Tier 3：会话级锁定 HEVC 并降级到 H.264 8-bit 4:2:0，再从 H.264 Tier 0 重新开始。
    CodecDowngradeToH264,
}

impl DecoderFallbackTier {
    /// 映射为 `MobileSessionSnapshot.video_recovery_stage` 的遥测阶段编号。
    pub const fn telemetry_stage(self) -> i32 {
        match self {
            Self::StandardLowLatency => 0,
            Self::MinimalSafeConfig => 1,
            Self::ExplicitSoftwareCodec => 2,
            Self::CodecDowngradeToH264 => 3,
        }
    }
}

/// 需要在网络控制面执行的视频编码恢复动作（由视频泵转译为 `UpdateProfile` / `RequestIdr`）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoRecoveryAction {
    /// 会话级降级到 H.264 8-bit 4:2:0 并重新开始 4 档阶梯。
    SwitchToH264,
    /// 用户主动点击「兼容模式重试」：显式 H.264 软件解码器 + 强制刷新 IDR。
    RetrySoftwareH264,
}

/// 解码器配置/零输出失败后的下一步恢复指令。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecoderRecoveryStep {
    /// 以新阶梯档位重建当前编码格式的解码器。
    Reconfigure {
        tier: DecoderFallbackTier,
        codec: VideoCodecKind,
        decoder_name: Option<String>,
        request_idr: bool,
        /// 需要下发 `UpdateProfile` 请求 H.264 8-bit 4:2:0。
        request_profile_update: bool,
    },
    /// 会话级锁定 HEVC 并请求宿主切换到 H.264。
    DowngradeToH264 {
        request_profile_update: bool,
        request_idr: bool,
    },
    /// 所有阶梯档位均已耗尽，交由 UI 提示用户手动「兼容模式重试」。
    Exhausted,
}

/// Kotlin `AndroidVideoCodecProbe` 通过 JNI JSON 注入的真实设备解码能力（主机单测/iOS 走安全默认值）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AndroidVideoCodecCapabilities {
    pub h264_supported: bool,
    pub hevc_supported: bool,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    /// 已按「首选硬件 -> 次选硬件」排序的 H.264 硬件解码器名称。
    pub h264_hardware_decoders: Vec<String>,
    /// 已按「首选软件 -> 兜底软件」排序的 H.264 软件解码器名称。
    pub h264_software_decoders: Vec<String>,
    pub hevc_hardware_decoders: Vec<String>,
    pub hevc_software_decoders: Vec<String>,
}

impl Default for AndroidVideoCodecCapabilities {
    fn default() -> Self {
        Self {
            h264_supported: true,
            hevc_supported: true,
            max_width: 3840,
            max_height: 2160,
            max_fps: 120,
            h264_hardware_decoders: Vec::new(),
            h264_software_decoders: vec![
                "c2.android.avc.decoder".to_owned(),
                "OMX.google.h264.decoder".to_owned(),
            ],
            hevc_hardware_decoders: Vec::new(),
            hevc_software_decoders: vec![
                "c2.android.hevc.decoder".to_owned(),
                "OMX.google.hevc.decoder".to_owned(),
            ],
        }
    }
}

static ANDROID_VIDEO_CODEC_CAPABILITIES: OnceLock<RwLock<AndroidVideoCodecCapabilities>> =
    OnceLock::new();

fn capabilities_cell() -> &'static RwLock<AndroidVideoCodecCapabilities> {
    ANDROID_VIDEO_CODEC_CAPABILITIES
        .get_or_init(|| RwLock::new(AndroidVideoCodecCapabilities::default()))
}

/// 注入 Kotlin 探测到的真实解码能力 JSON；畸形输入安全回退为默认基线，绝不导致初始化崩溃。
pub fn set_android_video_codec_capabilities_json(raw_json: &str) -> AndroidVideoCodecCapabilities {
    let parsed = serde_json::from_str::<AndroidVideoCodecCapabilities>(raw_json)
        .unwrap_or_default()
        .sanitized();
    *capabilities_cell()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = parsed.clone();
    parsed
}

/// 直接注入解码能力（供单测与 JNI 共用）。
pub fn set_android_video_codec_capabilities(
    caps: AndroidVideoCodecCapabilities,
) -> AndroidVideoCodecCapabilities {
    let sanitized = caps.sanitized();
    *capabilities_cell()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = sanitized.clone();
    sanitized
}

/// 读取当前设备解码能力（未注入时返回主机单测/iOS 安全默认值）。
pub fn android_video_codec_capabilities() -> AndroidVideoCodecCapabilities {
    capabilities_cell()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

impl AndroidVideoCodecCapabilities {
    /// 清洗非法分辨率/帧率与空白解码器名称，确保后续配置构造绝不 panic。
    fn sanitized(mut self) -> Self {
        self.max_width = self.max_width.clamp(320, 7680);
        self.max_height = self.max_height.clamp(240, 4320);
        self.max_fps = self.max_fps.clamp(15, 144);
        for list in [
            &mut self.h264_hardware_decoders,
            &mut self.h264_software_decoders,
            &mut self.hevc_hardware_decoders,
            &mut self.hevc_software_decoders,
        ] {
            list.retain(|name| !name.trim().is_empty());
            for name in list.iter_mut() {
                *name = name.trim().to_owned();
            }
        }
        if !self.h264_supported && !self.hevc_supported {
            // 极端畸形探测结果：至少保留 H.264 作为兼容兜底，避免握手能力列表为空。
            self.h264_supported = true;
        }
        self
    }

    /// 判断设备是否存在指定编码格式的解码器。
    pub fn supports_codec(&self, codec: VideoCodecKind) -> bool {
        match codec {
            VideoCodecKind::H264 => self.h264_supported,
            VideoCodecKind::Hevc => self.hevc_supported,
            VideoCodecKind::Av1 => false,
        }
    }

    /// 按优先级生成握手能力列表：HEVC 可用且未被会话锁定时优先 HEVC，否则仅 H.264。
    pub fn supported_codecs(&self, prefer_h264: bool) -> Vec<VideoCodecKind> {
        if !prefer_h264 && self.hevc_supported {
            vec![VideoCodecKind::Hevc, VideoCodecKind::H264]
        } else {
            vec![VideoCodecKind::H264]
        }
    }

    /// 返回当前应请求的首选编码格式。
    pub fn preferred_codec(&self, prefer_h264: bool) -> VideoCodecKind {
        if !prefer_h264 && self.hevc_supported {
            VideoCodecKind::Hevc
        } else {
            VideoCodecKind::H264
        }
    }

    /// 返回指定编码格式的首选硬件解码器名称（无显式候选时返回 `None` 以走 MIME 默认选择）。
    pub fn hardware_decoder(&self, codec: VideoCodecKind) -> Option<String> {
        let list = match codec {
            VideoCodecKind::H264 => &self.h264_hardware_decoders,
            VideoCodecKind::Hevc => &self.hevc_hardware_decoders,
            VideoCodecKind::Av1 => return None,
        };
        list.first().cloned()
    }

    /// 返回指定编码格式按优先级排序的软件解码器候选；缺省时回退到 Android 公共软件解码器名称。
    pub fn software_candidates(&self, codec: VideoCodecKind) -> Vec<String> {
        match codec {
            VideoCodecKind::H264 if !self.h264_software_decoders.is_empty() => {
                self.h264_software_decoders.clone()
            }
            VideoCodecKind::Hevc if !self.hevc_software_decoders.is_empty() => {
                self.hevc_software_decoders.clone()
            }
            VideoCodecKind::H264 => vec![
                "c2.android.avc.decoder".to_owned(),
                "OMX.google.h264.decoder".to_owned(),
            ],
            VideoCodecKind::Hevc => vec![
                "c2.android.hevc.decoder".to_owned(),
                "OMX.google.hevc.decoder".to_owned(),
            ],
            VideoCodecKind::Av1 => Vec::new(),
        }
    }

    /// 按索引返回软件解码器候选，越界返回 `None`。
    pub fn software_decoder(&self, codec: VideoCodecKind, index: usize) -> Option<String> {
        self.software_candidates(codec).into_iter().nth(index)
    }
}

/// 会话级 Android 解码器降级状态机（跨重连 Surface 保留 HEVC 锁定，只在新建会话时重置）。
#[derive(Clone, Debug)]
pub struct AndroidDecoderFallbackLadder {
    tier: DecoderFallbackTier,
    active_codec: VideoCodecKind,
    software_candidate_index: usize,
    hevc_locked_out: bool,
    exhausted: bool,
    /// 降级协商失败后暂停自动阶梯，但保留活动 HEVC；仅成功提交/显式重试/重挂输出可清除。
    recovery_paused: bool,
    configure_attempts: u32,
}

impl Default for AndroidDecoderFallbackLadder {
    fn default() -> Self {
        Self::new()
    }
}

impl AndroidDecoderFallbackLadder {
    /// 创建初始 Tier 0 状态机（默认等待 HEVC，如设备仅支持 H.264 由调用方设置首选编码）。
    pub fn new() -> Self {
        Self {
            tier: DecoderFallbackTier::StandardLowLatency,
            active_codec: VideoCodecKind::Hevc,
            software_candidate_index: 0,
            hevc_locked_out: false,
            exhausted: false,
            recovery_paused: false,
            configure_attempts: 0,
        }
    }

    /// 当前处于的阶梯档位。
    pub fn tier(&self) -> DecoderFallbackTier {
        self.tier
    }

    /// 当前会话锁定的编码格式。
    pub fn active_codec(&self) -> VideoCodecKind {
        if self.hevc_locked_out {
            VideoCodecKind::H264
        } else {
            self.active_codec
        }
    }

    /// 是否已锁定禁止 HEVC（质量档位切换与 Surface 重绑均必须保持该锁定）。
    pub fn is_hevc_locked_out(&self) -> bool {
        self.hevc_locked_out
    }

    /// 是否所有自动恢复档位均已耗尽。
    pub fn is_exhausted(&self) -> bool {
        self.exhausted
    }

    pub fn is_recovery_paused(&self) -> bool {
        self.recovery_paused
    }

    /// H.264 Profile 更新尚未确认时的待提交态，质量变化不得将其提前提交或取消。
    pub fn is_downgrade_pending(&self) -> bool {
        self.tier == DecoderFallbackTier::CodecDowngradeToH264 && !self.hevc_locked_out
    }

    /// 是否允许把协商结果提交到当前活动流；待确认/失败暂停期间只保留原编码。
    pub fn can_apply_stream_codec(&self, codec: VideoCodecKind) -> bool {
        !self.is_downgrade_pending() && (!self.recovery_paused || codec == self.active_codec)
    }

    /// 累计配置尝试次数（诊断用）。
    pub fn configure_attempts(&self) -> u32 {
        self.configure_attempts
    }

    /// 映射为跨语言快照的恢复阶段编号（4 表示所有阶梯耗尽）。
    pub fn telemetry_stage(&self) -> i32 {
        if self.exhausted {
            4
        } else {
            self.tier.telemetry_stage()
        }
    }

    /// 当流协商/首个视频帧确定编码格式时同步活跃编码；耗尽态只有显式重试或 Surface 重挂才可清除。
    pub fn set_stream_codec(&mut self, codec: VideoCodecKind) {
        if self.is_downgrade_pending() || (self.recovery_paused && codec != self.active_codec) {
            // 协商失败后仍保留旧活动编码；只有显式重试或 Surface 重挂可解除暂停。
            return;
        }
        let effective = if self.hevc_locked_out {
            VideoCodecKind::H264
        } else {
            codec
        };
        let codec_changed = effective != self.active_codec;
        if codec_changed {
            self.active_codec = effective;
        }
        if !self.exhausted
            && !self.recovery_paused
            && (codec_changed || self.tier == DecoderFallbackTier::CodecDowngradeToH264)
        {
            self.tier = DecoderFallbackTier::StandardLowLatency;
            self.software_candidate_index = 0;
        }
    }

    /// Surface 重挂是明确的新输出代次，允许从干净阶梯重试；HEVC 锁定仍跨代次保留。
    pub fn on_surface_reattach(&mut self) {
        self.tier = DecoderFallbackTier::StandardLowLatency;
        self.software_candidate_index = 0;
        self.exhausted = false;
        self.recovery_paused = false;
        if self.hevc_locked_out {
            self.active_codec = VideoCodecKind::H264;
        }
    }

    /// 会话级锁定 HEVC（可由降级阶梯、用户兼容模式或能力探测触发）。
    pub fn lock_out_hevc(&mut self) {
        // 显式降级动作必须从干净的 H.264 Tier 0 重新开始；即使此前 H.264 阶梯已耗尽，
        // 也不能保留 exhausted 导致用户/泵刚刚下发的 UpdateProfile 后仍无法重建解码器。
        self.hevc_locked_out = true;
        self.active_codec = VideoCodecKind::H264;
        self.tier = DecoderFallbackTier::StandardLowLatency;
        self.software_candidate_index = 0;
        self.exhausted = false;
        self.recovery_paused = false;
    }

    /// 降级协商失败时回滚到 HEVC，并暂停自动阶梯；会话层保留有界重试，成功后再提交锁定。
    pub fn rollback_h264_downgrade(&mut self) {
        if self.tier == DecoderFallbackTier::CodecDowngradeToH264 && !self.hevc_locked_out {
            self.active_codec = VideoCodecKind::Hevc;
            self.tier = DecoderFallbackTier::ExplicitSoftwareCodec;
            self.software_candidate_index = 0;
            self.exhausted = false;
            self.recovery_paused = true;
        }
    }
    /// 计算当前档位应显式打开的解码器组件名称（`None` 表示交由 MIME 默认选择）。
    pub fn decoder_name(&self, caps: &AndroidVideoCodecCapabilities) -> Option<String> {
        if self.exhausted {
            return None;
        }
        let codec = self.active_codec();
        match self.tier {
            DecoderFallbackTier::StandardLowLatency
            | DecoderFallbackTier::MinimalSafeConfig
            | DecoderFallbackTier::CodecDowngradeToH264 => caps.hardware_decoder(codec),
            DecoderFallbackTier::ExplicitSoftwareCodec => {
                caps.software_decoder(codec, self.software_candidate_index)
            }
        }
    }

    /// 构造当前档位对应的 `MediaFormat` 规约（Tier 3 降级后实际按 H.264 Tier 0 配置）。
    pub fn format_spec(
        &self,
        width: u32,
        height: u32,
        param_cache: &ParameterSetCache,
        caps: &AndroidVideoCodecCapabilities,
    ) -> LowLatencyMediaFormatSpec {
        let codec = self.active_codec();
        let (tier, decoder_name) = if self.tier == DecoderFallbackTier::CodecDowngradeToH264 {
            (
                DecoderFallbackTier::StandardLowLatency,
                caps.hardware_decoder(codec),
            )
        } else {
            (self.tier, self.decoder_name(caps))
        };
        LowLatencyMediaFormatSpec::build_for_tier(
            codec,
            width,
            height,
            param_cache,
            tier,
            decoder_name,
        )
    }

    /// 解码器配置/启动/零输出失败时推进一档；纯状态机便于宿主机确定性单测。
    pub fn next_recovery_step(
        &mut self,
        caps: &AndroidVideoCodecCapabilities,
    ) -> DecoderRecoveryStep {
        if self.exhausted || self.recovery_paused {
            return DecoderRecoveryStep::Exhausted;
        }
        self.configure_attempts = self.configure_attempts.saturating_add(1);
        let codec = self.active_codec();
        match self.tier {
            DecoderFallbackTier::StandardLowLatency => {
                self.tier = DecoderFallbackTier::MinimalSafeConfig;
                DecoderRecoveryStep::Reconfigure {
                    tier: self.tier,
                    codec,
                    decoder_name: self.decoder_name(caps),
                    request_idr: true,
                    request_profile_update: false,
                }
            }
            DecoderFallbackTier::MinimalSafeConfig => {
                self.tier = DecoderFallbackTier::ExplicitSoftwareCodec;
                self.software_candidate_index = 0;
                DecoderRecoveryStep::Reconfigure {
                    tier: self.tier,
                    codec,
                    decoder_name: self.decoder_name(caps),
                    request_idr: true,
                    request_profile_update: false,
                }
            }
            DecoderFallbackTier::ExplicitSoftwareCodec => {
                let candidates = caps.software_candidates(codec);
                if self.software_candidate_index + 1 < candidates.len() {
                    self.software_candidate_index += 1;
                    DecoderRecoveryStep::Reconfigure {
                        tier: self.tier,
                        codec,
                        decoder_name: self.decoder_name(caps),
                        request_idr: true,
                        request_profile_update: false,
                    }
                } else if codec != VideoCodecKind::H264 && !self.hevc_locked_out {
                    // 只进入「待协商」态；真正的 HEVC 锁定必须等 UpdateProfile 成功，失败可保留活动 HEVC。
                    self.tier = DecoderFallbackTier::CodecDowngradeToH264;
                    self.software_candidate_index = 0;
                    DecoderRecoveryStep::DowngradeToH264 {
                        request_profile_update: true,
                        request_idr: true,
                    }
                } else {
                    self.exhausted = true;
                    DecoderRecoveryStep::Exhausted
                }
            }
            DecoderFallbackTier::CodecDowngradeToH264 => {
                // 进入 H.264 后按干净 Tier 0 重新推进；异常路径下直接衔接 H.264 Tier 1。
                self.active_codec = VideoCodecKind::H264;
                self.tier = DecoderFallbackTier::MinimalSafeConfig;
                DecoderRecoveryStep::Reconfigure {
                    tier: self.tier,
                    codec: self.active_codec,
                    decoder_name: self.decoder_name(caps),
                    request_idr: true,
                    request_profile_update: true,
                }
            }
        }
    }

    /// 用户一键「兼容模式重试」：立即锁定 HEVC 并跳转 H.264 显式软件解码器。
    pub fn force_compatibility_step(
        &mut self,
        caps: &AndroidVideoCodecCapabilities,
    ) -> DecoderRecoveryStep {
        self.hevc_locked_out = true;
        self.active_codec = VideoCodecKind::H264;
        self.tier = DecoderFallbackTier::ExplicitSoftwareCodec;
        self.software_candidate_index = 0;
        self.exhausted = false;
        self.recovery_paused = false;
        self.configure_attempts = self.configure_attempts.saturating_add(1);
        DecoderRecoveryStep::Reconfigure {
            tier: self.tier,
            codec: self.active_codec,
            decoder_name: self.decoder_name(caps),
            request_idr: true,
            // 即使原本已是 H.264，也重新下发配置以确保宿主编码器回落 8-bit 4:2:0。
            request_profile_update: true,
        }
    }
}

/// 首帧零输出卡死看门狗纯状态机（与真实 `AMediaCodec` 解耦，宿主机可确定性测试）。
#[derive(Clone, Debug, Default)]
pub struct DecoderStallWatchdog {
    surface_attached: bool,
    rendered_frames_since_attach: u32,
    queued_inputs_since_render: u32,
    /// 首个任意有效输入的时刻，驱动「8 包 + 1500ms」分支；没有 IDR 时也能升级。
    first_queued_input_at: Option<Instant>,
    first_input_at: Option<Instant>,
    last_rendered_at: Option<Instant>,
    /// 跨解码器重建保留的零输出起点；否则每 2.5s 升级都会把 6s 告警重新清零，UI 永远看不到告警。
    warning_started_at: Option<Instant>,
}

impl DecoderStallWatchdog {
    /// 创建未挂载 Surface 的初始看门狗。
    pub fn new() -> Self {
        Self::default()
    }

    /// Surface 绑定或换代：清零首帧渲染计数并开始新的卡死观察窗口。
    pub fn on_surface_attached(&mut self) {
        self.on_surface_attached_at(Instant::now());
    }

    /// 显式时钟版本，供确定性测试和需要统一时钟的调用方使用。
    pub fn on_surface_attached_at(&mut self, now: Instant) {
        self.surface_attached = true;
        self.rendered_frames_since_attach = 0;
        self.queued_inputs_since_render = 0;
        self.first_queued_input_at = None;
        self.first_input_at = None;
        self.last_rendered_at = None;
        // 首帧 deadline 从输出 attach 开始，而不是等第一包才启动；重建时不清零它。
        self.warning_started_at = Some(now);
    }
    pub fn on_surface_detached(&mut self) {
        self.surface_attached = false;
        self.rendered_frames_since_attach = 0;
        self.queued_inputs_since_render = 0;
        self.first_queued_input_at = None;
        self.first_input_at = None;
        self.last_rendered_at = None;
        self.warning_started_at = None;
    }

    /// 解码器重建/参数切换后重置首帧观察窗口，但保留 Surface 挂载状态。
    pub fn reset_for_new_decoder(&mut self) {
        self.rendered_frames_since_attach = 0;
        self.queued_inputs_since_render = 0;
        self.first_queued_input_at = None;
        self.first_input_at = None;
        self.last_rendered_at = None;
        // 故意不清 warning_started_at：持续黑屏跨多次自动降级仍应累计到 6s 告警。
    }

    /// 记录成功送入解码器输入缓冲的一帧；`is_random_access` 为真时启动 IDR 等待时限。
    pub fn record_valid_input_queued(&mut self, now: Instant, is_random_access: bool) {
        self.record_input_attempt(now, is_random_access);
    }

    /// bootstrap 拒绝/队列失败也算输入尝试，防止反复失败帧永远不触发看门狗。
    pub fn record_input_failure(&mut self, now: Instant, is_random_access: bool) {
        self.record_input_attempt(now, is_random_access);
    }

    fn record_input_attempt(&mut self, now: Instant, is_random_access: bool) {
        if !self.surface_attached {
            return;
        }
        self.queued_inputs_since_render = self.queued_inputs_since_render.saturating_add(1);
        if self.first_queued_input_at.is_none() {
            self.first_queued_input_at = Some(now);
        }
        if self.warning_started_at.is_none_or(|started| started > now) {
            self.warning_started_at = Some(now);
        }
        if self.first_input_at.is_none() && is_random_access {
            self.first_input_at = Some(now);
        }
    }

    /// 已处理本轮升级但保留首帧告警起点和已呈现计数，避免终态每 250ms 重复告警。
    pub fn acknowledge_escalation(&mut self) {
        self.queued_inputs_since_render = 0;
        self.first_queued_input_at = None;
        self.first_input_at = None;
    }

    /// 记录解码器成功释放到 Surface 的一帧，首帧到达后清空输入积压计时。
    pub fn record_rendered_frame(&mut self, now: Instant) {
        self.rendered_frames_since_attach = self.rendered_frames_since_attach.saturating_add(1);
        self.queued_inputs_since_render = 0;
        self.first_queued_input_at = None;
        self.first_input_at = None;
        self.last_rendered_at = Some(now);
        self.warning_started_at = None;
    }

    /// 当前是否有「已送入但尚未确认出帧」的输入窗口（首帧后的卡死也纳入判断）。
    pub fn has_pending_zero_output(&self) -> bool {
        self.surface_attached
            && (self.first_input_at.is_some() || self.queued_inputs_since_render > 0)
    }

    /// Surface 挂载后是否已至少渲染过一帧。
    pub fn rendered_any_frame(&self) -> bool {
        self.rendered_frames_since_attach > 0
    }

    /// 当前 Surface 代次累计渲染帧数。
    pub fn rendered_frames_since_attach(&self) -> u32 {
        self.rendered_frames_since_attach
    }

    /// 最近一次渲染后累计送入但未出帧的输入包数。
    pub fn queued_inputs_since_render(&self) -> u32 {
        self.queued_inputs_since_render
    }

    /// 首个有效随机访问输入（IDR）送入时刻。
    pub fn first_input_at(&self) -> Option<Instant> {
        self.first_input_at
    }

    /// 最近一次成功出帧时刻。
    pub fn last_rendered_at(&self) -> Option<Instant> {
        self.last_rendered_at
    }

    /// 自首个有效 IDR 输入以来的卡死等待时长。
    pub fn stall_elapsed(&self, now: Instant) -> Option<Duration> {
        self.first_input_at
            .map(|first| now.saturating_duration_since(first))
    }

    /// 是否满足自动升级恢复条件：
    /// - `queued_inputs >= 8` 且等待 `>= 1500ms`；或
    /// - 收到有效 IDR 后仍零输出且等待 `>= 2500ms`。
    pub fn should_escalate(&self, now: Instant) -> bool {
        if !self.surface_attached || self.queued_inputs_since_render == 0 {
            return false;
        }
        if self.first_queued_input_at.is_some_and(|first| {
            self.queued_inputs_since_render >= DECODER_STALL_MIN_QUEUED_INPUTS
                && now.saturating_duration_since(first) >= DECODER_STALL_INPUT_WINDOW
        }) {
            return true;
        }
        let Some(elapsed) = self.stall_elapsed(now) else {
            return false;
        };
        elapsed >= DECODER_STALL_IDR_DEADLINE
    }

    /// 是否应向 UI 暴露持续无画面的可操作恢复告警（超过 6 秒仍未出帧）。
    pub fn should_warn(&self, now: Instant) -> bool {
        if !self.surface_attached {
            return false;
        }
        self.warning_started_at.is_some_and(|started| {
            now.saturating_duration_since(started) >= DECODER_STALL_WARNING_AFTER
        })
    }
}

/// 纯 Rust 构造的 `AMediaFormat` 配置规约（在主机单测与 Android NDK 真实硬解间 100% 共享同一生成逻辑）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LowLatencyMediaFormatSpec {
    pub mime: &'static str,
    pub width: i32,
    pub height: i32,
    /// 构造本规约所对应的降级档位。
    pub tier: DecoderFallbackTier,
    /// 显式解码器组件名（Tier 0/1 为首选硬件名，Tier 2 为软件解码器名；`None` 表示 MIME 默认）。
    pub decoder_name: Option<String>,
    pub int32_entries: Vec<(&'static str, i32)>,
    pub csd_0: Option<Vec<u8>>,
    pub csd_1: Option<Vec<u8>>,
}

impl LowLatencyMediaFormatSpec {
    /// 按默认 Tier 0 标准低延迟规约构造配置表（保留旧入口兼容测试与调用方）。
    pub fn build(
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        param_cache: &ParameterSetCache,
    ) -> Self {
        Self::build_for_tier(
            codec,
            width,
            height,
            param_cache,
            DecoderFallbackTier::StandardLowLatency,
            None,
        )
    }

    /// 按指定降级档位构造配置表：
    /// - Tier 0 仅附加标准 `low-latency=1` 与 `max-input-size`，不再盲目注入跨厂商 QTI/MTK/RTC 键或 `i32::MAX`；
    /// - Tier 1/2 严格只保留 `mime + width + height + csd-*`，规避固件拒绝任何扩展键导致的配置失败。
    pub fn build_for_tier(
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        param_cache: &ParameterSetCache,
        tier: DecoderFallbackTier,
        decoder_name: Option<String>,
    ) -> Self {
        let mime = codec_to_android_mime(codec);
        let safe_w = width.clamp(64, 7680) as i32;
        let safe_h = height.clamp(64, 4320) as i32;

        let mut int32_entries = vec![("width", safe_w), ("height", safe_h)];
        if tier == DecoderFallbackTier::StandardLowLatency {
            int32_entries.push((KEY_MAX_INPUT_SIZE, DEFAULT_MAX_INPUT_BYTES));
            int32_entries.push((KEY_LOW_LATENCY, 1));
        }

        let (csd_0, csd_1) = extract_csd_buffers(codec, param_cache);
        Self {
            mime,
            width: safe_w,
            height: safe_h,
            tier,
            decoder_name,
            int32_entries,
            csd_0,
            csd_1,
        }
    }
}

/// 将领域编码器类型映射为 Android `MediaFormat` 标准 MIME 字符串。
pub const fn codec_to_android_mime(codec: VideoCodecKind) -> &'static str {
    match codec {
        VideoCodecKind::H264 => "video/avc",
        VideoCodecKind::Hevc => "video/hevc",
        VideoCodecKind::Av1 => "video/av01",
    }
}

fn extract_csd_buffers(
    codec: VideoCodecKind,
    cache: &ParameterSetCache,
) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    if !cache.has_complete_sets(codec) {
        return (None, None);
    }
    match codec {
        VideoCodecKind::H264 => {
            let sps = cache.raw_sps().map(wrap_with_annex_b_start_code);
            let pps = cache.raw_pps().map(wrap_with_annex_b_start_code);
            (sps, pps)
        }
        VideoCodecKind::Hevc => {
            let combined = cache.to_annex_b_parameter_sets(VideoCodecKind::Hevc);
            ((!combined.is_empty()).then_some(combined), None)
        }
        VideoCodecKind::Av1 => (None, None),
    }
}

/// 帧未能送入 `AMediaCodec`（输入队列忙或超过输入缓冲上限）后应请求的关键帧原因。
///
/// 设计原因：若本帧已取出更紧急的待发原因（如重绑 Surface 的 `DecoderReset`），必须原样送回，
/// 否则一律按 `PacketLoss` 请求新关键帧修复断裂的参考链。纯函数，宿主单测可覆盖。
pub fn idr_reason_after_input_drop(taken_pending: Option<IdrReason>) -> IdrReason {
    taken_pending.unwrap_or(IdrReason::PacketLoss)
}

/// 根据 `OutputFormatChanged` 的 `width/height` 与 `crop-*` 键计算真实显示尺寸。
///
/// 设计原因：硬解器的 `width/height` 是宏块对齐后的缓冲尺寸（1080p 常报 1088），
/// 直接使用会让画面纵向拉伸 8px、触控坐标偏移；因此 `crop-right - crop-left + 1` 与
/// `crop-bottom - crop-top + 1` 为合法正数时优先使用，否则回退裸 `width/height`。
pub fn resolve_output_display_size(
    width: Option<i32>,
    height: Option<i32>,
    crop_left: Option<i32>,
    crop_right: Option<i32>,
    crop_top: Option<i32>,
    crop_bottom: Option<i32>,
) -> Option<(u32, u32)> {
    let cropped_w = match (crop_left, crop_right) {
        (Some(l), Some(r)) if l >= 0 && r >= l => r.checked_sub(l)?.checked_add(1),
        _ => None,
    };
    let cropped_h = match (crop_top, crop_bottom) {
        (Some(t), Some(b)) if t >= 0 && b >= t => b.checked_sub(t)?.checked_add(1),
        _ => None,
    };
    let w = cropped_w.or(width.filter(|v| *v > 0))?;
    let h = cropped_h.or(height.filter(|v| *v > 0))?;
    (w > 0 && h > 0).then_some((w as u32, h as u32))
}

fn wrap_with_annex_b_start_code(raw_nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + raw_nal.len());
    out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    out.extend_from_slice(raw_nal);
    out
}

#[cfg(target_os = "android")]
pub mod imp {
    use std::{
        collections::VecDeque,
        mem::MaybeUninit,
        slice,
        time::{Duration, Instant},
    };

    use ndk::{
        media::media_codec::{
            DequeuedInputBufferResult, DequeuedOutputBufferInfoResult, MediaCodec,
            MediaCodecDirection, MediaFormat,
        },
        native_window::NativeWindow,
    };
    use nndesk_domain::VideoCodecKind;
    use nndesk_media::codec::annex_b::ParameterSetCache;
    use tracing::warn;

    use super::{DecoderFallbackTier, LowLatencyMediaFormatSpec};
    use crate::media::RenderedVideoFrame;

    /// 解码器在途帧身份上限；超过后淘汰最旧 PTS，避免异常不出帧时内存无界增长。
    const MAX_TRACKED_FRAME_IDENTITIES: usize = 256;

    /// 将 `ndk::media::media_codec::MediaCodec` 封装为受外层 `Mutex` 独占同步保护的 `Send` 类型。
    struct SendMediaCodec(MediaCodec);

    // SAFETY: 所有对 `AMediaCodec*` 的访问均在外层 `Mutex<AndroidCodecSlot>` 互斥锁保护下串行执行，
    // 绝无多线程并发调用同一 `AMediaCodec*` 的情况。
    unsafe impl Send for SendMediaCodec {}

    struct ActiveDecoder {
        codec: SendMediaCodec,
        codec_kind: VideoCodecKind,
        width: u32,
        height: u32,
        tier: DecoderFallbackTier,
        decoder_name: Option<String>,
        /// 解码器自己通过 `OutputFormatChanged` 报告的裁剪后尺寸；上层按它更新流尺寸后不应触发重建。
        output_size: Option<(u32, u32)>,
        /// 输入 PTS 到原始线缆帧身份的先进先出映射，重复 PTS 也不会覆盖旧帧。
        frame_identities: VecDeque<(u64, RenderedVideoFrame)>,
    }

    /// 单帧送入输入缓冲的结果。
    enum InputQueueResult {
        Queued,
        Busy,
        Oversized,
        Fatal,
    }

    impl ActiveDecoder {
        /// 显式按安全顺序停机：先 `AMediaCodec_stop()` 断开与 `ANativeWindow` 缓冲队列连接，再在 `Drop` 中销毁实例。
        fn stop_cleanly(self) {
            let _ = self.codec.0.stop();
            drop(self);
        }
    }

    /// 单帧硬解执行结果；以下计数与身份仅表示 released，不代表已经显示。
    #[derive(Clone, Debug, Default)]
    pub struct AndroidDecodeStep {
        pub released_frames: u32,
        /// 成功释放到 `ANativeWindow` 但仍等待 post-composition 确认的帧身份。
        pub(crate) released_frame_identities: Vec<RenderedVideoFrame>,
        pub output_size: Option<(u32, u32)>,
        pub fatal_codec_error: bool,
        /// 本帧未能送入解码器（输入队列持续忙或帧超过输入缓冲），上层必须保持等待 IDR。
        pub input_dropped: bool,
    }

    /// 绑定单个远控会话的 Android NDK 硬解槽位（由外层 `Mutex` 保护）。
    #[derive(Default)]
    pub struct AndroidCodecSlot {
        window: Option<NativeWindow>,
        surface_width: u32,
        surface_height: u32,
        active: Option<ActiveDecoder>,
    }

    impl AndroidCodecSlot {
        /// 返回当前是否已绑定有效 `ANativeWindow` Surface。
        pub fn has_surface(&self) -> bool {
            self.window.is_some()
        }

        /// 返回当前活跃解码器组件名（供遥测快照展示）。
        pub fn active_decoder_name(&self) -> Option<String> {
            self.active
                .as_ref()
                .and_then(|dec| dec.decoder_name.clone())
        }

        /// 当前是否已存在完成配置并启动的活跃解码器实例。
        pub fn has_active_decoder(&self) -> bool {
            self.active.is_some()
        }

        /// 绑定或更新 `SurfaceView` 对应的 `NativeWindow`：先停止旧解码器，保存新窗口，下次喂入关键帧即以零拷贝启动。
        pub fn attach_window(&mut self, window: NativeWindow, width: u32, height: u32) {
            if let Some(old) = self.active.take() {
                old.stop_cleanly();
            }
            self.surface_width = width.max(64);
            self.surface_height = height.max(64);
            self.window = Some(window);
        }

        /// 在 `surfaceDestroyed` 退后台/息屏时同步立即停机：
        /// 严格先 `stop_cleanly()` 释放 `AMediaCodec`，再 `drop(NativeWindow)` 归还 `ANativeWindow_release` 引用计数！
        pub fn detach_window(&mut self) {
            if let Some(old_codec) = self.active.take() {
                old_codec.stop_cleanly();
            }
            let _ = self.window.take();
            self.surface_width = 0;
            self.surface_height = 0;
        }

        /// 当编码标准或参数集发生变更时重置活跃硬解实例。
        pub fn reset_decoder(&mut self) {
            if let Some(old_codec) = self.active.take() {
                old_codec.stop_cleanly();
            }
        }

        /// 确保针对当前 `codec_kind`、分辨率与降级档位的 `AMediaCodec` 已在 `NativeWindow` 上完成配置并启动。
        /// 配置/启动失败时不再就地重复选择同一损坏组件，而是返回 `Err` 交由上层四档阶梯推进到下一档。
        #[allow(clippy::too_many_arguments)]
        pub fn ensure_started(
            &mut self,
            codec_kind: VideoCodecKind,
            stream_width: u32,
            stream_height: u32,
            param_cache: &ParameterSetCache,
            tier: DecoderFallbackTier,
            decoder_name: Option<&str>,
        ) -> Result<bool, String> {
            let Some(window) = self.window.as_ref() else {
                return Err("Surface 尚未就绪".to_owned());
            };
            let w = if stream_width > 0 {
                stream_width
            } else {
                self.surface_width.max(1920)
            };
            let h = if stream_height > 0 {
                stream_height
            } else {
                self.surface_height.max(1080)
            };

            if let Some(existing) = &self.active
                && existing.codec_kind == codec_kind
                && existing.tier == tier
                && existing.decoder_name.as_deref() == decoder_name
                && ((existing.width == w && existing.height == h)
                    || existing.output_size == Some((w, h)))
            {
                return Ok(false);
            }

            if let Some(old) = self.active.take() {
                old.stop_cleanly();
            }

            let spec = LowLatencyMediaFormatSpec::build_for_tier(
                codec_kind,
                w,
                h,
                param_cache,
                tier,
                decoder_name.map(str::to_owned),
            );
            let mut format = MediaFormat::new();
            format.set_str("mime", spec.mime);
            for (k, v) in &spec.int32_entries {
                format.set_i32(k, *v);
            }
            if let Some(csd0) = &spec.csd_0 {
                format.set_buffer("csd-0", csd0);
            }
            if let Some(csd1) = &spec.csd_1 {
                format.set_buffer("csd-1", csd1);
            }

            let codec = match spec.decoder_name.as_deref() {
                Some(name) => MediaCodec::from_codec_name(name)
                    .ok_or_else(|| format!("无法按名称打开解码器组件 {name}"))?,
                None => MediaCodec::from_decoder_type(spec.mime)
                    .ok_or_else(|| format!("设备不支持硬件解码器 {}", spec.mime))?,
            };
            if let Err(err) = codec.configure(&format, Some(window), MediaCodecDirection::Decoder) {
                return Err(format!(
                    "配置 AMediaCodec 失败（tier={tier:?}, decoder={:?}）：{err:?}",
                    spec.decoder_name
                ));
            }
            codec
                .start()
                .map_err(|e| format!("启动 AMediaCodec 失败（tier={tier:?}）：{e:?}"))?;
            self.active = Some(ActiveDecoder {
                codec: SendMediaCodec(codec),
                codec_kind,
                width: w,
                height: h,
                tier,
                decoder_name: spec.decoder_name,
                output_size: None,
                frame_identities: VecDeque::new(),
            });
            Ok(true)
        }

        /// 静止桌面或无输入帧的周期看门狗节拍中，非阻塞排空解码器已就绪的延迟输出帧。
        pub(crate) fn drain_outputs(&mut self) -> AndroidDecodeStep {
            let mut step = AndroidDecodeStep::default();
            let Some(dec) = self.active.as_mut() else {
                return step;
            };
            drain_ready_outputs(dec, &mut step, Duration::ZERO);
            if step.fatal_codec_error {
                self.reset_decoder();
            } else if let Some(size) = step.output_size
                && let Some(active) = self.active.as_mut()
            {
                active.output_size = Some(size);
            }
            step
        }

        /// 将单帧 Annex-B 码流零拷贝送入 `AMediaCodec` 输入缓冲，并立即排干已就绪输出帧直出 `ANativeWindow`。
        pub(crate) fn decode_annex_b(
            &mut self,
            annex_b: &[u8],
            identity: RenderedVideoFrame,
            eager_first_frame_poll: bool,
        ) -> AndroidDecodeStep {
            let mut step = AndroidDecodeStep::default();
            let Some(dec) = self.active.as_mut() else {
                // 解码器尚未就绪：本帧同样未送入，必须保持等待 IDR。
                step.input_dropped = true;
                return step;
            };

            let mut queued = try_queue_input(&dec.codec.0, annex_b, identity.pts_us);
            if matches!(queued, InputQueueResult::Busy) {
                // 输入队列占满通常是输出未及时归还：先排空已就绪输出释放缓冲，再重试一次。
                drain_ready_outputs(dec, &mut step, Duration::ZERO);
                if !step.fatal_codec_error {
                    queued = try_queue_input(&dec.codec.0, annex_b, identity.pts_us);
                }
            }
            match queued {
                InputQueueResult::Queued => {
                    if dec.frame_identities.len() >= MAX_TRACKED_FRAME_IDENTITIES {
                        let _ = dec.frame_identities.pop_front();
                    }
                    dec.frame_identities.push_back((identity.pts_us, identity));
                }
                InputQueueResult::Busy => step.input_dropped = true,
                InputQueueResult::Oversized => {
                    warn!(
                        "单帧 {} 字节超过 AMediaCodec 输入缓冲，已丢弃并请求关键帧",
                        annex_b.len()
                    );
                    step.input_dropped = true;
                }
                InputQueueResult::Fatal => step.fatal_codec_error = true,
            }
            if step.fatal_codec_error {
                self.reset_decoder();
                return step;
            }

            drain_ready_outputs(dec, &mut step, Duration::ZERO);
            // 首帧 IDR 或画面静止期单帧到达时，执行最多 4ms 微轮询确保第 1 帧不等下一帧即刻上屏！
            if eager_first_frame_poll && step.released_frames == 0 {
                let deadline = Instant::now() + Duration::from_millis(4);
                while step.released_frames == 0 && Instant::now() < deadline {
                    drain_ready_outputs(dec, &mut step, Duration::from_micros(1_000));
                    if step.fatal_codec_error {
                        break;
                    }
                }
            }

            if step.fatal_codec_error {
                self.reset_decoder();
            } else if let Some(size) = step.output_size
                && let Some(active) = self.active.as_mut()
            {
                active.output_size = Some(size);
            }
            step
        }
    }

    /// 尝试取一个输入缓冲并拷入整帧 Annex-B；不修改任何上层状态，由调用方决定重试或丢帧。
    fn try_queue_input(codec: &MediaCodec, annex_b: &[u8], pts_us: u64) -> InputQueueResult {
        match codec.dequeue_input_buffer(Duration::from_micros(2_500)) {
            Ok(DequeuedInputBufferResult::Buffer(mut in_buf)) => {
                let dst: &mut [MaybeUninit<u8>] = in_buf.buffer_mut();
                if annex_b.len() > dst.len() {
                    // 必须把缓冲归还解码器，否则该缓冲永久泄漏；以 0 字节提交。
                    return match codec.queue_input_buffer(in_buf, 0, 0, pts_us, 0) {
                        Ok(_) => InputQueueResult::Oversized,
                        Err(_) => InputQueueResult::Fatal,
                    };
                }
                // SAFETY: `MaybeUninit<u8>` 与 `u8` 内存布局完全一致，仅向前 `annex_b.len()` 字节拷贝有效负载。
                let src_uninit: &[MaybeUninit<u8>] =
                    unsafe { slice::from_raw_parts(annex_b.as_ptr().cast(), annex_b.len()) };
                dst[..annex_b.len()].copy_from_slice(src_uninit);
                match codec.queue_input_buffer(in_buf, 0, annex_b.len(), pts_us, 0) {
                    Ok(_) => InputQueueResult::Queued,
                    Err(_) => InputQueueResult::Fatal,
                }
            }
            Ok(DequeuedInputBufferResult::TryAgainLater) => InputQueueResult::Busy,
            Err(_) => InputQueueResult::Fatal,
        }
    }

    /// 取出并移除匹配 PTS 的最早身份；相同 PTS 的包按输入顺序对应输出，避免覆盖。
    fn take_frame_identity(
        identities: &mut VecDeque<(u64, RenderedVideoFrame)>,
        pts_us: u64,
    ) -> Option<RenderedVideoFrame> {
        let index = identities
            .iter()
            .position(|(candidate, _)| *candidate == pts_us)?;
        identities.remove(index).map(|(_, identity)| identity)
    }

    fn drain_ready_outputs(
        dec: &mut ActiveDecoder,
        step: &mut AndroidDecodeStep,
        initial_timeout: Duration,
    ) {
        let ActiveDecoder {
            codec,
            frame_identities,
            ..
        } = dec;
        let codec = &codec.0;
        let mut timeout = initial_timeout;
        loop {
            match codec.dequeue_output_buffer(timeout) {
                Ok(DequeuedOutputBufferInfoResult::Buffer(out_buf)) => {
                    let info = out_buf.info();
                    let should_render = info.size() > 0;
                    let pts_us = info.presentation_time_us() as u64;
                    let identity = take_frame_identity(frame_identities, pts_us);
                    if codec.release_output_buffer(out_buf, should_render).is_err() {
                        step.fatal_codec_error = true;
                        break;
                    }
                    if should_render {
                        step.released_frames += 1;
                        if let Some(identity) = identity {
                            step.released_frame_identities.push(identity);
                        }
                    }
                    timeout = Duration::ZERO;
                }
                Ok(DequeuedOutputBufferInfoResult::OutputFormatChanged) => {
                    let fmt = codec.output_format();
                    if let Some(size) = super::resolve_output_display_size(
                        fmt.i32("width"),
                        fmt.i32("height"),
                        fmt.i32("crop-left"),
                        fmt.i32("crop-right"),
                        fmt.i32("crop-top"),
                        fmt.i32("crop-bottom"),
                    ) {
                        step.output_size = Some(size);
                    }
                    timeout = Duration::ZERO;
                }
                Ok(DequeuedOutputBufferInfoResult::OutputBuffersChanged) => {
                    timeout = Duration::ZERO;
                }
                Ok(DequeuedOutputBufferInfoResult::TryAgainLater) => break,
                Err(_) => {
                    step.fatal_codec_error = true;
                    break;
                }
            }
        }
    }
}
