//! 会话视频管线内部状态（`VideoPipelineState`）与单帧推送反馈（`VideoPushOutcome`）。
//! 从 `media/mod.rs` 拆出，保持门面文件精简；字段仅对 `media` 模块可见。
//!
//! @author kongweiguang

#[cfg(any(target_os = "android", test))]
use std::collections::BTreeMap;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use nndesk_domain::VideoCodecKind;
use nndesk_media::codec::annex_b::ParameterSetCache;
use nndesk_protocol::IdrReason;

use crate::{
    media::{
        android_codec::{
            AndroidDecoderFallbackLadder, DecoderFallbackTier, DecoderStallWatchdog,
            VideoRecoveryAction,
        },
        recovery_gate::MobileFrameRecoveryGate,
    },
    types::MobileVideoFrameSink,
};

/// 已真正送入平台渲染输出的帧身份；代次用于拒绝对重连后的迟到渲染回调。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RenderedVideoFrame {
    pub(crate) display_id: u16,
    pub(crate) frame_seq: u64,
    pub(crate) generation: u64,
    pub(crate) pts_us: u64,
    /// Android Surface 代次；iOS 使用渲染器本地代次，因此这里留空。
    pub(crate) surface_generation: Option<u64>,
}

/// 已释放到 Surface 但尚未获得显示合成确认的单帧呈现身份。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingSurfacePresentation {
    pub(crate) identity: RenderedVideoFrame,
    /// 在成功 `release_output_buffer(..., true)` 后由队列单调分配，用于 doFrame cutoff。
    pub(crate) release_watermark: u64,
}

/// 已释放到 Surface 但尚未获得显示合成确认的帧队列。
///
/// 队列只负责暂存与合并，绝不会在 `push` 时发送呈现事件；调用方必须在
/// post-composition 回调中显式执行带 cutoff 的 `commit_latest`。
#[derive(Default)]
pub(crate) struct PendingPresentationQueue {
    frames: VecDeque<PendingSurfacePresentation>,
    /// 跨 flush／detach 保留，避免旧 cutoff 在新 Surface 上提前提交新帧。
    next_release_watermark: u64,
}

impl PendingPresentationQueue {
    const MAX_PENDING_FRAMES: usize = 256;
    /// 暂存一帧已释放输出并分配水位；超过上限时丢弃最旧帧，且不产生任何所有权推进。
    pub(crate) fn push(&mut self, identity: RenderedVideoFrame) -> u64 {
        self.next_release_watermark = self
            .next_release_watermark
            .checked_add(1)
            .expect("surface release watermark exhausted");
        let release_watermark = self.next_release_watermark;
        if self.frames.len() >= Self::MAX_PENDING_FRAMES {
            let _ = self.frames.pop_front();
        }
        self.frames.push_back(PendingSurfacePresentation {
            identity,
            release_watermark,
        });
        release_watermark
    }

    /// Surface detach、codec flush 或代次变化时整队失效，但水位本身不回退。
    pub(crate) fn clear(&mut self) {
        self.frames.clear();
    }

    /// 返回指定连接／Surface 当前仍 pending 的最高水位；没有待提交帧时返回 0。
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn latest_release_watermark(&self, generation: u64, surface_generation: u64) -> u64 {
        self.frames
            .iter()
            .filter(|frame| {
                frame.identity.generation == generation
                    && frame.identity.surface_generation == Some(surface_generation)
            })
            .map(|frame| frame.release_watermark)
            .max()
            .unwrap_or(0)
    }

    /// 只提取 `release_watermark <= cutoff` 的帧，每 display/generation 合并为最新一帧；
    /// 晚于 doFrame 采样的释放原样留队，绝不能被本次 commit 顺带排空。
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn commit_latest(&mut self, cutoff_watermark: u64) -> Vec<RenderedVideoFrame> {
        let mut eligible = Vec::new();
        let mut remaining = VecDeque::new();
        for frame in self.frames.drain(..) {
            if frame.release_watermark <= cutoff_watermark {
                eligible.push(frame);
            } else {
                remaining.push_back(frame);
            }
        }
        self.frames = remaining;

        let mut latest = BTreeMap::new();
        for frame in eligible {
            latest.insert(
                (
                    frame.identity.generation,
                    frame.identity.display_id,
                    frame.identity.surface_generation,
                ),
                frame,
            );
        }
        latest.into_values().map(|frame| frame.identity).collect()
    }
}

/// 单帧视频推入媒体引擎后的反馈结果（供 `run_video_pump` 驱动节流 `RequestIdr` 与尺寸通知）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VideoPushOutcome {
    pub decode_time_us: u32,
    pub need_idr: Option<IdrReason>,
    pub format_changed_size: Option<(u32, u32)>,
    pub decoded_or_accepted: bool,
    /// 解码器配置失败或零输出卡死升级时需要视频泵执行的编码恢复动作。
    pub recovery_action: Option<VideoRecoveryAction>,
}

/// 视频泵 250ms 周期看门狗节拍输出。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VideoWatchdogOutcome {
    pub need_idr: Option<IdrReason>,
    pub recovery_action: Option<VideoRecoveryAction>,
    pub format_changed_size: Option<(u32, u32)>,
    pub telemetry_changed: bool,
}

pub(super) struct VideoPipelineState {
    pub(super) codec: Option<VideoCodecKind>,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) param_cache: ParameterSetCache,
    /// 帧序号断层检测、乱序过滤与关键帧恢复门控状态机（单一真值源）。
    pub(super) recovery_gate: MobileFrameRecoveryGate,
    pub(super) rendered_any_frame: bool,
    pub(super) surface_attached: bool,
    pub(super) sink_generation: u64,
    pub(super) pending_idr: Option<IdrReason>,
    pub(super) frames_scratch: Vec<u8>,
    pub(super) video_sink: Option<Arc<dyn MobileVideoFrameSink>>,
    /// 会话级 4 档解码器降级状态机（含 HEVC 锁定，跨质量切换与 Surface 重绑持久）。
    pub(super) decoder_ladder: AndroidDecoderFallbackLadder,
    /// 首帧零输出卡死看门狗（与真实解码器隔离，便于宿主机确定性单测）。
    pub(super) watchdog: DecoderStallWatchdog,
    /// 当前活跃解码器组件名（Android 实测名或宿主渲染器标签）。
    pub(super) active_decoder_name: Option<String>,
    /// 上一次快照是否包含持续无画面告警，用于抑制重复快照风暴。
    pub(super) last_warning_present: bool,
    #[cfg(target_os = "android")]
    pub(super) android_slot: super::android_codec::imp::AndroidCodecSlot,
}

impl VideoPipelineState {
    /// 创建初始待命态：默认 1920x1080，等待首个 IDR，尚未挂载输出。
    pub(super) fn new() -> Self {
        Self {
            codec: None,
            width: 1920,
            height: 1080,
            param_cache: ParameterSetCache::new(),
            recovery_gate: MobileFrameRecoveryGate::new(),
            rendered_any_frame: false,
            surface_attached: false,
            sink_generation: 0,
            pending_idr: None,
            frames_scratch: Vec::with_capacity(256 * 1024),
            video_sink: None,
            decoder_ladder: AndroidDecoderFallbackLadder::new(),
            watchdog: DecoderStallWatchdog::new(),
            active_decoder_name: None,
            last_warning_present: false,
            #[cfg(target_os = "android")]
            android_slot: super::android_codec::imp::AndroidCodecSlot::default(),
        }
    }

    /// 判断当前是否存在活跃的视频渲染输出（Android 原生 `Surface` 或宿主 `video_sink`）。
    pub(super) fn has_active_output(&self) -> bool {
        #[cfg(target_os = "android")]
        {
            self.android_slot.has_surface() || self.video_sink.is_some()
        }
        #[cfg(not(target_os = "android"))]
        {
            self.surface_attached || self.video_sink.is_some()
        }
    }

    /// 每次绑定或解绑渲染目标时递增代数并同步至原子镜像，拦截锁外回调窗口内的晚到旧帧。
    pub(super) fn bump_sink_generation(&mut self, mirror: &AtomicU64) {
        self.sink_generation = self.sink_generation.wrapping_add(1);
        mirror.store(self.sink_generation, Ordering::Release);
    }

    /// 标记渲染输出刚刚绑定就绪：递增代数并置位 `DecoderReset` 待发关键帧请求。
    pub(super) fn mark_output_attached(&mut self, mirror: &AtomicU64) {
        self.bump_sink_generation(mirror);
        self.surface_attached = true;
        self.recovery_gate.reset_stream();
        self.rendered_any_frame = false;
        self.pending_idr = Some(IdrReason::DecoderReset);
        self.decoder_ladder.on_surface_reattach();
        self.watchdog.on_surface_attached();
        self.last_warning_present = false;
    }

    /// 标记全部渲染输出已解绑：置回未挂载态并清空待发 IDR 请求。
    pub(super) fn mark_all_outputs_detached(&mut self) {
        self.surface_attached = false;
        self.recovery_gate.reset_stream();
        self.rendered_any_frame = false;
        self.pending_idr = None;
        self.watchdog.on_surface_detached();
        self.last_warning_present = false;
    }

    /// 重置流参数集缓存与解码状态；若当前已挂载活跃输出则置位 `DisplaySwitch` 待发请求。
    pub(super) fn reset_for_stream_switch(&mut self) -> bool {
        self.param_cache.clear();
        self.recovery_gate.reset_stream();
        self.rendered_any_frame = false;
        self.watchdog.reset_for_new_decoder();
        #[cfg(target_os = "android")]
        self.android_slot.reset_decoder();
        if self.has_active_output() {
            self.pending_idr = Some(IdrReason::DisplaySwitch);
            true
        } else {
            self.pending_idr = None;
            false
        }
    }

    /// 首帧渲染成功后统一推进看门狗与首帧标记；若门控已因断层/重置冻结，不得因迟到呈现回执误解冻。
    pub(super) fn record_rendered_frame(&mut self, now: Instant) -> bool {
        let first_presentation = !self.rendered_any_frame || !self.watchdog.rendered_any_frame();
        self.rendered_any_frame = true;
        if !self.recovery_gate.is_awaiting_idr() {
            self.pending_idr = None;
        }
        self.watchdog.record_rendered_frame(now);
        first_presentation
    }

    /// 生成视频恢复遥测三元组：`(stage, active_decoder_name, stall_warning)`。
    pub(super) fn recovery_telemetry(&self, now: Instant) -> (i32, Option<String>, Option<String>) {
        let stage = self.decoder_ladder.telemetry_stage();
        let active_decoder_name = self.active_decoder_name.clone();
        let unrendered = self.has_active_output() && !self.watchdog.rendered_any_frame();
        let warning = if unrendered
            && (self.decoder_ladder.is_exhausted() || self.watchdog.should_warn(now))
        {
            let text = if self.decoder_ladder.is_exhausted() {
                "当前设备硬件解码异常，可一键切换 H.264 兼容模式重试"
            } else if self.decoder_ladder.tier() != DecoderFallbackTier::StandardLowLatency
                || self.decoder_ladder.is_hevc_locked_out()
            {
                "正在尝试兼容模式恢复画面…"
            } else {
                "画面解码暂未出帧，正在自动恢复…"
            };
            Some(text.to_owned())
        } else {
            None
        };
        (stage, active_decoder_name, warning)
    }

    /// 构造跨语言快照字段并返回告警可见性是否发生变化。
    pub(super) fn snapshot_recovery_fields(
        &mut self,
        now: Instant,
    ) -> (i32, Option<String>, Option<String>, bool) {
        let (stage, decoder, warning) = self.recovery_telemetry(now);
        let present = warning.is_some();
        let changed = present != self.last_warning_present;
        self.last_warning_present = present;
        (stage, decoder, warning, changed)
    }

    /// 帧未能送入解码器（输入队列忙或超过输入缓冲上限）时标记参考链断裂。
    ///
    /// 设计原因：丢掉的可能是 IDR 或参考 P 帧，后续 P 帧都会引用它，继续解码只会花屏；
    /// 因此保持/恢复 `awaiting_idr = true`，并优先保留更紧急的已取出原因，否则以 `PacketLoss` 请求新关键帧。
    #[cfg(target_os = "android")]
    pub(super) fn mark_reference_chain_broken(
        &mut self,
        taken_pending: Option<IdrReason>,
    ) -> IdrReason {
        self.recovery_gate.freeze_until_idr();
        super::android_codec::idr_reason_after_input_drop(taken_pending)
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;
    use crate::media::android_codec::AndroidVideoCodecCapabilities;

    #[test]
    fn exhausted_decoder_warning_does_not_require_a_queued_input() {
        let mut state = VideoPipelineState::new();
        state.mark_output_attached(&AtomicU64::new(0));
        state.decoder_ladder.set_stream_codec(VideoCodecKind::H264);
        let caps = AndroidVideoCodecCapabilities::default();
        for _ in 0..8 {
            let _ = state.decoder_ladder.next_recovery_step(&caps);
        }
        assert!(state.decoder_ladder.is_exhausted());
        let (_, _, warning) = state.recovery_telemetry(Instant::now());
        assert!(
            warning.is_some(),
            "configuration exhaustion must be visible even before any input is queued"
        );
    }
}
