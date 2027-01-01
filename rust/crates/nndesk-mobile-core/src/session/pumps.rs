//! 远控会话后台三平面数据泵（Plane 0 控制与剪贴板/光标、Plane 1 Opus 音频与 RTT 遥测、Plane 2 Annex-B 硬解视频流）
//! 及防抖门控 `RequestIdr` 自愈调度。
//!
//! @author kongweiguang

use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use nndesk_application::{
    ViewerCursorCoordinator,
    ports::transport::{PeerConnectionStats, PeerPathIdentity, PeerTransport},
};
use nndesk_domain::{CursorCaptureMode, CursorPresentation, SessionGeneration, TransportPathKind};
use nndesk_protocol::{
    ClipboardPayload, ControlMessage, CursorBitmap, CursorPresentationUpdate, CursorStateUpdate,
    CursorStreamScope, DatagramPacket, FEAT_CURSOR_PRESENTATION, IdrReason,
    PeerCapabilitiesExtInfo, SystemControlKind,
};
use tokio_util::sync::CancellationToken;

pub use crate::session::telemetry::{
    TelemetryExtFields, TelemetryMediaSample, build_telemetry_snapshot,
    build_telemetry_snapshot_with_ext, is_service_takeover_ack,
};
use crate::{
    media::android_codec::{
        BOOTSTRAP_IDR_RETRY_INITIAL, BOOTSTRAP_IDR_RETRY_MAX, WATCHDOG_TICK_INTERVAL,
    },
    session::{
        MobileRemoteSession,
        telemetry::{
            PathSyncOutcome, SharedTelemetryRttState, refresh_session_telemetry,
            refresh_session_telemetry_with_stats,
        },
    },
    types::MobileCursorSnapshot,
};

/// 两次自动 `RequestIdr` 之间的最小节流窗口，避免弱网抖动时连续风暴刷爆关键帧。
const IDR_REQUEST_THROTTLE: Duration = Duration::from_millis(350);

/// 单个连接代次内共享的光标协调状态。控制泵负责协议状态，视频泵只推进帧门限，
/// 因而旧代次取消后不会把待迁移队列或形状缓存带入重连后的新泵。
#[derive(Debug)]
pub struct MobileCursorPumpState {
    coordinator: ViewerCursorCoordinator,
    generation: SessionGeneration,
    peer_capabilities: Option<PeerCapabilitiesExtInfo>,
    cancellation: Option<CancellationToken>,
    hold_overlay: bool,
    authoritative_displays: BTreeSet<u16>,
}

impl MobileCursorPumpState {
    /// 创建指定代次的空光标状态，并立即应用握手时已经得到的对端能力。
    pub fn new(
        generation: SessionGeneration,
        peer_capabilities: Option<PeerCapabilitiesExtInfo>,
    ) -> Self {
        let mut state = Self {
            coordinator: ViewerCursorCoordinator::new(),
            generation,
            peer_capabilities: None,
            cancellation: None,
            hold_overlay: false,
            authoritative_displays: BTreeSet::new(),
        };
        state.reset_for_connection(generation, peer_capabilities);
        state.hold_overlay = false;
        state
    }

    /// 重连使用保守初始态：在新代次确认前保持隐藏，避免旧视频帧与新回退箭头短暂叠加。
    pub fn new_for_reconnect(
        generation: SessionGeneration,
        peer_capabilities: Option<PeerCapabilitiesExtInfo>,
    ) -> Self {
        let mut state = Self::new(generation, peer_capabilities);
        state.hold_overlay = true;
        state
    }

    /// 清空跨连接状态；新代次必须重新确认呈现、可见性与形状，旧位图不得复用。
    pub fn reset_for_connection(
        &mut self,
        generation: SessionGeneration,
        peer_capabilities: Option<PeerCapabilitiesExtInfo>,
    ) {
        self.generation = generation;
        self.peer_capabilities = peer_capabilities.clone();
        self.hold_overlay = true;
        self.authoritative_displays.clear();
        self.coordinator.reset_for_connection(generation.0);
        self.configure_peer(peer_capabilities.as_ref());
    }

    /// 同代次刷新对端能力；只作废旧 Authority，保留协调器内已呈现帧水位。
    pub fn set_peer_capabilities(&mut self, ext: PeerCapabilitiesExtInfo) {
        let ownership_changed = self.peer_capabilities.as_ref().is_none_or(|previous| {
            previous.supports(FEAT_CURSOR_PRESENTATION) != ext.supports(FEAT_CURSOR_PRESENTATION)
                || previous.capture_backend != ext.capture_backend
        });
        if ownership_changed {
            self.hold_overlay = true;
            self.authoritative_displays.clear();
        }
        self.peer_capabilities = Some(ext.clone());
        // Wave 5A 的同代次刷新会清理旧 Ownership/形状，但保留 last_presented_frame_seq。
        // 绝不能在这里 reset_for_connection，否则首帧后的 presentation 会永久变成未来待提升。
        self.configure_peer(Some(&ext));
    }

    /// 将能力位与后端标签交给共享协调器，由它判断同代次刷新并保留帧水位。
    fn configure_peer(&mut self, ext: Option<&PeerCapabilitiesExtInfo>) {
        let supports_presentation = ext.is_some_and(|info| info.supports(FEAT_CURSOR_PRESENTATION));
        self.coordinator.set_peer_capabilities(
            supports_presentation,
            ext.map(|info| info.capture_backend.as_str()),
        );
    }

    /// 接受现代呈现迁移；只有协调器真正提交的 presentation epoch 才能释放重连保护。
    pub fn on_presentation_update(&mut self, update: CursorPresentationUpdate) -> Option<u16> {
        let display_id = cursor_stream_display_id(&update.stream);
        let accepted = self.coordinator.on_presentation_changed(update, None);
        if accepted {
            self.mark_confirmed_presentation(display_id);
        }
        accepted.then_some(display_id)
    }

    /// 接受现代光标状态；形状 ID 与位图统一由协调器的 confirmed epoch 读取。
    pub fn on_cursor_state(&mut self, update: CursorStateUpdate) -> Option<u16> {
        let display_id = cursor_stream_display_id(&update.stream);
        if self.coordinator.on_cursor_state(update) {
            if self.coordinator.remote_visibility(display_id).is_some() {
                self.authoritative_displays.insert(display_id);
            }
            Some(display_id)
        } else {
            None
        }
    }

    /// 记录已实际呈现的帧，并由协调器在同一把锁内推进水位与到期迁移。
    pub fn on_frame_presented(&mut self, display_id: u16, presented_frame_seq: u64) -> bool {
        let changed = self
            .coordinator
            .on_frame_presented(display_id, presented_frame_seq);
        if changed {
            self.authoritative_displays.insert(display_id);
        }
        // 即使本次没有状态翻转，已提交的 modern epoch 也是独立的权威证据。
        self.mark_confirmed_presentation(display_id);
        changed
    }

    /// 以 Wave 4A 的确认识别替代语义 diff；默认 Excluded + NativeLocal 也能确认为权威。
    fn mark_confirmed_presentation(&mut self, display_id: u16) {
        if self
            .coordinator
            .confirmed_presentation_epoch(display_id)
            .is_some()
        {
            self.authoritative_displays.insert(display_id);
        }
    }

    /// 返回当前代次，供回调发送前拒绝迟到的旧泵状态。
    pub fn generation(&self) -> SessionGeneration {
        self.generation
    }

    /// 绑定当前泵的取消令牌，重连时拒绝已经失效的旧代次回调。
    fn bind_cancellation(&mut self, cancel: CancellationToken) {
        self.cancellation = Some(cancel);
    }

    /// 在快照锁内读取取消状态，避免跨 FFI 回调持锁或等待异步任务。
    fn is_cancelled(&self) -> bool {
        self.cancellation
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    }

    /// 将协调器状态归一化为既有 UniFFI 光标回调，embedded/hidden 统一映射为不可见。
    pub fn snapshot(&self, display_id: u16) -> MobileCursorSnapshot {
        let presentation_confirmed = self
            .coordinator
            .confirmed_presentation_epoch(display_id)
            .is_some();
        if self.hold_overlay
            && !presentation_confirmed
            && !self.authoritative_displays.contains(&display_id)
        {
            return MobileCursorSnapshot::hidden();
        }
        // modern 对端在首个 presentation epoch 前使用 Excluded 默认态；
        // 后端标签仍需传给共享协调器，用于检测同代次能力变化。
        let capture_mode = if !presentation_confirmed
            && self
                .peer_capabilities
                .as_ref()
                .is_some_and(|info| info.supports(FEAT_CURSOR_PRESENTATION))
        {
            CursorCaptureMode::Excluded
        } else {
            self.coordinator.effective_capture_mode(display_id)
        };
        // 移动状态锁排除了并发写入，两次只读调用必然取自同一个 confirmed epoch。
        let shape_id = self.coordinator.confirmed_shape_id(display_id).unwrap_or(0);
        let shape = self.coordinator.current_shape(display_id);
        cursor_snapshot(
            capture_mode,
            self.coordinator.confirmed_presentation(display_id),
            self.coordinator.remote_visibility(display_id),
            shape_id,
            shape.as_deref(),
        )
    }
}

/// 将协议流 Scope 映射到移动端单视口使用的显示器槽位。
fn cursor_stream_display_id(stream: &CursorStreamScope) -> u16 {
    match stream {
        CursorStreamScope::Display { display_id, .. } => *display_id,
        CursorStreamScope::AppWindow { stream_slot, .. } => *stream_slot,
    }
}

/// 在既有 FFI 字段内表达单一 Ownership，嵌入和隐藏共用不可见快照而不新增字段。
fn cursor_snapshot(
    capture_mode: CursorCaptureMode,
    presentation: CursorPresentation,
    remote_visible: Option<bool>,
    shape_id: u64,
    shape: Option<&CursorBitmap>,
) -> MobileCursorSnapshot {
    // 视频内嵌与明确 Hidden 由呈现所有权抑制叠加；只有 Separate 的远端可见性才是权威隐藏信号。
    // Excluded + NativeLocal 表示使用本地指针，旧端或异常观察中的 visible=false 不得误藏回退箭头。
    let embedded_ownership = capture_mode == CursorCaptureMode::Embedded
        || presentation == CursorPresentation::EmbeddedVideo;
    let explicitly_hidden = presentation == CursorPresentation::Hidden
        || (capture_mode == CursorCaptureMode::Separate && remote_visible == Some(false));
    if embedded_ownership || explicitly_hidden {
        return MobileCursorSnapshot::hidden();
    }

    let visible = if capture_mode == CursorCaptureMode::Separate {
        remote_visible.unwrap_or(true)
    } else {
        true
    };
    let Some(shape) = shape else {
        return if visible {
            MobileCursorSnapshot::fallback()
        } else {
            MobileCursorSnapshot::hidden()
        };
    };
    MobileCursorSnapshot {
        shape_id: shape_id as i64,
        visible,
        width: i32::from(shape.width),
        height: i32::from(shape.height),
        hotspot_x: i32::from(shape.hotspot_x),
        hotspot_y: i32::from(shape.hotspot_y),
        rgba_pixels: shape.rgba_pixels.clone(),
    }
}

/// 启动指定会话代次的 Plane 0 / Plane 1 / Plane 2 并发接收与遥测心跳泵。
pub(crate) fn spawn_session_pumps(
    session: &Arc<MobileRemoteSession>,
    generation: SessionGeneration,
    cancel: CancellationToken,
) {
    let peer_capabilities = session
        .orchestrator
        .remote_capabilities_ext()
        .or_else(|| session.rpc_hub.remote_capabilities_ext());
    spawn_session_pumps_with_cursor_state(
        session,
        generation,
        cancel,
        MobileCursorPumpState::new(generation, peer_capabilities),
    );
}

/// 使用调用方显式创建的全新光标代次启动三平面泵，重连路径借此清空旧形状缓存。
pub(crate) fn spawn_session_pumps_with_cursor_state(
    session: &Arc<MobileRemoteSession>,
    generation: SessionGeneration,
    cancel: CancellationToken,
    cursor_state: MobileCursorPumpState,
) {
    let Some(transport) = session.orchestrator.active_transport() else {
        return;
    };
    // 在启动控制泵之前同步接管代次，避免新代次控制泵先于数据报泵收到消息并误读旧代次 RTT。
    let claimed = session
        .telemetry_rtt
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .claim_generation(generation);
    if !claimed {
        return;
    }
    let cursor_state = Arc::new(Mutex::new(cursor_state));
    cursor_state
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .bind_cancellation(cancel.clone());
    if let Some(display_id) = session.orchestrator.snapshot().active_display_id {
        emit_cursor_snapshot(session, &cursor_state, display_id);
    }
    let handle = session.runtime.tokio_rt.handle();

    let s_ctrl = Arc::clone(session);
    let t_ctrl = Arc::clone(&transport);
    let c_ctrl = cancel.child_token();
    let cursor_ctrl = Arc::clone(&cursor_state);
    handle.spawn(async move {
        run_control_pump(s_ctrl, t_ctrl, generation, c_ctrl, cursor_ctrl).await;
    });

    let s_dgram = Arc::clone(session);
    let t_dgram = Arc::clone(&transport);
    let c_dgram = cancel.child_token();
    handle.spawn(async move {
        run_datagram_and_ping_pump(s_dgram, t_dgram, generation, c_dgram).await;
    });

    let s_vid = Arc::clone(session);
    let t_vid = transport;
    let c_vid = cancel;
    handle.spawn(async move {
        run_video_pump(s_vid, t_vid, c_vid, generation, cursor_state).await;
    });
}

/// 只向当前代次的活动显示器推送光标，禁止旧泵或非活动屏幕覆盖手机上的光标状态。
fn emit_cursor_snapshot(
    session: &Arc<MobileRemoteSession>,
    cursor_state: &Arc<Mutex<MobileCursorPumpState>>,
    display_id: u16,
) {
    let core = session.orchestrator.snapshot();
    if core.active_display_id.unwrap_or(0) != display_id {
        return;
    }
    let snapshot = {
        let state = cursor_state.lock().unwrap_or_else(|p| p.into_inner());
        if state.generation() != core.generation || state.is_cancelled() {
            return;
        }
        state.snapshot(display_id)
    };
    session.listener.on_cursor_updated(snapshot);
}

/// 拓扑与能力更新共用活动显示器入口，避免各分支分别猜测显示器 ID。
fn emit_active_cursor_snapshot(
    session: &Arc<MobileRemoteSession>,
    cursor_state: &Arc<Mutex<MobileCursorPumpState>>,
) {
    let display_id = session
        .orchestrator
        .snapshot()
        .active_display_id
        .unwrap_or(0);
    emit_cursor_snapshot(session, cursor_state, display_id);
}

/// 按连接代次接收已路由的控制帧，重连后的新泵使用新传输状态。
async fn run_control_pump(
    session: Arc<MobileRemoteSession>,
    transport: Arc<dyn nndesk_application::ports::transport::PeerTransport>,
    generation: SessionGeneration,
    cancel: CancellationToken,
    cursor_state: Arc<Mutex<MobileCursorPumpState>>,
) {
    loop {
        let inbound = tokio::select! {
            _ = cancel.cancelled() => break,
            msg = crate::runtime::lightweight_pump::recv_routed_control(transport.as_ref()) => msg,
        };
        match inbound {
            Ok(Some(ControlMessage::SessionClosing { reason })) => {
                session.on_remote_session_closing(generation, reason).await;
                break;
            }
            Ok(Some(ControlMessage::SessionTakenOver {
                by_client_name,
                reason,
            })) => {
                session
                    .on_remote_session_taken_over(generation, by_client_name, reason)
                    .await;
                break;
            }
            Ok(Some(msg)) => {
                handle_inbound_control(&session, &transport, generation, msg, &cursor_state).await;
            }
            Ok(None) => {
                session
                    .on_transport_dropped(generation, "远端已关闭控制连接")
                    .await;
                break;
            }
            Err(err)
                if crate::runtime::lightweight_pool::is_skippable_unknown_control_error(&err) =>
            {
                tracing::warn!("远控会话控制流跳过高版本未知控制消息：{err}");
            }
            Err(err) => {
                session
                    .on_transport_dropped(generation, &format!("控制通道中断：{err}"))
                    .await;
                break;
            }
        }
    }
}

/// 传输层路由后继续更新会话能力缓存、回复和其他应用状态。
async fn handle_inbound_control(
    session: &Arc<MobileRemoteSession>,
    transport: &Arc<dyn nndesk_application::ports::transport::PeerTransport>,
    generation: SessionGeneration,
    msg: ControlMessage,
    cursor_state: &Arc<Mutex<MobileCursorPumpState>>,
) {
    match msg {
        ControlMessage::DisplayTopology(displays) => {
            // 严格遵守 adaptive_op_lock -> mirror 锁序，并串行化拓扑状态迁移与后续切屏/重挂派发。
            let op_guard = session.adaptive_op_lock.lock().await;
            let op_gen = session.current_adaptive_op_generation();
            let action = session.with_adaptive_armed(|state| state.on_topology(&displays));
            let _ = session.orchestrator.update_displays(generation, displays);
            if matches!(
                action,
                crate::session::adaptive::AdaptiveTopologyAction::SwitchTo(_)
            ) && session.is_adaptive_op_current(op_gen)
            {
                session.media_engine.notify_display_switching();
            }
            session.run_adaptive_topology_action(action, op_gen).await;
            drop(op_guard);
            session.emit_snapshot_changed();
            emit_active_cursor_snapshot(session, cursor_state);
        }
        ControlMessage::NegotiateStream(negotiated) => {
            let width = negotiated.width as i32;
            let height = negotiated.height as i32;
            let cursor_display_id = negotiated.display_id;
            let display_id = i32::from(cursor_display_id);
            session.media_engine.update_stream_params(
                negotiated.selected_codec,
                negotiated.width,
                negotiated.height,
            );
            let _ = session
                .orchestrator
                .update_negotiated(generation, negotiated);
            session
                .listener
                .on_video_size_changed(display_id, width, height);
            session.emit_snapshot_changed();
            emit_cursor_snapshot(session, cursor_state, cursor_display_id);
        }
        ControlMessage::HostInfo {
            host_os,
            host_name,
            capabilities,
        } => {
            let _ = session.orchestrator.update_remote_host_info(
                generation,
                host_os,
                Some(host_name),
                capabilities,
            );
            session.emit_snapshot_changed();
        }
        ControlMessage::CursorShape(_) => {
            // 移动端已移除旧版 CursorShape 兼容路径；光标状态与呈现统一由 CursorState / CursorPresentationChanged 驱动。
        }
        ControlMessage::CursorPresentationChanged(update) => {
            let display_id = cursor_state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .on_presentation_update(update);
            if let Some(display_id) = display_id {
                emit_cursor_snapshot(session, cursor_state, display_id);
            }
        }
        ControlMessage::CursorState(update) => {
            let display_id = cursor_state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .on_cursor_state(update);
            if let Some(display_id) = display_id {
                emit_cursor_snapshot(session, cursor_state, display_id);
            }
        }
        ControlMessage::ClipboardUpdate(ClipboardPayload::Text(text)) => {
            session.listener.on_remote_clipboard_text(text);
        }
        ControlMessage::InstalledAppsList { apps } => {
            session.rpc_hub.on_installed_apps(apps);
        }
        ControlMessage::AppsCatalogV2 { apps } => {
            session.rpc_hub.on_apps_catalog_v2(apps);
        }
        ControlMessage::PeerCapabilitiesExt {
            feature_bits,
            hw_encode,
            capture_backend,
        } => {
            let first_time = session.rpc_hub.remote_capabilities_ext().is_none();
            let ext = PeerCapabilitiesExtInfo {
                feature_bits,
                hw_encode,
                capture_backend,
            };
            cursor_state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .set_peer_capabilities(ext.clone());
            session.runtime.lightweight_pool.record_peer_tier(
                &session.target_endpoint(),
                crate::runtime::control_rpc::PeerProtocolTier::ConfirmedV3(ext.clone()),
            );
            session.rpc_hub.on_peer_capabilities_ext(ext.clone());
            let _ = session
                .orchestrator
                .update_remote_capabilities_ext(generation, ext);
            emit_active_cursor_snapshot(session, cursor_state);
            if first_time {
                let _ = session
                    .orchestrator
                    .send_peer_capabilities_ext(
                        crate::runtime::diagnostics::mobile_session_capabilities_ext(),
                    )
                    .await;
            }
            refresh_session_telemetry(session, transport, generation);
            session.emit_snapshot_changed();
        }
        ControlMessage::DiagProbeResponse {
            probe_id,
            client_send_us,
            host_env,
            downlink_payload,
        } => {
            session.rpc_hub.on_diag_probe_response(
                probe_id,
                client_send_us,
                host_env,
                downlink_payload.len(),
            );
        }
        ControlMessage::MobileViewportFitAck {
            active,
            user_overridden,
            detail,
        } => {
            session.on_mobile_viewport_fit_ack(active, user_overridden, detail.clone());
            // 用户主动关闭自适应或一键还原全部窗口时，被控端返回 `active=false, user_overridden=false`，
            // 属于正常成功回执，不应伪装为失败告警弹红框。
            let fit_enabled = session
                .mirror
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .window_fit
                .enabled;
            let accepted = !user_overridden && (active || !fit_enabled);
            session.listener.on_system_control_ack(
                "MobileViewportFit".to_owned(),
                accepted,
                detail,
            );
            session.emit_snapshot_changed();
        }
        ControlMessage::SystemControlAck {
            action,
            accepted,
            detail,
        } => {
            if action == SystemControlKind::LaunchApp {
                session.rpc_hub.on_launch_app_ack(accepted, detail.clone());
            }
            let mute_transition = if action == SystemControlKind::MuteHostAudio {
                let transition = session.apply_host_audio_mute_ack(accepted, generation.0);
                if transition.changed {
                    session.emit_snapshot_changed();
                }
                transition.follow_up
            } else {
                None
            };
            if let Some(next) = mute_transition
                && let Err(err) = session
                    .send_host_audio_mute_follow_up(next, generation.0)
                    .await
            {
                tracing::warn!("发送合并后的被控端静音请求失败：{err}");
            }
            let mut adaptive_changed = false;
            if !accepted
                && matches!(
                    action,
                    SystemControlKind::VirtualDisplay
                        | SystemControlKind::AttachVirtualDisplay
                        | SystemControlKind::DetachVirtualDisplay
                )
            {
                let _op_guard = session.adaptive_op_lock.lock().await;
                adaptive_changed = match action {
                    SystemControlKind::VirtualDisplay | SystemControlKind::AttachVirtualDisplay => {
                        session.with_adaptive_armed(|state| state.on_attach_rejected())
                    }
                    SystemControlKind::DetachVirtualDisplay => {
                        session.with_adaptive_armed(|state| state.on_detach_rejected())
                    }
                    _ => false,
                };
            }
            if adaptive_changed {
                session.emit_snapshot_changed();
            }
            if is_service_takeover_ack(action, accepted, detail.as_deref()) {
                session.arm_service_takeover_deadline();
            }
            session
                .listener
                .on_system_control_ack(format!("{action:?}"), accepted, detail);
        }
        ControlMessage::Ping { seq, client_ts_us } => {
            let _ = transport
                .send_control(&ControlMessage::Pong {
                    seq,
                    client_ts_us,
                    host_rx_us: now_unix_micros(),
                })
                .await;
        }
        _ => {}
    }
}

/// Android 前台且传输层报告为 `DirectLan` 时使用 200ms 上行保活；此门控不检测物理 Wi-Fi 接口。
///
/// 200ms 节拍来自同一局域网的实测：空闲 Android 手机的 ICMP 丢包曾达 80%，持续上行后恢复为 0%。
/// 快节拍只用于 Android、Surface 已绑定且路径为 `DirectLan` 的组合，其余场景维持 1s，
/// 避免把实测结论外推到 Relay、DirectWan、蜂窝、iOS 或后台场景。
const FAST_TELEMETRY_PING_PERIOD: Duration = Duration::from_millis(200);
/// 所有不满足 Android 前台 `DirectLan` 门控条件的组合维持原版 1s 节拍。
const SLOW_TELEMETRY_PING_PERIOD: Duration = Duration::from_secs(1);
/// 遥测快照与 16 样本历史抖动维持独立的 1s 聚合，与上行保活节拍解耦。
const TELEMETRY_REFRESH_PERIOD: Duration = Duration::from_secs(1);

/// 仅 Android、Surface 已绑定且传输层报告 `DirectLan` 时启用实测的 200ms 保活。
fn telemetry_ping_period(
    is_android: bool,
    surface_attached: bool,
    path_kind: TransportPathKind,
) -> Duration {
    if is_android && surface_attached && path_kind == TransportPathKind::DirectLan {
        FAST_TELEMETRY_PING_PERIOD
    } else {
        SLOW_TELEMETRY_PING_PERIOD
    }
}

/// 已成功发送且尚未确认的遥测 Ping；回显时间戳原样用于关联本地单调时钟。
#[derive(Clone, Copy, Debug)]
struct PendingTelemetryPing {
    seq: u64,
    client_ts_us: u64,
    sent_at: Instant,
}

/// 有界发送/回包表：仅接受本人发出且未过期的完整 `(seq, timestamp)` 匹配回包。
#[derive(Default)]
struct TelemetryPingTracker {
    sent: VecDeque<PendingTelemetryPing>,
    latest_seq: u64,
}

impl TelemetryPingTracker {
    const MAX_PENDING: usize = 8;
    const MAX_PENDING_AGE: Duration = Duration::from_secs(10);

    fn next_seq(&mut self) -> u64 {
        self.latest_seq = self.latest_seq.wrapping_add(1);
        self.latest_seq
    }

    /// 仅在 datagram 发送成功后登记，保留发送时的 Unix 时间戳与单调时钟采样点。
    fn record_sent_at(&mut self, seq: u64, client_ts_us: u64, sent_at: Instant) {
        if self.sent.len() >= Self::MAX_PENDING {
            self.sent.pop_front();
        }
        self.sent.push_back(PendingTelemetryPing {
            seq,
            client_ts_us,
            sent_at,
        });
    }

    /// 先做低成本待确认候选检查，使未知/重复/错戳回包在查询传输路径前即被过滤。
    fn has_pending_candidate(&self, seq: u64, echoed_client_ts_us: u64) -> bool {
        self.sent
            .iter()
            .any(|item| item.seq == seq && item.client_ts_us == echoed_client_ts_us)
    }

    /// 使用当前单调时钟确认回显时间戳完全匹配的待确认 Ping。
    fn confirm(&mut self, seq: u64, echoed_client_ts_us: u64) -> Option<u32> {
        self.confirm_at(seq, echoed_client_ts_us, Instant::now())
    }

    /// 先淘汰超龄项，再按序号和原始客户端时间戳共同匹配，避免坏回包消耗合法记录。
    fn confirm_at(&mut self, seq: u64, echoed_client_ts_us: u64, now: Instant) -> Option<u32> {
        self.sent
            .retain(|item| now.saturating_duration_since(item.sent_at) <= Self::MAX_PENDING_AGE);
        let pos = self
            .sent
            .iter()
            .position(|item| item.seq == seq && item.client_ts_us == echoed_client_ts_us)?;
        let entry = self.sent.remove(pos)?;
        Some(rtt_from_elapsed(
            now.saturating_duration_since(entry.sent_at),
        ))
    }

    fn clear(&mut self) {
        self.sent.clear();
    }
}

/// 以本地 `Instant` 计算回包 RTT，对系统时钟跳变免疫并饱和到 HUD 可表示范围。
fn rtt_from_elapsed(elapsed: Duration) -> u32 {
    elapsed.as_millis().min(u32::MAX as u128) as u32
}

/// 集中管理一个泵代次内的 Pong、HUD 去抖和基于完整 `PeerPathIdentity` 的路径切换状态。
struct TelemetrySamplingState {
    tracker: TelemetryPingTracker,
    hud_rtt: [u32; 3],
    hud_len: usize,
    hud_idx: usize,
    pending_history: Option<u32>,
    last_path: PeerPathIdentity,
}

impl TelemetrySamplingState {
    /// 以启动时无副作用读取的活跃路径身份建立全新本地采样窗口。
    fn new(path: PeerPathIdentity) -> Self {
        Self {
            tracker: TelemetryPingTracker::default(),
            hud_rtt: [0; 3],
            hud_len: 0,
            hud_idx: 0,
            pending_history: None,
            last_path: path,
        }
    }

    /// 每次均在锁内同步共享路径身份，消除控制泵观察 B 后切回 A 的 ABA 失配；
    /// 任一侧路径变化均清空本地窗口但保留递增序号水位，过期代次直接返回 `StaleGeneration`。
    fn sync_path(
        &mut self,
        path: PeerPathIdentity,
        shared: &Mutex<SharedTelemetryRttState>,
        generation: SessionGeneration,
    ) -> PathSyncOutcome {
        let shared_outcome = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .sync_path(generation, path);
        if shared_outcome == PathSyncOutcome::StaleGeneration {
            return PathSyncOutcome::StaleGeneration;
        }
        if path != self.last_path || shared_outcome == PathSyncOutcome::Changed {
            self.tracker.clear();
            self.hud_len = 0;
            self.hud_idx = 0;
            self.pending_history = None;
            self.last_path = path;
            return PathSyncOutcome::Changed;
        }
        PathSyncOutcome::Unchanged
    }

    /// 发送 `await` 返回后单次同步路径身份与代次：
    /// 过期代次返回 `None`；路径变化（含跨切换 A→B→A）丢弃旧 Ping 返回 `Some(false)`。
    fn record_sent_for_current_path(
        &mut self,
        ping: PendingTelemetryPing,
        sent_path: PeerPathIdentity,
        current_path: PeerPathIdentity,
        shared: &Mutex<SharedTelemetryRttState>,
        generation: SessionGeneration,
    ) -> Option<bool> {
        let outcome = self.sync_path(current_path, shared, generation);
        if outcome == PathSyncOutcome::StaleGeneration {
            return None;
        }
        if outcome == PathSyncOutcome::Changed || sent_path != current_path {
            return Some(false);
        }
        self.tracker
            .record_sent_at(ping.seq, ping.client_ts_us, ping.sent_at);
        Some(true)
    }

    /// 确认有效 Pong，同锁校验代次写入 HUD 三样本中位数，并仅暂存最新原始 RTT 供 1Hz 写入。
    fn confirm_pong(
        &mut self,
        seq: u64,
        echoed_client_ts_us: u64,
        shared: &Mutex<SharedTelemetryRttState>,
        generation: SessionGeneration,
    ) -> Option<u32> {
        let rtt_ms = self.tracker.confirm(seq, echoed_client_ts_us)?;
        self.hud_rtt[self.hud_idx] = rtt_ms;
        self.hud_idx = (self.hud_idx + 1) % self.hud_rtt.len();
        self.hud_len = (self.hud_len + 1).min(self.hud_rtt.len());
        let median_ms = median_rtt_ms(&self.hud_rtt[..self.hud_len], rtt_ms);
        let updated = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_latest_rtt(generation, self.last_path, median_ms);
        if !updated {
            return None;
        }
        self.pending_history = Some(rtt_ms);
        Some(rtt_ms)
    }

    /// 每个 1s tick 最多同锁校验代次并提交一个期间收到的最新 Pong 样本。
    fn flush_pending_history(
        &mut self,
        shared: &Mutex<SharedTelemetryRttState>,
        generation: SessionGeneration,
    ) -> bool {
        let Some(rtt_ms) = self.pending_history.take() else {
            return false;
        };
        shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .record_history_sample(generation, self.last_path, rtt_ms)
    }
}

/// 计算 ping 到期后的下一截止时间；快慢切换时只等待剩余间隔，不追补过期 tick。
fn telemetry_ping_schedule(
    now: tokio::time::Instant,
    last_ping_sent_at: Option<tokio::time::Instant>,
    period: Duration,
) -> (bool, tokio::time::Instant) {
    if let Some(previous) = last_ping_sent_at
        && now.saturating_duration_since(previous) < period
    {
        return (false, previous + period);
    }
    (true, now + period)
}

/// 数据报与遥测保活泵入口：将会话依赖收口为轻量子参数，便于直接驱动真实循环做并发与统计计数回归。
async fn run_datagram_and_ping_pump(
    session: Arc<MobileRemoteSession>,
    transport: Arc<dyn PeerTransport>,
    generation: SessionGeneration,
    cancel: CancellationToken,
) {
    let is_android = session.runtime.client_os.eq_ignore_ascii_case("android");
    let media_engine = Arc::clone(&session.media_engine);
    let audio = session.media_engine.audio();
    let session_for_refresh = Arc::clone(&session);
    run_datagram_and_ping_pump_core(
        transport,
        generation,
        cancel,
        is_android,
        || media_engine.is_surface_attached(),
        audio,
        &session.telemetry_rtt,
        &session.latest_encode_us,
        move |path, stats| {
            refresh_session_telemetry_with_stats(&session_for_refresh, generation, path, stats);
        },
    )
    .await;
}

/// 用单一动态截止时间发送遥测 Ping；循环内绝不克隆会话快照，也绝不在非 1Hz 分支调用 `stats()`。
#[allow(clippy::too_many_arguments)]
async fn run_datagram_and_ping_pump_core(
    transport: Arc<dyn PeerTransport>,
    generation: SessionGeneration,
    cancel: CancellationToken,
    is_android: bool,
    is_surface_attached: impl Fn() -> bool,
    audio: &crate::media::audio_engine::MobileAudioEngine,
    telemetry_rtt: &Mutex<SharedTelemetryRttState>,
    latest_encode_us: &std::sync::atomic::AtomicU32,
    mut on_refresh: impl FnMut(PeerPathIdentity, PeerConnectionStats),
) {
    if cancel.is_cancelled() {
        return;
    }
    let claimed = telemetry_rtt
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .claim_generation(generation);
    if !claimed {
        return;
    }
    let initial_path = transport.active_path_identity();
    if telemetry_rtt
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .sync_path(generation, initial_path)
        == PathSyncOutcome::StaleGeneration
    {
        return;
    }
    let mut sampling = TelemetrySamplingState::new(initial_path);
    let mut next_ping_at = tokio::time::Instant::now();
    let mut last_ping_sent_at: Option<tokio::time::Instant> = None;
    let mut refresh_ticker = tokio::time::interval(TELEMETRY_REFRESH_PERIOD);
    refresh_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if cancel.is_cancelled() {
            break;
        }
        while let Some(mic_pkt) = audio.pop_outbound_mic_datagram() {
            let _ = transport.send_datagram(&mic_pkt).await;
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = audio.mic_outbound_notify().notified() => {
                while let Some(mic_pkt) = audio.pop_outbound_mic_datagram() {
                    let _ = transport.send_datagram(&mic_pkt).await;
                }
            }
            _ = refresh_ticker.tick() => {
                if cancel.is_cancelled() {
                    break;
                }
                let path = transport.active_path_identity();
                if sampling.sync_path(path, telemetry_rtt, generation)
                    == PathSyncOutcome::StaleGeneration
                {
                    break;
                }
                sampling.flush_pending_history(telemetry_rtt, generation);
                let stats = transport.stats();
                // 复核 stats() 采样期间路径是否变化，防止将旧路径共享 RTT 与新路径 stats 拼成混合快照。
                let after_path = transport.active_path_identity();
                if after_path != path {
                    if sampling.sync_path(after_path, telemetry_rtt, generation)
                        == PathSyncOutcome::StaleGeneration
                    {
                        break;
                    }
                    continue;
                }
                on_refresh(after_path, stats);
            }
            _ = tokio::time::sleep_until(next_ping_at) => {
                if cancel.is_cancelled() {
                    break;
                }
                let path = transport.active_path_identity();
                if sampling.sync_path(path, telemetry_rtt, generation)
                    == PathSyncOutcome::StaleGeneration
                {
                    break;
                }
                let period = telemetry_ping_period(
                    is_android,
                    is_surface_attached(),
                    path.path_kind,
                );
                let now = tokio::time::Instant::now();
                let (should_send, mut next_deadline) =
                    telemetry_ping_schedule(now, last_ping_sent_at, period);
                if !should_send {
                    next_ping_at = next_deadline;
                    continue;
                }
                let sent_at = Instant::now();
                let ts = now_unix_micros();
                let seq = sampling.tracker.next_seq();
                let pending_ping = PendingTelemetryPing {
                    seq,
                    client_ts_us: ts,
                    sent_at,
                };
                let sent = transport
                    .send_datagram(&DatagramPacket::TelemetryPing {
                        seq: pending_ping.seq,
                        client_ts_us: pending_ping.client_ts_us,
                    })
                    .await
                    .is_ok();
                if cancel.is_cancelled() {
                    break;
                }
                if sent {
                    let completion_path = transport.active_path_identity();
                    match sampling.record_sent_for_current_path(
                        pending_ping,
                        path,
                        completion_path,
                        telemetry_rtt,
                        generation,
                    ) {
                        None => break,
                        Some(false) if completion_path != path => {
                            next_deadline = now
                                + telemetry_ping_period(
                                    is_android,
                                    is_surface_attached(),
                                    completion_path.path_kind,
                                );
                        }
                        Some(_) => {}
                    }
                }
                last_ping_sent_at = Some(now);
                next_ping_at = next_deadline;
            }
            dgram = transport.recv_datagram() => {
                match dgram {
                    Ok(Some(DatagramPacket::OpusAudio { seq, channels, frame_ms, payload, .. })) => {
                        audio.enqueue_opus_packet(seq, channels, frame_ms, &payload);
                    }
                    Ok(Some(DatagramPacket::TelemetryPong { seq, client_ts_us, host_encode_us, .. })) => {
                        if cancel.is_cancelled() {
                            break;
                        }
                        // 先做低成本待确认匹配过滤，杜绝未知/重复/错戳回包触发任何路径或统计查询。
                        if !sampling.tracker.has_pending_candidate(seq, client_ts_us) {
                            continue;
                        }
                        let path = transport.active_path_identity();
                        if sampling.sync_path(path, telemetry_rtt, generation)
                            == PathSyncOutcome::StaleGeneration
                        {
                            break;
                        }
                        let Some(_) = sampling.confirm_pong(
                            seq,
                            client_ts_us,
                            telemetry_rtt,
                            generation,
                        ) else {
                            continue;
                        };
                        if host_encode_us > 0 {
                            latest_encode_us.store(host_encode_us, Ordering::Relaxed);
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }
}

/// 判断给定 `IdrReason` 是否属于必须豁免 `IDR_REQUEST_THROTTLE` 立即下发的紧急恢复事件
///（如前后台切换重绑 `Surface` 的 `DecoderReset`、切换显示器的 `DisplaySwitch` 与手动刷新）。
pub fn should_bypass_idr_throttle(reason: IdrReason) -> bool {
    matches!(
        reason,
        IdrReason::DecoderReset | IdrReason::DisplaySwitch | IdrReason::ManualRefresh
    )
}

/// 统一执行带紧急豁免与未发送回填保护的 `RequestIdr` 门控判决（纯函数可测核心）。
pub fn try_acquire_idr_dispatch(
    reason: IdrReason,
    last_sent_at: &mut Option<Instant>,
    now: Instant,
) -> bool {
    if should_bypass_idr_throttle(reason)
        || last_sent_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= IDR_REQUEST_THROTTLE)
    {
        *last_sent_at = Some(now);
        true
    } else {
        false
    }
}

/// 帧到达触发的 IDR 不得把 `DecoderReset` 当作每次都免节流的紧急事件；
/// attach/显示切换仍走上面的紧急入口，重复 bootstrap 失败只能通过此调度器限频。
pub fn try_acquire_frame_idr_dispatch(
    reason: IdrReason,
    last_sent_at: &mut Option<Instant>,
    now: Instant,
) -> bool {
    if reason != IdrReason::DecoderReset {
        return try_acquire_idr_dispatch(reason, last_sent_at, now);
    }
    if last_sent_at.is_none_or(|prev| now.saturating_duration_since(prev) >= IDR_REQUEST_THROTTLE) {
        *last_sent_at = Some(now);
        true
    } else {
        false
    }
}

async fn run_video_pump(
    session: Arc<MobileRemoteSession>,
    transport: Arc<dyn nndesk_application::ports::transport::PeerTransport>,
    cancel: CancellationToken,
    generation: SessionGeneration,
    cursor_state: Arc<Mutex<MobileCursorPumpState>>,
) {
    let mut last_idr_req_at: Option<Instant> = None;
    let mut fps_window_start = Instant::now();
    let mut frames_in_window = 0u32;
    let mut bytes_in_window = 0u64;
    let mut rendered_frame_rx = session.media_engine.subscribe_rendered_frames();
    let mut watchdog_ticker = tokio::time::interval(WATCHDOG_TICK_INTERVAL);
    watchdog_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_watchdog_surface_gen = session.media_engine.sink_generation();
    let mut bootstrap_idr_backoff = BOOTSTRAP_IDR_RETRY_INITIAL;
    let mut next_bootstrap_idr_at: Option<Instant> = None;

    loop {
        let next_frame = tokio::select! {
            _ = cancel.cancelled() => break,
            _ = watchdog_ticker.tick() => {
                let now = Instant::now();
                let sink_gen = session.media_engine.sink_generation();
                if sink_gen != last_watchdog_surface_gen {
                    last_watchdog_surface_gen = sink_gen;
                    bootstrap_idr_backoff = BOOTSTRAP_IDR_RETRY_INITIAL;
                    next_bootstrap_idr_at = None;
                }
                if let Some((action, display_id)) = session.due_video_recovery_retry(now) {
                    if let Err(err) = session.apply_video_recovery_action(action, display_id).await {
                        tracing::warn!("视频降级重试失败，等待下一次有界退避：{err}");
                    }
                    // 同一 tick 不再叠加 ladder 动作，避免一次失败触发两次 Profile 更新。
                    continue;
                }
                let outcome = session.media_engine.tick_video_watchdog(generation, now);
                if let Some((w, h)) = outcome.format_changed_size {
                    let display_id = session
                        .orchestrator
                        .snapshot()
                        .active_display_id
                        .unwrap_or(0);
                    session.listener.on_video_size_changed(
                        i32::from(display_id),
                        w as i32,
                        h as i32,
                    );
                    session.emit_snapshot_changed();
                }
                let mut dispatched_idr = false;
                if let Some(action) = outcome.recovery_action {
                    let display_id = session
                        .orchestrator
                        .snapshot()
                        .active_display_id
                        .unwrap_or(0);
                    if let Err(err) = session
                        .apply_video_recovery_action(action, display_id)
                        .await
                    {
                        tracing::warn!("应用视频解码恢复动作失败：{err}");
                    }
                    dispatched_idr = true;
                }
                if let Some(reason) = outcome.need_idr {
                    if try_acquire_idr_dispatch(reason, &mut last_idr_req_at, now) {
                        let active_id = session
                            .orchestrator
                            .snapshot()
                            .active_display_id
                            .unwrap_or(0);
                        if session
                            .orchestrator
                            .request_idr_for_display(active_id, reason)
                            .await
                            .is_err()
                        {
                            session.media_engine.restore_pending_idr(reason);
                        }
                    } else {
                        session.media_engine.restore_pending_idr(reason);
                    }
                    dispatched_idr = true;
                }
                if outcome.telemetry_changed {
                    session.emit_snapshot_changed();
                }
                if dispatched_idr {
                    next_bootstrap_idr_at = Some(now + bootstrap_idr_backoff);
                } else if session.media_engine.is_surface_attached_without_render() {
                    if let Some(reason) = session.media_engine.peek_pending_idr() {
                        let due = next_bootstrap_idr_at.is_none_or(|t| now >= t);
                        if due {
                            let active_id = session
                                .orchestrator
                                .snapshot()
                                .active_display_id
                                .unwrap_or(0);
                            if session
                                .orchestrator
                                .request_idr_for_display(active_id, reason)
                                .await
                                .is_ok()
                            {
                                bootstrap_idr_backoff =
                                    (bootstrap_idr_backoff * 2).min(BOOTSTRAP_IDR_RETRY_MAX);
                                next_bootstrap_idr_at = Some(now + bootstrap_idr_backoff);
                            } else {
                                session.media_engine.restore_pending_idr(reason);
                                next_bootstrap_idr_at = Some(now + BOOTSTRAP_IDR_RETRY_INITIAL);
                            }
                        }
                    } else {
                        next_bootstrap_idr_at = None;
                    }
                } else {
                    bootstrap_idr_backoff = BOOTSTRAP_IDR_RETRY_INITIAL;
                    next_bootstrap_idr_at = None;
                }
                continue;
            }
            _ = session.media_engine.idr_notify().notified() => {
                if let Some(urgent_reason) = session.media_engine.take_pending_idr() {
                    if try_acquire_idr_dispatch(urgent_reason, &mut last_idr_req_at, Instant::now())
                    {
                        let active_id = session.orchestrator.snapshot().active_display_id.unwrap_or(0);
                        if session
                            .orchestrator
                            .request_idr_for_display(active_id, urgent_reason)
                            .await
                            .is_err()
                        {
                            session.media_engine.restore_pending_idr(urgent_reason);
                        }
                    } else {
                        session.media_engine.restore_pending_idr(urgent_reason);
                    }
                }
                continue;
            }
            rendered = rendered_frame_rx.recv() => {
                match rendered {
                    Ok(identity) => {
                        let surface_is_current = identity.surface_generation.is_none_or(|surface| {
                            session.media_engine.sink_generation() == surface
                        });
                        if identity.generation == generation.0
                            && surface_is_current
                            && session.orchestrator.snapshot().generation == generation
                        {
                            let presentation_changed = cursor_state
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .on_frame_presented(identity.display_id, identity.frame_seq);
                            if presentation_changed {
                                emit_cursor_snapshot(&session, &cursor_state, identity.display_id);
                            }
                            if session.media_engine.take_presentation_state_dirty() {
                                session.emit_snapshot_changed();
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
                continue;
            }
            frame = transport.recv_video_frame() => frame,
        };
        let frame = match next_frame {
            Ok(Some(f)) => f,
            Ok(None) | Err(_) => break,
        };
        let header = frame.header;
        let payload = frame.payload;

        if header.encode_time_us > 0 {
            session
                .latest_encode_us
                .store(header.encode_time_us, Ordering::Relaxed);
        }

        let outcome = session
            .media_engine
            .push_video_frame_for_generation(&header, &payload, generation);
        session
            .latest_decode_us
            .store(outcome.decode_time_us, Ordering::Relaxed);

        // 配置/启动失败可能在有输入帧时就已确定需要降级，不能等 250ms 看门狗才处理；
        // 与看门狗共用同一恢复入口，保证 UpdateProfile + DecoderReset 原子衔接。
        if let Some(action) = outcome.recovery_action {
            if let Err(err) = session
                .apply_video_recovery_action(action, header.display_id)
                .await
            {
                tracing::warn!("应用视频帧解码恢复动作失败：{err}");
            }
            session.emit_snapshot_changed();
        }

        if let Some((w, h)) = outcome.format_changed_size {
            session.listener.on_video_size_changed(
                i32::from(header.display_id),
                w as i32,
                h as i32,
            );
        }

        let candidate_idr = outcome
            .need_idr
            .or_else(|| session.media_engine.take_pending_idr());
        if let Some(reason) = candidate_idr {
            if try_acquire_frame_idr_dispatch(reason, &mut last_idr_req_at, Instant::now()) {
                if session
                    .orchestrator
                    .request_idr_for_display(header.display_id, reason)
                    .await
                    .is_err()
                {
                    session.media_engine.restore_pending_idr(reason);
                }
            } else {
                session.media_engine.restore_pending_idr(reason);
            }
        }

        frames_in_window += 1;
        bytes_in_window += payload.len() as u64;
        let elapsed = fps_window_start.elapsed();
        if elapsed >= Duration::from_millis(950) {
            let secs = elapsed.as_secs_f32().max(0.001);
            let fps = frames_in_window as f32 / secs;
            let kbps = ((bytes_in_window as f32 * 8.0) / 1000.0 / secs) as u32;
            session
                .latest_fps_x10
                .store((fps * 10.0) as u32, Ordering::Relaxed);
            session.latest_bitrate_kbps.store(kbps, Ordering::Relaxed);
            frames_in_window = 0;
            bytes_in_window = 0;
            fps_window_start = Instant::now();
            // 仅更新原子遥测指标，由 `run_datagram_and_ping_pump` 的单一 1s 节拍统一聚合推送快照，
            // 消除 0.95s 与 1.0s 双定时器交错导致的重复 UniFFI 快照与 SwiftUI 冗余重绘。
        }
    }
}

fn now_unix_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// 返回最近 RTT 样本的中位数；样本不足时取单值或均值。
fn median_rtt_ms(samples: &[u32], fallback: u32) -> u32 {
    match samples {
        [] => fallback,
        [only] => *only,
        [a, b] => u32::midpoint(*a, *b),
        _ => {
            let mut sorted = [samples[0], samples[1], samples[2]];
            sorted.sort_unstable();
            sorted[1]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FAST_TELEMETRY_PING_PERIOD, PendingTelemetryPing, SLOW_TELEMETRY_PING_PERIOD,
        SharedTelemetryRttState, TelemetryPingTracker, TelemetrySamplingState, median_rtt_ms,
        rtt_from_elapsed, run_datagram_and_ping_pump_core, telemetry_ping_period,
        telemetry_ping_schedule,
    };
    use crate::{
        media::audio_engine::MobileAudioEngine,
        session::telemetry::{
            PathSyncOutcome, RTT_HISTORY_CAPACITY, sample_consistent_stats_for_refresh,
        },
    };
    use nndesk_application::{
        AppError, BulkChannelKind, ControlMessage,
        ports::transport::{
            BulkStream, IncomingVideoFrame, PeerConnectionStats, PeerPathIdentity, PeerTransport,
        },
    };
    use nndesk_domain::{
        EndpointIdentity, SessionGeneration, TransportPathKind, compute_rtt_stats,
    };
    use nndesk_protocol::{DatagramPacket, VideoFrameHeader};
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicU32, AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };
    use tokio::sync::{Notify, mpsc};
    use tokio_util::sync::CancellationToken;

    fn lan_path(epoch: u64, path_id: u64) -> PeerPathIdentity {
        PeerPathIdentity {
            epoch,
            path_id: Some(path_id),
            path_kind: TransportPathKind::DirectLan,
        }
    }

    fn relay_path(epoch: u64) -> PeerPathIdentity {
        PeerPathIdentity {
            epoch,
            path_id: None,
            path_kind: TransportPathKind::Relay,
        }
    }

    /// 可控异步传输替身：精确统计 `stats()` / `active_path_identity()` 调用次数，并支持挂起 Ping 发送与采样期切路径。
    struct MockTelemetryTransport {
        path: Mutex<PeerPathIdentity>,
        switch_path_on_stats: Mutex<Option<PeerPathIdentity>>,
        stats_calls: AtomicUsize,
        identity_calls: AtomicUsize,
        ping_tx: mpsc::UnboundedSender<(u64, u64)>,
        inbound_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<DatagramPacket>>,
        send_started: Arc<Notify>,
        send_release: Option<Arc<Notify>>,
    }

    #[async_trait::async_trait]
    impl PeerTransport for MockTelemetryTransport {
        fn remote_endpoint_id(&self) -> EndpointIdentity {
            EndpointIdentity::parse(
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            )
            .expect("valid test endpoint id")
        }

        fn stats(&self) -> PeerConnectionStats {
            self.stats_calls.fetch_add(1, Ordering::SeqCst);
            let mut path_guard = self.path.lock().unwrap();
            let path_kind = path_guard.path_kind;
            if let Some(next_path) = self.switch_path_on_stats.lock().unwrap().take() {
                *path_guard = next_path;
            }
            PeerConnectionStats {
                path_kind,
                ..PeerConnectionStats::default()
            }
        }

        fn active_path_identity(&self) -> PeerPathIdentity {
            self.identity_calls.fetch_add(1, Ordering::SeqCst);
            *self.path.lock().unwrap()
        }

        async fn send_control(&self, _message: &ControlMessage) -> Result<(), AppError> {
            Ok(())
        }

        async fn recv_control(&self) -> Result<Option<ControlMessage>, AppError> {
            Ok(None)
        }

        async fn send_datagram(&self, packet: &DatagramPacket) -> Result<(), AppError> {
            if let DatagramPacket::TelemetryPing { seq, client_ts_us } = *packet {
                let _ = self.ping_tx.send((seq, client_ts_us));
                self.send_started.notify_waiters();
                if let Some(release) = &self.send_release {
                    release.notified().await;
                }
            }
            Ok(())
        }

        async fn recv_datagram(&self) -> Result<Option<DatagramPacket>, AppError> {
            let mut rx = self.inbound_rx.lock().await;
            Ok(rx.recv().await)
        }

        async fn send_video_frame(
            &self,
            _header: &VideoFrameHeader,
            _payload: &[u8],
        ) -> Result<(), AppError> {
            Ok(())
        }

        async fn recv_video_frame(&self) -> Result<Option<IncomingVideoFrame>, AppError> {
            Ok(None)
        }

        async fn open_bulk_stream(
            &self,
            _kind: BulkChannelKind,
        ) -> Result<Box<dyn BulkStream>, AppError> {
            Err(AppError::Transport("unsupported".into()))
        }

        async fn accept_bulk_stream(
            &self,
        ) -> Result<Option<(BulkChannelKind, Box<dyn BulkStream>)>, AppError> {
            Ok(None)
        }

        async fn close(&self, _reason: &str, _deadline: Instant) -> Result<(), AppError> {
            Ok(())
        }
    }

    /// 单样本中位数应直接返回该样本。
    #[test]
    fn median_uses_single_value_when_one_sample() {
        assert_eq!(median_rtt_ms(&[7], 0), 7);
    }

    /// 两个样本的均值使用中点算法，避免极值加法溢出。
    #[test]
    fn median_averages_two_samples() {
        assert_eq!(median_rtt_ms(&[4, 8], 0), 6);
    }

    /// 三样本 HUD 中位数应忽略单次尖峰。
    #[test]
    fn median_ignores_single_spike() {
        assert_eq!(median_rtt_ms(&[3, 180, 4], 0), 4);
    }

    /// 最大值附近的两个 RTT 仍应得到正确中点。
    #[test]
    fn median_does_not_overflow_on_extreme_samples() {
        assert_eq!(median_rtt_ms(&[u32::MAX, u32::MAX - 1], 0), u32::MAX - 1);
    }

    /// 保活周期常量保持实测快节拍、兼容慢节拍和 16 条历史上限。
    #[test]
    fn keepalive_periods_match_measured_and_legacy() {
        assert_eq!(FAST_TELEMETRY_PING_PERIOD, Duration::from_millis(200));
        assert_eq!(SLOW_TELEMETRY_PING_PERIOD, Duration::from_secs(1));
        assert_eq!(RTT_HISTORY_CAPACITY, 16);
    }

    /// 快节拍严格限定在 Android 前台且传输层报告 DirectLan 的唯一组合。
    #[test]
    fn ping_period_covers_all_platform_surface_and_path_combinations() {
        let paths = [
            TransportPathKind::Connecting,
            TransportPathKind::DirectLan,
            TransportPathKind::DirectWan,
            TransportPathKind::Relay,
        ];
        for is_android in [false, true] {
            for surface_attached in [false, true] {
                for path_kind in paths {
                    let expected = if is_android
                        && surface_attached
                        && path_kind == TransportPathKind::DirectLan
                    {
                        FAST_TELEMETRY_PING_PERIOD
                    } else {
                        SLOW_TELEMETRY_PING_PERIOD
                    };
                    assert_eq!(
                        telemetry_ping_period(is_android, surface_attached, path_kind),
                        expected,
                        "android={is_android}, attached={surface_attached}, path={path_kind:?}"
                    );
                }
            }
        }
    }

    /// RTT 毫秒换算在常规值准确，并在超大持续时间饱和到 u32 上限。
    #[test]
    fn rtt_elapsed_is_clamped() {
        assert_eq!(rtt_from_elapsed(Duration::from_millis(37)), 37);
        assert_eq!(rtt_from_elapsed(Duration::from_secs(u64::MAX)), u32::MAX);
    }

    /// Unix 微秒时间戳原样匹配，RTT 只由发送和确认的单调时钟差计算。
    #[test]
    fn tracker_matches_real_unix_timestamp_and_measures_rtt() {
        let mut tracker = TelemetryPingTracker::default();
        let sent_at = Instant::now();
        let seq = tracker.next_seq();
        let client_ts_us = 1_797_897_600_000_000;
        tracker.record_sent_at(seq, client_ts_us, sent_at);

        assert_eq!(
            tracker.confirm_at(seq, client_ts_us, sent_at + Duration::from_millis(37)),
            Some(37)
        );
    }

    /// 错误时间戳不得消耗同序号的合法待确认记录。
    #[test]
    fn tracker_rejects_wrong_timestamp_without_consuming_pending_ping() {
        let mut tracker = TelemetryPingTracker::default();
        let sent_at = Instant::now();
        let seq = tracker.next_seq();
        let client_ts_us = 1_797_897_600_000_000;
        tracker.record_sent_at(seq, client_ts_us, sent_at);

        assert!(tracker.confirm_at(seq, client_ts_us + 1, sent_at).is_none());
        assert_eq!(tracker.sent.len(), 1);
        assert_eq!(
            tracker.confirm_at(seq, client_ts_us, sent_at + Duration::from_millis(5)),
            Some(5)
        );
    }

    /// 未知、重复和超过显式十秒年龄上限的回包均被拒绝。
    #[test]
    fn tracker_rejects_unknown_duplicate_and_expired_pings() {
        let mut tracker = TelemetryPingTracker::default();
        let start = Instant::now();
        tracker.record_sent_at(1, 101, start);
        tracker.record_sent_at(2, 202, start + Duration::from_secs(2));

        assert!(
            tracker
                .confirm_at(99, 999, start + Duration::from_secs(3))
                .is_none()
        );
        assert!(
            tracker
                .confirm_at(
                    1,
                    101,
                    start + Duration::from_secs(10) + Duration::from_nanos(1)
                )
                .is_none()
        );
        let confirmed_at = start + Duration::from_secs(10) + Duration::from_nanos(1);
        assert_eq!(tracker.confirm_at(2, 202, confirmed_at), Some(8_000));
        assert!(tracker.confirm_at(2, 202, confirmed_at).is_none());
    }

    /// Pong 可以乱序确认各自完整匹配的 pending 项。
    #[test]
    fn tracker_confirms_out_of_order_pongs() {
        let mut tracker = TelemetryPingTracker::default();
        let start = Instant::now();
        tracker.record_sent_at(1, 101, start);
        tracker.record_sent_at(2, 202, start + Duration::from_millis(10));

        assert_eq!(
            tracker.confirm_at(2, 202, start + Duration::from_millis(50)),
            Some(40)
        );
        assert_eq!(
            tracker.confirm_at(1, 101, start + Duration::from_millis(60)),
            Some(60)
        );
    }

    /// pending 队列淘汰最旧记录，clear 保留递增序号并拒绝旧回包。
    #[test]
    fn tracker_bounds_pending_and_clear_preserves_sequence_watermark() {
        let mut tracker = TelemetryPingTracker::default();
        let start = Instant::now();
        for index in 0..10u64 {
            let seq = tracker.next_seq();
            tracker.record_sent_at(seq, 100 + seq, start + Duration::from_millis(index));
        }
        assert_eq!(tracker.sent.len(), TelemetryPingTracker::MAX_PENDING);
        assert!(
            tracker
                .confirm_at(1, 101, start + Duration::from_millis(20))
                .is_none()
        );
        assert_eq!(
            tracker.confirm_at(3, 103, start + Duration::from_millis(20)),
            Some(18)
        );

        tracker.clear();
        assert!(tracker.sent.is_empty());
        assert!(
            tracker
                .confirm_at(10, 110, start + Duration::from_millis(20))
                .is_none()
        );
        assert_eq!(tracker.next_seq(), 11);
    }

    /// 多个 Pong 只暂存同一刷新周期的最新 RTT，且无新 Pong 时历史不重复追加。
    #[test]
    fn history_flushes_only_latest_rtt_once_per_refresh() {
        let generation = SessionGeneration(1);
        let path = lan_path(0, 1);
        let shared = Mutex::new(SharedTelemetryRttState::new());
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(generation));
            assert_eq!(guard.sync_path(generation, path), PathSyncOutcome::Changed);
        }
        let mut sampling = TelemetrySamplingState::new(path);

        for (seq, ts) in [(1, 1_797_897_600_000_001), (2, 1_797_897_600_000_002)] {
            sampling.tracker.record_sent_at(seq, ts, Instant::now());
            assert!(
                sampling
                    .confirm_pong(seq, ts, &shared, generation)
                    .is_some()
            );
        }
        assert!(sampling.pending_history.is_some());
        assert!(sampling.flush_pending_history(&shared, generation));
        let hist = shared.lock().unwrap().history_vec(generation, path);
        assert_eq!(hist.len(), 1);
        assert!(!sampling.flush_pending_history(&shared, generation));
        assert_eq!(
            shared.lock().unwrap().history_vec(generation, path).len(),
            1
        );
        assert_eq!(
            shared.lock().unwrap().snapshot_rtt(generation, path).1,
            compute_rtt_stats(&hist).jitter_ms
        );
    }

    /// 连续 17 次 1Hz 有效采样只保留最新 16 条，并按共享队列计算 jitter。
    #[test]
    fn history_keeps_latest_sixteen_samples_and_matching_jitter() {
        let generation = SessionGeneration(2);
        let path = relay_path(0);
        let shared = Mutex::new(SharedTelemetryRttState::new());
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(generation));
            assert_eq!(guard.sync_path(generation, path), PathSyncOutcome::Changed);
        }
        let mut sampling = TelemetrySamplingState::new(path);

        for rtt_ms in 1..=17 {
            sampling.pending_history = Some(rtt_ms);
            assert!(sampling.flush_pending_history(&shared, generation));
        }
        let guard = shared.lock().unwrap();
        let hist = guard.history_vec(generation, path);
        assert_eq!(hist.len(), RTT_HISTORY_CAPACITY);
        assert_eq!(hist.first(), Some(&2));
        assert_eq!(hist.last(), Some(&17));
        assert_eq!(
            guard.snapshot_rtt(generation, path).1,
            compute_rtt_stats(&hist).jitter_ms
        );
    }

    /// T1：相同 DirectLan 类别下切换 `path_id` 或 `epoch` 均清零共享值并拒绝旧 Pong。
    #[test]
    fn same_kind_path_id_and_epoch_switch_clears_old_rtt_and_rejects_old_pong() {
        let generation = SessionGeneration(5);
        let p1 = lan_path(1, 10);
        let p2 = lan_path(1, 11);
        let p3 = lan_path(2, 11);
        let shared = Mutex::new(SharedTelemetryRttState::new());
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(generation));
            assert_eq!(guard.sync_path(generation, p1), PathSyncOutcome::Changed);
            assert!(guard.record_history_sample(generation, p1, 8));
            assert!(guard.record_history_sample(generation, p1, 14));
            assert!(guard.set_latest_rtt(generation, p1, 44));
        }
        let mut sampling = TelemetrySamplingState::new(p1);
        let old_seq = sampling.tracker.next_seq();
        sampling
            .tracker
            .record_sent_at(old_seq, 101, Instant::now());
        sampling.pending_history = Some(33);

        // 同为 DirectLan 但 path_id 从 10 变为 11。
        assert_eq!(
            sampling.sync_path(p2, &shared, generation),
            PathSyncOutcome::Changed
        );
        assert!(
            shared
                .lock()
                .unwrap()
                .history_vec(generation, p2)
                .is_empty()
        );
        assert_eq!(shared.lock().unwrap().snapshot_rtt(generation, p2), (0, 0));
        assert_eq!(shared.lock().unwrap().snapshot_rtt(generation, p1), (0, 0));
        assert!(sampling.tracker.sent.is_empty());
        assert_eq!(sampling.pending_history, None);
        assert!(
            sampling
                .confirm_pong(old_seq, 101, &shared, generation)
                .is_none()
        );

        // 同为 DirectLan 与 path_id 但 epoch 从 1 变为 2。
        let seq_epoch1 = sampling.tracker.next_seq();
        sampling
            .tracker
            .record_sent_at(seq_epoch1, 202, Instant::now());
        assert!(shared.lock().unwrap().set_latest_rtt(generation, p2, 19));
        assert_eq!(
            sampling.sync_path(p3, &shared, generation),
            PathSyncOutcome::Changed
        );
        assert_eq!(shared.lock().unwrap().snapshot_rtt(generation, p3), (0, 0));
        assert!(
            sampling
                .confirm_pong(seq_epoch1, 202, &shared, generation)
                .is_none()
        );

        let fresh_seq = sampling.tracker.next_seq();
        assert_eq!(fresh_seq, seq_epoch1 + 1);
        let ts = 1_797_897_600_000_099;
        sampling
            .tracker
            .record_sent_at(fresh_seq, ts, Instant::now());
        assert_eq!(
            sampling.sync_path(p3, &shared, generation),
            PathSyncOutcome::Unchanged
        );
        assert!(
            sampling
                .confirm_pong(fresh_seq, ts, &shared, generation)
                .is_some()
        );
    }

    /// T3：同锁代次与路径双重隔离杜绝旧泵覆写与跨代/跨路径串读。
    #[test]
    fn shared_rtt_state_rejects_stale_generation_after_reconnect_claim() {
        let g1 = SessionGeneration(1);
        let g2 = SessionGeneration(2);
        let p1 = lan_path(0, 1);
        let p2 = lan_path(0, 2);
        let shared = Mutex::new(SharedTelemetryRttState::new());
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(g1));
            assert_eq!(guard.sync_path(g1, p1), PathSyncOutcome::Changed);
            assert!(guard.set_latest_rtt(g1, p1, 35));
            assert!(guard.record_history_sample(g1, p1, 35));
            assert!(guard.record_history_sample(g1, p1, 55));

            // 跨路径读取必须返回零值与空历史。
            assert_eq!(guard.snapshot_rtt(g1, p2), (0, 0));
            assert!(guard.history_vec(g1, p2).is_empty());

            // 重连后 G2 接管并清零。
            assert!(guard.claim_generation(g2));
            assert_eq!(guard.sync_path(g2, p1), PathSyncOutcome::Changed);
            assert_eq!(guard.snapshot_rtt(g2, p1), (0, 0));
            assert!(guard.history_vec(g2, p1).is_empty());
            // 跨代读取 G1 也必须返回零值与空历史，防止控制泵/诊断串读。
            assert_eq!(guard.snapshot_rtt(g1, p1), (0, 0));
            assert!(guard.history_vec(g1, p1).is_empty());

            // G1 迟到恢复后全部写入/同步/清空/重新接管均必须被拒绝。
            assert!(!guard.claim_generation(g1));
            assert_eq!(guard.sync_path(g1, p1), PathSyncOutcome::StaleGeneration);
            assert!(!guard.set_latest_rtt(g1, p1, 999));
            assert!(!guard.record_history_sample(g1, p1, 999));
            assert!(!guard.clear_for_generation(g1));

            // G2 写入不受影响；同代次重复接管保持幂等且不清空已采样本。
            assert!(guard.set_latest_rtt(g2, p1, 4));
            assert!(guard.record_history_sample(g2, p1, 4));
            assert!(guard.claim_generation(g2));
            assert_eq!(guard.sync_path(g2, p1), PathSyncOutcome::Unchanged);
            assert_eq!(guard.snapshot_rtt(g2, p1), (4, 0));
            assert_eq!(guard.history_vec(g2, p1), vec![4]);
            assert_eq!(guard.snapshot_rtt(g1, p1), (0, 0));
            assert!(guard.history_vec(g1, p1).is_empty());
        }
    }

    /// 发送完成时遇到路径切换则丢弃旧 Ping；过期代次也不得同步或写入。
    #[test]
    fn ping_completion_after_path_or_generation_change_is_discarded() {
        let g1 = SessionGeneration(8);
        let g2 = SessionGeneration(9);
        let p1 = lan_path(0, 1);
        let p2 = lan_path(0, 2);
        let p3 = relay_path(1);
        let shared = Mutex::new(SharedTelemetryRttState::new());
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(g1));
            assert_eq!(guard.sync_path(g1, p1), PathSyncOutcome::Changed);
            assert!(guard.set_latest_rtt(g1, p1, 44));
            assert!(guard.record_history_sample(g1, p1, 3));
        }
        let mut sampling = TelemetrySamplingState::new(p1);
        let old_path_seq = sampling.tracker.next_seq();

        assert_eq!(
            sampling.record_sent_for_current_path(
                PendingTelemetryPing {
                    seq: old_path_seq,
                    client_ts_us: 1_797_897_600_000_004,
                    sent_at: Instant::now(),
                },
                p1,
                p2,
                &shared,
                g1,
            ),
            Some(false)
        );
        assert_eq!(sampling.last_path, p2);
        assert!(sampling.tracker.sent.is_empty());
        assert!(shared.lock().unwrap().history_vec(g1, p2).is_empty());
        assert_eq!(shared.lock().unwrap().snapshot_rtt(g1, p2), (0, 0));

        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(g2));
            assert_eq!(guard.sync_path(g2, p3), PathSyncOutcome::Changed);
            assert!(guard.set_latest_rtt(g2, p3, 60));
            assert!(guard.record_history_sample(g2, p3, 6));
        }
        assert_eq!(
            sampling.record_sent_for_current_path(
                PendingTelemetryPing {
                    seq: old_path_seq + 1,
                    client_ts_us: 1_797_897_600_000_006,
                    sent_at: Instant::now(),
                },
                p2,
                p3,
                &shared,
                g1,
            ),
            None
        );
        assert_eq!(shared.lock().unwrap().snapshot_rtt(g2, p3), (60, 0));
        assert_eq!(shared.lock().unwrap().history_vec(g2, p3), vec![6]);
    }

    /// T2：真实挂起 `send_datagram().await`，在挂起期间切换同类型路径身份后旧 Ping 不得进入新路径。
    #[tokio::test]
    async fn suspended_ping_send_across_same_kind_path_switch_is_discarded() {
        let (ping_tx, mut ping_rx) = mpsc::unbounded_channel();
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let send_started = Arc::new(Notify::new());
        let send_release = Arc::new(Notify::new());
        let transport = Arc::new(MockTelemetryTransport {
            path: Mutex::new(lan_path(0, 1)),
            switch_path_on_stats: Mutex::new(None),
            stats_calls: AtomicUsize::new(0),
            identity_calls: AtomicUsize::new(0),
            ping_tx,
            inbound_rx: tokio::sync::Mutex::new(inbound_rx),
            send_started: Arc::clone(&send_started),
            send_release: Some(Arc::clone(&send_release)),
        });
        let audio = MobileAudioEngine::new();
        let shared = Arc::new(Mutex::new(SharedTelemetryRttState::new()));
        let encode_us = Arc::new(AtomicU32::new(0));
        let cancel = CancellationToken::new();

        let task = {
            let transport = Arc::clone(&transport);
            let shared = Arc::clone(&shared);
            let encode_us = Arc::clone(&encode_us);
            let cancel = cancel.clone();
            tokio::spawn(async move {
                run_datagram_and_ping_pump_core(
                    transport,
                    SessionGeneration(3),
                    cancel,
                    true,
                    || true,
                    &audio,
                    &shared,
                    &encode_us,
                    |_, _| {},
                )
                .await;
            })
        };

        send_started.notified().await;
        let (seq, client_ts_us) = ping_rx.recv().await.expect("first ping emitted");
        // 发送挂起期间切换 DirectLan path_id: 1 -> 2。
        *transport.path.lock().unwrap() = lan_path(0, 2);
        send_release.notify_waiters();
        tokio::time::sleep(Duration::from_millis(40)).await;

        // 旧路径迟到 Pong 必须被拒绝且不写入新路径共享状态。
        let _ = inbound_tx.send(DatagramPacket::TelemetryPong {
            seq,
            client_ts_us,
            host_rx_us: client_ts_us,
            host_encode_us: 1234,
        });
        tokio::time::sleep(Duration::from_millis(40)).await;

        assert_eq!(
            shared
                .lock()
                .unwrap()
                .snapshot_rtt(SessionGeneration(3), lan_path(0, 2)),
            (0, 0)
        );
        assert!(
            shared
                .lock()
                .unwrap()
                .history_vec(SessionGeneration(3), lan_path(0, 2))
                .is_empty()
        );
        assert_eq!(encode_us.load(Ordering::Relaxed), 0);

        cancel.cancel();
        task.await.expect("pump task exited cleanly");
    }

    /// 控制泵独立刷新入口在路径变更前、采样中切路径与过期代次三种情况下都必须杜绝混合快照。
    #[test]
    fn control_refresh_guards_against_path_switch_before_and_during_stats() {
        let (ping_tx, _ping_rx) = mpsc::unbounded_channel();
        let (_inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let p1 = lan_path(0, 1);
        let p2 = lan_path(0, 2);
        let p3 = lan_path(0, 3);
        let transport = MockTelemetryTransport {
            path: Mutex::new(p1),
            switch_path_on_stats: Mutex::new(None),
            stats_calls: AtomicUsize::new(0),
            identity_calls: AtomicUsize::new(0),
            ping_tx,
            inbound_rx: tokio::sync::Mutex::new(inbound_rx),
            send_started: Arc::new(Notify::new()),
            send_release: None,
        };
        let g1 = SessionGeneration(1);
        let g2 = SessionGeneration(2);
        let shared = Mutex::new(SharedTelemetryRttState::new());

        // Case 1：路径 A→B 切换后控制泵触发刷新，应清空旧路径 RTT/历史并返回新路径快照。
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(g1));
            assert_eq!(guard.sync_path(g1, p1), PathSyncOutcome::Changed);
            assert!(guard.set_latest_rtt(g1, p1, 44));
            assert!(guard.record_history_sample(g1, p1, 44));
        }
        *transport.path.lock().unwrap() = p2;
        let sampled = sample_consistent_stats_for_refresh(&transport, &shared, g1);
        assert_eq!(sampled.map(|(p, _)| p), Some(p2));
        {
            let guard = shared.lock().unwrap();
            assert_eq!(guard.snapshot_rtt(g1, p2), (0, 0));
            assert_eq!(guard.snapshot_rtt(g1, p1), (0, 0));
            assert!(guard.history_vec(g1, p2).is_empty());
        }

        // Case 2：控制泵 `stats()` 期间路径 B→C 切换，应丢弃混合快照并清空共享状态。
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.set_latest_rtt(g1, p2, 18));
            assert!(guard.record_history_sample(g1, p2, 18));
        }
        *transport.switch_path_on_stats.lock().unwrap() = Some(p3);
        assert!(sample_consistent_stats_for_refresh(&transport, &shared, g1).is_none());
        {
            let guard = shared.lock().unwrap();
            assert_eq!(guard.snapshot_rtt(g1, p3), (0, 0));
            assert!(guard.history_vec(g1, p3).is_empty());
        }

        // Case 3：G2 接管后过期 G1 调用刷新，不得触发 `stats()` 也不得污染 G2 状态。
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(g2));
            assert_eq!(guard.sync_path(g2, p3), PathSyncOutcome::Changed);
            assert!(guard.set_latest_rtt(g2, p3, 9));
            assert!(guard.record_history_sample(g2, p3, 9));
        }
        let stats_before = transport.stats_calls.load(Ordering::SeqCst);
        assert!(sample_consistent_stats_for_refresh(&transport, &shared, g1).is_none());
        assert_eq!(transport.stats_calls.load(Ordering::SeqCst), stats_before);
        {
            let guard = shared.lock().unwrap();
            assert_eq!(guard.snapshot_rtt(g2, p3), (9, 0));
            assert_eq!(guard.history_vec(g2, p3), vec![9]);
        }
    }

    /// ABA 往返回归：控制泵观察到 B 并同步共享状态后路径恢复 A，数据报泵必须重同步并清空旧窗口。
    #[test]
    fn control_path_round_trip_resynchronizes_datagram_sampling() {
        let (ping_tx, _ping_rx) = mpsc::unbounded_channel();
        let (_inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let path_a = lan_path(0, 1);
        let path_b = lan_path(0, 2);
        let g1 = SessionGeneration(11);
        let transport = MockTelemetryTransport {
            path: Mutex::new(path_a),
            switch_path_on_stats: Mutex::new(None),
            stats_calls: AtomicUsize::new(0),
            identity_calls: AtomicUsize::new(0),
            ping_tx,
            inbound_rx: tokio::sync::Mutex::new(inbound_rx),
            send_started: Arc::new(Notify::new()),
            send_release: None,
        };
        let shared = Mutex::new(SharedTelemetryRttState::new());
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(g1));
            assert_eq!(guard.sync_path(g1, path_a), PathSyncOutcome::Changed);
            assert!(guard.set_latest_rtt(g1, path_a, 32));
            assert!(guard.record_history_sample(g1, path_a, 32));
        }
        let mut sampling = TelemetrySamplingState::new(path_a);
        let stale_seq = sampling.tracker.next_seq();
        sampling
            .tracker
            .record_sent_at(stale_seq, 1001, Instant::now());
        sampling.pending_history = Some(32);

        // 控制泵先观察到路径 B 并推进共享 `owner_path` 到 B。
        *transport.path.lock().unwrap() = path_b;
        assert_eq!(
            sample_consistent_stats_for_refresh(&transport, &shared, g1).map(|(p, _)| p),
            Some(path_b)
        );
        // 传输恢复路径 A，而数据报泵 `last_path` 仍缓存为 A。
        *transport.path.lock().unwrap() = path_a;
        assert_eq!(sampling.last_path, path_a);

        // 数据报泵同步 A 时必须感知共享侧曾切往 B，清空本地旧窗口并将共享侧重绑回 A。
        assert_eq!(
            sampling.sync_path(path_a, &shared, g1),
            PathSyncOutcome::Changed
        );
        assert!(sampling.tracker.sent.is_empty());
        assert_eq!(sampling.pending_history, None);
        assert!(
            sampling
                .confirm_pong(stale_seq, 1001, &shared, g1)
                .is_none()
        );

        // 新路径 A 的 Ping/Pong 与历史写入必须恢复正常。
        let fresh_seq = sampling.tracker.next_seq();
        let fresh_ts = 1_797_897_600_000_222;
        assert_eq!(
            sampling.record_sent_for_current_path(
                PendingTelemetryPing {
                    seq: fresh_seq,
                    client_ts_us: fresh_ts,
                    sent_at: Instant::now(),
                },
                path_a,
                path_a,
                &shared,
                g1,
            ),
            Some(true)
        );
        assert!(
            sampling
                .confirm_pong(fresh_seq, fresh_ts, &shared, g1)
                .is_some()
        );
        assert!(sampling.flush_pending_history(&shared, g1));
        assert_eq!(shared.lock().unwrap().history_vec(g1, path_a).len(), 1);
    }

    /// B1-R：当 `stats()` 执行期间活跃路径切换，刷新必须丢弃混合快照并清空旧路径共享 RTT 与历史。
    #[tokio::test]
    async fn refresh_discards_mixed_snapshot_when_path_changes_during_stats() {
        let (ping_tx, _ping_rx) = mpsc::unbounded_channel();
        let (_inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let transport = Arc::new(MockTelemetryTransport {
            path: Mutex::new(lan_path(0, 1)),
            switch_path_on_stats: Mutex::new(Some(lan_path(0, 2))),
            stats_calls: AtomicUsize::new(0),
            identity_calls: AtomicUsize::new(0),
            ping_tx,
            inbound_rx: tokio::sync::Mutex::new(inbound_rx),
            send_started: Arc::new(Notify::new()),
            send_release: None,
        });
        let audio = MobileAudioEngine::new();
        let generation = SessionGeneration(6);
        let shared = Arc::new(Mutex::new(SharedTelemetryRttState::new()));
        {
            let mut guard = shared.lock().unwrap();
            assert!(guard.claim_generation(generation));
            assert_eq!(
                guard.sync_path(generation, lan_path(0, 1)),
                PathSyncOutcome::Changed
            );
            assert!(guard.set_latest_rtt(generation, lan_path(0, 1), 42));
            assert!(guard.record_history_sample(generation, lan_path(0, 1), 42));
        }
        let encode_us = Arc::new(AtomicU32::new(0));
        let refreshes = Arc::new(AtomicUsize::new(0));
        let cancel = CancellationToken::new();

        let task = {
            let transport = Arc::clone(&transport);
            let shared = Arc::clone(&shared);
            let encode_us = Arc::clone(&encode_us);
            let refreshes = Arc::clone(&refreshes);
            let cancel = cancel.clone();
            tokio::spawn(async move {
                run_datagram_and_ping_pump_core(
                    transport,
                    generation,
                    cancel,
                    true,
                    || true,
                    &audio,
                    &shared,
                    &encode_us,
                    move |_, _| {
                        refreshes.fetch_add(1, Ordering::SeqCst);
                    },
                )
                .await;
            })
        };

        tokio::time::sleep(Duration::from_millis(60)).await;
        cancel.cancel();
        task.await.expect("pump task exited cleanly");

        assert_eq!(transport.stats_calls.load(Ordering::SeqCst), 1);
        assert_eq!(refreshes.load(Ordering::SeqCst), 0);
        assert_eq!(*transport.path.lock().unwrap(), lan_path(0, 2));
        assert_eq!(
            shared
                .lock()
                .unwrap()
                .snapshot_rtt(generation, lan_path(0, 2)),
            (0, 0)
        );
        assert!(
            shared
                .lock()
                .unwrap()
                .history_vec(generation, lan_path(0, 2))
                .is_empty()
        );
    }

    /// T4：驱动真实泵持续收发音频与正常/重复/错戳 Pong，验证 `stats()` 严格受限于 1Hz 且音频不推迟 Ping。
    #[tokio::test]
    async fn real_pump_limits_stats_to_refresh_cadence_and_audio_does_not_starve_ping() {
        let (ping_tx, mut ping_rx) = mpsc::unbounded_channel();
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let transport = Arc::new(MockTelemetryTransport {
            path: Mutex::new(lan_path(0, 7)),
            switch_path_on_stats: Mutex::new(None),
            stats_calls: AtomicUsize::new(0),
            identity_calls: AtomicUsize::new(0),
            ping_tx,
            inbound_rx: tokio::sync::Mutex::new(inbound_rx),
            send_started: Arc::new(Notify::new()),
            send_release: None,
        });
        let audio = Arc::new(MobileAudioEngine::new());
        let shared = Arc::new(Mutex::new(SharedTelemetryRttState::new()));
        let encode_us = Arc::new(AtomicU32::new(0));
        let refreshes = Arc::new(AtomicUsize::new(0));
        let cancel = CancellationToken::new();

        let task = {
            let transport = Arc::clone(&transport);
            let audio = Arc::clone(&audio);
            let shared = Arc::clone(&shared);
            let encode_us = Arc::clone(&encode_us);
            let refreshes = Arc::clone(&refreshes);
            let cancel = cancel.clone();
            tokio::spawn(async move {
                run_datagram_and_ping_pump_core(
                    transport,
                    SessionGeneration(4),
                    cancel,
                    true,
                    || true,
                    &audio,
                    &shared,
                    &encode_us,
                    move |_, _| {
                        refreshes.fetch_add(1, Ordering::SeqCst);
                    },
                )
                .await;
            })
        };

        let mut pings = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1250);
        let mut audio_seq = 1u32;
        while tokio::time::Instant::now() < deadline {
            while let Ok((seq, ts)) = ping_rx.try_recv() {
                pings += 1;
                // 先投递错戳与未知包，再投递真实回包与重复回包。
                let _ = inbound_tx.send(DatagramPacket::TelemetryPong {
                    seq,
                    client_ts_us: ts + 999,
                    host_rx_us: ts,
                    host_encode_us: 111,
                });
                let _ = inbound_tx.send(DatagramPacket::TelemetryPong {
                    seq: 9999,
                    client_ts_us: ts,
                    host_rx_us: ts,
                    host_encode_us: 222,
                });
                let _ = inbound_tx.send(DatagramPacket::TelemetryPong {
                    seq,
                    client_ts_us: ts,
                    host_rx_us: ts,
                    host_encode_us: 555,
                });
                let _ = inbound_tx.send(DatagramPacket::TelemetryPong {
                    seq,
                    client_ts_us: ts,
                    host_rx_us: ts,
                    host_encode_us: 666,
                });
            }
            let _ = inbound_tx.send(DatagramPacket::OpusAudio {
                seq: audio_seq,
                timestamp_us: u64::from(audio_seq) * 20_000,
                channels: 2,
                frame_ms: 20,
                payload: vec![1, 2, 3],
            });
            // 与下行音频并行持续触发麦克风上行通知，确认不会推迟保活也不触发 stats() 调用。
            audio.mic_outbound_notify().notify_one();
            audio_seq += 1;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // 额外投递一批未知/错戳回包，确认不会触发任何 active_path_identity() 查询。
        let identity_before_spam = transport.identity_calls.load(Ordering::SeqCst);
        for spam_seq in 50_000..50_020 {
            let _ = inbound_tx.send(DatagramPacket::TelemetryPong {
                seq: spam_seq,
                client_ts_us: 123,
                host_rx_us: 123,
                host_encode_us: 777,
            });
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let identity_after_spam = transport.identity_calls.load(Ordering::SeqCst);
        cancel.cancel();
        task.await.expect("pump task exited cleanly");

        assert!(
            pings >= 5,
            "1250ms 内 200ms 快档至少应发出 5 次 Ping，且不得被音频饥饿推迟，实际={pings}"
        );
        let stats_calls = transport.stats_calls.load(Ordering::SeqCst);
        assert_eq!(
            stats_calls,
            refreshes.load(Ordering::SeqCst),
            "stats() 只允许在 1Hz refresh_ticker 分支调用，且与刷新次数严格 1:1"
        );
        assert_eq!(
            stats_calls, 2,
            "1300ms 内 1Hz refresh_ticker 应精确触发 2 次（0s 与 1s），实际={stats_calls}"
        );
        assert!(
            identity_after_spam.saturating_sub(identity_before_spam) <= 2,
            "20 个未知 Pong 不得触发高频 active_path_identity() 查询，增量={}",
            identity_after_spam.saturating_sub(identity_before_spam)
        );
        assert_eq!(encode_us.load(Ordering::Relaxed), 555);
    }

    /// 快慢路径切换只安排下一次合法截止时间，长延迟后也只补发一个 Ping。
    #[test]
    fn ping_schedule_handles_fast_slow_switches_without_catch_up() {
        let start = tokio::time::Instant::now();
        let (first_send, first_deadline) =
            telemetry_ping_schedule(start, None, FAST_TELEMETRY_PING_PERIOD);
        assert!(first_send);
        assert_eq!(first_deadline, start + FAST_TELEMETRY_PING_PERIOD);

        let fast_ping_at = first_deadline;
        let (second_fast_send, second_fast_deadline) =
            telemetry_ping_schedule(fast_ping_at, Some(start), FAST_TELEMETRY_PING_PERIOD);
        assert!(second_fast_send);
        assert_eq!(
            second_fast_deadline,
            fast_ping_at + FAST_TELEMETRY_PING_PERIOD
        );

        let slow_switch_at = second_fast_deadline;
        let (slow_switch_send, slow_deadline) = telemetry_ping_schedule(
            slow_switch_at,
            Some(fast_ping_at),
            SLOW_TELEMETRY_PING_PERIOD,
        );
        assert!(!slow_switch_send);
        assert_eq!(slow_deadline, fast_ping_at + SLOW_TELEMETRY_PING_PERIOD);
        let (slow_send, next_slow_deadline) = telemetry_ping_schedule(
            slow_deadline,
            Some(fast_ping_at),
            SLOW_TELEMETRY_PING_PERIOD,
        );
        assert!(slow_send);
        assert_eq!(
            next_slow_deadline,
            slow_deadline + SLOW_TELEMETRY_PING_PERIOD
        );

        let delayed_now = slow_deadline + Duration::from_secs(8);
        let (single_delayed_send, delayed_deadline) =
            telemetry_ping_schedule(delayed_now, Some(slow_deadline), FAST_TELEMETRY_PING_PERIOD);
        assert!(single_delayed_send);
        assert_eq!(delayed_deadline, delayed_now + FAST_TELEMETRY_PING_PERIOD);

        let audio_arrival_at = delayed_now + Duration::from_millis(50);
        assert!(audio_arrival_at < delayed_deadline);
        assert_eq!(delayed_deadline, delayed_now + FAST_TELEMETRY_PING_PERIOD);
    }
}
