//! `SessionMediaEngine` 呈现回执、降级确认门控与能力注入单元测试。
//!
//! @author kongweiguang

use std::sync::Arc;

use nndesk_domain::{SessionGeneration, VideoCodecKind};
use nndesk_protocol::{FrameFlags, VideoFrameHeader, WireVideoCodec};
use tokio::sync::broadcast::error::TryRecvError;

use crate::{
    media::{
        SessionMediaEngine, android_codec::AndroidVideoCodecCapabilities,
        video_state::RenderedVideoFrame,
    },
    types::{MobileEncodedVideoFrame, MobileVideoFrameSink},
};

struct NoopVideoSink;

impl MobileVideoFrameSink for NoopVideoSink {
    fn on_video_frame(&self, _frame: MobileEncodedVideoFrame) {}
}

/// 解码器/宿主 Sink 受理不等于呈现；只有显式渲染回执才进入边界队列。
#[test]
fn accepted_sink_frame_waits_for_explicit_rendered_notification() {
    let engine = SessionMediaEngine::new();
    engine.update_stream_params(VideoCodecKind::H264, 1920, 1080);
    engine.attach_host_video_sink(Arc::new(NoopVideoSink));
    let _ = engine.take_pending_idr();
    let mut rendered_rx = engine.subscribe_rendered_frames();

    let p_header = VideoFrameHeader::new(1, 1_000, 0, WireVideoCodec::H264, FrameFlags::empty(), 8);
    let p_nal = [0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x22, 0x11];
    let rejected = engine.push_video_frame_for_generation(&p_header, &p_nal, SessionGeneration(7));
    assert!(!rejected.decoded_or_accepted);
    assert!(matches!(rendered_rx.try_recv(), Err(TryRecvError::Empty)));

    let idr_nal = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1F, 0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C,
        0x80, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84,
    ];
    let idr_header = VideoFrameHeader::new(
        2,
        16_000,
        0,
        WireVideoCodec::H264,
        FrameFlags::empty().with(FrameFlags::KEY_FRAME),
        idr_nal.len() as u32,
    );
    let accepted =
        engine.push_video_frame_for_generation(&idr_header, &idr_nal, SessionGeneration(7));
    assert!(accepted.decoded_or_accepted);
    assert!(
        matches!(rendered_rx.try_recv(), Err(TryRecvError::Empty)),
        "sink acceptance must not advance the cursor presentation boundary"
    );

    engine.notify_video_frame_rendered(0, 2, 7);
    let identity = rendered_rx.try_recv().expect("explicit rendered event");
    assert_eq!(
        identity,
        RenderedVideoFrame {
            display_id: 0,
            frame_seq: 2,
            generation: 7,
            pts_us: 0,
            surface_generation: None,
        }
    );
}

#[test]
fn pending_and_paused_downgrade_reject_late_codec_switch_at_media_boundary() {
    let custom_caps = AndroidVideoCodecCapabilities {
        hevc_supported: true,
        h264_supported: true,
        ..AndroidVideoCodecCapabilities::default()
    };
    let engine = SessionMediaEngine::with_codec_capabilities(custom_caps);
    engine.update_stream_params(VideoCodecKind::Hevc, 1920, 1080);
    {
        let mut guard = engine.video.lock().unwrap_or_else(|p| p.into_inner());
        for _ in 0..8 {
            if guard.decoder_ladder.is_downgrade_pending() {
                break;
            }
            let _ = guard
                .decoder_ladder
                .next_recovery_step(&engine.codec_capabilities);
        }
        assert!(guard.decoder_ladder.is_downgrade_pending());
    }

    // Profile 尚未确认时，迟到的 H.264 协商不能提前提交本地流状态。
    engine.update_stream_params(VideoCodecKind::H264, 1280, 720);
    {
        let mut guard = engine.video.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(guard.codec, Some(VideoCodecKind::Hevc));
        assert_eq!((guard.width, guard.height), (1920, 1080));
        assert!(guard.decoder_ladder.is_downgrade_pending());
        guard.decoder_ladder.rollback_h264_downgrade();
    }

    // 失败暂停同样拒绝异编码协商，保留活动 HEVC 和旧分辨率。
    engine.update_stream_params(VideoCodecKind::H264, 1280, 720);
    let guard = engine.video.lock().unwrap_or_else(|p| p.into_inner());
    assert_eq!(guard.codec, Some(VideoCodecKind::Hevc));
    assert_eq!((guard.width, guard.height), (1920, 1080));
    assert!(guard.decoder_ladder.is_recovery_paused());
}

/// release 只暂存身份；错误代次、detach 都不能把待呈现帧变成 Ownership 事件。
#[test]
fn released_frame_waits_for_matching_post_composition_commit() {
    let engine = SessionMediaEngine::new();
    engine.simulate_attach_surface_for_host();
    engine.prepare_presentation_generation(7);
    let surface_generation = engine.sink_generation();
    let mut rendered_rx = engine.subscribe_rendered_frames();
    let watermark = engine.stage_video_frame_for_presentation(RenderedVideoFrame {
        display_id: 0,
        frame_seq: 11,
        generation: 7,
        pts_us: 11_000,
        surface_generation: Some(surface_generation),
    });
    assert_eq!(watermark, 1);
    let cutoff = engine.capture_surface_release_watermark(surface_generation);
    assert_eq!(cutoff, watermark);

    assert!(matches!(rendered_rx.try_recv(), Err(TryRecvError::Empty)));
    assert!(!engine.commit_surface_presentation(surface_generation + 1, cutoff));
    assert!(matches!(rendered_rx.try_recv(), Err(TryRecvError::Empty)));

    engine.detach_surface();
    assert!(!engine.commit_surface_presentation(surface_generation, cutoff));
    assert!(matches!(rendered_rx.try_recv(), Err(TryRecvError::Empty)));
}

/// 同一 commit 批次只提交每 display/generation 最后释放的帧，避免旧帧倒退或重复推进。
#[test]
fn post_composition_commit_coalesces_to_latest_released_frame() {
    let engine = SessionMediaEngine::new();
    engine.simulate_attach_surface_for_host();
    engine.prepare_presentation_generation(9);
    let surface_generation = engine.sink_generation();
    let mut rendered_rx = engine.subscribe_rendered_frames();
    for (frame_seq, pts_us) in [(1, 1_000), (2, 2_000), (3, 3_000)] {
        engine.stage_video_frame_for_presentation(RenderedVideoFrame {
            display_id: 0,
            frame_seq,
            generation: 9,
            pts_us,
            surface_generation: Some(surface_generation),
        });
    }

    let cutoff = engine.capture_surface_release_watermark(surface_generation);
    assert_eq!(cutoff, 3);
    assert!(engine.commit_surface_presentation(surface_generation, cutoff));
    let identity = rendered_rx.try_recv().expect("latest presented frame");
    assert_eq!(identity.frame_seq, 3);
    assert_eq!(identity.pts_us, 3_000);
    assert!(matches!(rendered_rx.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn actual_presentation_controls_first_frame_and_rejects_stale_surface() {
    let engine = SessionMediaEngine::new();
    engine.simulate_attach_surface_for_host();
    engine.prepare_presentation_generation(7);
    let surface_generation = engine.sink_generation();
    let watermark = engine.stage_video_frame_for_presentation(RenderedVideoFrame {
        display_id: 0,
        frame_seq: 1,
        generation: 7,
        pts_us: 1_000,
        surface_generation: Some(surface_generation),
    });
    assert!(engine.is_surface_attached_without_render());
    assert!(!engine.commit_surface_presentation(surface_generation + 1, watermark));
    assert!(engine.is_surface_attached_without_render());

    assert!(engine.commit_surface_presentation(surface_generation, watermark));
    assert!(!engine.is_surface_attached_without_render());

    engine.simulate_attach_surface_for_host();
    assert!(engine.is_surface_attached_without_render());
    assert!(!engine.commit_surface_presentation(surface_generation, watermark));
    assert!(engine.is_surface_attached_without_render());
}

/// 连接代次变化必须清空上一代队列，旧 commit 不能唤醒新连接的光标门限。
#[test]
fn connection_generation_change_drops_pending_presentation() {
    let engine = SessionMediaEngine::new();
    engine.simulate_attach_surface_for_host();
    engine.prepare_presentation_generation(1);
    let surface_generation = engine.sink_generation();
    let mut rendered_rx = engine.subscribe_rendered_frames();
    engine.stage_video_frame_for_presentation(RenderedVideoFrame {
        display_id: 0,
        frame_seq: 4,
        generation: 1,
        pts_us: 4_000,
        surface_generation: Some(surface_generation),
    });

    let cutoff = engine.capture_surface_release_watermark(surface_generation);
    engine.prepare_presentation_generation(2);
    assert!(!engine.commit_surface_presentation(surface_generation, cutoff));
    assert!(matches!(rendered_rx.try_recv(), Err(TryRecvError::Empty)));
}

/// doFrame 采样后新释放的帧必须留队，旧 cutoff 重复提交也不能把它提前排空。
#[test]
fn doframe_cutoff_leaves_later_release_pending() {
    let engine = SessionMediaEngine::new();
    engine.simulate_attach_surface_for_host();
    engine.prepare_presentation_generation(11);
    let surface_generation = engine.sink_generation();
    let mut rendered_rx = engine.subscribe_rendered_frames();

    let first_watermark = engine.stage_video_frame_for_presentation(RenderedVideoFrame {
        display_id: 0,
        frame_seq: 1,
        generation: 11,
        pts_us: 1_000,
        surface_generation: Some(surface_generation),
    });
    assert_eq!(first_watermark, 1);
    let captured_cutoff = engine.capture_surface_release_watermark(surface_generation);
    assert_eq!(captured_cutoff, first_watermark);

    let second_watermark = engine.stage_video_frame_for_presentation(RenderedVideoFrame {
        display_id: 0,
        frame_seq: 2,
        generation: 11,
        pts_us: 2_000,
        surface_generation: Some(surface_generation),
    });
    assert_eq!(second_watermark, 2);

    assert!(engine.commit_surface_presentation(surface_generation, captured_cutoff));
    assert_eq!(rendered_rx.try_recv().expect("frame N").frame_seq, 1);
    assert_eq!(
        engine.capture_surface_release_watermark(surface_generation),
        second_watermark,
        "frame N+1 must remain pending after the old cutoff"
    );
    assert!(!engine.commit_surface_presentation(surface_generation, captured_cutoff));
    assert!(matches!(rendered_rx.try_recv(), Err(TryRecvError::Empty)));

    assert!(engine.commit_surface_presentation(surface_generation, second_watermark));
    assert_eq!(rendered_rx.try_recv().expect("frame N+1").frame_seq, 2);
    assert_eq!(
        engine.capture_surface_release_watermark(surface_generation),
        0
    );
    assert!(matches!(rendered_rx.try_recv(), Err(TryRecvError::Empty)));
}

/// 注入的解码器能力必须仅影响当前引擎实例，不依赖也不污染全局静态状态。
#[test]
fn injected_codec_capabilities_are_scoped_per_engine_instance() {
    let custom = AndroidVideoCodecCapabilities {
        hevc_supported: false,
        hevc_hardware_decoders: Vec::new(),
        hevc_software_decoders: Vec::new(),
        ..AndroidVideoCodecCapabilities::default()
    };
    let engine = SessionMediaEngine::with_codec_capabilities(custom.clone());
    assert_eq!(engine.codec_capabilities(), &custom);
    assert!(!engine.codec_capabilities().hevc_supported);
}
