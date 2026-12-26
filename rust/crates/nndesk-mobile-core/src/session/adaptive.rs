//! 「自适应手机比例虚拟屏」状态机与会话侧执行动作：
//! - `AdaptiveDisplayState` 为纯状态机（可宿主单测），统一管理扩展/独占模式、待挂载、虚拟屏 ID、
//!   原物理屏、退出独占反向恢复与重连重挂；
//! - 会话侧负责把状态机给出的 `AdaptiveTopologyAction` 落实为切屏（先 `notify_display_switching`）或重新挂载。
//!
//! @author kongweiguang

use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use nndesk_application::AUTO_VIRTUAL_DISPLAY_SLOT;
use nndesk_domain::{DeviceOs, VirtualDisplayMode};
use nndesk_protocol::DisplayDescriptor;

use crate::{
    error::MobileError,
    session::{MobileRemoteSession, controls::compute_adaptive_mobile_virtual_resolution},
};

/// 独占超级屏（`SuperScreenExclusive`）协议约定的固定槽位（主仓仅对 slot 0 启用物理屏屏蔽）。
pub const EXCLUSIVE_VIRTUAL_DISPLAY_SLOT: u8 = 0;

/// 过渡态（等待挂载或等待物理屏恢复）的最大有效时长，超时自动解锁 UI 防止永久卡死。
pub const ADAPTIVE_PENDING_TTL: Duration = Duration::from_secs(10);

/// 一次自适应虚拟屏挂载请求的参数（重连后重挂沿用）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdaptiveDisplayRequest {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub exclusive: bool,
}

/// 收到显示器拓扑后应执行的动作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdaptiveTopologyAction {
    None,
    /// 切换观看到指定显示器（调用方必须先 `notify_display_switching`）。
    SwitchTo(u16),
    /// 虚拟屏在重连/服务接管后已消失，按原参数重新挂载。
    Reattach(AdaptiveDisplayRequest),
}

/// 自适应虚拟屏纯状态机（支持扩展副屏与 Windows 独占超级屏）。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AdaptiveDisplayState {
    pub enabled: bool,
    pub exclusive: bool,
    pub virtual_display_id: Option<u16>,
    pub pending_attach: bool,
    /// 退出独占模式已发送 `detach` 后，等待物理显示器重新上线并自动切回原物理屏。
    pub pending_restore_physical: bool,
    /// 已发送 `detach` 卸载旧虚拟屏，等待宿主机拓扑确认旧屏彻底消失后再发送新分辨率/新模式的 `attach`。
    pub pending_reattach: Option<AdaptiveDisplayRequest>,
    /// 正在等待卸载确认的旧虚拟屏 ID（仅在 `pending_reattach.is_some()` 时有效）。
    pub detaching_virtual_display_id: Option<u16>,
    /// 两段式重挂前保存的旧独占标志与旧请求，用于异步 `DetachVirtualDisplay` 被拒绝时无损回滚。
    pub reattach_prev_exclusive: bool,
    pub reattach_prev_request: Option<AdaptiveDisplayRequest>,
    /// 过渡态自动解锁截止时间，防止丢拓扑或无头主机导致过渡态永久锁死 UI。
    pub pending_deadline: Option<Instant>,
    /// UI 过渡态定时器代次：每次进入或续期 pending 状态时递增，使过期定时器自动失效。
    pub pending_generation: u64,
    /// UI 过渡态是否已因 TTL 到期解锁；仅影响 `is_pending*()` 展示，保留底层 flags 以便迟到拓扑继续收敛。
    pub pending_ui_expired: bool,
    pub resync_pending: bool,
    pub request: Option<AdaptiveDisplayRequest>,
    pub previous_physical_display_id: Option<u16>,
    /// 发起挂载时已存在的虚拟屏 ID，用于在多块虚拟屏中精确识别新建的那块。
    pub known_virtual_ids: Vec<u16>,
    /// 独占原地改分辨率前虚拟屏的旧尺寸，用于在物理屏保持在线（如 macOS 镜像模式）时识别同 ID 尺寸变更。
    pub pre_resize_dimensions: Option<(u32, u32)>,
}

impl AdaptiveDisplayState {
    /// 以连接时的活跃显示器初始化（只记录原物理屏，不开启自适应）。
    pub fn with_previous_display(previous: Option<u16>) -> Self {
        Self {
            previous_physical_display_id: previous,
            ..Self::default()
        }
    }

    /// 指定时刻下是否处于等待被控端拓扑确认的过渡态（挂载中、两段式重挂中或退出独占恢复物理屏中）。
    pub fn is_pending_at(&self, now: Instant) -> bool {
        !self.pending_ui_expired
            && (self.pending_attach
                || self.pending_restore_physical
                || self.pending_reattach.is_some())
            && self.pending_deadline.is_none_or(|deadline| now < deadline)
    }

    /// 武装或续期 UI 过渡态截止时间，推进定时器代次并复位过期标志。
    fn arm_pending_deadline(&mut self, ttl: Duration) -> u64 {
        self.pending_generation = self.pending_generation.wrapping_add(1);
        self.pending_ui_expired = false;
        self.pending_deadline = Some(Instant::now() + ttl);
        self.pending_generation
    }

    /// 清除 UI 过渡态截止时间并推进代次，确保先前在途的超时定时器醒来后失效。
    fn clear_pending_deadline(&mut self) {
        self.pending_generation = self.pending_generation.wrapping_add(1);
        self.pending_ui_expired = false;
        self.pending_deadline = None;
    }

    /// 仅解锁 UI 过渡态而不清除 `pending_attach` / `pending_reattach` / `pending_restore_physical`，
    /// 使零拓扑事件下 UI 能按 TTL 恢复可操作，同时迟到拓扑仍能完成切换或重挂收敛。
    pub fn expire_pending_ui(&mut self, generation: u64) -> bool {
        if self.pending_generation != generation {
            return false;
        }
        if !self.pending_attach && !self.pending_restore_physical && self.pending_reattach.is_none()
        {
            return false;
        }
        if self.pending_ui_expired && self.pending_deadline.is_none() {
            return false;
        }
        self.pending_ui_expired = true;
        self.pending_deadline = None;
        true
    }

    /// 判定目标显示器是否对应当前活跃或独占在途（`slot 0`）的自适应虚拟屏。
    pub fn matches_active_virtual_display(&self, display_id: u16) -> bool {
        self.virtual_display_id == Some(display_id)
            || (self.enabled
                && self.exclusive
                && self.virtual_display_id.is_none()
                && display_id == u16::from(EXCLUSIVE_VIRTUAL_DISPLAY_SLOT))
    }

    /// 是否处于等待被控端拓扑确认的过渡态（超过 TTL 自动解锁 UI）。
    pub fn is_pending(&self) -> bool {
        self.is_pending_at(Instant::now())
    }

    /// 开始一次挂载请求：记录参数、原物理屏与已存在虚拟屏，等待拓扑回报新屏。
    pub fn begin_request(
        &mut self,
        request: AdaptiveDisplayRequest,
        current_active: Option<u16>,
        displays: &[DisplayDescriptor],
    ) {
        let was_exclusive_resize = self.enabled && self.exclusive && request.exclusive;
        let prev_vid = self.virtual_display_id.or(current_active);
        self.enabled = true;
        self.exclusive = request.exclusive;
        self.virtual_display_id = None;
        self.pending_attach = true;
        self.pending_restore_physical = false;
        self.pending_reattach = None;
        self.detaching_virtual_display_id = None;
        self.arm_pending_deadline(ADAPTIVE_PENDING_TTL);
        self.resync_pending = false;
        self.request = Some(request);
        // 仅记录非虚拟的物理显示器作为恢复目标，避免从扩展虚拟屏切换至独占时误记旧虚拟屏 ID。
        if self.previous_physical_display_id.is_none() {
            let active_is_physical =
                current_active.filter(|id| displays.iter().any(|d| d.id == *id && !d.is_virtual));
            self.previous_physical_display_id = active_is_physical.or_else(|| {
                displays
                    .iter()
                    .find(|d| !d.is_virtual && d.is_primary)
                    .or_else(|| displays.iter().find(|d| !d.is_virtual))
                    .map(|d| d.id)
            });
        }
        self.known_virtual_ids = displays
            .iter()
            .filter(|d| d.is_virtual)
            .map(|d| d.id)
            .collect();
        self.pre_resize_dimensions = if was_exclusive_resize {
            displays
                .iter()
                .find(|d| d.is_virtual && prev_vid == Some(d.id))
                .or_else(|| displays.iter().find(|d| d.is_virtual))
                .map(|d| (d.width, d.height))
        } else {
            None
        };
    }

    /// 开始两段式重挂（折叠屏改分辨率或独占↔扩展切换）：
    /// 先发送 `detach(detaching_vid)`，等待拓扑确认 `detaching_vid` 消失后再由 `on_topology` 触发 `Reattach(request)`，
    /// 彻底避免宿主机 `Detach` 与 `Attach` 两个异步任务并发抢锁乱序。
    pub fn begin_reattach(
        &mut self,
        detaching_vid: u16,
        request: AdaptiveDisplayRequest,
        current_active: Option<u16>,
        displays: &[DisplayDescriptor],
    ) {
        let prev_exclusive = self.exclusive;
        let prev_request = self.request;
        self.begin_request(request, current_active, displays);
        self.detaching_virtual_display_id = Some(detaching_vid);
        self.pending_reattach = Some(request);
        self.reattach_prev_exclusive = prev_exclusive;
        self.reattach_prev_request = prev_request;
    }

    /// 处理显示器拓扑更新，返回需要执行的动作。
    ///
    /// 设计原因：
    /// - 退出独占恢复期：等待物理显示器重新上线，优先切回原物理屏（或主物理屏）；
    /// - 独占挂载等待期：要求拓扑中已屏蔽物理屏或出现全新虚拟屏，避免被切换前的旧扩展屏拓扑误判；
    /// - 扩展挂载等待期：优先选“发起请求后新出现”的虚拟屏；
    /// - 重连后若原虚拟屏仍在则重新切过去同步视口，消失则按原参数重挂；稳态下虚拟屏被远端拔掉时清空状态。
    pub fn on_topology(&mut self, displays: &[DisplayDescriptor]) -> AdaptiveTopologyAction {
        if self.pending_restore_physical && !self.enabled {
            let physical: Vec<&DisplayDescriptor> =
                displays.iter().filter(|d| !d.is_virtual).collect();
            if !physical.is_empty() {
                self.pending_restore_physical = false;
                self.clear_pending_deadline();
                let preferred = self
                    .previous_physical_display_id
                    .take()
                    .filter(|id| physical.iter().any(|d| d.id == *id));
                let target = preferred.unwrap_or_else(|| {
                    physical
                        .iter()
                        .find(|d| d.is_primary)
                        .copied()
                        .unwrap_or(physical[0])
                        .id
                });
                return AdaptiveTopologyAction::SwitchTo(target);
            }
            // 无头宿主机退出独占后不会出现物理屏：一旦独占虚拟屏已从拓扑移除即结束恢复等待。
            let exclusive_still_present = displays
                .iter()
                .any(|d| d.is_virtual && d.id == u16::from(EXCLUSIVE_VIRTUAL_DISPLAY_SLOT));
            if !exclusive_still_present {
                self.pending_restore_physical = false;
                self.clear_pending_deadline();
            }
            return AdaptiveTopologyAction::None;
        }
        if !self.enabled {
            return AdaptiveTopologyAction::None;
        }
        let virtual_ids: Vec<u16> = displays
            .iter()
            .filter(|d| d.is_virtual)
            .map(|d| d.id)
            .collect();
        let has_physical = displays.iter().any(|d| !d.is_virtual);

        // 两段式重挂第一阶段：等待被卸载的旧虚拟屏从拓扑中彻底消失后，再触发新分辨率/新模式的 Attach。
        if let Some(reattach_req) = self.pending_reattach {
            let still_present = self
                .detaching_virtual_display_id
                .is_some_and(|vid| virtual_ids.contains(&vid));
            if still_present {
                return AdaptiveTopologyAction::None;
            }
            self.pending_reattach = None;
            self.detaching_virtual_display_id = None;
            self.known_virtual_ids = virtual_ids;
            self.pending_attach = true;
            self.arm_pending_deadline(ADAPTIVE_PENDING_TTL);
            return AdaptiveTopologyAction::Reattach(reattach_req);
        }

        if self.pending_attach {
            let fresh = if self.exclusive {
                if virtual_ids.is_empty() {
                    // 独占改分辨率前已先卸载旧独占屏：一旦观察到旧虚拟屏消失，清空旧 ID 集合以放行新独占屏。
                    self.known_virtual_ids.clear();
                    None
                } else if !has_physical {
                    // 独占确认：所有在线显示器均为虚拟屏（物理屏已屏蔽）。
                    // 若本次是独占改分辨率（slot 0 已在 known_virtual_ids 中且尚未观察到卸载清空），
                    // 要求新分辨率已生效，防止被卸载前遗留的旧分辨率拓扑误判。
                    let slot0 = u16::from(EXCLUSIVE_VIRTUAL_DISPLAY_SLOT);
                    let candidate = virtual_ids
                        .iter()
                        .copied()
                        .find(|id| *id == slot0)
                        .or_else(|| virtual_ids.last().copied());
                    candidate.filter(|id| {
                        !self.known_virtual_ids.contains(id)
                            || self.request.is_some_and(|req| {
                                displays.iter().any(|d| {
                                    d.id == *id && d.width == req.width && d.height == req.height
                                })
                            })
                    })
                } else {
                    // 兼容物理屏仍在线的场景（如 macOS 硬件镜像独占模式）：
                    // 优先接受新出现的虚拟屏；若是同 ID 原地改分辨率，当新拓扑分辨率匹配请求或相对改前尺寸发生变化时立即确认。
                    virtual_ids
                        .iter()
                        .rev()
                        .find(|id| !self.known_virtual_ids.contains(id))
                        .copied()
                        .or_else(|| {
                            let (pw, ph) = self.pre_resize_dimensions?;
                            let slot0 = u16::from(EXCLUSIVE_VIRTUAL_DISPLAY_SLOT);
                            let candidate = virtual_ids
                                .iter()
                                .copied()
                                .find(|id| *id == slot0)
                                .or_else(|| virtual_ids.last().copied())?;
                            let disp = displays.iter().find(|d| d.id == candidate)?;
                            let matches_req = self.request.is_some_and(|req| {
                                disp.width.abs_diff(req.width) <= 8
                                    && disp.height.abs_diff(req.height) <= 8
                            });
                            let changed_from_prev = disp.width != pw || disp.height != ph;
                            (matches_req || changed_from_prev).then_some(candidate)
                        })
                }
            } else {
                virtual_ids
                    .iter()
                    .rev()
                    .find(|id| !self.known_virtual_ids.contains(id))
                    .or_else(|| {
                        self.known_virtual_ids
                            .is_empty()
                            .then(|| virtual_ids.last())
                            .flatten()
                    })
                    .copied()
            };
            if let Some(found) = fresh {
                self.virtual_display_id = Some(found);
                self.pending_attach = false;
                self.clear_pending_deadline();
                self.pre_resize_dimensions = None;
                self.resync_pending = false;
                return AdaptiveTopologyAction::SwitchTo(found);
            }
            return AdaptiveTopologyAction::None;
        }
        if self.resync_pending {
            self.resync_pending = false;
            if let Some(vid) = self.virtual_display_id
                && virtual_ids.contains(&vid)
            {
                return AdaptiveTopologyAction::SwitchTo(vid);
            }
            self.virtual_display_id = None;
            return match self.request {
                Some(req) => {
                    self.pending_attach = true;
                    self.arm_pending_deadline(ADAPTIVE_PENDING_TTL);
                    self.known_virtual_ids = virtual_ids;
                    AdaptiveTopologyAction::Reattach(req)
                }
                None => {
                    self.enabled = false;
                    self.exclusive = false;
                    self.clear_pending_deadline();
                    AdaptiveTopologyAction::None
                }
            };
        }
        match self.virtual_display_id {
            Some(vid) if !virtual_ids.contains(&vid) => {
                self.virtual_display_id = None;
                if self.exclusive && has_physical {
                    // 被控端已退出独占并恢复物理显示器，同步清空移动端独占态。
                    self.enabled = false;
                    self.exclusive = false;
                    self.request = None;
                }
            }
            None => self.virtual_display_id = virtual_ids.last().copied(),
            Some(_) => {}
        }
        AdaptiveTopologyAction::None
    }

    /// 被控端拒绝挂载虚拟屏时回滚；返回是否确实发生了回滚（仅在等待挂载期间生效）。
    pub fn on_attach_rejected(&mut self) -> bool {
        if !self.pending_attach && self.pending_reattach.is_none() {
            return false;
        }
        self.enabled = false;
        self.exclusive = false;
        self.pending_attach = false;
        self.pending_restore_physical = false;
        self.pending_reattach = None;
        self.detaching_virtual_display_id = None;
        self.clear_pending_deadline();
        self.resync_pending = false;
        self.request = None;
        self.known_virtual_ids.clear();
        true
    }

    /// 被控端拒绝卸载虚拟屏时清除恢复等待或两段式重挂过渡态，防止过渡态卡死。
    pub fn on_detach_rejected(&mut self) -> bool {
        if self.pending_restore_physical {
            self.pending_restore_physical = false;
            self.clear_pending_deadline();
            return true;
        }
        if self.pending_reattach.is_some() {
            let prev_vid = self.detaching_virtual_display_id.take();
            self.pending_reattach = None;
            self.pending_attach = false;
            self.clear_pending_deadline();
            self.exclusive = self.reattach_prev_exclusive;
            if self.reattach_prev_request.is_some() {
                self.request = self.reattach_prev_request.take();
            }
            if self.virtual_display_id.is_none() {
                self.virtual_display_id = prev_vid;
            }
            return true;
        }
        false
    }

    /// 重连或服务接管成功后调用：旧连接上的在途挂载已作废，下次拓扑结算时统一重新切换或重挂自适应视口。
    pub fn arm_resync(&mut self) {
        if self.enabled {
            self.pending_attach = false;
            self.pending_reattach = None;
            self.detaching_virtual_display_id = None;
            self.clear_pending_deadline();
            self.resync_pending = true;
        }
    }

    /// 退出独占模式且 `detach_virtual_display` 成功后调用：
    /// 保留 `previous_physical_display_id` 并进入等待物理拓扑恢复态，待物理屏上线后自动切回。
    pub fn mark_exclusive_detached_for_restore(&mut self) {
        self.enabled = false;
        self.exclusive = false;
        self.pending_attach = false;
        self.pending_reattach = None;
        self.detaching_virtual_display_id = None;
        self.resync_pending = false;
        self.request = None;
        self.virtual_display_id = None;
        self.known_virtual_ids.clear();
        self.pending_restore_physical = true;
        self.arm_pending_deadline(ADAPTIVE_PENDING_TTL);
    }

    /// 关闭自适应（扩展模式或断开会话清理），返回 `(待拔除虚拟屏, 待切回原物理屏)`。
    pub fn disable(&mut self) -> (Option<u16>, Option<u16>) {
        let vid = self
            .virtual_display_id
            .take()
            .or_else(|| self.detaching_virtual_display_id.take())
            .or_else(|| {
                (self.enabled && self.exclusive)
                    .then_some(u16::from(EXCLUSIVE_VIRTUAL_DISPLAY_SLOT))
            });
        self.enabled = false;
        self.exclusive = false;
        self.pending_attach = false;
        self.pending_restore_physical = false;
        self.pending_reattach = None;
        self.clear_pending_deadline();
        self.resync_pending = false;
        self.request = None;
        self.known_virtual_ids.clear();
        (vid, self.previous_physical_display_id.take())
    }

    /// 手动移除的虚拟屏恰好是自适应屏时同步关闭自适应状态；若为独占屏则转入物理屏恢复等待。
    pub fn forget_if_matches(&mut self, display_id: u16) {
        if self.matches_active_virtual_display(display_id) {
            if self.exclusive {
                self.mark_exclusive_detached_for_restore();
            } else {
                self.enabled = false;
                self.exclusive = false;
                self.pending_attach = false;
                self.pending_reattach = None;
                self.detaching_virtual_display_id = None;
                self.clear_pending_deadline();
                self.virtual_display_id = None;
                self.resync_pending = false;
                self.request = None;
            }
        }
    }
}

impl MobileRemoteSession {
    /// 推进自适应操作代次并返回新值，用于在 await 之后识别被新命令、重连或关机淘汰的动作。
    pub(crate) fn next_adaptive_op_generation(&self) -> u64 {
        self.adaptive_op_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
    }

    /// 读取当前自适应操作代次。
    pub(crate) fn current_adaptive_op_generation(&self) -> u64 {
        self.adaptive_op_generation.load(Ordering::Acquire)
    }

    /// 确认会话仍活跃且操作代次未被后续命令、重连或关机覆盖。
    pub(crate) fn is_adaptive_op_current(&self, op_gen: u64) -> bool {
        !self.closed_by_user.load(Ordering::Acquire)
            && !self.session_closed_cancel.is_cancelled()
            && self.adaptive_op_generation.load(Ordering::Acquire) == op_gen
    }

    /// 覆盖当前会话的自适应过渡态 UI 解锁超时时长（仅供外置回归测试缩短等待，不导出至 UniFFI）。
    #[doc(hidden)]
    pub fn set_adaptive_pending_ttl_for_test(&self, ttl: Duration) {
        let nanos = ttl.as_nanos().min(u128::from(u64::MAX)) as u64;
        self.adaptive_pending_ttl_nanos
            .store(nanos, Ordering::Release);
    }

    /// 手动移除指定虚拟屏：先在操作锁内判定并预置独占恢复意图，再发送 detach，失败则按代次回滚。
    ///
    /// 设计原因：快局域网下被控端可能在 `detach_virtual_display` 的写入完成前就回传物理屏恢复拓扑；
    /// 配合 `pumps.rs` 共享 `adaptive_op_lock`，预置意图可保证物理屏恢复绝不丢切回。
    pub(crate) async fn remove_virtual_display_inner(
        self: &Arc<Self>,
        target: u16,
    ) -> Result<(), MobileError> {
        let op_guard = self.adaptive_op_lock.lock().await;
        let op_gen = self.next_adaptive_op_generation();
        let staged_prev = self.with_adaptive_armed(|state| {
            if state.exclusive && state.matches_active_virtual_display(target) {
                let snapshot = state.clone();
                state.mark_exclusive_detached_for_restore();
                Some(snapshot)
            } else {
                None
            }
        });
        if staged_prev.is_some() {
            self.emit_snapshot_changed();
        }
        if let Err(err) = self.orchestrator.detach_virtual_display(target).await {
            let had_staged = staged_prev.is_some();
            if let Some(prev_state) = staged_prev {
                self.rollback_adaptive_if_current(op_gen, prev_state);
            }
            drop(op_guard);
            if had_staged {
                self.emit_snapshot_changed();
            }
            return Err(err.into());
        }
        if staged_prev.is_none() {
            self.with_adaptive_armed(|state| state.forget_if_matches(target));
        }
        drop(op_guard);
        self.emit_snapshot_changed();
        Ok(())
    }

    /// 一键开关自适应虚拟屏（支持扩展副屏与 Windows 独占超级屏）的内部实现。
    pub(crate) async fn apply_adaptive_display_inner(
        self: &Arc<Self>,
        enabled: bool,
        exclusive: bool,
        phone_width_px: i32,
        phone_height_px: i32,
        refresh_hz: i32,
    ) -> Result<(), MobileError> {
        let op_guard = self.adaptive_op_lock.lock().await;
        let op_gen = self.next_adaptive_op_generation();
        if enabled {
            let snap = self.orchestrator.snapshot();
            if exclusive {
                if !matches!(snap.remote_os, Some(DeviceOs::Windows | DeviceOs::MacOs)) {
                    return Err(MobileError::Unsupported {
                        reason: "当前仅 Windows / macOS 被控端支持独占虚拟屏模式".to_owned(),
                    });
                }
                let supports_vdd = snap
                    .remote_capabilities
                    .as_ref()
                    .is_some_and(|c| c.supports_virtual_display);
                if !supports_vdd {
                    return Err(MobileError::Unsupported {
                        reason: "被控端未启用虚拟显示器驱动，暂不支持独占虚拟屏".to_owned(),
                    });
                }
            }

            let (width, height) =
                compute_adaptive_mobile_virtual_resolution(phone_width_px, phone_height_px);
            let request = AdaptiveDisplayRequest {
                width,
                height,
                refresh_hz: refresh_hz.clamp(30, 120) as u32,
                exclusive,
            };

            let already_active_same_request = self.with_adaptive(|state| {
                state.enabled
                    && state.exclusive == exclusive
                    && state.virtual_display_id.is_some()
                    && !state.pending_attach
                    && !state.pending_restore_physical
                    && state.pending_reattach.is_none()
                    && state.request == Some(request)
            });
            if already_active_same_request {
                return Ok(());
            }

            // 若已在两段式重挂等待卸载中（如折叠屏连续快速开合），直接更新目标参数，等旧屏卸载完直接按最新目标重挂。
            let updated_inflight_reattach = self.with_adaptive_armed(|state| {
                if state.pending_reattach.is_some() {
                    state.exclusive = exclusive;
                    state.request = Some(request);
                    state.pending_reattach = Some(request);
                    state.arm_pending_deadline(ADAPTIVE_PENDING_TTL);
                    true
                } else {
                    false
                }
            });
            if updated_inflight_reattach {
                drop(op_guard);
                self.emit_snapshot_changed();
                return Ok(());
            }

            // 仅同模式「独占 → 独占」改分辨率直接下发 `AttachVirtualDisplay(slot=0)` 走宿主机原地改分辨率；
            // 「独占 → 扩展」、「扩展 → 独占」及「扩展 → 扩展」改分辨率均先走两段式卸载旧虚拟屏，避免孤立屏泄漏。
            let prev_vid_to_detach = self.with_adaptive(|state| {
                if state.enabled && state.exclusive && !exclusive {
                    Some(
                        state
                            .virtual_display_id
                            .unwrap_or(u16::from(EXCLUSIVE_VIRTUAL_DISPLAY_SLOT)),
                    )
                } else if state.enabled && !state.exclusive {
                    state.virtual_display_id
                } else {
                    None
                }
            });
            if let Some(vid) = prev_vid_to_detach {
                // 必须在 await detach 之前武装 begin_reattach，避免快局域网下宿主机提前回传新拓扑造成丢唤醒。
                let prev_state = self.with_adaptive_armed(|state| {
                    let snapshot = state.clone();
                    state.begin_reattach(vid, request, snap.active_display_id, &snap.displays);
                    snapshot
                });
                self.emit_snapshot_changed();
                if let Err(err) = self.orchestrator.detach_virtual_display(vid).await {
                    self.rollback_adaptive_if_current(op_gen, prev_state);
                    drop(op_guard);
                    self.emit_snapshot_changed();
                    return Err(err.into());
                }
                return Ok(());
            }

            self.with_adaptive_armed(|state| {
                state.begin_request(request, snap.active_display_id, &snap.displays);
            });
            self.emit_snapshot_changed();
            if let Err(err) = self.send_adaptive_attach(request).await {
                if self.is_adaptive_op_current(op_gen) {
                    self.with_adaptive_armed(|state| state.on_attach_rejected());
                }
                drop(op_guard);
                self.emit_snapshot_changed();
                return Err(err);
            }
            return Ok(());
        } else {
            let already_detaching = self.with_adaptive_armed(|state| {
                if state.pending_reattach.is_some() {
                    let was_exclusive = state.exclusive
                        || state.detaching_virtual_display_id
                            == Some(u16::from(EXCLUSIVE_VIRTUAL_DISPLAY_SLOT));
                    if was_exclusive {
                        state.mark_exclusive_detached_for_restore();
                    } else {
                        let _ = state.disable();
                    }
                    true
                } else {
                    false
                }
            });
            if already_detaching {
                drop(op_guard);
                self.emit_snapshot_changed();
                return Ok(());
            }
            let exclusive_detach_vid = self.with_adaptive(|state| {
                if state.exclusive {
                    Some(
                        state
                            .virtual_display_id
                            .unwrap_or(u16::from(EXCLUSIVE_VIRTUAL_DISPLAY_SLOT)),
                    )
                } else {
                    None
                }
            });
            if let Some(vid) = exclusive_detach_vid {
                // 独占模式退出必须先预置物理屏恢复意图再 await detach，
                // 绝不向离线物理屏发 switch_display，也不让快拓扑在写入返回前丢失切回；失败则按代次回滚。
                let prev_state = self.with_adaptive_armed(|state| {
                    let snapshot = state.clone();
                    state.mark_exclusive_detached_for_restore();
                    snapshot
                });
                self.emit_snapshot_changed();
                if let Err(err) = self.orchestrator.detach_virtual_display(vid).await {
                    self.rollback_adaptive_if_current(op_gen, prev_state);
                    drop(op_guard);
                    self.emit_snapshot_changed();
                    return Err(err.into());
                }
            } else {
                let (maybe_vid, maybe_prev) =
                    self.with_adaptive_armed(AdaptiveDisplayState::disable);
                if let Some(prev) = maybe_prev {
                    self.media_engine.notify_display_switching();
                    let _ = self.orchestrator.switch_display(prev).await;
                }
                if let Some(vid) = maybe_vid {
                    let _ = self.orchestrator.detach_virtual_display(vid).await;
                }
            }
        }
        drop(op_guard);
        self.emit_snapshot_changed();
        Ok(())
    }

    /// 执行状态机给出的拓扑动作；切屏前必须先让解码器进入等待新流 IDR 状态。
    /// 调用方须持有 `adaptive_op_lock`，并在释放锁后再调用 `emit_snapshot_changed`。
    pub(crate) async fn run_adaptive_topology_action(
        self: &Arc<Self>,
        action: AdaptiveTopologyAction,
        op_gen: u64,
    ) {
        if !self.is_adaptive_op_current(op_gen) {
            return;
        }
        match action {
            AdaptiveTopologyAction::None => {}
            AdaptiveTopologyAction::SwitchTo(vid) => {
                self.media_engine.notify_display_switching();
                let _ = self.orchestrator.switch_display(vid).await;
            }
            AdaptiveTopologyAction::Reattach(request) => {
                if self.send_adaptive_attach(request).await.is_err()
                    && self.is_adaptive_op_current(op_gen)
                {
                    self.with_adaptive_armed(|state| state.on_attach_rejected());
                }
            }
        }
    }

    /// 重连或服务接管成功后：先用重连快照里的拓扑立即同步，拓扑尚未到达时留给控制泵处理。
    pub(crate) async fn resync_adaptive_after_reconnect(
        self: &Arc<Self>,
        displays: &[DisplayDescriptor],
    ) {
        let _op_guard = self.adaptive_op_lock.lock().await;
        let op_gen = self.next_adaptive_op_generation();
        let action = self.with_adaptive_armed(|state| {
            state.arm_resync();
            if (state.resync_pending || state.pending_restore_physical) && !displays.is_empty() {
                state.on_topology(displays)
            } else {
                AdaptiveTopologyAction::None
            }
        });
        self.run_adaptive_topology_action(action, op_gen).await;
    }

    /// 在镜像状态锁内操作自适应状态机（闭包内禁止跨 await 与回调宿主）。
    pub(crate) fn with_adaptive<R>(&self, f: impl FnOnce(&mut AdaptiveDisplayState) -> R) -> R {
        let mut guard = self.mirror.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut guard.adaptive)
    }

    /// 在镜像状态锁内操作自适应状态机；若武装或续期了 `pending_deadline`，在锁外自动拉起 UI 解锁定时器。
    pub(crate) fn with_adaptive_armed<R>(
        self: &Arc<Self>,
        f: impl FnOnce(&mut AdaptiveDisplayState) -> R,
    ) -> R {
        let ttl = Duration::from_nanos(self.adaptive_pending_ttl_nanos.load(Ordering::Acquire));
        let (result, timer_to_spawn) = {
            let mut guard = self.mirror.lock().unwrap_or_else(|p| p.into_inner());
            let prev_gen = guard.adaptive.pending_generation;
            let result = f(&mut guard.adaptive);
            let timer = if guard.adaptive.pending_generation != prev_gen
                && guard.adaptive.pending_deadline.is_some()
            {
                if ttl != ADAPTIVE_PENDING_TTL {
                    guard.adaptive.pending_deadline = Some(Instant::now() + ttl);
                }
                Some((guard.adaptive.pending_generation, ttl))
            } else {
                None
            };
            (result, timer)
        };
        if let Some((pending_gen, ttl)) = timer_to_spawn {
            self.spawn_adaptive_pending_timer(pending_gen, ttl);
        }
        result
    }

    /// 仅在操作代次仍有效时回滚预置状态；推进 `pending_generation` 使失败操作的定时器失效，
    /// 若恢复后的旧状态仍处于未过期 pending，则按剩余时长重新武装定时器。
    fn rollback_adaptive_if_current(
        self: &Arc<Self>,
        op_gen: u64,
        mut prev_state: AdaptiveDisplayState,
    ) {
        if !self.is_adaptive_op_current(op_gen) {
            return;
        }
        let rearm = self.with_adaptive(|state| {
            let next_gen = state.pending_generation.wrapping_add(1);
            let still_pending = !prev_state.pending_ui_expired
                && (prev_state.pending_attach
                    || prev_state.pending_restore_physical
                    || prev_state.pending_reattach.is_some());
            prev_state.pending_generation = next_gen;
            let remaining = still_pending.then(|| {
                prev_state
                    .pending_deadline
                    .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or(ADAPTIVE_PENDING_TTL)
            });
            *state = prev_state;
            remaining.map(|ttl| (next_gen, ttl))
        });
        if let Some((pending_gen, ttl)) = rearm {
            self.spawn_adaptive_pending_timer(pending_gen, ttl);
        }
    }

    /// 拉起受会话关闭令牌取消的过渡态 UI 解锁定时器：仅持有 `Weak<MobileRemoteSession>`，
    /// 确保未显式 `disconnect` 就释放会话时 `Drop` 不会被定时器延长；到期后严格按
    /// `adaptive_op_lock -> mirror` 校验代次，仅解锁 UI 并保留底层 pending flags 供迟到拓扑收敛。
    fn spawn_adaptive_pending_timer(self: &Arc<Self>, pending_gen: u64, ttl: Duration) {
        let session = Arc::downgrade(self);
        let cancel = self.session_closed_cancel.clone();
        self.runtime.tokio_rt.handle().spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(ttl) => {}
            }
            let Some(session) = session.upgrade() else {
                return;
            };
            let op_guard = session.adaptive_op_lock.lock().await;
            if session.closed_by_user.load(Ordering::Acquire)
                || session.session_closed_cancel.is_cancelled()
            {
                return;
            }
            let expired = session.with_adaptive(|state| state.expire_pending_ui(pending_gen));
            drop(op_guard);
            if expired {
                session.emit_snapshot_changed();
            }
        });
    }

    /// 按扩展/独占模式发送挂载请求：扩展用自动槽位允许并存，独占固定使用 `slot = 0`。
    async fn send_adaptive_attach(
        &self,
        request: AdaptiveDisplayRequest,
    ) -> Result<(), MobileError> {
        let (slot, mode) = if request.exclusive {
            (
                EXCLUSIVE_VIRTUAL_DISPLAY_SLOT,
                VirtualDisplayMode::SuperScreenExclusive,
            )
        } else {
            (AUTO_VIRTUAL_DISPLAY_SLOT, VirtualDisplayMode::Extend)
        };
        self.orchestrator
            .attach_virtual_display(
                slot,
                request.width,
                request.height,
                request.refresh_hz,
                mode,
            )
            .await?;
        Ok(())
    }
}
