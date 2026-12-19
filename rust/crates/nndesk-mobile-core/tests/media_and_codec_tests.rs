//! `AMediaFormat` 超低延迟参数规约、`SessionMediaEngine` 首帧 IDR 门控/前后台 Surface 自愈与纯 Rust Opus 双向音频测试。
//!
//! @author kongweiguang

use std::{
    f32::consts::PI,
    time::{Duration, Instant},
};

use nndesk_application::ports::transport::PeerConnectionStats;
use nndesk_domain::{TransportPathKind, VideoCodecKind};
use nndesk_media::{
    audio::{OPUS_FRAME_SAMPLES_PER_CHANNEL, OpusAudioDecoder, OpusAudioEncoder},
    codec::annex_b::ParameterSetCache,
};
use nndesk_mobile_core::{
    media::{
        SessionMediaEngine,
        android_codec::{
            KEY_LOW_LATENCY, KEY_MTK_LOW_LATENCY, KEY_OPERATING_RATE, KEY_PRIORITY,
            KEY_QTI_LOW_LATENCY, KEY_RTC_LOW_LATENCY, LowLatencyMediaFormatSpec,
        },
        audio_engine::MobileAudioEngine,
    },
    session::pumps::{
        build_telemetry_snapshot, should_bypass_idr_throttle, try_acquire_idr_dispatch,
    },
};
use nndesk_protocol::{DatagramPacket, FrameFlags, IdrReason, VideoFrameHeader, WireVideoCodec};

#[test]
fn low_latency_media_format_spec_contains_all_mandatory_vendor_keys_and_csd() {
    let mut cache = ParameterSetCache::new();
    // 构造标准 H.264 SPS (nal_type=7) + PPS (nal_type=8)
    let fake_h264_params = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1F, 0xE9, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS
    ];
    cache.inspect_and_update(VideoCodecKind::H264, &fake_h264_params);

    let spec = LowLatencyMediaFormatSpec::build(VideoCodecKind::H264, 1920, 1080, &cache);
    assert_eq!(spec.mime, "video/avc");
    assert!(spec.int32_entries.contains(&(KEY_LOW_LATENCY, 1)));
    assert!(spec.int32_entries.contains(&(KEY_PRIORITY, 0)));
    assert!(spec.int32_entries.contains(&(KEY_OPERATING_RATE, i32::MAX)));
    assert!(spec.int32_entries.contains(&(KEY_QTI_LOW_LATENCY, 1)));
    assert!(spec.int32_entries.contains(&(KEY_RTC_LOW_LATENCY, 1)));
    assert!(spec.int32_entries.contains(&(KEY_MTK_LOW_LATENCY, 1)));
    assert!(
        spec.csd_0
            .as_deref()
            .unwrap()
            .starts_with(&[0, 0, 0, 1, 0x67])
    );
    assert!(
        spec.csd_1
            .as_deref()
            .unwrap()
            .starts_with(&[0, 0, 0, 1, 0x68])
    );
}

#[test]
fn minimal_fallback_format_entries_drop_low_latency_for_hisi_decoder_compat() {
    // 回归 issue #3：华为 HiSilicon OMX 硬解（OMX.hisi.video.decoder.avc）对
    // setConfig(low-latency=1) 返回 0x80001001 使 configureCodec 失败；
    // 回退的最小兼容格式严禁再携带 low-latency 键，否则二次 configure 仍失败而黑屏。
    let entries = LowLatencyMediaFormatSpec::minimal_fallback_int32_entries(1920, 1080);
    assert!(!entries.iter().any(|(k, _)| *k == KEY_LOW_LATENCY));
    assert_eq!(entries, vec![("width", 1920), ("height", 1080)]);
}

#[test]
fn media_engine_gates_p_frames_until_idr_and_recovers_after_surface_reattach() {
    let engine = SessionMediaEngine::new();
    engine.update_stream_params(VideoCodecKind::H264, 1920, 1080);
    engine.simulate_attach_surface_for_host();
    assert!(engine.is_surface_attached());

    // 1. 首帧到达非关键 P 帧时，必须拒绝花屏解码并立即返回请求 IDR
    let p_header = VideoFrameHeader::new(1, 1_000, 0, WireVideoCodec::H264, FrameFlags::empty(), 8);
    let p_nal = [0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x22, 0x11];
    let p_out = engine.push_video_frame(&p_header, &p_nal);
    assert!(!p_out.decoded_or_accepted);
    assert!(p_out.need_idr.is_some());

    // 2. IDR 关键帧到达后立即放行，后续 STILL_KEEPALIVE 保活帧正常接纳
    let idr_header = VideoFrameHeader::new(
        2,
        16_000,
        0,
        WireVideoCodec::H264,
        FrameFlags::empty().with(FrameFlags::KEY_FRAME),
        17,
    );
    let idr_nal = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1F, 0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C,
        0x80, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84,
    ];
    let idr_out = engine.push_video_frame(&idr_header, &idr_nal);
    assert!(idr_out.decoded_or_accepted);

    let keepalive_header = VideoFrameHeader::new(
        3,
        766_000,
        0,
        WireVideoCodec::H264,
        FrameFlags::empty().with(FrameFlags::STILL_KEEPALIVE),
        p_nal.len() as u32,
    );
    let keepalive_out = engine.push_video_frame(&keepalive_header, &p_nal);
    assert!(keepalive_out.decoded_or_accepted);

    // 3. 退后台 detach_surface 后再重回前台 attach_surface，必须自动请求 DecoderReset IDR
    engine.detach_surface();
    assert!(!engine.is_surface_attached());
    let bg_out = engine.push_video_frame(&keepalive_header, &p_nal);
    assert!(!bg_out.decoded_or_accepted);

    engine.simulate_attach_surface_for_host();
    assert_eq!(engine.take_pending_idr(), Some(IdrReason::DecoderReset));
    let before_re_idr = engine.push_video_frame(&keepalive_header, &p_nal);
    assert!(!before_re_idr.decoded_or_accepted);
    assert_eq!(before_re_idr.need_idr, Some(IdrReason::InitialSync));

    let recovered = engine.push_video_frame(&idr_header, &idr_nal);
    assert!(recovered.decoded_or_accepted);
}

#[test]
fn pure_rust_opus_playback_jitter_ring_and_mic_uplink_roundtrip() {
    let audio = MobileAudioEngine::new();
    let mut stereo_enc = OpusAudioEncoder::new_system_stereo().expect("stereo enc");
    let mut opus_pkt = Vec::new();

    // 推入 4 帧（40ms > 20ms 预缓冲门控）440Hz 双声道正弦波
    for seq in 1..=4u32 {
        let mut pcm = Vec::with_capacity(OPUS_FRAME_SAMPLES_PER_CHANNEL * 2);
        for i in 0..OPUS_FRAME_SAMPLES_PER_CHANNEL {
            let phase = 2.0 * PI * 440.0 * ((seq as usize * 480 + i) as f32) / 48_000.0;
            let sample = phase.sin() * 0.6;
            pcm.push(sample);
            pcm.push(sample);
        }
        stereo_enc
            .encode_10ms_frame(&pcm, &mut opus_pkt)
            .expect("encode");
        audio.push_opus_packet(seq, 2, 10, &opus_pkt);
    }

    let mut out_i16 = vec![0i16; 960];
    let pulled = audio.pull_playback_pcm16(&mut out_i16);
    assert_eq!(pulled, 480);
    let peak = out_i16.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    assert!(
        peak > 2_000,
        "decoded Opus playback waveform must be audible, peak={peak}"
    );

    // 本地静音后拉取必须立即输出全 0 静音
    audio.set_local_muted(true);
    audio.pull_playback_pcm16(&mut out_i16);
    assert!(out_i16.iter().all(|&s| s == 0));

    // 麦克风上行单声道编码闭环验证
    audio.set_mic_enabled(true);
    let mic_in: Vec<i16> = (0..480)
        .map(|i| ((2.0 * PI * 300.0 * (i as f32) / 48_000.0).sin() * 12_000.0) as i16)
        .collect();
    assert!(audio.push_mic_pcm16(&mic_in));

    let pkt = audio.pop_outbound_mic_datagram().expect("mic datagram");
    match pkt {
        DatagramPacket::MicAudio {
            seq,
            channels,
            frame_ms,
            payload,
            ..
        } => {
            assert_eq!(seq, 1);
            assert_eq!(channels, 1);
            assert_eq!(frame_ms, 10);
            let mut dec = OpusAudioDecoder::new(1).expect("mono dec");
            let mut decoded = Vec::new();
            let n = dec.decode(&payload, &mut decoded).expect("decode mic");
            assert_eq!(n, 480);
        }
        other => panic!("expected MicAudio datagram, got {other:?}"),
    }
}

#[test]
fn idr_dispatch_bypasses_throttle_on_decoder_reset_and_preserves_pending_non_urgent_idr() {
    assert!(should_bypass_idr_throttle(IdrReason::DecoderReset));
    assert!(should_bypass_idr_throttle(IdrReason::DisplaySwitch));
    assert!(should_bypass_idr_throttle(IdrReason::ManualRefresh));
    assert!(!should_bypass_idr_throttle(IdrReason::InitialSync));
    assert!(!should_bypass_idr_throttle(IdrReason::PacketLoss));

    let t0 = Instant::now();
    let mut last_sent: Option<Instant> = None;

    // 1. 首次 InitialSync 允许立即发送并记录节流起点
    assert!(try_acquire_idr_dispatch(
        IdrReason::InitialSync,
        &mut last_sent,
        t0
    ));
    assert_eq!(last_sent, Some(t0));

    // 2. 10ms 后普通丢包恢复命中 350ms 节流时返回 false，且 restore_pending_idr 确保不丢失待发请求
    let engine = SessionMediaEngine::new();
    let _ = engine.take_pending_idr();
    assert!(!try_acquire_idr_dispatch(
        IdrReason::PacketLoss,
        &mut last_sent,
        t0 + Duration::from_millis(10)
    ));
    engine.restore_pending_idr(IdrReason::PacketLoss);
    assert_eq!(engine.peek_pending_idr(), Some(IdrReason::PacketLoss));

    // 3. 15ms 后前后台切换重绑 Surface 触发 DecoderReset，必须豁免 350ms 节流立即放行（0ms 恢复）
    engine.simulate_attach_surface_for_host();
    assert_eq!(engine.peek_pending_idr(), Some(IdrReason::DecoderReset));
    assert!(try_acquire_idr_dispatch(
        IdrReason::DecoderReset,
        &mut last_sent,
        t0 + Duration::from_millis(15)
    ));
    assert_eq!(engine.take_pending_idr(), Some(IdrReason::DecoderReset));
    assert_eq!(engine.peek_pending_idr(), None);
}

#[test]
fn mono_opus_playback_pulls_tail_and_plc_via_pcm16_upmix() {
    let audio = MobileAudioEngine::new();
    let mut mono_enc = OpusAudioEncoder::new_microphone_mono().expect("mono enc");
    let mut opus_pkt = Vec::new();

    // 推入 2 帧（20ms）440Hz 单声道 Opus：刚满抖动缓冲预缓冲水位，拉空环形缓冲后再拉取将触发 jitter_mono 尾帧/PLC 上混补偿
    for seq in 1..=2u32 {
        let pcm: Vec<f32> = (0..OPUS_FRAME_SAMPLES_PER_CHANNEL)
            .map(|i| {
                let phase = 2.0 * PI * 440.0 * ((seq as usize * 480 + i) as f32) / 48_000.0;
                phase.sin() * 0.65
            })
            .collect();
        mono_enc
            .encode_10ms_frame(&pcm, &mut opus_pkt)
            .expect("encode mono");
        audio.push_opus_packet(seq, 1, 10, &opus_pkt);
    }

    // 一次性请求 3 帧（30ms = 1440 帧 = 2880 个双声道交错 i16 样本）：前 2 帧来自环形缓冲，第 3 帧触发单声道 PLC 补偿且左右声道对称
    let mut out_i16 = vec![0i16; 2_880];
    let pulled = audio.pull_playback_pcm16(&mut out_i16);
    assert_eq!(pulled, 1_440);
    let plc_tail = &out_i16[1_920..2_880];
    let plc_peak = plc_tail.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    assert!(
        plc_peak > 200,
        "mono PLC tail must produce smooth non-zero concealment samples, peak={plc_peak}"
    );
    for &[left, right] in plc_tail.as_chunks::<2>().0 {
        assert_eq!(left, right, "mono PLC upmix must keep L/R symmetric");
    }
}

#[test]
fn muted_audio_engine_short_circuits_opus_decode_and_recovers_after_seq_jump() {
    let audio = MobileAudioEngine::new();
    let mut stereo_enc = OpusAudioEncoder::new_system_stereo().expect("stereo enc");
    let mut opus_pkt = Vec::new();
    let mut left = vec![1.0_f32; 960];
    let mut right = vec![1.0_f32; 960];

    // 0. 未静音态先积压 4 帧有效 PCM 到播放环，随后静音再立刻解除静音：
    //    `set_local_muted(true)` 必须同步清空 `playback_ring`，解除静音后不得爆出静音前陈旧残音
    for seq in 1..=4u32 {
        let mut pcm = Vec::with_capacity(OPUS_FRAME_SAMPLES_PER_CHANNEL * 2);
        for i in 0..OPUS_FRAME_SAMPLES_PER_CHANNEL {
            let phase = 2.0 * PI * 440.0 * ((seq as usize * 480 + i) as f32) / 48_000.0;
            let sample = phase.sin() * 0.65;
            pcm.push(sample);
            pcm.push(sample);
        }
        stereo_enc
            .encode_10ms_frame(&pcm, &mut opus_pkt)
            .expect("encode pre-mute frame");
        audio.push_opus_packet(seq, 2, 10, &opus_pkt);
    }
    audio.set_local_muted(true);
    audio.set_local_muted(false);
    let popped_stale = audio.pull_playback_f32_planar(&mut left, &mut right);
    assert_eq!(
        popped_stale, 0,
        "set_local_muted(true) must drain pre-mute PCM from playback_ring so unmuting never plays a stale burst"
    );
    assert!(left.iter().all(|&s| s == 0.0));
    assert!(right.iter().all(|&s| s == 0.0));

    // 1. 静音态推入多包有效 Opus 帧：必须直接短路跳过解码，无锁播放环保持 0 帧输出
    audio.set_local_muted(true);
    for seq in 10..=15u32 {
        let mut pcm = Vec::with_capacity(OPUS_FRAME_SAMPLES_PER_CHANNEL * 2);
        for i in 0..OPUS_FRAME_SAMPLES_PER_CHANNEL {
            let phase = 2.0 * PI * 440.0 * ((seq as usize * 480 + i) as f32) / 48_000.0;
            let sample = phase.sin() * 0.65;
            pcm.push(sample);
            pcm.push(sample);
        }
        stereo_enc
            .encode_10ms_frame(&pcm, &mut opus_pkt)
            .expect("encode muted frame");
        audio.push_opus_packet(seq, 2, 10, &opus_pkt);
    }

    left.fill(1.0);
    right.fill(1.0);
    let popped_while_muted = audio.pull_playback_f32_planar(&mut left, &mut right);
    assert_eq!(
        popped_while_muted, 0,
        "muted push_opus_packet must short-circuit without pushing decoded frames into ring"
    );
    assert!(left.iter().all(|&s| s == 0.0));
    assert!(right.iter().all(|&s| s == 0.0));

    // 2. 解除静音后即便序号跨越大段静音期（如 seq=5000..=5004），也必须立即锚定并恢复清晰波形
    audio.set_local_muted(false);
    for seq in 5_000..=5_004u32 {
        let mut pcm = Vec::with_capacity(OPUS_FRAME_SAMPLES_PER_CHANNEL * 2);
        for i in 0..OPUS_FRAME_SAMPLES_PER_CHANNEL {
            let phase = 2.0 * PI * 440.0 * ((seq as usize * 480 + i) as f32) / 48_000.0;
            let sample = phase.sin() * 0.65;
            pcm.push(sample);
            pcm.push(sample);
        }
        stereo_enc
            .encode_10ms_frame(&pcm, &mut opus_pkt)
            .expect("encode resumed frame");
        audio.push_opus_packet(seq, 2, 10, &opus_pkt);
    }

    let popped_after_unmute = audio.pull_playback_f32_planar(&mut left, &mut right);
    assert!(
        popped_after_unmute >= 480,
        "unmuted playback must resume immediately after seq jump, got {popped_after_unmute}"
    );
    let peak = left[..popped_after_unmute]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f32, f32::max);
    assert!(peak > 0.2, "unmuted waveform must be audible, peak={peak}");
}

/// 在未启动升级时改变 RTT，验证遥测不会据此猜测连接路径。
#[test]
fn telemetry_snapshot_preserves_honest_connecting_path_kind_even_with_nonzero_rtt() {
    let connecting_stats = PeerConnectionStats {
        path_kind: TransportPathKind::Connecting,
        p2p_upgrade_phase: Default::default(),
        p2p_diagnostics: String::new(),
        rtt_ms: 0,
        packet_loss_pct: 0.0,
        tx_bitrate_kbps: 0,
        rx_bitrate_kbps: 0,
        remote_addr: None,
    };
    let snap = build_telemetry_snapshot(
        &connecting_stats,
        18,
        2_000,
        1_500,
        60.0,
        4_500,
        (1920, 1080, Some(VideoCodecKind::Hevc), true),
    );
    assert_eq!(
        snap.path_kind,
        TransportPathKind::Connecting,
        "must not fabricate DirectLan when transport reports Connecting with non-zero RTT"
    );
    assert_eq!(snap.rtt_ms, 18);
    assert_eq!(snap.remote_addr, None);
    assert_eq!(snap.local_addr, None);

    let relay_stats = PeerConnectionStats {
        path_kind: TransportPathKind::Relay,
        p2p_upgrade_phase: Default::default(),
        p2p_diagnostics: String::new(),
        rtt_ms: 42,
        packet_loss_pct: 0.5,
        tx_bitrate_kbps: 0,
        rx_bitrate_kbps: 0,
        remote_addr: Some("relay.example.com".to_owned()),
    };
    let relay_snap = build_telemetry_snapshot(
        &relay_stats,
        0,
        3_000,
        2_000,
        30.0,
        2_000,
        (1920, 1080, Some(VideoCodecKind::H264), true),
    );
    assert_eq!(relay_snap.path_kind, TransportPathKind::Relay);
    assert_eq!(relay_snap.rtt_ms, 42);
    assert_eq!(relay_snap.remote_addr.as_deref(), Some("relay.example.com"));
}
