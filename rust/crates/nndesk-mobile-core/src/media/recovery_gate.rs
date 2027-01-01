//! 视频帧序号连续性与丢帧恢复门控状态机（`MobileFrameRecoveryGate`）。
//! 从 `media/mod.rs` 拆出，集中维护连接代次、活跃显示器与单调 `last_seq` 水位，
//! 在非 IDR 帧出现 `frame_seq` 断层时立即冻结参考链并请求 `IdrReason::PacketLoss`，
//! 静默丢弃乱序/重复旧 P 帧且绝不污染水位，防止丢帧后持续花屏。
//!
//! @author kongweiguang

use nndesk_protocol::IdrReason;

/// 单帧经过恢复门控后的裁决结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameGateDecision {
    /// 允许送入解码器或宿主 `MobileVideoFrameSink`；仅在投递成功后调用 `record_accepted`。
    Allow,
    /// 处于等待关键帧冻结态而被拦截（`need_idr` 为 `Some` 时表示有活跃输出需请求 IDR）。
    DropAwaitingIdr { need_idr: Option<IdrReason> },
    /// 非 IDR 帧序号不高于已受理水位（乱序迟到或重复包），静默丢弃且绝不改写 `last_seq`。
    DropOutOfOrder,
    /// 非 IDR 帧出现 `frame_seq > prev + 1` 断层，已冻结参考链并保留原 `last_seq`。
    DropGap { need_idr: Option<IdrReason> },
}

/// 跨帧连续性门控状态机（嵌入 `VideoPipelineState`）。
///
/// 设计约束与取舍：
/// - `last_seq` 仅在带完整参数集的真 IDR 或连续非 IDR 帧**成功送入解码器/Sink** 后推进；
/// - 断层时仅置位 `awaiting_idr = true` 并保留原 `last_seq`，使迟到旧包仍被静默丢弃；
/// - 所有重置边界（初始态、切代、切屏、编解码器/参数集变更、降级重建、Surface 解绑/重绑）
///   统一收敛为 `awaiting_idr = true` 与 `last_seq = None`。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MobileFrameRecoveryGate {
    generation: Option<u64>,
    display_id: Option<u16>,
    last_seq: Option<u64>,
    awaiting_idr: bool,
}

impl Default for MobileFrameRecoveryGate {
    fn default() -> Self {
        Self::new()
    }
}

impl MobileFrameRecoveryGate {
    /// 创建初始待命态门控：等待首个带完整参数集的真实 IDR 锚定活跃显示器与帧水位。
    pub const fn new() -> Self {
        Self {
            generation: None,
            display_id: None,
            last_seq: None,
            awaiting_idr: true,
        }
    }

    /// 观察连接代次；跨代次切换时清空显示器与水位并回到等待 IDR 态。
    /// 首次绑定代次不触发额外重置，避免覆盖挂载前已就绪的门控状态。
    pub fn observe_generation(&mut self, generation: u64) -> bool {
        match self.generation {
            None => {
                self.generation = Some(generation);
                false
            }
            Some(prev) if prev != generation => {
                self.generation = Some(generation);
                self.reset_stream();
                true
            }
            Some(_) => false,
        }
    }

    /// 观察入站帧所属显示器；相对当前活跃显示器变化时立即切换归属并复位水位等待 IDR。
    /// 返回 `true` 时调用方须同步清空旧屏幕的 `ParameterSetCache` 与解码器实例。
    pub fn observe_display(&mut self, display_id: u16) -> bool {
        match self.display_id {
            Some(active) if active != display_id => {
                self.display_id = Some(display_id);
                self.last_seq = None;
                self.awaiting_idr = true;
                true
            }
            _ => false,
        }
    }

    /// 重置流状态（保留已记录连接代次），覆盖显式切屏、编解码器/参数集变更、降级重建与 Surface 解绑/重绑。
    pub fn reset_stream(&mut self) {
        self.display_id = None;
        self.last_seq = None;
        self.awaiting_idr = true;
    }

    /// 冻结非关键帧并保留原 `last_seq`，用于输入队列满或断层后拦截后续坏 P 帧。
    pub fn freeze_until_idr(&mut self) {
        self.awaiting_idr = true;
    }

    /// 返回当前是否正在等待真实完整 IDR 关键帧。
    pub const fn is_awaiting_idr(&self) -> bool {
        self.awaiting_idr
    }

    /// 返回当前活跃显示器 ID。
    pub const fn active_display_id(&self) -> Option<u16> {
        self.display_id
    }

    /// 返回最近一次成功送入解码器/Sink 的单调帧序号水位。
    pub const fn last_accepted_seq(&self) -> Option<u64> {
        self.last_seq
    }

    /// 在确认存在活跃渲染输出且已处理切代/切屏/参数集变更后，裁决单帧是否允许解码。
    /// 后台无输出态禁止调用此方法生成 IDR 请求。
    pub fn evaluate_frame(
        &mut self,
        display_id: u16,
        frame_seq: u64,
        is_key: bool,
        pending_idr: Option<IdrReason>,
        suppress_idr_requests: bool,
    ) -> FrameGateDecision {
        // 真 IDR + 完整参数集是安全随机访问点，允许放行重锚；水位推进推迟到投递成功后。
        if is_key {
            return FrameGateDecision::Allow;
        }

        // 无论是否处于冻结态，同屏乱序/重复旧非 IDR 包均静默丢弃且绝不改写 last_seq。
        if let Some(prev) = self.last_seq
            && self.display_id == Some(display_id)
            && frame_seq <= prev
        {
            return FrameGateDecision::DropOutOfOrder;
        }

        if self.awaiting_idr || self.last_seq.is_none() {
            return FrameGateDecision::DropAwaitingIdr {
                need_idr: (!suppress_idr_requests)
                    .then(|| pending_idr.unwrap_or(IdrReason::InitialSync)),
            };
        }

        if self.display_id != Some(display_id) {
            self.display_id = Some(display_id);
            self.last_seq = None;
            self.awaiting_idr = true;
            return FrameGateDecision::DropAwaitingIdr {
                need_idr: (!suppress_idr_requests)
                    .then(|| pending_idr.unwrap_or(IdrReason::DisplaySwitch)),
            };
        }

        let prev = self.last_seq.unwrap_or_default();
        if frame_seq > prev.saturating_add(1) {
            // 保留 prev 水位只置冻结标志，避免后续迟到旧包误触发重复恢复或覆写水位。
            self.awaiting_idr = true;
            return FrameGateDecision::DropGap {
                need_idr: (!suppress_idr_requests)
                    .then(|| pending_idr.unwrap_or(IdrReason::PacketLoss)),
            };
        }

        FrameGateDecision::Allow
    }

    /// 仅在帧成功送入解码器/Sink（未丢弃、未报错）后调用，推进单调水位并在真 IDR 时解除冻结。
    pub fn record_accepted(&mut self, display_id: u16, frame_seq: u64, is_key: bool) {
        if is_key {
            self.display_id = Some(display_id);
            self.last_seq = Some(frame_seq);
            self.awaiting_idr = false;
            return;
        }
        // 非关键帧仅在同屏未冻结且严格连续时才推进水位，守住状态机不变量。
        if !self.awaiting_idr
            && self.display_id == Some(display_id)
            && self
                .last_seq
                .is_some_and(|prev| frame_seq == prev.saturating_add(1))
        {
            self.last_seq = Some(frame_seq);
        }
    }
}
