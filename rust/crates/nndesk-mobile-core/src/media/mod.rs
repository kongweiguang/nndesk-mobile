//! 会话级音视频媒体管线门面（`SessionMediaEngine`）：
//! - 统一维护 `ParameterSetCache`（`VPS/SPS/PPS` 提取、切屏变更检测与 IDR 参数集前置补齐）、
//!   首帧/重绑渲染器后的关键帧门控自愈状态机，以及 `MobileAudioEngine`；
//! - Android 零拷贝解码实现位于 `media/android_pipeline.rs`，呈现确认队列位于 `media/presentation.rs`；
//! - 在 iOS / 宿主渲染器挂载时先释放互斥锁再向 `MobileVideoFrameSink` 投递补齐参数集的 Annex-B 帧，根绝重入死锁。
//!
//! @author kongweiguang

pub mod android_codec;
mod android_pipeline;
pub mod audio_engine;
pub mod audio_ring;
mod presentation;
mod recovery;
pub mod recovery_gate;
pub mod sps_dims;
mod video_state;

#[cfg(all(test, not(target_os = "android")))]
mod tests;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

use nndesk_domain::{SessionGeneration, VideoCodecKind};
use nndesk_protocol::{IdrReason, VideoFrameHeader};
use tokio::sync::{Notify, broadcast};

pub use crate::media::android_codec::VideoRecoveryAction;
use crate::media::android_codec::{
    AndroidVideoCodecCapabilities, android_video_codec_capabilities,
};
use crate::{
    media::audio_engine::MobileAudioEngine,
    types::{MobileEncodedVideoFrame, MobileVideoCodec, MobileVideoFrameSink},
};
use recovery_gate::FrameGateDecision;
use video_state::VideoPipelineState;
pub(crate) use video_state::{PendingPresentationQueue, RenderedVideoFrame};
pub use video_state::{VideoPushOutcome, VideoWatchdogOutcome};

/// 单个远控会话持有的音视频媒体核心引擎。
pub struct SessionMediaEngine {
    pub(in crate::media) video: Mutex<VideoPipelineState>,
    /// 实例级解码器能力快照；默认从 JNI 全局表读取，单测可直接注入以彻底消除并行竞态。
    pub(super) codec_capabilities: AndroidVideoCodecCapabilities,
    pub(super) sink_generation: AtomicU64,
    pub(super) idr_notify: Notify,
    audio: Arc<MobileAudioEngine>,
    /// 已确认显示合成的帧事件队列；与下方待呈现队列严格分离。
    pub(super) rendered_frame_tx: broadcast::Sender<RenderedVideoFrame>,
    /// 已释放但尚未获得 post-composition 确认的帧，禁止在 release 时直接推进 Ownership。
    pub(super) pending_presentation: Mutex<PendingPresentationQueue>,
    pub(super) presentation_connection_generation: AtomicU64,
    /// 实际首帧回执使恢复横幅/首帧状态失效；视频泵收到事件后只因此标志刷新一次快照。
    pub(super) presentation_state_dirty: AtomicBool,
}

impl Default for SessionMediaEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionMediaEngine {
    /// 创建初始待命态的会话媒体引擎，默认采集当前 JNI 全局解码能力快照。
    pub fn new() -> Self {
        Self::with_codec_capabilities(android_video_codec_capabilities())
    }

    /// 使用显式注入的解码能力构造会话媒体引擎，供测试隔离实例状态。
    pub fn with_codec_capabilities(codec_capabilities: AndroidVideoCodecCapabilities) -> Self {
        let (rendered_frame_tx, _) = broadcast::channel(256);
        Self {
            video: Mutex::new(VideoPipelineState::new()),
            codec_capabilities,
            sink_generation: AtomicU64::new(0),
            idr_notify: Notify::new(),
            audio: Arc::new(MobileAudioEngine::new()),
            rendered_frame_tx,
            pending_presentation: Mutex::new(PendingPresentationQueue::default()),
            presentation_connection_generation: AtomicU64::new(0),
            presentation_state_dirty: AtomicBool::new(false),
        }
    }

    /// 返回当前引擎实例绑定的解码能力快照。
    pub fn codec_capabilities(&self) -> &AndroidVideoCodecCapabilities {
        &self.codec_capabilities
    }

    /// 返回低延迟 Opus 音频子引擎借用引用。
    pub fn audio(&self) -> &MobileAudioEngine {
        &self.audio
    }

    /// 克隆音频子引擎强引用，供 C-ABI `nndesk_session_retain_audio_handle` 转换为实时线程零查表句柄。
    pub fn audio_arc(&self) -> Arc<MobileAudioEngine> {
        Arc::clone(&self.audio)
    }

    /// 返回紧急 IDR 需求即时唤醒器（供视频接收泵在 750ms 静止桌面间隙 0ms 响应前后台恢复）。
    pub fn idr_notify(&self) -> &Notify {
        &self.idr_notify
    }

    /// 当前是否处于「Surface 已挂载但尚未渲染出首帧」的引导期。
    pub fn is_surface_attached_without_render(&self) -> bool {
        let guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
        guard.has_active_output() && !guard.watchdog.rendered_any_frame()
    }

    /// 绑定宿主侧视频帧接收器（如 iOS `AVSampleBufferVideoRenderer`），递增代数并立即触发免节流 `DecoderReset` IDR。
    pub fn attach_host_video_sink(&self, sink: Arc<dyn MobileVideoFrameSink>) {
        self.clear_pending_presentation();
        let old_sink = {
            let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
            guard.mark_output_attached(&self.sink_generation);
            guard.active_decoder_name = Some("VideoToolbox".to_owned());
            guard.video_sink.replace(sink)
        };
        // 在互斥锁外释放旧外层回调引用，严防宿主 deinit 反调 Rust 引发死锁。
        drop(old_sink);
        self.idr_notify.notify_one();
    }

    /// 解绑宿主侧视频帧接收器（退后台或最小化同步调用），递增代数阻断在途旧帧，无原生 Surface 时清空待发 IDR。
    pub fn detach_host_video_sink(&self) {
        self.clear_pending_presentation();
        let old_sink = {
            let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
            guard.bump_sink_generation(&self.sink_generation);
            let removed = guard.video_sink.take();
            if removed.is_some() {
                guard.active_decoder_name = None;
            }
            #[cfg(target_os = "android")]
            let has_native_surface = guard.android_slot.has_surface();
            #[cfg(not(target_os = "android"))]
            let has_native_surface = false;
            if !has_native_surface {
                guard.mark_all_outputs_detached();
            }
            removed
        };
        drop(old_sink);
    }

    /// 主机测试模拟绑定 Surface 状态（递增代数并触发 `DecoderReset` 前后台自愈状态机）。
    #[cfg(not(target_os = "android"))]
    pub fn simulate_attach_surface_for_host(&self) {
        self.clear_pending_presentation();
        self.video
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .mark_output_attached(&self.sink_generation);
        self.idr_notify.notify_one();
    }

    /// 同步立即解绑并停止硬解（`surfaceDestroyed` / 退后台 / 会话关闭时调用，递增代数并锁外释放回调）。
    pub fn detach_surface(&self) {
        let _ = self.detach_surface_for_generation(None);
    }

    /// 携带期望 Surface 代次的解绑入口：仅当代次仍为当前代次时执行，
    /// 拦截旧 `SurfaceView` 迟到的 `surfaceDestroyed` 误拆刚挂载的新 Surface。
    pub fn detach_surface_for_generation(&self, expected_generation: Option<u64>) -> bool {
        let old_sink = {
            let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(expected) = expected_generation
                && expected != guard.sink_generation
            {
                return false;
            }
            self.clear_pending_presentation();
            guard.bump_sink_generation(&self.sink_generation);
            #[cfg(target_os = "android")]
            guard.android_slot.detach_window();
            let removed = guard.video_sink.take();
            if removed.is_some() {
                guard.active_decoder_name = None;
            }
            guard.mark_all_outputs_detached();
            removed
        };
        drop(old_sink);
        true
    }

    /// 返回当前渲染目标绑定代数（每次 `attach` / `detach` 单调递增）。
    pub fn sink_generation(&self) -> u64 {
        self.sink_generation.load(Ordering::Acquire)
    }

    /// 返回当前是否有已绑定的渲染 Surface 或宿主 `video_sink`。
    pub fn is_surface_attached(&self) -> bool {
        self.video
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .has_active_output()
    }

    /// 仅窥视待发送的一次性 `IdrReason` 而不提前消费，防止被节流窗口误吞丢弃。
    pub fn peek_pending_idr(&self) -> Option<IdrReason> {
        self.video
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_idr
    }

    /// 取出待发送的一次性 `IdrReason`。
    pub fn take_pending_idr(&self) -> Option<IdrReason> {
        self.video
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_idr
            .take()
    }

    /// 当 `IdrReason` 命中节流窗口或底层发送失败时安全回填；若已有更高优先级的紧急原因则不降级覆盖。
    pub fn restore_pending_idr(&self, reason: IdrReason) {
        let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
        match guard.pending_idr {
            None => guard.pending_idr = Some(reason),
            Some(existing)
                if !crate::session::pumps::should_bypass_idr_throttle(existing)
                    && crate::session::pumps::should_bypass_idr_throttle(reason) =>
            {
                guard.pending_idr = Some(reason);
            }
            Some(_) => {}
        }
    }

    /// 读取当前视频遥测元数据 `(width, height, codec, hw_accelerated)`。
    pub fn video_telemetry_meta(&self) -> (u32, u32, Option<VideoCodecKind>, bool) {
        let guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
        #[cfg(target_os = "android")]
        let hw_accelerated = guard.android_slot.has_surface() || guard.video_sink.is_some();
        #[cfg(not(target_os = "android"))]
        let hw_accelerated = guard.video_sink.is_some();
        (guard.width, guard.height, guard.codec, hw_accelerated)
    }

    /// 消费单帧 28B `VideoFrameHeader` + Annex-B 负载（默认连接代次）。
    pub fn push_video_frame(&self, header: &VideoFrameHeader, payload: &[u8]) -> VideoPushOutcome {
        self.push_video_frame_for_generation(header, payload, SessionGeneration::default())
    }

    /// 按连接代次消费视频帧，锁内完成参数集补齐与序号断档门控后**先释放互斥锁**再投递宿主回调。
    #[doc(hidden)]
    pub fn push_video_frame_for_generation(
        &self,
        header: &VideoFrameHeader,
        payload: &[u8],
        generation: SessionGeneration,
    ) -> VideoPushOutcome {
        self.prepare_presentation_generation(generation.0);
        let started = Instant::now();
        let Ok(frame_codec) = header.codec_kind() else {
            return VideoPushOutcome {
                need_idr: Some(IdrReason::PacketLoss),
                ..Default::default()
            };
        };
        let Ok(flags) = header.frame_flags() else {
            return VideoPushOutcome::default();
        };

        let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
        let reject = |need_idr| VideoPushOutcome {
            decode_time_us: started.elapsed().as_micros() as u32,
            need_idr,
            format_changed_size: None,
            decoded_or_accepted: false,
            recovery_action: None,
        };
        if guard.recovery_gate.observe_generation(generation.0) {
            self.clear_pending_presentation();
            guard.param_cache.clear();
            guard.rendered_any_frame = false;
            guard.watchdog.reset_for_new_decoder();
            guard.pending_idr = guard.has_active_output().then_some(IdrReason::DecoderReset);
            #[cfg(target_os = "android")]
            guard.android_slot.reset_decoder();
        }
        if guard.decoder_ladder.is_hevc_locked_out() && frame_codec == VideoCodecKind::Hevc {
            return reject(Some(IdrReason::DecoderReset));
        }
        if guard.codec != Some(frame_codec) {
            if !guard.decoder_ladder.can_apply_stream_codec(frame_codec) {
                return reject(None);
            }
            guard.codec = Some(frame_codec);
            guard.decoder_ladder.set_stream_codec(frame_codec);
            guard.param_cache.clear();
            guard.recovery_gate.reset_stream();
            guard.rendered_any_frame = false;
            guard.watchdog.reset_for_new_decoder();
            #[cfg(target_os = "android")]
            {
                self.clear_pending_presentation();
                guard.android_slot.reset_decoder();
            }
        }
        if guard.recovery_gate.observe_display(header.display_id) {
            self.clear_pending_presentation();
            guard.param_cache.clear();
            guard.rendered_any_frame = false;
            guard.watchdog.reset_for_new_decoder();
            guard.pending_idr = guard
                .has_active_output()
                .then_some(IdrReason::DisplaySwitch);
            #[cfg(target_os = "android")]
            guard.android_slot.reset_decoder();
        }
        #[cfg(not(target_os = "android"))]
        let _ = flags;

        let (summary, param_changed) = guard
            .param_cache
            .inspect_and_track_changes(frame_codec, payload);
        if !guard.has_active_output() {
            self.clear_pending_presentation();
            guard.mark_all_outputs_detached();
            return reject(None);
        }
        if param_changed {
            guard.recovery_gate.reset_stream();
            guard.rendered_any_frame = false;
            guard.watchdog.reset_for_new_decoder();
            if guard.pending_idr.is_none() {
                guard.pending_idr = Some(IdrReason::DecoderReset);
            }
            #[cfg(target_os = "android")]
            {
                self.clear_pending_presentation();
                guard.android_slot.reset_decoder();
            }
        }

        let is_genuine_idr = summary.has_idr;
        let is_key = is_genuine_idr && guard.param_cache.has_complete_sets(frame_codec);
        let pending = guard.pending_idr;
        let suppress_idr_requests = guard.decoder_ladder.is_exhausted()
            || guard.decoder_ladder.is_recovery_paused()
            || guard.decoder_ladder.is_downgrade_pending();
        match guard.recovery_gate.evaluate_frame(
            header.display_id,
            header.frame_seq,
            is_key,
            pending,
            suppress_idr_requests,
        ) {
            FrameGateDecision::Allow => {}
            FrameGateDecision::DropOutOfOrder => return reject(None),
            FrameGateDecision::DropGap { need_idr } => {
                guard.watchdog.record_input_failure(started, is_genuine_idr);
                if !suppress_idr_requests && guard.pending_idr.is_none() {
                    guard.pending_idr = Some(IdrReason::PacketLoss);
                }
                return reject(need_idr);
            }
            FrameGateDecision::DropAwaitingIdr { need_idr } => {
                guard.watchdog.record_input_failure(started, is_genuine_idr);
                return reject(need_idr);
            }
        }
        #[cfg(target_os = "android")]
        if guard.android_slot.has_surface() && !guard.android_slot.has_active_decoder() && !is_key {
            guard.recovery_gate.freeze_until_idr();
            guard.watchdog.record_input_failure(started, is_genuine_idr);
            return reject(
                (!suppress_idr_requests).then(|| pending.unwrap_or(IdrReason::InitialSync)),
            );
        }
        #[cfg(not(target_os = "android"))]
        let format_changed_size = if summary.has_sps {
            sps_dims::sps_display_size(frame_codec, &guard.param_cache)
                .filter(|&(w, h)| w != guard.width || h != guard.height)
                .inspect(|&(w, h)| {
                    guard.width = w;
                    guard.height = h;
                })
        } else {
            None
        };

        let mut temp_buf = std::mem::take(&mut guard.frames_scratch);
        temp_buf.clear();
        temp_buf.extend_from_slice(payload);
        if is_key {
            guard
                .param_cache
                .ensure_parameter_sets_on_idr(frame_codec, summary, &mut temp_buf);
        }
        let captured_gen = guard.sink_generation;
        let sink_dispatch = guard.video_sink.as_ref().map(|sink| {
            (
                Arc::clone(sink),
                MobileEncodedVideoFrame {
                    codec: MobileVideoCodec::from(frame_codec),
                    width: guard.width,
                    height: guard.height,
                    is_keyframe: is_key,
                    timestamp_us: header.capture_timestamp_us,
                    annex_b_data: temp_buf.clone(),
                    display_id: i32::from(header.display_id),
                    frame_seq: header.frame_seq,
                    connection_generation: generation.0,
                },
            )
        });

        #[cfg(target_os = "android")]
        let (
            mut accepted,
            accepted_by_native_surface,
            format_changed_size,
            need_idr,
            recovery_action,
            released_frames,
        ) = if guard.android_slot.has_surface() {
            let eager = !guard.rendered_any_frame || is_key || flags.is_still_keepalive();
            let res = self.decode_frame_on_android(
                &mut guard,
                frame_codec,
                header,
                generation,
                &temp_buf,
                is_key,
                eager,
                pending,
                captured_gen,
                started,
            );
            (
                res.accepted,
                res.accepted_by_native_surface,
                res.format_changed_size,
                res.need_idr,
                res.recovery_action,
                res.released_frames,
            )
        } else {
            let ok = sink_dispatch.is_some();
            if ok {
                guard
                    .recovery_gate
                    .record_accepted(header.display_id, header.frame_seq, is_key);
                if is_key {
                    guard.pending_idr = None;
                }
            }
            (ok, false, None, None, None, Vec::new())
        };
        #[cfg(not(target_os = "android"))]
        let (mut accepted, accepted_by_native_surface, need_idr, recovery_action) = {
            let ok = sink_dispatch.is_some() || guard.surface_attached;
            if ok {
                guard
                    .recovery_gate
                    .record_accepted(header.display_id, header.frame_seq, is_key);
                if is_key {
                    guard.pending_idr = None;
                }
            }
            (
                ok,
                guard.surface_attached && sink_dispatch.is_none(),
                None,
                None,
            )
        };

        temp_buf.clear();
        guard.frames_scratch = temp_buf;
        // 铁律：先释放互斥锁再跨 FFI 回调宿主，严防回调内重入访问会话状态导致死锁。
        drop(guard);

        #[cfg(target_os = "android")]
        for identity in released_frames {
            self.stage_video_frame_for_presentation(identity);
        }
        if let Some((sink, encoded_frame)) = sink_dispatch {
            if self.sink_generation.load(Ordering::Acquire) == captured_gen {
                sink.on_video_frame(encoded_frame);
            } else if !accepted_by_native_surface {
                accepted = false;
            }
        }
        VideoPushOutcome {
            decode_time_us: started.elapsed().as_micros() as u32,
            need_idr,
            format_changed_size,
            decoded_or_accepted: accepted,
            recovery_action,
        }
    }
}
