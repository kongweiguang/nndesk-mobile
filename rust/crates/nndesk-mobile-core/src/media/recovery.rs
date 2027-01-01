//! 会话视频管线的流切换、编码器降级确认与周期看门狗自愈逻辑。
//!
//! 从 `media/mod.rs` 拆出，使门面文件保持 `< 550` 行并聚焦核心结构体与单帧派发边界。
//!
//! @author kongweiguang

use std::time::Instant;

use nndesk_domain::{SessionGeneration, VideoCodecKind};
use nndesk_protocol::IdrReason;

#[cfg(target_os = "android")]
use crate::media::android_pipeline;
use crate::media::{
    SessionMediaEngine, android_codec::DecoderRecoveryStep, video_state::VideoWatchdogOutcome,
};

impl SessionMediaEngine {
    /// 更新协商确认的编码格式与流分辨率；发生切换且存在活跃输出时自动请求新流关键帧。
    /// 会话级 HEVC 锁定生效时即使宿主回包仍为 HEVC 也按 H.264 处理，防止质量档位切换绕过降级。
    pub fn update_stream_params(&self, codec: VideoCodecKind, width: u32, height: u32) {
        let should_notify = {
            let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
            let effective_codec = if guard.decoder_ladder.is_hevc_locked_out() {
                VideoCodecKind::H264
            } else {
                codec
            };
            if !guard.decoder_ladder.can_apply_stream_codec(effective_codec) {
                false
            } else {
                guard.decoder_ladder.set_stream_codec(effective_codec);
                let changed = guard.codec != Some(effective_codec)
                    || guard.width != width
                    || guard.height != height;
                guard.codec = Some(effective_codec);
                guard.width = width.max(64);
                guard.height = height.max(64);
                changed && guard.reset_for_stream_switch()
            }
        };
        if should_notify {
            self.clear_pending_presentation();
            self.idr_notify.notify_one();
        }
    }

    /// 会话级锁定 HEVC（降级阶梯或用户兼容模式触发，跨质量档位切换与 Surface 重绑保留）。
    pub fn lock_out_hevc(&self) {
        self.clear_pending_presentation();
        {
            let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
            guard.decoder_ladder.lock_out_hevc();
            // 降级是完整的流状态切换：必须清空旧 HEVC CSD，否则首个裸 H.264 IDR 会被永久拒收。
            guard.codec = Some(VideoCodecKind::H264);
            guard.param_cache.clear();
            guard.recovery_gate.reset_stream();
            guard.rendered_any_frame = false;
            guard.pending_idr = Some(IdrReason::DecoderReset);
            guard.watchdog.reset_for_new_decoder();
            guard.active_decoder_name = None;
            #[cfg(target_os = "android")]
            guard.android_slot.reset_decoder();
        }
        self.idr_notify.notify_one();
    }

    /// 协商降级失败时保留活动 HEVC：只回滚 ladder 的待切换标记，不清 CSD、解码器或首帧状态。
    pub fn rollback_h264_downgrade(&self) {
        let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
        guard.decoder_ladder.rollback_h264_downgrade();
        if !guard.decoder_ladder.is_hevc_locked_out() {
            guard.codec = Some(VideoCodecKind::Hevc);
            #[cfg(target_os = "android")]
            {
                guard.active_decoder_name = guard.android_slot.active_decoder_name();
            }
            #[cfg(not(target_os = "android"))]
            {
                guard.active_decoder_name = guard
                    .video_sink
                    .is_some()
                    .then(|| "VideoToolbox".to_owned());
            }
        }
    }

    /// 返回当前会话是否已锁定禁止 HEVC。
    pub fn is_hevc_locked_out(&self) -> bool {
        self.video
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .decoder_ladder
            .is_hevc_locked_out()
    }

    /// 返回当前视频恢复遥测三元组 `(stage, active_decoder_name, stall_warning)`。
    pub fn video_recovery_status(&self, now: Instant) -> (i32, Option<String>, Option<String>) {
        self.video
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .recovery_telemetry(now)
    }

    /// 用户一键「兼容模式重试」：锁定 H.264；Android 跳转显式软件解码器，iOS 保留 VideoToolbox。
    pub fn force_software_h264_recovery(&self) {
        self.clear_pending_presentation();
        let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
        let step = guard
            .decoder_ladder
            .force_compatibility_step(&self.codec_capabilities);
        if let DecoderRecoveryStep::Reconfigure { decoder_name, .. } = step {
            #[cfg(target_os = "android")]
            {
                guard.active_decoder_name = decoder_name;
            }
            #[cfg(not(target_os = "android"))]
            {
                // 保留阶梯遥测，但 iOS 真实输出仍是 VideoToolbox，绝不虚报 Android 组件名。
                let _ = decoder_name;
                guard.active_decoder_name = guard
                    .video_sink
                    .is_some()
                    .then(|| "VideoToolbox".to_owned());
            }
        }
        guard.codec = Some(VideoCodecKind::H264);
        guard.param_cache.clear();
        guard.recovery_gate.reset_stream();
        guard.rendered_any_frame = false;
        guard.pending_idr = Some(IdrReason::DecoderReset);
        guard.watchdog.reset_for_new_decoder();
        #[cfg(target_os = "android")]
        guard.android_slot.reset_decoder();
        drop(guard);
        self.idr_notify.notify_one();
    }

    /// 切换显示器前预先标记解码器等待新流 IDR（仅在活跃输出已挂载时立即唤醒请求）。
    pub fn notify_display_switching(&self) {
        let should_notify = self
            .video
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .reset_for_stream_switch();
        if should_notify {
            self.clear_pending_presentation();
            self.idr_notify.notify_one();
        }
    }

    /// 周期看门狗节拍：静止桌面期也排空延迟输出、检查零输出卡死等级并重挂待发 IDR 请求。
    pub fn tick_video_watchdog(
        &self,
        _generation: SessionGeneration,
        now: Instant,
    ) -> VideoWatchdogOutcome {
        let mut outcome = VideoWatchdogOutcome::default();
        #[allow(unused_mut)]
        let mut staged_identities = Vec::new();
        {
            let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
            if !guard.has_active_output() {
                return outcome;
            }
            #[cfg(target_os = "android")]
            if guard.android_slot.has_surface() {
                let step = guard.android_slot.drain_outputs();
                if step.fatal_codec_error {
                    self.clear_pending_presentation();
                    let (need_idr, action) = android_pipeline::advance_decoder_ladder(
                        &mut guard,
                        &self.codec_capabilities,
                    );
                    outcome.need_idr = need_idr;
                    outcome.recovery_action = action;
                    outcome.telemetry_changed = true;
                } else {
                    staged_identities.extend(step.released_frame_identities);
                    if let Some((nw, nh)) = step.output_size
                        && (nw != guard.width || nh != guard.height)
                    {
                        guard.width = nw;
                        guard.height = nh;
                        outcome.format_changed_size = Some((nw, nh));
                    }
                }
            }
            if guard.has_active_output()
                && guard.watchdog.has_pending_zero_output()
                && guard.watchdog.should_escalate(now)
            {
                self.clear_pending_presentation();
                let stage_before = guard.decoder_ladder.telemetry_stage();
                #[cfg(target_os = "android")]
                {
                    let (need_idr, action) = android_pipeline::advance_decoder_ladder(
                        &mut guard,
                        &self.codec_capabilities,
                    );
                    if need_idr.is_some() {
                        outcome.need_idr = need_idr;
                    }
                    if action.is_some() {
                        outcome.recovery_action = action;
                    }
                }
                #[cfg(not(target_os = "android"))]
                {
                    guard.watchdog.reset_for_new_decoder();
                    outcome.need_idr = Some(IdrReason::DecoderReset);
                }
                outcome.telemetry_changed = outcome.need_idr.is_some()
                    || outcome.recovery_action.is_some()
                    || stage_before != guard.decoder_ladder.telemetry_stage();
            }
            if guard.has_active_output() && !guard.rendered_any_frame && guard.pending_idr.is_none()
            {
                guard.pending_idr = Some(IdrReason::DecoderReset);
            }
            let (_, _, _, warning_changed) = guard.snapshot_recovery_fields(now);
            if warning_changed {
                outcome.telemetry_changed = true;
            }
        }
        for identity in staged_identities {
            self.stage_video_frame_for_presentation(identity);
        }
        outcome
    }
}
