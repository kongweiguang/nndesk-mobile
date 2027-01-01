//! Android `AMediaCodec` 零拷贝渲染管线、Surface 绑定与 4 档解码器降级阶梯推进逻辑。
//!
//! 从 `media/mod.rs` 拆出，使门面层聚焦平台无关的媒体状态与回调锁外派发契约。
//!
//! @author kongweiguang

#[cfg(target_os = "android")]
use std::time::Instant;

#[cfg(target_os = "android")]
use nndesk_domain::{SessionGeneration, VideoCodecKind};
#[cfg(target_os = "android")]
use nndesk_protocol::{IdrReason, VideoFrameHeader};

#[cfg(target_os = "android")]
use crate::media::{
    SessionMediaEngine,
    android_codec::{AndroidVideoCodecCapabilities, DecoderRecoveryStep, VideoRecoveryAction},
    video_state::{RenderedVideoFrame, VideoPipelineState},
};

/// Android 单帧解码投递结果汇总。
#[cfg(target_os = "android")]
pub(super) struct AndroidDecodeResult {
    pub(super) accepted: bool,
    pub(super) accepted_by_native_surface: bool,
    pub(super) format_changed_size: Option<(u32, u32)>,
    pub(super) need_idr: Option<IdrReason>,
    pub(super) recovery_action: Option<VideoRecoveryAction>,
    pub(super) released_frames: Vec<RenderedVideoFrame>,
}

#[cfg(target_os = "android")]
impl SessionMediaEngine {
    /// Android JNI 入口：绑定或更新 `SurfaceView` 的 `NativeWindow`，返回本次 Surface 代次。
    pub fn attach_android_window(
        &self,
        window: ndk::native_window::NativeWindow,
        w: u32,
        h: u32,
    ) -> u64 {
        self.clear_pending_presentation();
        {
            let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
            guard.android_slot.attach_window(window, w, h);
            guard.active_decoder_name = None;
            guard.mark_output_attached(&self.sink_generation);
        }
        self.idr_notify.notify_one();
        self.sink_generation()
    }

    /// 在已持有 `video` 锁的临界区内驱动 Android `AMediaCodec` 配置、重试与单帧解码。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn decode_frame_on_android(
        &self,
        guard: &mut VideoPipelineState,
        frame_codec: VideoCodecKind,
        header: &VideoFrameHeader,
        generation: SessionGeneration,
        temp_buf: &[u8],
        is_key: bool,
        eager: bool,
        pending: Option<IdrReason>,
        captured_gen: u64,
        started: Instant,
    ) -> AndroidDecodeResult {
        let mut res = AndroidDecodeResult {
            accepted: false,
            accepted_by_native_surface: false,
            format_changed_size: None,
            need_idr: None,
            recovery_action: None,
            released_frames: Vec::new(),
        };
        let w = guard.width;
        let h = guard.height;
        let caps = &self.codec_capabilities;
        let mut ensure_ok = false;
        let mut last_decoder_name = None;
        for _attempt in 0..4u32 {
            if guard.decoder_ladder.is_exhausted()
                || guard.decoder_ladder.is_downgrade_pending()
                || (guard.decoder_ladder.is_recovery_paused()
                    && !guard.android_slot.has_active_decoder())
            {
                break;
            }
            let tier = guard.decoder_ladder.tier();
            let decoder_name = guard.decoder_ladder.decoder_name(caps);
            let ensure_res = {
                let VideoPipelineState {
                    param_cache,
                    android_slot,
                    ..
                } = &mut *guard;
                android_slot.ensure_started(
                    frame_codec,
                    w,
                    h,
                    param_cache,
                    tier,
                    decoder_name.as_deref(),
                )
            };
            match ensure_res {
                Ok(rebuilt) => {
                    if rebuilt {
                        // 解码器重建后旧待呈现帧失效，首帧观察窗口重新开始。
                        self.clear_pending_presentation();
                        guard.watchdog.reset_for_new_decoder();
                    }
                    last_decoder_name = guard.android_slot.active_decoder_name().or(decoder_name);
                    ensure_ok = true;
                    break;
                }
                Err(err) => {
                    tracing::warn!(
                        "AMediaCodec 配置/启动失败（tier={tier:?}, codec={frame_codec:?}），推进降级阶梯：{err}"
                    );
                    self.clear_pending_presentation();
                    let (step_idr, step_action) = advance_decoder_ladder(guard, caps);
                    res.need_idr = step_idr;
                    res.recovery_action = step_action;
                    if res.recovery_action.is_some()
                        || guard.decoder_ladder.is_exhausted()
                        || guard.decoder_ladder.active_codec() != frame_codec
                    {
                        break;
                    }
                }
            }
        }
        if ensure_ok {
            guard.active_decoder_name =
                last_decoder_name.or_else(|| guard.android_slot.active_decoder_name());
            let step = guard.android_slot.decode_annex_b(
                temp_buf,
                RenderedVideoFrame {
                    display_id: header.display_id,
                    frame_seq: header.frame_seq,
                    generation: generation.0,
                    pts_us: header.capture_timestamp_us,
                    surface_generation: Some(captured_gen),
                },
                eager,
            );
            if !step.fatal_codec_error {
                res.released_frames
                    .extend(step.released_frame_identities.iter().copied());
            }
            if step.fatal_codec_error {
                guard.watchdog.record_input_failure(started, is_key);
                self.clear_pending_presentation();
                let (step_idr, step_action) = advance_decoder_ladder(guard, caps);
                res.need_idr = step_idr;
                res.recovery_action = step_action;
            } else {
                if step.input_dropped {
                    guard.watchdog.record_input_failure(started, is_key);
                    // 输入队列忙未送入解码器：绝不能清 `awaiting_idr`，丢掉的帧会让后续参考链全部花屏。
                    res.need_idr = Some(guard.mark_reference_chain_broken(pending));
                } else {
                    guard.watchdog.record_valid_input_queued(started, is_key);
                    guard.recovery_gate.record_accepted(
                        header.display_id,
                        header.frame_seq,
                        is_key,
                    );
                    if is_key {
                        guard.pending_idr = None;
                    }
                    res.accepted = true;
                    res.accepted_by_native_surface = true;
                }
                if let Some((nw, nh)) = step.output_size
                    && (nw != guard.width || nh != guard.height)
                {
                    guard.width = nw;
                    guard.height = nh;
                    res.format_changed_size = Some((nw, nh));
                }
            }
        } else {
            guard.active_decoder_name = guard.decoder_ladder.decoder_name(caps);
            guard.watchdog.record_input_failure(started, is_key);
            // 降级协商中/暂停时保留活动 HEVC 的首帧与解码状态；真正耗尽才进入终态。
            if res.recovery_action.is_none()
                && !guard.decoder_ladder.is_recovery_paused()
                && !guard.decoder_ladder.is_downgrade_pending()
            {
                guard.recovery_gate.reset_stream();
                guard.rendered_any_frame = false;
            }
            if res.need_idr.is_none()
                && !guard.decoder_ladder.is_exhausted()
                && !guard.decoder_ladder.is_recovery_paused()
                && !guard.decoder_ladder.is_downgrade_pending()
            {
                res.need_idr = Some(IdrReason::DecoderReset);
            }
        }
        res
    }
}

/// 推进视频解码器降级阶梯并同步管线门控状态；返回本次需要发送的关键帧请求与编码恢复动作。
#[cfg(target_os = "android")]
pub(super) fn advance_decoder_ladder(
    guard: &mut VideoPipelineState,
    caps: &AndroidVideoCodecCapabilities,
) -> (Option<IdrReason>, Option<VideoRecoveryAction>) {
    // 耗尽/协商暂停是终态；重复 tick 不得反复 reset 或靠 MIME 默认值偷偷复活解码器。
    if guard.decoder_ladder.is_exhausted()
        || guard.decoder_ladder.is_recovery_paused()
        || guard.decoder_ladder.is_downgrade_pending()
    {
        guard.watchdog.acknowledge_escalation();
        return (None, None);
    }
    let step = guard.decoder_ladder.next_recovery_step(caps);
    match step {
        DecoderRecoveryStep::DowngradeToH264 {
            request_profile_update,
            request_idr,
        } => {
            // 仅标记待协商，保留当前 HEVC 解码器、CSD 和已呈现状态直到 UpdateProfile 成功。
            guard.active_decoder_name = guard.decoder_ladder.decoder_name(caps);
            (
                request_idr.then_some(IdrReason::DecoderReset),
                request_profile_update.then_some(VideoRecoveryAction::SwitchToH264),
            )
        }
        DecoderRecoveryStep::Reconfigure {
            decoder_name,
            request_idr,
            request_profile_update,
            ..
        } => {
            guard.recovery_gate.reset_stream();
            guard.rendered_any_frame = false;
            guard.watchdog.reset_for_new_decoder();
            guard.android_slot.reset_decoder();
            guard.active_decoder_name = decoder_name;
            (
                request_idr.then_some(IdrReason::DecoderReset),
                request_profile_update.then_some(VideoRecoveryAction::SwitchToH264),
            )
        }
        DecoderRecoveryStep::Exhausted => {
            guard.recovery_gate.reset_stream();
            guard.rendered_any_frame = false;
            guard.watchdog.reset_for_new_decoder();
            guard.android_slot.reset_decoder();
            guard.active_decoder_name = None;
            (Some(IdrReason::DecoderReset), None)
        }
    }
}
