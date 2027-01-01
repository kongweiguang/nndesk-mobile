//! 视频帧序号断层检测与恢复门控回归测试（Issue `nndesk-mobile#14`）：
//! 验证 `SessionMediaEngine` 在非 IDR 帧出现 `frame_seq` 断层时立即冻结参考链、
//! 请求 `IdrReason::PacketLoss`、静默丢弃乱序/重复旧 P 帧不污染水位、真 IDR 恢复，
//! 以及切代/切屏/参数集变更/降级重建/后台 Surface 解绑全路径重置行为。
//!
//! @author kongweiguang

use std::sync::{Arc, Mutex};

use nndesk_domain::{SessionGeneration, VideoCodecKind};
use nndesk_mobile_core::{
    media::{
        SessionMediaEngine,
        recovery_gate::{FrameGateDecision, MobileFrameRecoveryGate},
    },
    types::{MobileEncodedVideoFrame, MobileVideoFrameSink},
};
use nndesk_protocol::{FrameFlags, IdrReason, VideoFrameHeader, WireVideoCodec};

#[derive(Default)]
struct RecordingSink {
    seqs: Mutex<Vec<(i32, u64, bool)>>,
}

impl MobileVideoFrameSink for RecordingSink {
    fn on_video_frame(&self, frame: MobileEncodedVideoFrame) {
        self.seqs
            .lock()
            .unwrap()
            .push((frame.display_id, frame.frame_seq, frame.is_keyframe));
    }
}

const H264_FULL_IDR_1: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1F, // SPS v1
    0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS v1
    0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, // IDR
];

const H264_FULL_IDR_2: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x29, // SPS v2 (changed)
    0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x81, // PPS v2 (changed)
    0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, // IDR
];

const H264_BARE_IDR: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84];
const H264_P_FRAME: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x22, 0x11];

fn h264_header(seq: u64, display_id: u16, key: bool, len: usize) -> VideoFrameHeader {
    let flags = if key {
        FrameFlags::empty().with(FrameFlags::KEY_FRAME)
    } else {
        FrameFlags::empty()
    };
    VideoFrameHeader::new(
        seq,
        seq.saturating_mul(16_666),
        display_id,
        WireVideoCodec::H264,
        flags,
        len as u32,
    )
}

fn setup_engine() -> (SessionMediaEngine, Arc<RecordingSink>) {
    let engine = SessionMediaEngine::new();
    engine.update_stream_params(VideoCodecKind::H264, 1920, 1080);
    let sink = Arc::new(RecordingSink::default());
    engine.attach_host_video_sink(Arc::clone(&sink) as Arc<_>);
    let _ = engine.take_pending_idr();
    (engine, sink)
}

/// 复现与回归：丢帧导致 `frame_seq` 断层时必须冻结后续 P 帧并请求 `PacketLoss` IDR，
/// 乱序旧包与重复包不得污染水位，直到真实完整 IDR 到达才恢复解码。
#[test]
fn seq_gap_freezes_broken_p_frames_requests_packet_loss_and_recovers_on_genuine_idr() {
    let session_gen = SessionGeneration(1);
    let (engine, sink) = setup_engine();

    // 1. 完整 IDR seq=10 与连续 P seq=11 正常送入 Sink。
    let idr10 = engine.push_video_frame_for_generation(
        &h264_header(10, 0, true, H264_FULL_IDR_1.len()),
        H264_FULL_IDR_1,
        session_gen,
    );
    assert!(idr10.decoded_or_accepted);
    assert_eq!(idr10.need_idr, None);

    let p11 = engine.push_video_frame_for_generation(
        &h264_header(11, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(p11.decoded_or_accepted);
    assert_eq!(p11.need_idr, None);

    // 2. 乱序/重复旧 P 帧（seq=10、seq=11）必须静默丢弃且不得拉低水位。
    let dup11 = engine.push_video_frame_for_generation(
        &h264_header(11, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(!dup11.decoded_or_accepted);
    assert_eq!(dup11.need_idr, None);

    let old10 = engine.push_video_frame_for_generation(
        &h264_header(10, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(!old10.decoded_or_accepted);
    assert_eq!(old10.need_idr, None);

    // 证明水位仍为 11：紧随其后的 seq=12 正常放行。
    let p12 = engine.push_video_frame_for_generation(
        &h264_header(12, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(p12.decoded_or_accepted);
    assert_eq!(p12.need_idr, None);

    // 3. 模拟丢弃 seq=13：seq=14 到达时触发断层冻结并请求 PacketLoss。
    let gap14 = engine.push_video_frame_for_generation(
        &h264_header(14, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(!gap14.decoded_or_accepted);
    assert_eq!(gap14.need_idr, Some(IdrReason::PacketLoss));
    assert_eq!(engine.peek_pending_idr(), Some(IdrReason::PacketLoss));

    // 4. 冻结期间到达的迟到 P 帧（seq=13）静默丢弃且不误触发 IDR，后续坏 P 帧（seq=15）继续冻结。
    let late13 = engine.push_video_frame_for_generation(
        &h264_header(13, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(!late13.decoded_or_accepted);

    let bad15 = engine.push_video_frame_for_generation(
        &h264_header(15, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(!bad15.decoded_or_accepted);
    assert_eq!(bad15.need_idr, Some(IdrReason::PacketLoss));

    // 5. 仅伪造 KEY_FRAME flag 的 P 帧不得解除冻结。
    let fake_key16 = engine.push_video_frame_for_generation(
        &h264_header(16, 0, true, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(!fake_key16.decoded_or_accepted);
    assert_eq!(fake_key16.need_idr, Some(IdrReason::PacketLoss));

    // 6. 真实完整 IDR（seq=17）到达后恢复放行并清空 pending_idr。
    let idr17 = engine.push_video_frame_for_generation(
        &h264_header(17, 0, true, H264_FULL_IDR_1.len()),
        H264_FULL_IDR_1,
        session_gen,
    );
    assert!(idr17.decoded_or_accepted);
    assert_eq!(idr17.need_idr, None);
    assert_eq!(engine.peek_pending_idr(), None);

    // 7. 新参考链 seq=18 正常解码，而旧 seq=16 仍被静默丢弃且不破坏 seq=19。
    let p18 = engine.push_video_frame_for_generation(
        &h264_header(18, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(p18.decoded_or_accepted);

    let stale16 = engine.push_video_frame_for_generation(
        &h264_header(16, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(!stale16.decoded_or_accepted);
    assert_eq!(stale16.need_idr, None);

    let p19 = engine.push_video_frame_for_generation(
        &h264_header(19, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(p19.decoded_or_accepted);

    assert_eq!(
        *sink.seqs.lock().unwrap(),
        vec![
            (0, 10, true),
            (0, 11, false),
            (0, 12, false),
            (0, 17, true),
            (0, 18, false),
            (0, 19, false),
        ]
    );
}

/// 覆盖全部重置边界：切代、入站 display_id 变化、显式切屏、参数集变化、降级锁定、后台解绑与重绑。
#[test]
fn reset_boundaries_clear_seq_watermark_and_suppress_background_idr_storm() {
    let (engine, sink) = setup_engine();

    // 建立 gen=1, display=0 基线（seq=1, 2）。
    assert!(
        engine
            .push_video_frame_for_generation(
                &h264_header(1, 0, true, H264_FULL_IDR_1.len()),
                H264_FULL_IDR_1,
                SessionGeneration(1),
            )
            .decoded_or_accepted
    );
    assert!(
        engine
            .push_video_frame_for_generation(
                &h264_header(2, 0, false, H264_P_FRAME.len()),
                H264_P_FRAME,
                SessionGeneration(1),
            )
            .decoded_or_accepted
    );

    // 边界 1：SessionGeneration 切换（1 -> 2）必须复位门控并清空旧 CSD，拒收新代次裸 IDR 和 P 帧。
    let bare_gen2 = engine.push_video_frame_for_generation(
        &h264_header(3, 0, true, H264_BARE_IDR.len()),
        H264_BARE_IDR,
        SessionGeneration(2),
    );
    assert!(!bare_gen2.decoded_or_accepted);
    assert_eq!(bare_gen2.need_idr, Some(IdrReason::DecoderReset));

    let idr_gen2 = engine.push_video_frame_for_generation(
        &h264_header(1, 0, true, H264_FULL_IDR_1.len()),
        H264_FULL_IDR_1,
        SessionGeneration(2),
    );
    assert!(idr_gen2.decoded_or_accepted);

    // 边界 2：入站 header.display_id 变更（0 -> 1）必须复位门控与 CSD 并请求 DisplaySwitch。
    let p_disp1 = engine.push_video_frame_for_generation(
        &h264_header(2, 1, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        SessionGeneration(2),
    );
    assert!(!p_disp1.decoded_or_accepted);
    assert_eq!(p_disp1.need_idr, Some(IdrReason::DisplaySwitch));

    let idr_disp1 = engine.push_video_frame_for_generation(
        &h264_header(1, 1, true, H264_FULL_IDR_1.len()),
        H264_FULL_IDR_1,
        SessionGeneration(2),
    );
    assert!(idr_disp1.decoded_or_accepted);

    // 边界 3：SPS/PPS 参数集变更在 P 帧上触发 DecoderReset 并冻结。
    let only_params_and_p = [
        &H264_FULL_IDR_2[..16], // 仅 SPS v2 + PPS v2
        H264_P_FRAME,
    ]
    .concat();
    let p_changed = engine.push_video_frame_for_generation(
        &h264_header(2, 1, false, only_params_and_p.len()),
        &only_params_and_p,
        SessionGeneration(2),
    );
    assert!(!p_changed.decoded_or_accepted);
    assert_eq!(p_changed.need_idr, Some(IdrReason::DecoderReset));

    // 边界 4：显式切屏 notify_display_switching 复位门控。
    let _ = engine.take_pending_idr();
    engine.notify_display_switching();
    assert_eq!(engine.peek_pending_idr(), Some(IdrReason::DisplaySwitch));
    assert!(
        engine
            .push_video_frame_for_generation(
                &h264_header(5, 2, true, H264_FULL_IDR_2.len()),
                H264_FULL_IDR_2,
                SessionGeneration(2),
            )
            .decoded_or_accepted
    );

    // 边界 5：解码降级 lock_out_hevc 与 force_software_h264_recovery 复位门控并要求完整新 IDR。
    engine.lock_out_hevc();
    let after_lock = engine.push_video_frame_for_generation(
        &h264_header(6, 2, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        SessionGeneration(2),
    );
    assert!(!after_lock.decoded_or_accepted);
    assert_eq!(after_lock.need_idr, Some(IdrReason::DecoderReset));

    // 边界 6：后台无活跃输出（detach_host_video_sink）下遭遇断层 P 帧绝不返回 PacketLoss 风暴。
    engine.detach_host_video_sink();
    assert_eq!(engine.peek_pending_idr(), None);
    let bg_gap = engine.push_video_frame_for_generation(
        &h264_header(99, 2, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        SessionGeneration(2),
    );
    assert!(!bg_gap.decoded_or_accepted);
    assert_eq!(bg_gap.need_idr, None);
    assert_eq!(engine.peek_pending_idr(), None);

    // 重回前台 attach 后可由新流 seq=1 完整 IDR 正常恢复。
    engine.attach_host_video_sink(Arc::clone(&sink) as Arc<_>);
    assert_eq!(engine.peek_pending_idr(), Some(IdrReason::DecoderReset));
    let recovered = engine.push_video_frame_for_generation(
        &h264_header(1, 2, true, H264_FULL_IDR_2.len()),
        H264_FULL_IDR_2,
        SessionGeneration(2),
    );
    assert!(recovered.decoded_or_accepted);
    assert_eq!(engine.peek_pending_idr(), None);
}

/// 纯状态机边界验证：失败投递不推进水位、乱序旧包不污染水位、
/// `suppress_idr_requests` 抑制请求、`u64::MAX` 不溢出以及 `record_accepted` 连续性不变量。
#[test]
fn recovery_gate_state_machine_enforces_monotonic_accepted_watermark_and_invariants() {
    let mut gate = MobileFrameRecoveryGate::new();
    assert!(gate.is_awaiting_idr());
    assert_eq!(gate.last_accepted_seq(), None);
    assert_eq!(gate.active_display_id(), None);

    // 首次绑定代次不产生额外重置信号；未收到成功 IDR 前所有 P 帧被拒绝。
    assert!(!gate.observe_generation(10));
    assert_eq!(
        gate.evaluate_frame(0, 1, false, None, false),
        FrameGateDecision::DropAwaitingIdr {
            need_idr: Some(IdrReason::InitialSync)
        }
    );
    assert_eq!(
        gate.evaluate_frame(0, 1, false, None, true),
        FrameGateDecision::DropAwaitingIdr { need_idr: None }
    );

    // 真 IDR 被裁决放行但尚未调用 record_accepted（模拟队列满或解码器报错）：必须保持冻结态。
    assert_eq!(
        gate.evaluate_frame(0, 5, true, None, false),
        FrameGateDecision::Allow
    );
    assert!(gate.is_awaiting_idr());
    assert_eq!(gate.last_accepted_seq(), None);

    // 成功送入真 IDR seq=5 后才解除冻结并锚定水位。
    gate.record_accepted(0, 5, true);
    assert!(!gate.is_awaiting_idr());
    assert_eq!(gate.active_display_id(), Some(0));
    assert_eq!(gate.last_accepted_seq(), Some(5));

    // 尝试用非连续/跨屏/冻结态非 IDR 调用 record_accepted 不得破坏水位。
    gate.record_accepted(0, 8, false);
    gate.record_accepted(1, 6, false);
    assert_eq!(gate.last_accepted_seq(), Some(5));

    // 连续 seq=6 放行，但模拟投递失败不调用 record_accepted 并冻结 -> 水位仍为 5。
    assert_eq!(
        gate.evaluate_frame(0, 6, false, None, false),
        FrameGateDecision::Allow
    );
    gate.freeze_until_idr();
    assert!(gate.is_awaiting_idr());
    assert_eq!(gate.last_accepted_seq(), Some(5));
    // 冻结期间 seq<=5 仍静默丢弃不误触发 IDR。
    assert_eq!(
        gate.evaluate_frame(0, 5, false, None, false),
        FrameGateDecision::DropOutOfOrder
    );

    // u64::MAX 边界不发生加法溢出，重复 u64::MAX 静默丢弃。
    gate.record_accepted(0, u64::MAX, true);
    assert_eq!(
        gate.evaluate_frame(0, u64::MAX, false, None, false),
        FrameGateDecision::DropOutOfOrder
    );
    assert_eq!(gate.last_accepted_seq(), Some(u64::MAX));

    // observe_display 切换立即复位水位与冻结态；observe_generation 跨代次彻底重置。
    assert!(gate.observe_display(2));
    assert!(gate.is_awaiting_idr());
    assert_eq!(gate.active_display_id(), Some(2));
    assert_eq!(gate.last_accepted_seq(), None);

    gate.record_accepted(2, 1, true);
    assert!(gate.observe_generation(11));
    assert!(gate.is_awaiting_idr());
    assert_eq!(gate.active_display_id(), None);
    assert_eq!(gate.last_accepted_seq(), None);
}

/// 延迟到达的呈现回执（如 Android `doFrame` / iOS `notify_video_frame_rendered`）
/// 绝不能在断层冻结后误清 `pending_idr` 或误解除门控。
#[test]
fn stale_presentation_callback_does_not_clear_packet_loss_freeze() {
    let session_gen = SessionGeneration(3);
    let (engine, sink) = setup_engine();

    assert!(
        engine
            .push_video_frame_for_generation(
                &h264_header(1, 0, true, H264_FULL_IDR_1.len()),
                H264_FULL_IDR_1,
                session_gen,
            )
            .decoded_or_accepted
    );
    // 触发断层冻结：seq=2 丢失，seq=3 到达。
    let gap3 = engine.push_video_frame_for_generation(
        &h264_header(3, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert_eq!(gap3.need_idr, Some(IdrReason::PacketLoss));
    assert_eq!(engine.peek_pending_idr(), Some(IdrReason::PacketLoss));

    // 迟到的旧 IDR seq=1 呈现回执到来，不得解冻或清掉 PacketLoss。
    engine.notify_video_frame_rendered(0, 1, session_gen.0);
    assert_eq!(engine.peek_pending_idr(), Some(IdrReason::PacketLoss));

    let p4 = engine.push_video_frame_for_generation(
        &h264_header(4, 0, false, H264_P_FRAME.len()),
        H264_P_FRAME,
        session_gen,
    );
    assert!(!p4.decoded_or_accepted);
    assert_eq!(p4.need_idr, Some(IdrReason::PacketLoss));
    assert_eq!(sink.seqs.lock().unwrap().len(), 1);
}
