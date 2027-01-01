//! Issue #31 移动端光标 Ownership 回归测试：现代协商、旧后端推断、分离形状与重连隔离。
//!
//! @author kongweiguang

use nndesk_domain::{CursorCaptureMode, CursorMode, CursorPresentation, SessionGeneration};
use nndesk_mobile_core::{
    runtime::diagnostics::mobile_viewer_capabilities_ext, session::pumps::MobileCursorPumpState,
};
use nndesk_protocol::{
    CursorBitmap, CursorPresentationUpdate, CursorStateUpdate, CursorStreamScope,
    FEAT_CURSOR_PRESENTATION, PeerCapabilitiesExtInfo,
};

fn capabilities(backend: &str, modern: bool) -> PeerCapabilitiesExtInfo {
    PeerCapabilitiesExtInfo {
        feature_bits: if modern { FEAT_CURSOR_PRESENTATION } else { 0 },
        hw_encode: false,
        capture_backend: backend.to_owned(),
    }
}

fn stream() -> CursorStreamScope {
    CursorStreamScope::Display {
        display_id: 0,
        binding_generation: 0,
    }
}

fn presentation(
    epoch: u64,
    from_frame: u64,
    capture_mode: CursorCaptureMode,
    effective_mode: CursorPresentation,
) -> CursorPresentationUpdate {
    CursorPresentationUpdate {
        stream: stream(),
        epoch,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode,
        effective_mode,
        effective_from_frame_seq: from_frame,
        fallback_reason: None,
    }
}

fn bitmap() -> CursorBitmap {
    CursorBitmap {
        width: 2,
        height: 2,
        hotspot_x: 1,
        hotspot_y: 1,
        rgba_pixels: (0..16).collect(),
    }
}

fn modern_state(
    epoch: u64,
    sequence: u64,
    visible: bool,
    shape: Option<CursorBitmap>,
) -> CursorStateUpdate {
    modern_state_with_shape(epoch, sequence, visible, 42, shape)
}

fn modern_state_with_shape(
    epoch: u64,
    sequence: u64,
    visible: bool,
    shape_id: u64,
    shape: Option<CursorBitmap>,
) -> CursorStateUpdate {
    CursorStateUpdate {
        stream: stream(),
        epoch,
        sequence,
        visible,
        x_norm: 1_024,
        y_norm: 2_048,
        shape_id,
        shape,
    }
}

fn solid_16x16_bitmap(fill: u8) -> CursorBitmap {
    CursorBitmap {
        width: 16,
        height: 16,
        hotspot_x: 8,
        hotspot_y: 8,
        rgba_pixels: (0..16 * 16 * 4)
            .map(|index| if index % 4 == 3 { 255 } else { fill })
            .collect(),
    }
}

#[test]
fn mobile_advertises_cursor_presentation_after_wiring() {
    assert!(
        mobile_viewer_capabilities_ext().supports(FEAT_CURSOR_PRESENTATION),
        "mobile must negotiate modern cursor ownership messages"
    );
}

#[test]
fn modern_embedded_presentation_suppresses_fallback_at_frame_boundary() {
    let mut state =
        MobileCursorPumpState::new(SessionGeneration(1), Some(capabilities("SCK", true)));
    assert!(
        state
            .on_presentation_update(presentation(
                1,
                10,
                CursorCaptureMode::Embedded,
                CursorPresentation::EmbeddedVideo,
            ))
            .is_some()
    );

    // 未到帧门限时保留旧呈现；到达后即使远端 state.visible=true 也不得回退绘制。
    assert!(!state.on_frame_presented(0, 9));
    assert!(state.snapshot(0).visible);
    assert!(state.on_frame_presented(0, 10));
    assert!(!state.snapshot(0).visible);
    assert!(
        state
            .on_cursor_state(modern_state(1, 1, true, Some(bitmap())))
            .is_some()
    );
    let suppressed = state.snapshot(0);
    assert!(!suppressed.visible);
    assert_eq!(suppressed.shape_id, 0);
    assert!(suppressed.rgba_pixels.is_empty());
}

#[test]
fn remote_invisibility_is_scoped_to_separate_capture() {
    let mut excluded =
        MobileCursorPumpState::new(SessionGeneration(1), Some(capabilities("DXGI", true)));
    assert!(
        excluded
            .on_presentation_update(presentation(
                1,
                0,
                CursorCaptureMode::Excluded,
                CursorPresentation::NativeLocal,
            ))
            .is_some()
    );
    assert!(
        excluded
            .on_cursor_state(modern_state(1, 1, false, None))
            .is_some()
    );
    let fallback = excluded.snapshot(0);
    assert!(
        fallback.visible,
        "Excluded + NativeLocal must ignore stray remote invisibility"
    );
    assert_eq!(fallback.shape_id, 0);
    assert!(fallback.rgba_pixels.is_empty());

    // 有缓存形状时也不能把 Excluded 的异常 visible=false 带入最终快照。
    assert!(
        excluded
            .on_cursor_state(modern_state(1, 2, false, Some(bitmap())))
            .is_some()
    );
    let shaped = excluded.snapshot(0);
    assert!(shaped.visible);
    assert_eq!(shaped.shape_id, 42);
    assert_eq!(shaped.rgba_pixels.len(), 16);

    let mut embedded =
        MobileCursorPumpState::new(SessionGeneration(1), Some(capabilities("SCK", true)));
    assert!(
        embedded
            .on_presentation_update(presentation(
                1,
                0,
                CursorCaptureMode::Embedded,
                CursorPresentation::NativeLocal,
            ))
            .is_some()
    );
    assert!(
        embedded
            .on_cursor_state(modern_state(1, 1, false, None))
            .is_some()
    );
    assert!(!embedded.snapshot(0).visible);

    let mut separate =
        MobileCursorPumpState::new(SessionGeneration(1), Some(capabilities("DXGI", true)));
    assert!(
        separate
            .on_presentation_update(presentation(
                1,
                0,
                CursorCaptureMode::Separate,
                CursorPresentation::LocalOverlay,
            ))
            .is_some()
    );
    assert!(
        separate
            .on_cursor_state(modern_state(1, 1, false, None))
            .is_some()
    );
    assert!(!separate.snapshot(0).visible);
}

#[test]
fn modern_separated_position_only_updates_keep_cached_shape() {
    let mut state =
        MobileCursorPumpState::new(SessionGeneration(1), Some(capabilities("DXGI", true)));
    assert!(
        state
            .on_presentation_update(presentation(
                1,
                0,
                CursorCaptureMode::Separate,
                CursorPresentation::LocalOverlay,
            ))
            .is_some()
    );
    assert!(
        state
            .on_cursor_state(modern_state(1, 1, true, Some(bitmap())))
            .is_some()
    );
    assert_eq!(state.snapshot(0).rgba_pixels.len(), 16);

    // 纯位置增量不重复携带位图，仍应使用同 epoch 缓存形状。
    assert!(
        state
            .on_cursor_state(modern_state(1, 2, true, None))
            .is_some()
    );
    assert!(state.snapshot(0).visible);
    assert_eq!(state.snapshot(0).rgba_pixels.len(), 16);

    assert!(
        state
            .on_cursor_state(modern_state(1, 3, false, None))
            .is_some()
    );
    assert!(!state.snapshot(0).visible);
    assert!(
        state
            .on_cursor_state(modern_state(1, 4, true, None))
            .is_some()
    );
    assert!(state.snapshot(0).visible);
    assert_eq!(state.snapshot(0).rgba_pixels.len(), 16);
}

#[test]
fn late_lower_rendered_sequence_cannot_regress_presentation_boundary() {
    let mut state =
        MobileCursorPumpState::new(SessionGeneration(1), Some(capabilities("SCK", true)));
    assert!(
        state
            .on_presentation_update(presentation(
                1,
                10,
                CursorCaptureMode::Embedded,
                CursorPresentation::EmbeddedVideo,
            ))
            .is_some()
    );
    assert!(state.on_frame_presented(0, 10));
    assert!(!state.snapshot(0).visible);

    assert!(
        state
            .on_presentation_update(presentation(
                2,
                20,
                CursorCaptureMode::Separate,
                CursorPresentation::LocalOverlay,
            ))
            .is_some()
    );
    assert!(!state.on_frame_presented(0, 9));
    assert!(
        !state.snapshot(0).visible,
        "stale output must not commit or regress the pending transition"
    );
    assert!(state.on_frame_presented(0, 20));
    assert!(state.snapshot(0).visible);
}

#[test]
fn confirmed_shape_id_and_bitmap_flip_atomically_at_frame_boundary() {
    let arrow = solid_16x16_bitmap(0x11);
    let ibeam = solid_16x16_bitmap(0xE0);
    assert_eq!((arrow.width, arrow.height), (16, 16));
    assert_eq!((ibeam.width, ibeam.height), (16, 16));
    assert_ne!(arrow.rgba_pixels, ibeam.rgba_pixels);

    let mut state =
        MobileCursorPumpState::new(SessionGeneration(1), Some(capabilities("DXGI", true)));
    assert!(
        state
            .on_presentation_update(presentation(
                5,
                0,
                CursorCaptureMode::Separate,
                CursorPresentation::LocalOverlay,
            ))
            .is_some()
    );
    assert!(
        state
            .on_cursor_state(modern_state_with_shape(5, 1, true, 10, Some(arrow.clone()),))
            .is_some()
    );
    let epoch5 = state.snapshot(0);
    assert_eq!(epoch5.shape_id, 10);
    assert_eq!(epoch5.rgba_pixels, arrow.rgba_pixels);

    // epoch 6 的 I-beam 与 presentation 都早到，但 frame 20 尚未真正呈现。
    assert!(
        state
            .on_presentation_update(presentation(
                6,
                20,
                CursorCaptureMode::Separate,
                CursorPresentation::LocalOverlay,
            ))
            .is_some()
    );
    assert!(
        state
            .on_cursor_state(modern_state_with_shape(6, 1, true, 20, Some(ibeam.clone()),))
            .is_some()
    );
    let before_frame20 = state.snapshot(0);
    assert_eq!(before_frame20.shape_id, 10);
    assert_eq!(before_frame20.rgba_pixels, arrow.rgba_pixels);
    assert!(!state.on_frame_presented(0, 19));
    assert_eq!(state.snapshot(0).shape_id, 10);
    assert_eq!(state.snapshot(0).rgba_pixels, arrow.rgba_pixels);

    // 同一锁内的 frame 20 提交必须同时翻转 ID 和像素，不能出现 B ID + A 箭头。
    assert!(state.on_frame_presented(0, 20));
    let epoch6 = state.snapshot(0);
    assert_eq!(epoch6.shape_id, 20);
    assert_eq!(epoch6.rgba_pixels, ibeam.rgba_pixels);
    assert_eq!((epoch6.width, epoch6.height), (16, 16));
}

#[test]
fn late_peer_capabilities_preserve_presented_frame_watermark() {
    let mut state = MobileCursorPumpState::new_for_reconnect(SessionGeneration(3), None);
    assert!(!state.snapshot(0).visible);

    // 能力未知时先呈现 frame 1，水位必须属于当前 connection generation。
    let _ = state.on_frame_presented(0, 1);
    assert!(!state.snapshot(0).visible);

    // Late PeerCapabilitiesExt 只刷新同代次能力，不得 reset 掉 frame 1 水位。
    state.set_peer_capabilities(capabilities("SCK", true));
    assert!(
        !state.snapshot(0).visible,
        "capability refresh must re-arm hold until a fresh presentation confirms"
    );

    // 不再有视频帧或 cursor metadata；effective_from=1 必须立即基于保留水位提交。
    assert!(
        state
            .on_presentation_update(presentation(
                1,
                1,
                CursorCaptureMode::Excluded,
                CursorPresentation::NativeLocal,
            ))
            .is_some()
    );
    let fallback = state.snapshot(0);
    assert!(
        fallback.visible,
        "late capabilities must not erase the presented frame watermark"
    );
    assert_eq!(fallback.shape_id, 0);
    assert!(fallback.rgba_pixels.is_empty());
}

#[test]
fn reconnect_hold_releases_on_confirmed_default_presentation_after_early_frame() {
    let mut state = MobileCursorPumpState::new_for_reconnect(
        SessionGeneration(2),
        Some(capabilities("DXGI", true)),
    );
    assert!(!state.snapshot(0).visible);

    // 视频帧先于控制消息到达，不能伪造 presentation epoch，也不能永久占住 hold。
    let _ = state.on_frame_presented(0, 1);
    assert!(!state.snapshot(0).visible);

    // 默认值相同的 Excluded + NativeLocal 一旦提交，也必须立即释放 reconnect hold。
    assert!(
        state
            .on_presentation_update(presentation(
                1,
                1,
                CursorCaptureMode::Excluded,
                CursorPresentation::NativeLocal,
            ))
            .is_some()
    );
    let fallback = state.snapshot(0);
    assert!(
        fallback.visible,
        "confirmed presentation epoch must release the hold without cursor metadata"
    );
    assert_eq!(fallback.shape_id, 0);
    assert!(fallback.rgba_pixels.is_empty());
}

#[test]
fn capability_change_reholds_instead_of_reusing_old_presentation_epoch() {
    let mut state =
        MobileCursorPumpState::new(SessionGeneration(1), Some(capabilities("DXGI", true)));
    assert!(
        state
            .on_presentation_update(presentation(
                1,
                0,
                CursorCaptureMode::Excluded,
                CursorPresentation::NativeLocal,
            ))
            .is_some()
    );
    assert!(state.snapshot(0).visible);

    state.set_peer_capabilities(capabilities("SCK", true));
    assert!(
        !state.snapshot(0).visible,
        "a backend change must clear the old confirmed epoch before releasing hold"
    );
}

#[test]
fn reconnect_reset_drops_previous_generation_shape_and_presentation() {
    let mut state =
        MobileCursorPumpState::new(SessionGeneration(1), Some(capabilities("DXGI", true)));
    assert!(
        state
            .on_presentation_update(presentation(
                4,
                0,
                CursorCaptureMode::Separate,
                CursorPresentation::LocalOverlay,
            ))
            .is_some()
    );
    assert!(
        state
            .on_cursor_state(modern_state(4, 1, true, Some(bitmap())))
            .is_some()
    );
    assert_eq!(state.snapshot(0).shape_id, 42);

    state.reset_for_connection(SessionGeneration(2), Some(capabilities("DXGI", true)));
    assert_eq!(state.generation(), SessionGeneration(2));
    let reset = state.snapshot(0);
    assert!(
        !reset.visible,
        "reconnect must hold the overlay until fresh authority"
    );
    assert_eq!(reset.shape_id, 0);
    assert_eq!((reset.width, reset.height), (0, 0));
    assert!(reset.rgba_pixels.is_empty());

    // 其他显示器的新状态不得提前释放当前显示器的重连保护。
    let mut other_presentation = presentation(
        5,
        0,
        CursorCaptureMode::Separate,
        CursorPresentation::LocalOverlay,
    );
    other_presentation.stream = CursorStreamScope::Display {
        display_id: 1,
        binding_generation: 0,
    };
    assert!(state.on_presentation_update(other_presentation).is_some());
    let mut other_state = modern_state(5, 1, true, Some(bitmap()));
    other_state.stream = CursorStreamScope::Display {
        display_id: 1,
        binding_generation: 0,
    };
    other_state.shape_id = 77;
    assert!(state.on_cursor_state(other_state).is_some());
    assert!(!state.snapshot(0).visible);
    assert!(state.snapshot(1).visible);

    // 新代次收到新形状后只渲染新状态，旧位图不会被位置增量唤醒。
    assert!(
        state
            .on_presentation_update(presentation(
                6,
                0,
                CursorCaptureMode::Separate,
                CursorPresentation::LocalOverlay,
            ))
            .is_some()
    );
    let mut replacement = bitmap();
    replacement.rgba_pixels = vec![255; 16];
    let mut replacement_state = modern_state(6, 1, true, Some(replacement));
    replacement_state.shape_id = 99;
    assert!(state.on_cursor_state(replacement_state).is_some());
    let current = state.snapshot(0);
    assert_eq!(current.shape_id, 99);
    assert_eq!(current.rgba_pixels, vec![255; 16]);
}
