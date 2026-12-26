//! Mobile Core P0/P1 媒体与虚拟屏/音频回归测试集：
//! 1. iOS / 非 Android 分支从 H.264 & HEVC SPS 实时解析扣除裁剪偏移后的真实显示尺寸（消除 1088->1080 失聪）；
//! 2. Android `AMediaCodec` `OutputFormatChanged` 裁剪窗口优先计算与 `InputBusy` 参考链断裂关键帧自愈；
//! 3. 自适应虚拟屏横竖屏方向保持、多虚拟屏并存槽位识别、挂载拒绝回滚与重连/服务接管后自动重挂；
//! 4. `jni_bridge::pull_session_playback_pcm16_or_idle` 静音或无效会话句柄时显式返回 `0` 供 Android 低功耗休眠。
//!
//! @author kongweiguang

use std::sync::{Arc, Mutex};

use nndesk_domain::VideoCodecKind;
use nndesk_mobile_core::{
    MobileEncodedVideoFrame, MobileVideoFrameSink,
    jni_bridge::pull_session_playback_pcm16_or_idle,
    media::{
        SessionMediaEngine,
        android_codec::{idr_reason_after_input_drop, resolve_output_display_size},
        sps_dims::{parse_h264_sps_dimensions, parse_hevc_sps_dimensions},
    },
    session::{
        adaptive::{AdaptiveDisplayRequest, AdaptiveDisplayState, AdaptiveTopologyAction},
        controls::compute_adaptive_mobile_virtual_resolution,
        register_session_media_engine, unregister_session_media_engine,
    },
};
use nndesk_protocol::{DisplayDescriptor, FrameFlags, IdrReason, VideoFrameHeader, WireVideoCodec};

#[derive(Default)]
struct LocalFrameSink {
    frames: Mutex<Vec<MobileEncodedVideoFrame>>,
}

impl MobileVideoFrameSink for LocalFrameSink {
    fn on_video_frame(&self, frame: MobileEncodedVideoFrame) {
        self.frames.lock().unwrap().push(frame);
    }
}

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            cur: 0,
            bits_in_cur: 0,
        }
    }

    fn write_bit(&mut self, bit: bool) {
        self.cur = (self.cur << 1) | u8::from(bit);
        self.bits_in_cur += 1;
        if self.bits_in_cur == 8 {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.bits_in_cur = 0;
        }
    }

    fn write_bits(&mut self, val: u32, count: u32) {
        for shift in (0..count).rev() {
            self.write_bit(((val >> shift) & 1) != 0);
        }
    }

    fn write_ue(&mut self, val: u32) {
        let code_num = u64::from(val) + 1;
        let bit_len = 64 - code_num.leading_zeros();
        for _ in 0..(bit_len - 1) {
            self.write_bit(false);
        }
        for shift in (0..bit_len).rev() {
            self.write_bit(((code_num >> shift) & 1) != 0);
        }
    }

    fn finish_ebsp(mut self) -> Vec<u8> {
        self.write_bit(true);
        while self.bits_in_cur != 0 {
            self.write_bit(false);
        }
        let mut ebsp = Vec::with_capacity(self.bytes.len() + 4);
        let mut zeros = 0usize;
        for b in self.bytes {
            if zeros == 2 && b <= 0x03 {
                ebsp.push(0x03);
                zeros = 0;
            }
            ebsp.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        ebsp
    }
}

fn build_h264_sps_nal(profile_idc: u32, width: u32, height: u32) -> Vec<u8> {
    let mbs_w = width.div_ceil(16);
    let mbs_h = height.div_ceil(16);
    let crop_right = (mbs_w * 16 - width) / 2;
    let crop_bottom = (mbs_h * 16 - height) / 2;

    let mut w = BitWriter::new();
    w.write_bits(profile_idc, 8);
    w.write_bits(0x00, 8);
    w.write_bits(40, 8);
    w.write_ue(0);
    if profile_idc == 100 {
        w.write_ue(1);
        w.write_ue(0);
        w.write_ue(0);
        w.write_bit(false);
        w.write_bit(false);
    }
    w.write_ue(0);
    w.write_ue(0);
    w.write_ue(0);
    w.write_ue(1);
    w.write_bit(false);
    w.write_ue(mbs_w - 1);
    w.write_ue(mbs_h - 1);
    w.write_bit(true);
    w.write_bit(true);
    let has_crop = crop_right > 0 || crop_bottom > 0;
    w.write_bit(has_crop);
    if has_crop {
        w.write_ue(0);
        w.write_ue(crop_right);
        w.write_ue(0);
        w.write_ue(crop_bottom);
    }
    w.write_bit(false);

    let mut nal = vec![0x67];
    nal.extend_from_slice(&w.finish_ebsp());
    nal
}

fn build_hevc_sps_nal(width: u32, height: u32, coded_height: u32) -> Vec<u8> {
    let crop_bottom = (coded_height - height) / 2;
    let mut w = BitWriter::new();
    w.write_bits(0, 4);
    w.write_bits(0, 3);
    w.write_bits(1, 1);
    for _ in 0..3 {
        w.write_bits(0, 32);
    }
    w.write_ue(0);
    w.write_ue(1);
    w.write_ue(width);
    w.write_ue(coded_height);
    w.write_bit(crop_bottom > 0);
    if crop_bottom > 0 {
        w.write_ue(0);
        w.write_ue(0);
        w.write_ue(0);
        w.write_ue(crop_bottom);
    }

    let mut nal = vec![33u8 << 1, 0x01];
    nal.extend_from_slice(&w.finish_ebsp());
    nal
}

fn make_video_header(
    codec: VideoCodecKind,
    seq: u32,
    key: bool,
    payload_len: usize,
) -> VideoFrameHeader {
    let flags = if key {
        FrameFlags::empty().with(FrameFlags::KEY_FRAME)
    } else {
        FrameFlags::empty()
    };
    let wire_codec = match codec {
        VideoCodecKind::H264 => WireVideoCodec::H264,
        VideoCodecKind::Hevc => WireVideoCodec::Hevc,
        VideoCodecKind::Av1 => WireVideoCodec::Av1,
    };
    VideoFrameHeader::new(
        u64::from(seq),
        u64::from(seq) * 16_666,
        1,
        wire_codec,
        flags,
        payload_len as u32,
    )
}

#[test]
fn sps_parser_and_media_engine_report_cropped_display_size_changes_for_h264_and_hevc() {
    let sps_1080p = build_h264_sps_nal(100, 1920, 1080);
    assert_eq!(parse_h264_sps_dimensions(&sps_1080p), Some((1920, 1080)));

    let sps_virtual = build_h264_sps_nal(66, 1440, 900);
    assert_eq!(parse_h264_sps_dimensions(&sps_virtual), Some((1440, 900)));

    let hevc_1080p = build_hevc_sps_nal(1920, 1080, 1088);
    assert_eq!(parse_hevc_sps_dimensions(&hevc_1080p), Some((1920, 1080)));

    let hevc_adaptive = build_hevc_sps_nal(2400, 1080, 1088);
    assert_eq!(
        parse_hevc_sps_dimensions(&hevc_adaptive),
        Some((2400, 1080))
    );

    assert_eq!(parse_h264_sps_dimensions(&[0x67, 0x64]), None);
    assert_eq!(parse_hevc_sps_dimensions(&[33u8 << 1, 0x01]), None);

    let engine = SessionMediaEngine::new();
    engine.update_stream_params(VideoCodecKind::Hevc, 1920, 1080);
    let sink = Arc::new(LocalFrameSink::default());
    engine.attach_host_video_sink(Arc::clone(&sink) as Arc<_>);
    let _ = engine.take_pending_idr();

    let mut idr_2400 = Vec::new();
    idr_2400.extend_from_slice(&[0, 0, 0, 1, 32u8 << 1, 0x01, 0xAA]);
    idr_2400.extend_from_slice(&[0, 0, 0, 1]);
    idr_2400.extend_from_slice(&hevc_adaptive);
    idr_2400.extend_from_slice(&[0, 0, 0, 1, 34u8 << 1, 0x01, 0xBB]);
    idr_2400.extend_from_slice(&[0, 0, 0, 1, 19u8 << 1, 0x01, 0xCC]);

    let hdr1 = make_video_header(VideoCodecKind::Hevc, 1, true, idr_2400.len());
    let out1 = engine.push_video_frame(&hdr1, &idr_2400);
    assert!(out1.decoded_or_accepted);
    assert_eq!(out1.format_changed_size, Some((2400, 1080)));
    assert_eq!(engine.video_telemetry_meta().0, 2400);
    assert_eq!(engine.video_telemetry_meta().1, 1080);
    let delivered = sink.frames.lock().unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!((delivered[0].width, delivered[0].height), (2400, 1080));
    drop(delivered);

    let hdr2 = make_video_header(VideoCodecKind::Hevc, 2, true, idr_2400.len());
    let out2 = engine.push_video_frame(&hdr2, &idr_2400);
    assert_eq!(out2.format_changed_size, None);
}

#[test]
fn android_codec_crop_rect_and_input_drop_recovery_rules_are_exact() {
    assert_eq!(
        resolve_output_display_size(
            Some(1920),
            Some(1088),
            Some(0),
            Some(1919),
            Some(0),
            Some(1079)
        ),
        Some((1920, 1080))
    );
    assert_eq!(
        resolve_output_display_size(Some(2560), Some(1440), None, None, None, None),
        Some((2560, 1440))
    );
    assert_eq!(
        resolve_output_display_size(
            Some(1920),
            Some(1080),
            Some(10),
            Some(5),
            Some(-1),
            Some(100)
        ),
        Some((1920, 1080))
    );
    assert_eq!(
        resolve_output_display_size(Some(0), Some(1080), None, None, None, None),
        None
    );

    assert_eq!(
        idr_reason_after_input_drop(Some(IdrReason::DecoderReset)),
        IdrReason::DecoderReset
    );
    assert_eq!(idr_reason_after_input_drop(None), IdrReason::PacketLoss);
}

fn make_display(id: u16, is_virtual: bool) -> DisplayDescriptor {
    DisplayDescriptor {
        id,
        name: format!("Display-{id}"),
        model_name: None,
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        x: 0,
        y: 0,
        is_primary: id == 0,
        is_virtual,
        scale_percent: 100,
        dpi_scale_percent: 100,
    }
}

#[test]
fn adaptive_virtual_display_respects_portrait_and_closes_rejection_and_reconnect_loops() {
    let (pw, ph) = compute_adaptive_mobile_virtual_resolution(1080, 2400);
    assert!(
        pw < ph,
        "portrait phone must keep portrait virtual resolution: {pw}x{ph}"
    );
    assert_eq!(pw % 8, 0);
    assert_eq!(ph % 8, 0);
    let portrait_ratio = f64::from(ph) / f64::from(pw);
    assert!((portrait_ratio - (2400.0 / 1080.0)).abs() < 0.015);

    let (lw, lh) = compute_adaptive_mobile_virtual_resolution(2400, 1080);
    assert_eq!((lw, lh), (ph, pw));

    let mut state = AdaptiveDisplayState::with_previous_display(Some(0));
    let req = AdaptiveDisplayRequest {
        width: lw,
        height: lh,
        refresh_hz: 60,
        exclusive: false,
    };
    let existing_topology = vec![make_display(0, false), make_display(2, true)];

    state.begin_request(req, Some(0), &existing_topology);
    assert!(state.enabled && state.pending_attach);
    assert!(state.on_attach_rejected());
    assert!(!state.enabled && !state.pending_attach);

    state.begin_request(req, Some(0), &existing_topology);
    let after_attach = vec![
        make_display(0, false),
        make_display(2, true),
        make_display(3, true),
    ];
    assert_eq!(
        state.on_topology(&after_attach),
        AdaptiveTopologyAction::SwitchTo(3)
    );
    assert_eq!(state.virtual_display_id, Some(3));
    assert!(!state.pending_attach);

    state.arm_resync();
    assert_eq!(
        state.on_topology(&after_attach),
        AdaptiveTopologyAction::SwitchTo(3)
    );

    state.arm_resync();
    let only_physical = vec![make_display(0, false)];
    assert_eq!(
        state.on_topology(&only_physical),
        AdaptiveTopologyAction::Reattach(req)
    );
    assert!(state.pending_attach);
}

#[test]
fn exclusive_adaptive_virtual_display_ignores_stale_extend_and_restores_physical_after_detach() {
    let mut state = AdaptiveDisplayState::with_previous_display(Some(1));
    let req = AdaptiveDisplayRequest {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        exclusive: true,
    };
    let stale_extend = vec![make_display(1, false), make_display(2, true)];
    state.begin_request(req, Some(2), &stale_extend);
    assert!(state.enabled && state.exclusive && state.is_pending());
    assert_eq!(state.previous_physical_display_id, Some(1));

    // 切换独占前遗留的旧扩展屏拓扑不得提前触发确认。
    assert_eq!(
        state.on_topology(&stale_extend),
        AdaptiveTopologyAction::None
    );
    assert!(state.pending_attach);

    // Windows 屏蔽物理屏后仅保留 slot 0 独占虚拟屏 -> 确认独占并切过去。
    let exclusive_only = vec![make_display(0, true)];
    assert_eq!(
        state.on_topology(&exclusive_only),
        AdaptiveTopologyAction::SwitchTo(0)
    );
    assert_eq!(state.virtual_display_id, Some(0));
    assert!(!state.is_pending());

    // 退出独占反向顺序：先 detach 成功进入 pending_restore_physical，此时虚拟屏未消失前不切屏。
    state.mark_exclusive_detached_for_restore();
    assert!(!state.enabled && !state.exclusive && state.pending_restore_physical);
    assert!(state.is_pending());
    assert_eq!(
        state.on_topology(&exclusive_only),
        AdaptiveTopologyAction::None
    );

    // 物理显示器恢复上线后，自动切回原物理屏 1 并结束过渡态。
    let restored_physical = vec![make_display(0, false), make_display(1, false)];
    assert_eq!(
        state.on_topology(&restored_physical),
        AdaptiveTopologyAction::SwitchTo(1)
    );
    assert!(!state.pending_restore_physical && !state.is_pending());
}

#[test]
fn exclusive_adaptive_virtual_display_handles_headless_ttl_inflight_and_mode_switch_edges() {
    use std::time::{Duration, Instant};

    use nndesk_mobile_core::session::adaptive::ADAPTIVE_PENDING_TTL;

    // 1. 无头宿主机退出独占：物理屏为空且独占 slot 0 消失后，必须清除 pending_restore_physical 不锁死 UI。
    let mut headless = AdaptiveDisplayState::with_previous_display(None);
    headless.mark_exclusive_detached_for_restore();
    assert!(headless.is_pending());
    assert_eq!(headless.on_topology(&[]), AdaptiveTopologyAction::None);
    assert!(!headless.pending_restore_physical && !headless.is_pending());

    // 2. 过渡态 TTL 到期自动解锁 + DetachVirtualDisplay 被拒绝时清除恢复等待态。
    let mut ttl_state = AdaptiveDisplayState::with_previous_display(Some(1));
    ttl_state.mark_exclusive_detached_for_restore();
    assert!(ttl_state.is_pending_at(Instant::now()));
    assert!(
        !ttl_state.is_pending_at(Instant::now() + ADAPTIVE_PENDING_TTL + Duration::from_secs(1))
    );
    assert!(ttl_state.on_detach_rejected());
    assert!(!ttl_state.pending_restore_physical && !ttl_state.is_pending());

    // 2b. expire_pending_ui 仅解锁 UI，保留 pending_restore_physical 供迟到物理屏拓扑收敛，并拒绝过期代次。
    let mut ui_expire = AdaptiveDisplayState::with_previous_display(Some(1));
    ui_expire.mark_exclusive_detached_for_restore();
    let pending_gen = ui_expire.pending_generation;
    assert!(!ui_expire.expire_pending_ui(pending_gen.wrapping_add(1)));
    assert!(ui_expire.is_pending());
    assert!(ui_expire.expire_pending_ui(pending_gen));
    assert!(!ui_expire.is_pending() && ui_expire.pending_restore_physical);
    assert_eq!(
        ui_expire.on_topology(&[make_display(1, false)]),
        AdaptiveTopologyAction::SwitchTo(1)
    );
    assert!(!ui_expire.pending_restore_physical && !ui_expire.pending_ui_expired);

    // 3. 在途独占挂载期间（virtual_display_id 仍为 None），forget_if_matches(0) 与 disable() 均必须识别 slot 0。
    let req_excl = AdaptiveDisplayRequest {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        exclusive: true,
    };
    let mut inflight = AdaptiveDisplayState::with_previous_display(Some(1));
    inflight.begin_request(req_excl, Some(1), &[make_display(1, false)]);
    assert_eq!(inflight.virtual_display_id, None);
    let (vid, prev) = inflight.disable();
    assert_eq!(vid, Some(0));
    assert_eq!(prev, Some(1));

    let mut inflight_forget = AdaptiveDisplayState::with_previous_display(Some(1));
    inflight_forget.begin_request(req_excl, Some(1), &[make_display(1, false)]);
    inflight_forget.forget_if_matches(0);
    assert!(!inflight_forget.enabled && inflight_forget.pending_restore_physical);

    // 4. 独占 -> 扩展切换：begin_request 清空旧 virtual_display_id，且旧独占 slot 0 拓扑不得被扩展分支误匹配。
    let mut switching = AdaptiveDisplayState::with_previous_display(Some(1));
    switching.begin_request(req_excl, Some(1), &[make_display(1, false)]);
    assert_eq!(
        switching.on_topology(&[make_display(0, true)]),
        AdaptiveTopologyAction::SwitchTo(0)
    );
    assert_eq!(switching.virtual_display_id, Some(0));

    let req_ext = AdaptiveDisplayRequest {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        exclusive: false,
    };
    switching.begin_request(req_ext, Some(0), &[make_display(0, true)]);
    assert_eq!(switching.virtual_display_id, None);
    assert_eq!(
        switching.on_topology(&[make_display(0, true)]),
        AdaptiveTopologyAction::None
    );
    assert_eq!(
        switching.on_topology(&[make_display(1, false), make_display(2, true)]),
        AdaptiveTopologyAction::SwitchTo(2)
    );

    // 5. 两段式重挂（折叠屏外屏 <-> 内屏）：旧屏未消失前不得提前发 Reattach；
    // 旧屏消失（物理屏回来）后才触发 Reattach(新分辨率)，随后新独占屏上线立即 SwitchTo(0)。
    let mut foldable = AdaptiveDisplayState::with_previous_display(Some(1));
    let outer_req = AdaptiveDisplayRequest {
        width: 1024,
        height: 2400,
        refresh_hz: 120,
        exclusive: true,
    };
    let inner_req = AdaptiveDisplayRequest {
        width: 2160,
        height: 2400,
        refresh_hz: 120,
        exclusive: true,
    };
    foldable.begin_request(outer_req, Some(1), &[make_display(1, false)]);
    assert_eq!(
        foldable.on_topology(&[make_display(0, true)]),
        AdaptiveTopologyAction::SwitchTo(0)
    );
    foldable.begin_reattach(0, inner_req, Some(0), &[make_display(0, true)]);
    // 旧屏 0 仍在拓扑中 -> 严禁提前 Reattach
    assert_eq!(
        foldable.on_topology(&[make_display(0, true)]),
        AdaptiveTopologyAction::None
    );
    // 宿主机卸载旧屏 0 完成，物理屏 1 回来 -> 触发 Reattach(inner_req)
    assert_eq!(
        foldable.on_topology(&[make_display(1, false)]),
        AdaptiveTopologyAction::Reattach(inner_req)
    );
    assert!(foldable.pending_attach && foldable.pending_reattach.is_none());
    // 新独占屏 0 上线 -> 立即 SwitchTo(0)
    assert_eq!(
        foldable.on_topology(&[make_display(0, true)]),
        AdaptiveTopologyAction::SwitchTo(0)
    );
    assert!(!foldable.is_pending() && foldable.virtual_display_id == Some(0));

    // 6. macOS 镜像独占首次挂载 + 原地改分辨率（has_physical = true 且同 ID 虚拟屏尺寸变更）：
    // 首次挂载时物理屏仍在线，新出现的虚拟屏 23 立即确认；随后原地缩放时旧尺寸拓扑应被忽略，新尺寸拓扑应立即确认 SwitchTo(23) 并清掉 pending_attach。
    let mut mac_excl = AdaptiveDisplayState::with_previous_display(Some(1));
    let mut mac_v_old = make_display(23, true);
    mac_v_old.width = 1448;
    mac_v_old.height = 1568;
    let mut mac_v_new = make_display(23, true);
    mac_v_new.width = 1024;
    mac_v_new.height = 2400;
    let mac_phys = make_display(1, false);
    mac_excl.begin_request(inner_req, Some(1), std::slice::from_ref(&mac_phys));
    assert_eq!(
        mac_excl.on_topology(&[mac_phys.clone(), mac_v_old.clone()]),
        AdaptiveTopologyAction::SwitchTo(23)
    );
    assert!(!mac_excl.is_pending() && mac_excl.virtual_display_id == Some(23));

    mac_excl.begin_request(outer_req, Some(23), &[mac_phys.clone(), mac_v_old.clone()]);
    assert_eq!(
        mac_excl.on_topology(&[mac_phys.clone(), mac_v_old]),
        AdaptiveTopologyAction::None
    );
    assert_eq!(
        mac_excl.on_topology(&[mac_phys, mac_v_new]),
        AdaptiveTopologyAction::SwitchTo(23)
    );
    assert!(!mac_excl.is_pending() && mac_excl.virtual_display_id == Some(23));
}

#[test]
fn jni_audio_pull_returns_zero_when_muted_or_handle_invalid() {
    let mut pcm = [0x7FFFi16; 960];
    assert_eq!(pull_session_playback_pcm16_or_idle(999_999, &mut pcm), 0);

    let engine = Arc::new(SessionMediaEngine::new());
    let handle = register_session_media_engine(&engine);

    assert_eq!(pull_session_playback_pcm16_or_idle(handle, &mut pcm), 480);

    engine.audio().set_local_muted(true);
    assert_eq!(pull_session_playback_pcm16_or_idle(handle, &mut pcm), 0);

    engine.audio().set_local_muted(false);
    assert_eq!(pull_session_playback_pcm16_or_idle(handle, &mut pcm), 480);

    unregister_session_media_engine(handle);
    assert_eq!(pull_session_playback_pcm16_or_idle(handle, &mut pcm), 0);
}
