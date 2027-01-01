//! 会话视频呈现确认与 `Choreographer doFrame` post-composition 水位队列协调逻辑。
//!
//! 仅当平台确认帧已实际完成显示合成时才推进首帧状态与光标所有权事件，
//! `release_output_buffer` 仅暂存单调水位而绝不提前触发呈现事件。
//!
//! @author kongweiguang

use std::{sync::atomic::Ordering, time::Instant};

use tokio::sync::broadcast;

use crate::media::{SessionMediaEngine, video_state::RenderedVideoFrame};

impl SessionMediaEngine {
    /// 订阅平台渲染回执；每个连接代次的视频泵持有独立接收游标。
    pub(crate) fn subscribe_rendered_frames(&self) -> broadcast::Receiver<RenderedVideoFrame> {
        self.rendered_frame_tx.subscribe()
    }

    /// 发送已经获得平台呈现确认的帧事件。
    pub(super) fn emit_rendered_frame(&self, frame: RenderedVideoFrame) {
        let _ = self.rendered_frame_tx.send(frame);
    }

    /// 只有当前连接、当前 Surface 的实际呈现回执才能推进首帧与恢复状态。
    pub(super) fn record_actual_presentation(
        &self,
        frame: RenderedVideoFrame,
        now: Instant,
    ) -> bool {
        let mut guard = self.video.lock().unwrap_or_else(|p| p.into_inner());
        if frame.generation
            != self
                .presentation_connection_generation
                .load(Ordering::Acquire)
            || !guard.has_active_output()
            || frame
                .surface_generation
                .is_some_and(|surface| surface != guard.sink_generation)
        {
            return false;
        }
        let first = guard.record_rendered_frame(now);
        if first {
            self.presentation_state_dirty.store(true, Ordering::Release);
        }
        true
    }

    /// 供视频泵在实际呈现事件后合并恢复横幅刷新，避免每帧全量 UI 快照。
    pub(crate) fn take_presentation_state_dirty(&self) -> bool {
        self.presentation_state_dirty.swap(false, Ordering::AcqRel)
    }

    /// iOS 渲染器在真实显示进度确认后调用的既有 UniFFI 入口。
    #[doc(hidden)]
    pub fn notify_video_frame_rendered(&self, display_id: u16, frame_seq: u64, generation: u64) {
        let frame = RenderedVideoFrame {
            display_id,
            frame_seq,
            generation,
            pts_us: 0,
            surface_generation: None,
        };
        if self.record_actual_presentation(frame, Instant::now()) {
            self.emit_rendered_frame(frame);
        }
    }

    /// 连接代次变化时清空上一代待呈现帧，避免旧 Surface 回调污染新连接。
    pub(super) fn prepare_presentation_generation(&self, generation: u64) {
        if self
            .presentation_connection_generation
            .swap(generation, Ordering::AcqRel)
            != generation
        {
            self.clear_pending_presentation();
        }
    }

    /// Surface detach、codec flush 或流切换时整队失效。
    pub(super) fn clear_pending_presentation(&self) {
        self.pending_presentation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    /// 只暂存 released-to-surface 帧并返回其单调水位；此方法绝不发送呈现事件。
    pub(super) fn stage_video_frame_for_presentation(&self, frame: RenderedVideoFrame) -> u64 {
        self.pending_presentation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(frame)
    }

    /// 在 Choreographer doFrame 内同步读取当前代次的 pending 水位；无匹配帧时返回 0。
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn capture_surface_release_watermark(&self, surface_generation: u64) -> u64 {
        if surface_generation != self.sink_generation.load(Ordering::Acquire)
            || !self.is_surface_attached()
        {
            return 0;
        }
        let connection_generation = self
            .presentation_connection_generation
            .load(Ordering::Acquire);
        self.pending_presentation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .latest_release_watermark(connection_generation, surface_generation)
    }

    /// 只提交不晚于 doFrame 采样 cutoff 的帧；更晚释放的身份必须留到下一次采样。
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn commit_surface_presentation(
        &self,
        surface_generation: u64,
        cutoff_watermark: u64,
    ) -> bool {
        if cutoff_watermark == 0
            || surface_generation != self.sink_generation.load(Ordering::Acquire)
            || !self.is_surface_attached()
        {
            return false;
        }
        let connection_generation = self
            .presentation_connection_generation
            .load(Ordering::Acquire);
        let mut pending = self
            .pending_presentation
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let frames = pending
            .commit_latest(cutoff_watermark)
            .into_iter()
            .filter(|frame| {
                frame.generation == connection_generation
                    && frame.surface_generation == Some(surface_generation)
            })
            .collect::<Vec<_>>();
        // 先释放 pending 锁再取 video 锁，避免与「video -> clear_pending」路径形成锁序反转。
        drop(pending);
        if frames.is_empty() || surface_generation != self.sink_generation.load(Ordering::Acquire) {
            return false;
        }
        let mut committed = false;
        for frame in frames {
            // release 不算呈现；只有当前代次的 doFrame 确认才清首帧/告警并推进 Ownership。
            if self.record_actual_presentation(frame, Instant::now()) {
                self.emit_rendered_frame(frame);
                committed = true;
            }
        }
        committed
    }
}
