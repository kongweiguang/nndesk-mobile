//! 移动端 HID 键码查表、ASCII 可打印字符转 HID 组合键、自适应手机比例虚拟屏分辨率计算与会话控制动作实现。
//!
//! @author kongweiguang

use std::{collections::VecDeque, sync::Arc, time::Duration};

use nndesk_application::{
    AppError, ShutdownDeadline, ViewerConnectRequest, ViewerSessionOrchestrator,
};
use nndesk_domain::{AccessMode, DeviceOs, PrivacyScreenMode};
use nndesk_protocol::{
    ClipboardPayload, CodecCapabilities, ControlMessage, KeyState, NormalizedCoord,
    ReliableInputEvent, RemotePowerAction, hid::usage,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub use crate::session::hid_keymap::{
    ascii_char_to_hid_combo, build_hid_key_event, expand_key_combo_events, lookup_hid_usage_by_name,
};
use crate::{
    error::MobileError,
    media::SessionMediaEngine,
    runtime::{
        MobileCoreRuntime, control_rpc::ControlRpcHub, diagnostics::mobile_viewer_capabilities_ext,
        helpers::parse_device_uuid,
    },
    session::{
        MobileRemoteSession,
        adaptive::AdaptiveDisplayState,
        lifecycle::{
            NonBlockingInputCmd, SessionUiMirrorState, register_session_media_engine,
            spawn_input_pump,
        },
        pumps::spawn_session_pumps,
        viewport_fit::MobileWindowFitState,
    },
    types::{
        MobileConnectRequest, MobileDeviceOs, MobileInteractionMode, MobileMouseButton,
        MobilePowerAction, MobileQualityPreset, MobileSessionListener,
        fallback_auth_kind_after_pin_failure, resolve_auth_wire_credential,
    },
};

/// 按手机当前视口方向与长宽比计算最适配硬件编码器的虚拟显示器分辨率。
///
/// 设计原因与约束：
/// - 尊重传入方向：`phone_w < phone_h`（竖屏）时返回竖屏分辨率，不再一律翻成横屏；
/// - 长边限制在 `1280..=2560`、短边优先贴近手机实际短边（`720..=1440`），两边均 8 像素对齐；
/// - 在目标短边附近搜索 8 对齐候选，取长宽比误差最小者，保证远端画面铺满手机时不变形。
///
/// 取舍：长宽比限制在 `1.0..=3.0`，极端细长屏会被截断以免虚拟屏驱动拒绝。
pub fn compute_adaptive_mobile_virtual_resolution(phone_w: i32, phone_h: i32) -> (u32, u32) {
    let portrait = phone_w < phone_h;
    let raw_long = f64::from(phone_w.max(phone_h).max(1));
    let raw_short = f64::from(phone_w.min(phone_h).max(1));
    let aspect = (raw_long / raw_short).clamp(1.0, 3.0);
    let mut target_short = raw_short.clamp(720.0, 1440.0);
    if target_short * aspect > 2560.0 {
        target_short = 2560.0 / aspect;
    } else if target_short * aspect < 1280.0 {
        target_short = 1280.0 / aspect;
    }
    let center = ((target_short / 8.0).round() as i64).max(1);
    let mut best: Option<(u32, u32, f64)> = None;
    for units in (center - 8).max(1)..=(center + 8) {
        let short = (units * 8) as u32;
        let long = (((f64::from(short) * aspect) / 8.0).round() as u32) * 8;
        if !(1280..=2560).contains(&long) || short > long {
            continue;
        }
        let err = (f64::from(long) / f64::from(short) - aspect).abs();
        let distance = (f64::from(short) - target_short).abs();
        let better = best.is_none_or(|(_, best_short, best_err)| {
            err < best_err - 1e-9
                || ((err - best_err).abs() <= 1e-9
                    && distance < (f64::from(best_short) - target_short).abs())
        });
        if better {
            best = Some((long, short, err));
        }
    }
    let (long, short) = best.map(|(l, s, _)| (l, s)).unwrap_or((1920, 1080));
    if portrait {
        (short, long)
    } else {
        (long, short)
    }
}

impl MobileRemoteSession {
    /// 执行完整建链握手、注册媒体句柄并拉起三平面并发泵。
    pub(crate) async fn connect_new(
        runtime: Arc<MobileCoreRuntime>,
        req: MobileConnectRequest,
        listener: Arc<dyn MobileSessionListener>,
    ) -> Result<Arc<Self>, MobileError> {
        let target = runtime
            .resolve_peer_address(
                &req.ticket_or_endpoint,
                &req.direct_addrs,
                req.relay_url.as_deref(),
            )
            .await?;
        let device_id = req
            .device_id
            .as_deref()
            .and_then(|raw| parse_device_uuid(raw).ok());
        // 设计关键：客户端「默认操控模式 = 观看模式」属于本端防误触交互护栏，绝不能在握手层请求只读 AccessMode::ViewOnly，
        // 否则被控端会将整场会话定死为 granted_full_control = false，导致用户进场后永久无法点「解锁操控」。
        // 真实是否降级为只读会话完全由被控端凭据/宿主策略在握手回包 snap.access_mode 中权威裁决。
        let access_mode = AccessMode::FullControl;
        let profile = req.quality_preset.into_stream_profile(
            req.target_fps.clamp(15, 120) as u16,
            req.audio_enabled,
            true,
        );
        let mut caps = CodecCapabilities::baseline();
        caps.supports_yuv444 = false;
        caps.supports_hdr10 = false;
        caps.supports_opus_audio = true;
        caps.supports_true_opus = true;
        caps.max_width = 3840;
        caps.max_height = 2160;
        caps.max_fps = req.max_screen_fps.clamp(30, 120) as u16;

        let viewer_req = ViewerConnectRequest {
            target: target.clone(),
            device_id,
            access_mode,
            profile: profile.clone(),
            auth_method: req.auth_kind.into(),
            credential: resolve_auth_wire_credential(req.auth_kind, &req.credential),
            capabilities: caps,
            client_name: runtime.current_device_name(),
            client_os: DeviceOs::Unknown,
        };

        let orchestrator = Arc::new(ViewerSessionOrchestrator::new(
            runtime.transport_hub.clone(),
            target.endpoint_id.clone(),
            device_id,
            access_mode,
            profile,
        )?);

        let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(15));
        let snap = match orchestrator.connect(viewer_req.clone(), deadline).await {
            Ok(snap) => snap,
            Err(AppError::AuthFailed(first_err)) => {
                // 6 位纯数字凭据既可能是临时 PIN 也可能是无人值守密码：手机端按外形归类为
                // TemporaryPin 后被控端鉴权失败时，用同一串以 UnattendedPassword 再试一次
                // （对齐桌面主控端 viewer_session_lifecycle 的 6 位数字回退），否则 6 位
                // 纯数字的无人值守密码永远无法通过手机连接。
                let Some(fallback_kind) =
                    fallback_auth_kind_after_pin_failure(req.auth_kind, &req.credential)
                else {
                    return Err(AppError::AuthFailed(first_err).into());
                };
                let mut retry_req = viewer_req.clone();
                retry_req.auth_method = fallback_kind.into();
                retry_req.credential = resolve_auth_wire_credential(fallback_kind, &req.credential);
                orchestrator
                    .connect(
                        retry_req,
                        ShutdownDeadline::from_timeout(Duration::from_secs(15)),
                    )
                    .await?
            }
            Err(err) => return Err(err.into()),
        };
        // 远控视频会话建立后立即驱逐同 endpoint 的旧轻量连接，防止后续退出桌面时复用陈旧路径
        runtime.lightweight_pool.evict(&target.endpoint_id).await;
        let media_engine = Arc::new(SessionMediaEngine::new());
        if let Some(neg) = &snap.negotiated {
            media_engine.update_stream_params(neg.selected_codec, neg.width, neg.height);
        }
        let handle_id = register_session_media_engine(&media_engine);

        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let session_closed_cancel = CancellationToken::new();
        let rpc_hub = Arc::new(ControlRpcHub::new());
        if let Some(ext) = orchestrator.remote_capabilities_ext() {
            runtime.lightweight_pool.record_peer_tier(
                &target.endpoint_id,
                crate::runtime::control_rpc::PeerProtocolTier::ConfirmedV3(ext.clone()),
            );
            rpc_hub.on_peer_capabilities_ext(ext);
            let _ = orchestrator
                .send_peer_capabilities_ext(mobile_viewer_capabilities_ext())
                .await;
        }

        let session = Arc::new(Self {
            handle_id,
            runtime: Arc::clone(&runtime),
            orchestrator: Arc::clone(&orchestrator),
            media_engine: Arc::clone(&media_engine),
            listener,
            rpc_hub,
            session_closed_cancel: session_closed_cancel.clone(),
            closed_by_user: std::sync::atomic::AtomicBool::new(false),
            service_takeover_deadline: std::sync::Mutex::new(None),
            service_takeover_reconnecting: std::sync::atomic::AtomicBool::new(false),
            service_takeover_attempt: std::sync::atomic::AtomicU32::new(0),
            service_takeover_in_flight: std::sync::atomic::AtomicBool::new(false),
            reconnect_mutex: tokio::sync::Mutex::new(()),
            mirror: std::sync::Mutex::new(SessionUiMirrorState {
                interaction_mode: if crate::types::is_full_control(snap.access_mode) {
                    req.initial_interaction_mode
                } else {
                    MobileInteractionMode::ViewOnly
                },
                quality_preset: req.quality_preset,
                adaptive: AdaptiveDisplayState::with_previous_display(snap.active_display_id),
                window_fit: MobileWindowFitState::default(),
                mic_passthrough_enabled: false,
                host_audio_muted: false,
                privacy_curtain_enabled: false,
                auto_lock_on_disconnect: false,
                connect_request: viewer_req,
                pump_cancel: Some(cancel.clone()),
                remote_failure: None,
            }),
            input_tx,
            latest_rtt_ms: std::sync::atomic::AtomicU32::new(0),
            latest_jitter_ms: std::sync::atomic::AtomicU32::new(0),
            rtt_history_ms: std::sync::Mutex::new(VecDeque::with_capacity(16)),
            latest_encode_us: std::sync::atomic::AtomicU32::new(0),
            latest_decode_us: std::sync::atomic::AtomicU32::new(0),
            latest_fps_x10: std::sync::atomic::AtomicU32::new(0),
            latest_bitrate_kbps: std::sync::atomic::AtomicU32::new(0),
        });

        spawn_input_pump(
            runtime.tokio_rt.handle(),
            Arc::clone(&orchestrator),
            input_rx,
            session_closed_cancel,
        );
        spawn_session_pumps(&session, snap.generation, cancel);
        runtime.register_live_session(handle_id, &session);

        let host_label = snap
            .remote_host_name
            .clone()
            .unwrap_or_else(|| target.endpoint_id.short_label());
        let _ = runtime.recent_peers.upsert(
            target.endpoint_id.as_str(),
            &host_label,
            &req.ticket_or_endpoint,
            snap.remote_os.map(MobileDeviceOs::from).unwrap_or_default(),
            None,
        );
        session.emit_snapshot_changed();
        Ok(session)
    }

    pub(crate) async fn apply_stream_quality_inner(
        &self,
        preset: MobileQualityPreset,
        target_fps: i32,
    ) -> Result<(), MobileError> {
        let current = self.orchestrator.snapshot().profile;
        let next_profile = preset.into_stream_profile(
            target_fps.clamp(15, 120) as u16,
            current.audio_enabled,
            current.clipboard_sync,
        );
        {
            let mut guard = self.mirror.lock().unwrap_or_else(|p| p.into_inner());
            guard.quality_preset = preset;
            guard.connect_request.profile = next_profile.clone();
        }
        self.orchestrator.update_profile_hot(next_profile).await?;
        self.emit_snapshot_changed();
        Ok(())
    }

    pub(crate) async fn apply_privacy_curtain_inner(
        &self,
        enabled: bool,
    ) -> Result<(), MobileError> {
        self.ensure_remote_mutation_permitted("切换远端隐私防窥幕布")?;
        let mode = if enabled {
            PrivacyScreenMode::BlackoutCurtain
        } else {
            PrivacyScreenMode::Off
        };
        self.send_raw_control(ControlMessage::SetPrivacyMode { mode })
            .await?;
        self.mirror
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .privacy_curtain_enabled = enabled;
        self.emit_snapshot_changed();
        Ok(())
    }

    pub(crate) async fn send_power_action_inner(
        &self,
        action: MobilePowerAction,
    ) -> Result<(), MobileError> {
        self.ensure_remote_mutation_permitted("执行远端电源或安全指令")?;
        if action == MobilePowerAction::SendCtrlAltDel {
            let _ = self
                .send_raw_control(ControlMessage::PowerAction(
                    RemotePowerAction::SendCtrlAltDel,
                ))
                .await;
            let combo = vec![
                i32::from(usage::CONTROL_LEFT),
                i32::from(usage::ALT_LEFT),
                i32::from(usage::DELETE),
            ];
            for ev in expand_key_combo_events(&combo) {
                let _ = self.orchestrator.send_reliable_input(ev).await;
            }
            return Ok(());
        }
        self.send_raw_control(ControlMessage::PowerAction(action.into()))
            .await
    }

    pub(crate) async fn send_clipboard_text_inner(&self, text: String) -> Result<(), MobileError> {
        if text.is_empty() {
            return Ok(());
        }
        self.ensure_remote_mutation_permitted("向远端同步剪贴板")?;
        self.send_raw_control(ControlMessage::ClipboardUpdate(ClipboardPayload::Text(
            text,
        )))
        .await
    }

    /// 校验完整控制权限并下发 `ControlMessage::RequestInputElevation`。
    ///
    /// 设计原因与约束：复用统一 `is_full_control` 守卫拦截只读会话，避免非法触发远端提权流程。
    pub(crate) async fn request_input_elevation_inner(&self) -> Result<(), MobileError> {
        if !crate::types::is_full_control(self.orchestrator.snapshot().access_mode) {
            return Err(MobileError::PermissionDenied {
                reason: "当前远控会话处于只读观看授权，无法请求启用被控端高权限系统服务".to_owned(),
            });
        }
        self.send_raw_control(ControlMessage::RequestInputElevation)
            .await
    }

    pub(crate) fn dispatch_mouse_move_unit(&self, display_id: i32, x_unit: f32, y_unit: f32) {
        if !self.allows_outgoing_input() {
            return;
        }
        let coord = NormalizedCoord::from_unit_f32(x_unit, y_unit);
        let _ = self.input_tx.send(NonBlockingInputCmd::MouseMove {
            display_id: display_id.max(0) as u16,
            x_norm: coord.x,
            y_norm: coord.y,
        });
    }

    pub(crate) fn dispatch_mouse_move_norm(&self, display_id: i32, x_norm: i32, y_norm: i32) {
        if !self.allows_outgoing_input() {
            return;
        }
        let _ = self.input_tx.send(NonBlockingInputCmd::MouseMove {
            display_id: display_id.max(0) as u16,
            x_norm: x_norm.clamp(0, i32::from(u16::MAX)) as u16,
            y_norm: y_norm.clamp(0, i32::from(u16::MAX)) as u16,
        });
    }

    pub(crate) fn dispatch_mouse_relative(&self, dx: i32, dy: i32) {
        if !self.allows_outgoing_input() {
            return;
        }
        let clamped_dx = dx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let clamped_dy = dy.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        if clamped_dx == 0 && clamped_dy == 0 {
            return;
        }
        let _ = self.input_tx.send(NonBlockingInputCmd::MouseRelative {
            dx: clamped_dx,
            dy: clamped_dy,
        });
    }

    pub(crate) fn dispatch_mouse_button(
        &self,
        button: MobileMouseButton,
        pressed: bool,
        display_id: i32,
        x_unit: Option<f32>,
        y_unit: Option<f32>,
    ) {
        let permitted = if pressed {
            self.allows_outgoing_input()
        } else {
            self.allows_input_release()
        };
        if !permitted {
            return;
        }
        let pos = match (x_unit, y_unit) {
            (Some(x), Some(y)) => Some(NormalizedCoord::from_unit_f32(x, y)),
            _ => None,
        };
        let _ = self.input_tx.send(NonBlockingInputCmd::Reliable(
            ReliableInputEvent::MouseButton {
                button: button.into(),
                state: if pressed {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                },
                display_id: display_id.max(0) as u16,
                pos,
            },
        ));
    }

    pub(crate) fn dispatch_mouse_wheel(&self, delta_x: i32, delta_y: i32, high_resolution: bool) {
        if !self.allows_outgoing_input() {
            return;
        }
        let _ = self.input_tx.send(NonBlockingInputCmd::Reliable(
            ReliableInputEvent::MouseWheel {
                delta_x: delta_x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                delta_y: delta_y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                high_resolution,
            },
        ));
    }

    pub(crate) fn dispatch_hid_key(&self, hid_usage: i32, pressed: bool, modifiers_mask: i32) {
        let permitted = if pressed {
            self.allows_outgoing_input()
        } else {
            self.allows_input_release()
        };
        if !permitted || !(1..=0xFF).contains(&hid_usage) {
            return;
        }
        let ev = build_hid_key_event(hid_usage as u16, pressed, modifiers_mask as u8);
        let _ = self.input_tx.send(NonBlockingInputCmd::Reliable(ev));
    }

    pub(crate) fn dispatch_key_combo(&self, hid_usages: &[i32]) {
        if !self.allows_outgoing_input() {
            return;
        }
        for ev in expand_key_combo_events(hid_usages) {
            let _ = self.input_tx.send(NonBlockingInputCmd::Reliable(ev));
        }
    }

    pub(crate) fn dispatch_text(&self, text: String) {
        if !self.allows_outgoing_input() || text.is_empty() {
            return;
        }
        let _ = self.input_tx.send(NonBlockingInputCmd::Reliable(
            ReliableInputEvent::UnicodeText { text },
        ));
    }
}
