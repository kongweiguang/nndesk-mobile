//! NDK `AMediaCodec` + `ANativeWindow` 零拷贝超低延迟硬解引擎与跨平台可测参数策略：
//! - 显式写入 `low-latency = 1`、`priority = 0`、`operating-rate = i32::MAX` 及高通/联发科/RTC 低延迟厂商扩展键，
//!   彻底消除面对 PC 无限 GOP + 750ms `STILL_KEEPALIVE` 时的首屏黑屏与多帧缓冲延迟；
//! - 严格保证 `attach_surface` / `detach_surface` 并发安全：`detach_surface` 在互斥锁保护下先 `stop` 并销毁
//!   `AMediaCodec`，再释放 `ANativeWindow` 引用，杜绝锁屏/退后台 `surfaceDestroyed` 悬垂指针崩溃或死锁。
//!
//! @author kongweiguang

use nndesk_domain::VideoCodecKind;
use nndesk_media::codec::annex_b::ParameterSetCache;
use nndesk_protocol::IdrReason;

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

/// 纯 Rust 构造的 `AMediaFormat` 配置规约（在主机单测与 Android NDK 真实硬解间 100% 共享同一生成逻辑）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LowLatencyMediaFormatSpec {
    pub mime: &'static str,
    pub width: i32,
    pub height: i32,
    pub int32_entries: Vec<(&'static str, i32)>,
    pub csd_0: Option<Vec<u8>>,
    pub csd_1: Option<Vec<u8>>,
}

impl LowLatencyMediaFormatSpec {
    /// 根据协商的视频编码格式、尺寸与已缓存的 `VPS/SPS/PPS` 构造完整低延迟硬解配置表。
    pub fn build(
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        param_cache: &ParameterSetCache,
    ) -> Self {
        let mime = codec_to_android_mime(codec);
        let safe_w = width.clamp(64, 7680) as i32;
        let safe_h = height.clamp(64, 4320) as i32;

        let int32_entries = vec![
            ("width", safe_w),
            ("height", safe_h),
            (KEY_MAX_INPUT_SIZE, DEFAULT_MAX_INPUT_BYTES),
            (KEY_LOW_LATENCY, 1),
            (KEY_PRIORITY, 0),
            (KEY_OPERATING_RATE, i32::MAX),
            (KEY_QTI_LOW_LATENCY, 1),
            (KEY_RTC_LOW_LATENCY, 1),
            (KEY_MTK_LOW_LATENCY, 1),
        ];

        let (csd_0, csd_1) = extract_csd_buffers(codec, param_cache);
        Self {
            mime,
            width: safe_w,
            height: safe_h,
            int32_entries,
            csd_0,
            csd_1,
        }
    }

    /// 构造固件拒绝低延迟扩展参数时使用的“最小兼容格式”整型键值表。
    ///
    /// 设计原因：部分固件的 OMX 硬解（如华为 HiSilicon `OMX.hisi.video.decoder.avc`，
    /// 对应 P50 Pro 鸿蒙 4.2 黑屏 issue #3）对 `setConfig(low-latency=1)` 返回
    /// `OMX_ErrorUndefined (0x80001001)`，使整个 `configureCodec` 失败；若回退格式仍
    /// 写入低延迟键，会以同一原因二次失败导致黑屏。因此回退表仅保留 `width`/`height`，
    /// 严禁包含 `low-latency` 与厂商低延迟扩展键。
    pub fn minimal_fallback_int32_entries(width: i32, height: i32) -> Vec<(&'static str, i32)> {
        vec![("width", width), ("height", height)]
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

    use super::LowLatencyMediaFormatSpec;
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

        /// 确保针对当前 `codec_kind` 与分辨率的 `AMediaCodec` 已在 `NativeWindow` 上完成低延迟配置并启动。
        pub fn ensure_started(
            &mut self,
            codec_kind: VideoCodecKind,
            stream_width: u32,
            stream_height: u32,
            param_cache: &ParameterSetCache,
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
                && ((existing.width == w && existing.height == h)
                    || existing.output_size == Some((w, h)))
            {
                return Ok(false);
            }

            if let Some(old) = self.active.take() {
                old.stop_cleanly();
            }

            let spec = LowLatencyMediaFormatSpec::build(codec_kind, w, h, param_cache);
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

            let codec = MediaCodec::from_decoder_type(spec.mime)
                .ok_or_else(|| format!("设备不支持硬件解码器 {}", spec.mime))?;

            if let Err(err) = codec.configure(&format, Some(window), MediaCodecDirection::Decoder) {
                // 极端老旧 SoC 若拒绝扩展参数，回退至最小兼容格式重试一次以确保绝不黑屏。
                // 注意：回退格式严禁再写入 `low-latency = 1`——华为 HiSilicon OMX 硬解
                // （OMX.hisi.video.decoder.avc，如 P50 Pro 鸿蒙 4.2）对 setConfig(low-latency)
                // 返回 OMX_ErrorUndefined(0x80001001) 导致 configureCodec 整体失败，写入该键
                // 会让“回退”再次以同一原因失败而黑屏；不带该键的纯 mime/宽高/CSD 配置可正常起解。
                warn!("低延迟扩展配置被固件拒绝({err:?})，自动回退最小兼容格式重试");
                let fallback = MediaCodec::from_decoder_type(spec.mime)
                    .ok_or_else(|| format!("回退创建硬件解码器 {} 失败", spec.mime))?;
                let mut min_fmt = MediaFormat::new();
                min_fmt.set_str("mime", spec.mime);
                for (k, v) in LowLatencyMediaFormatSpec::minimal_fallback_int32_entries(
                    spec.width,
                    spec.height,
                ) {
                    min_fmt.set_i32(k, v);
                }
                if let Some(csd0) = &spec.csd_0 {
                    min_fmt.set_buffer("csd-0", csd0);
                }
                if let Some(csd1) = &spec.csd_1 {
                    min_fmt.set_buffer("csd-1", csd1);
                }
                fallback
                    .configure(&min_fmt, Some(window), MediaCodecDirection::Decoder)
                    .map_err(|e| format!("配置 AMediaCodec 失败：{e:?}"))?;
                fallback
                    .start()
                    .map_err(|e| format!("启动回退 AMediaCodec 失败：{e:?}"))?;
                self.active = Some(ActiveDecoder {
                    codec: SendMediaCodec(fallback),
                    codec_kind,
                    width: w,
                    height: h,
                    output_size: None,
                    frame_identities: VecDeque::new(),
                });
                return Ok(true);
            }

            codec
                .start()
                .map_err(|e| format!("启动低延迟 AMediaCodec 失败：{e:?}"))?;
            self.active = Some(ActiveDecoder {
                codec: SendMediaCodec(codec),
                codec_kind,
                width: w,
                height: h,
                output_size: None,
                frame_identities: VecDeque::new(),
            });
            Ok(true)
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
