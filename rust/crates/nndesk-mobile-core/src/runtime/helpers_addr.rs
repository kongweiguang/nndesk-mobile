//! `MobileCoreRuntime` 地址去重排序、中继策略推导与工具连接复用辅助模块（由 `helpers.rs` 聚合重导出）。
//!
//! @author kongweiguang

use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, Weak},
};

use nndesk_application::ports::{
    storage::DeviceRepository,
    transport::{PeerAddress, PeerTransport, RelayPolicy},
};
use nndesk_domain::DeviceId;
use nndesk_transport::{CustomRelayHint, parse_share_ticket};
use uuid::Uuid;

use crate::{
    error::MobileError,
    runtime::MobileCoreRuntime,
    types::{MobileToolTarget, resolve_auth_wire_credential},
};

impl MobileCoreRuntime {
    /// 解析 `MobileToolTarget` 并优先复用同目标活跃远控会话连接，未命中时建立免视频 Plane 0+3 轻量连接。
    pub(crate) async fn resolve_tool_transport(
        &self,
        target: &MobileToolTarget,
    ) -> Result<Arc<dyn PeerTransport>, MobileError> {
        if let Some(handle) = target.active_session_handle
            && let Some(sess) = self
                .active_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&handle)
                .and_then(Weak::upgrade)
            && let Some(transport) = sess.active_transport()
        {
            return Ok(transport);
        }

        let peer = self
            .resolve_peer_address(
                &target.ticket_or_endpoint,
                &target.direct_addrs,
                target.relay_url.as_deref(),
            )
            .await?;
        for sess in self.live_sessions() {
            if sess.target_endpoint() == peer.endpoint_id
                && let Some(transport) = sess.active_transport()
            {
                return Ok(transport);
            }
        }

        Ok(self
            .lightweight_pool
            .get_or_connect(
                &self.transport_hub,
                self.tokio_rt.handle(),
                peer,
                target.auth_kind.into(),
                resolve_auth_wire_credential(target.auth_kind, &target.credential),
                self.current_device_name(),
            )
            .await?)
    }

    /// 合并实时局域网 mDNS、分享票据、入参直传地址、本地设备簿与自建服云端缓存，构造多网卡 `PeerAddress`。
    ///
    /// 设计原因与约束：严格将实时 mDNS 局域网地址与其他私网 LAN 地址排在陈旧公网 WAN 地址之前，
    /// 避免局域网同网段场景因云端缓存的旧公网地址占先导致打洞绕路或握手变慢。
    pub(crate) async fn resolve_peer_address(
        &self,
        ticket_or_endpoint: &str,
        extra_direct: &[String],
        extra_relay: Option<&str>,
    ) -> Result<PeerAddress, MobileError> {
        let ticket = parse_share_ticket(ticket_or_endpoint)?;
        let mut addr = ticket.address;
        if addr.relay_url.is_none()
            && let Some(r) = extra_relay.map(str::trim).filter(|s| !s.is_empty())
        {
            addr.relay_url = Some(r.to_owned());
        }

        let mut live_mdns_addrs = Vec::new();
        for lan_peer in self.transport_hub.discovered_lan_peers().await {
            if lan_peer.endpoint_id == addr.endpoint_id {
                live_mdns_addrs.extend(lan_peer.addresses);
            }
        }

        let mut saved_addrs = Vec::new();
        if let Ok(saved_devices) = self.device_repo.list_devices().await {
            for dev in saved_devices
                .into_iter()
                .filter(|d| d.endpoint_id == addr.endpoint_id)
            {
                saved_addrs.extend(dev.lan_addresses);
            }
        }

        let (acct_hint, _) = self.account.lookup_peer_context(addr.endpoint_id.as_str());
        let mut cloud_addrs = Vec::new();
        if let Some(hint) = acct_hint {
            cloud_addrs = hint.direct_addrs;
            if addr.relay_url.is_none() {
                addr.relay_url = hint.relay_url;
            }
        }

        addr.direct_addrs = merge_and_prioritize_direct_addrs(
            &live_mdns_addrs,
            &[&addr.direct_addrs, extra_direct, &saved_addrs, &cloud_addrs],
        );

        if addr.relay_url.is_none() {
            let (adv_relay, _) = self.account.advertised_custom_relay();
            addr.relay_url = adv_relay;
        }
        Ok(addr)
    }

    pub(crate) fn effective_relay_policy_and_hint(&self) -> (RelayPolicy, CustomRelayHint) {
        let policy = self
            .cached_settings
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .relay_policy
            .clone();
        let (adv_url, adv_hint) = self.account.advertised_custom_relay();
        resolve_effective_relay_policy_and_hint(policy, adv_url, adv_hint)
    }

    pub(crate) async fn reapply_custom_relay_if_needed(&self) {
        let (policy, hint) = self.effective_relay_policy_and_hint();
        let _ = self
            .transport_hub
            .current_transport()
            .apply_relay_policy_with_hint(policy, hint)
            .await;
    }

    /// 返回当前账号管理器对外通告的自建中继 URL 与 QAD 证书提示（仅 Rust 侧测试/诊断观测，不导出至 UniFFI）。
    pub fn advertised_custom_relay(&self) -> (Option<String>, CustomRelayHint) {
        self.account.advertised_custom_relay()
    }

    /// 返回当前底层传输端点生效的 `CustomRelayHint` 快照（仅 Rust 侧测试/诊断观测，不导出至 UniFFI）。
    pub fn active_transport_custom_relay_hint(&self) -> CustomRelayHint {
        self.transport_hub.current_transport().custom_relay_hint()
    }
}

/// 判断用户配置的自定义中继 URL 列表中是否包含自建服通告的 `adv_url`（忽略首尾空白、末尾 `/` 与大小写）。
pub fn urls_contain_relay(urls: &[String], adv_url: &str) -> bool {
    let target = adv_url.trim().trim_end_matches('/');
    if target.is_empty() {
        return false;
    }
    urls.iter()
        .any(|u| u.trim().trim_end_matches('/').eq_ignore_ascii_case(target))
}

/// 统一计算生效的 `(RelayPolicy, CustomRelayHint)` 组合（冷启动装配与运行期热切换共享单一真值）。
///
/// STUN 站点独立于中继；QAD 与证书只允许用于匹配的自建中继，纯直连模式清空所有提示。
pub fn resolve_effective_relay_policy_and_hint(
    policy: RelayPolicy,
    adv_url: Option<String>,
    adv_hint: CustomRelayHint,
) -> (RelayPolicy, CustomRelayHint) {
    match policy {
        RelayPolicy::Custom(urls) => {
            let matched = adv_url
                .as_deref()
                .is_some_and(|adv| urls_contain_relay(&urls, adv));
            let mut hint = adv_hint;
            if !matched {
                hint.clear_relay_scoped();
            }
            (RelayPolicy::Custom(urls), hint)
        }
        RelayPolicy::DefaultN0 => {
            if let Some(url) = adv_url.filter(|u| !u.trim().is_empty()) {
                (RelayPolicy::Custom(vec![url]), adv_hint)
            } else {
                let mut hint = adv_hint;
                hint.clear_relay_scoped();
                (RelayPolicy::DefaultN0, hint)
            }
        }
        RelayPolicy::Disabled => (RelayPolicy::Disabled, CustomRelayHint::default()),
    }
}

/// 按「实时 mDNS 发现 -> 其他私网/LAN 直连地址 -> 公网/陈旧 WAN 地址」的优先级去重合并候选直连地址。
pub fn merge_and_prioritize_direct_addrs(
    live_mdns: &[String],
    other_sources: &[&[String]],
) -> Vec<String> {
    let mut out = Vec::new();
    for raw in live_mdns {
        push_unique_direct_addr(&mut out, raw);
    }
    for source in other_sources {
        for raw in *source {
            if is_lan_or_local_socket_addr(raw) {
                push_unique_direct_addr(&mut out, raw);
            }
        }
    }
    for source in other_sources {
        for raw in *source {
            if !is_lan_or_local_socket_addr(raw) {
                push_unique_direct_addr(&mut out, raw);
            }
        }
    }
    out
}

fn is_lan_or_local_socket_addr(raw: &str) -> bool {
    let Ok(sock) = raw.trim().parse::<SocketAddr>() else {
        return false;
    };
    match sock.ip() {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

pub(crate) fn parse_device_uuid(raw: &str) -> Result<DeviceId, MobileError> {
    let parsed = Uuid::parse_str(raw.trim())
        .map_err(|err| MobileError::invalid_arg(format!("非法设备 UUID `{raw}`：{err}")))?;
    Ok(DeviceId(parsed))
}

fn push_unique_direct_addr(out: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
        out.push(trimmed.to_owned());
    }
}
