//! `MobileAccountManager` 受控主机同步、账号范围对账与加密 Vault 凭据持久化辅助实现。
//!
//! @author kongweiguang

pub(super) mod mapping;
mod persistence;

use std::{
    collections::{HashMap, HashSet},
    sync::atomic::Ordering,
};

use chrono::Utc;
use nndesk_application::ports::transport::PeerAddress;
use nndesk_domain::{AccountHostSnapshot, AccountScope, EndpointIdentity};

use super::{
    MOBILE_ACCOUNT_VAULT_KEY, MobileAccountManager, StoredMobileAccount,
    discovered_matches_session, local_device::authoritative_pulled_device_name, same_server_url,
};
use crate::{
    error::MobileError,
    server_client::{
        MobileServerClient, RegisterControllerRequest, ServerAuthDto, ServerHealthDto,
        ServerNatDiscoveryDto, parse_pem_certs_to_der,
    },
    types::default_mobile_device_name,
};
use mapping::{controller_entry, host_snapshot, is_controller};

type StagedHealthMetadata = (
    Option<String>,
    Option<u16>,
    Option<[u16; 2]>,
    Option<String>,
    Option<ServerNatDiscoveryDto>,
);

impl MobileAccountManager {
    /// 手动刷新本机主控绑定与账号名下电脑列表；在发起网络请求前固定会话代次。
    pub async fn sync_devices_internal(
        &self,
        device_name: &str,
        local_addr: &PeerAddress,
    ) -> Result<(), MobileError> {
        let generation = self.current_generation();
        let stored = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard
                .session
                .clone()
                .ok_or_else(|| MobileError::AuthFailed {
                    reason: "尚未登录自建服务器账号".to_owned(),
                })?
        };
        self.sync_devices_with_account(stored, device_name, local_addr, generation, false)
            .await
    }

    /// 登录/注册的暂存凭据只有完成注册、对账和 Vault 写入后才提交并推进会话代次。
    pub(crate) async fn sync_staged_devices_internal(
        &self,
        stored: StoredMobileAccount,
        device_name: &str,
        local_addr: &PeerAddress,
        expected_generation: u64,
    ) -> Result<(), MobileError> {
        self.sync_devices_with_account(stored, device_name, local_addr, expected_generation, true)
            .await
    }

    /// 将设备对账和凭据持久化收敛到代次锁内，避免在途同步覆盖新账号或较新的健康发现。
    async fn sync_devices_with_account(
        &self,
        stored: StoredMobileAccount,
        device_name: &str,
        local_addr: &PeerAddress,
        expected_generation: u64,
        is_login_commit: bool,
    ) -> Result<(), MobileError> {
        let _sync_guard = self.sync_lock.lock().await;
        if self.current_generation() != expected_generation {
            return Err(MobileError::Cancelled {
                reason: "账号会话已切换或退出，已丢弃过期同步请求".to_owned(),
            });
        }
        let client = self.client_for_stored_account(&stored);
        if stored.user_id.trim().is_empty() {
            return Err(MobileError::AuthFailed {
                reason: "账号用户标识缺失，请重新登录".to_owned(),
            });
        }
        let user_id = stored.user_id.clone();
        let registered_dto = match client
            .register_controller_device(
                &stored.server_url,
                &stored.token,
                &RegisterControllerRequest {
                    endpoint_id: self.local_endpoint.as_str().to_owned(),
                    name: if device_name.trim().is_empty() {
                        default_mobile_device_name(&self.client_os).to_owned()
                    } else {
                        device_name.trim().to_owned()
                    },
                    os: self.client_os.clone(),
                    role: "controller".to_owned(),
                    relay_url: self.registration_relay_url(&stored, local_addr),
                    direct_addrs: local_addr.direct_addrs.clone(),
                    client_kind: Some("mobile".to_owned()),
                },
            )
            .await
        {
            Ok(dto) => dto,
            Err(err) => {
                return Err(self
                    .handle_sync_error(err, expected_generation, is_login_commit)
                    .await);
            }
        };
        let register_local_name = registered_dto
            .as_ref()
            .and_then(|dto| authoritative_pulled_device_name(&dto.name));

        let env = match client
            .list_host_devices(&stored.server_url, &stored.token)
            .await
        {
            Ok(env) => env,
            Err(err) => {
                return Err(self
                    .handle_sync_error(err, expected_generation, is_login_commit)
                    .await);
            }
        };

        let mut hosts: Vec<AccountHostSnapshot> = Vec::new();
        let mut cloud_controllers = Vec::new();
        let mut env_local_name = None;
        for dto in env.devices {
            let Ok(endpoint) = EndpointIdentity::parse(&dto.endpoint_id) else {
                continue;
            };
            if endpoint
                .as_str()
                .eq_ignore_ascii_case(self.local_endpoint.as_str())
            {
                if let Some(name) = authoritative_pulled_device_name(&dto.name) {
                    env_local_name = Some(name);
                }
                continue;
            }
            if is_controller(&dto) {
                cloud_controllers.push(controller_entry(&dto, endpoint));
            } else {
                hosts.push(host_snapshot(&dto, endpoint));
            }
        }
        let pulled_local_name = env_local_name.or(register_local_name);

        let now = Utc::now();
        let mut trusted_host_endpoints = HashSet::new();
        let mut persisted_trusted = Vec::new();
        for host in &hosts {
            let ep_str = host.endpoint_id.as_str().to_owned();
            trusted_host_endpoints.insert(ep_str.clone());
            persisted_trusted.push(ep_str);
        }
        let cloud_host_endpoints = hosts
            .iter()
            .map(|host| host.endpoint_id.clone())
            .collect::<Vec<_>>();

        let mut updated = stored;
        updated.user_id = user_id;
        updated.synced_host_count = hosts.len();
        updated.last_synced_unix_secs = Some(now.timestamp());
        updated.trusted_host_endpoints = persisted_trusted;
        let scope = AccountScope::new(updated.server_url.clone(), updated.user_id.clone());

        let _op = self.session_op_lock.lock().await;
        if self.current_generation() != expected_generation {
            return Err(MobileError::Cancelled {
                reason: "账号会话已切换或退出，已丢弃过期同步结果".to_owned(),
            });
        }
        // 同步开始后健康刷新可能已经提交；普通同步不得用旧快照覆盖较新的发现信息。
        if !is_login_commit {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(current) = guard.session.as_ref().filter(|current| {
                current.token == updated.token
                    && same_server_url(&current.server_url, &updated.server_url)
            }) {
                updated.relay_url.clone_from(&current.relay_url);
                updated.relay_quic_port = current.relay_quic_port;
                updated.relay_stun_ports = current.relay_stun_ports;
                updated
                    .relay_quic_cert_pem
                    .clone_from(&current.relay_quic_cert_pem);
                updated.nat_discovery.clone_from(&current.nat_discovery);
            }
        }
        // 主机未单独通告中继时，使用提交时最新的同服中继，而非同步开始时的快照。
        let peer_hints: HashMap<_, _> = hosts
            .iter()
            .map(|host| {
                (
                    host.endpoint_id.as_str().to_owned(),
                    PeerAddress {
                        endpoint_id: host.endpoint_id.clone(),
                        direct_addrs: host.direct_addrs.clone(),
                        relay_url: host.relay_url.clone().or_else(|| updated.relay_url.clone()),
                    },
                )
            })
            .collect();
        self.persist_synced_account(&scope, &hosts, &updated, now)
            .await?;

        {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.session = Some(updated.clone());
            guard.discovered_server_url = Some(updated.server_url.clone());
            guard.discovered_relay_url = updated.relay_url.clone();
            guard.discovered_quic_port = updated.relay_quic_port;
            guard.discovered_stun_ports = updated.relay_stun_ports;
            guard.discovered_nat_discovery = updated.nat_discovery.clone();
            guard.discovered_cert_pem = updated.relay_quic_cert_pem.clone();
            guard.synced_host_count = updated.synced_host_count;
            guard.last_synced_unix_secs = updated.last_synced_unix_secs;
            guard.peer_hints = peer_hints;
            guard.trusted_host_endpoints = trusted_host_endpoints;
            guard.cloud_controllers = cloud_controllers;
            guard.cloud_host_endpoints = cloud_host_endpoints;
        }
        if let Some(name) = pulled_local_name.as_deref() {
            self.persist_pulled_local_device_name(name).await;
        }
        if is_login_commit {
            self.session_generation.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    /// 同步请求出现 401 时仅在非登录提交路径立即失效当前会话，并把原始错误返回给 UI 提示。
    async fn handle_sync_error(
        &self,
        err: MobileError,
        expected_generation: u64,
        is_login_commit: bool,
    ) -> MobileError {
        if !is_login_commit && matches!(err, MobileError::AuthFailed { .. }) {
            self.expire_session_if_generation(expected_generation).await;
        }
        err
    }

    /// 暂存鉴权与完整健康发现；只有后续同步提交成功才替换会话和 Vault。
    pub(super) async fn stage_authenticated_account(
        &self,
        clean_url: &str,
        auth: ServerAuthDto,
        expected_generation: u64,
    ) -> Result<StoredMobileAccount, MobileError> {
        if self.current_generation() != expected_generation {
            return Err(MobileError::Cancelled {
                reason: "账号会话已切换或退出，已丢弃过期登录响应".to_owned(),
            });
        }
        let client = self.client_for_current_certs();
        // 健康结果只进入本地 staged 元数据；失败时也不能借用另一台服务器的 discovered_*。
        let metadata = match client.health(clean_url).await {
            Ok((health, _)) => (
                health.relay_url,
                health.relay_quic_port,
                health.relay_stun_ports,
                health.relay_quic_cert_pem,
                health.nat_discovery,
            ),
            Err(_) => self.staged_health_fallback(clean_url),
        };
        if self.current_generation() != expected_generation {
            return Err(MobileError::Cancelled {
                reason: "账号会话已切换或退出，已丢弃过期登录健康结果".to_owned(),
            });
        }
        let (relay_url, relay_quic_port, relay_stun_ports, relay_quic_cert_pem, nat_discovery) =
            metadata;
        let user_id = auth.user.id;
        let username = auth.user.username;
        Ok(StoredMobileAccount {
            server_url: clean_url.to_owned(),
            user_id,
            username,
            token: auth.token,
            relay_url,
            relay_quic_port,
            relay_stun_ports,
            relay_quic_cert_pem,
            nat_discovery,
            synced_host_count: 0,
            last_synced_unix_secs: None,
            trusted_host_endpoints: Vec::new(),
        })
    }

    /// 健康接口不可用时，仅允许同服会话或同服 probe 的旧元数据作为回退。
    fn staged_health_fallback(&self, clean_url: &str) -> StagedHealthMetadata {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match &guard.session {
            Some(session) if same_server_url(&session.server_url, clean_url) => (
                session.relay_url.clone(),
                session.relay_quic_port,
                session.relay_stun_ports,
                session.relay_quic_cert_pem.clone(),
                session.nat_discovery.clone(),
            ),
            Some(_) => (None, None, None, None, None),
            None if guard
                .discovered_server_url
                .as_deref()
                .is_some_and(|url| same_server_url(url, clean_url)) =>
            {
                (
                    guard.discovered_relay_url.clone(),
                    guard.discovered_quic_port,
                    guard.discovered_stun_ports,
                    guard.discovered_cert_pem.clone(),
                    guard.discovered_nat_discovery.clone(),
                )
            }
            None => (None, None, None, None, None),
        }
    }

    /// 更新并持久化完整健康发现；跨服、过期代次的响应绝不覆盖当前会话。
    pub(super) async fn record_health_metadata_and_persist(
        &self,
        health: &ServerHealthDto,
        expected_server_url: Option<&str>,
        expected_generation: Option<u64>,
    ) {
        let _op = self.session_op_lock.lock().await;
        if expected_generation.is_some_and(|generation| self.current_generation() != generation) {
            return;
        }
        let updated_to_persist = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let may_commit = match (expected_server_url, guard.session.as_ref()) {
                (Some(expected), Some(session)) => same_server_url(&session.server_url, expected),
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => true,
            };
            if !may_commit {
                return;
            }
            guard.discovered_server_url = expected_server_url.map(str::to_owned);
            guard.discovered_relay_url = health.relay_url.clone();
            guard.discovered_quic_port = health.relay_quic_port;
            guard.discovered_stun_ports = health.relay_stun_ports;
            guard.discovered_nat_discovery = health.nat_discovery.clone();
            guard.discovered_cert_pem = health.relay_quic_cert_pem.clone();

            if let Some(sess) = guard.session.as_mut()
                && expected_server_url.is_none_or(|url| same_server_url(url, &sess.server_url))
                && (sess.relay_url != health.relay_url
                    || sess.relay_quic_port != health.relay_quic_port
                    || sess.relay_stun_ports != health.relay_stun_ports
                    || sess.relay_quic_cert_pem != health.relay_quic_cert_pem
                    || sess.nat_discovery != health.nat_discovery)
            {
                sess.relay_url = health.relay_url.clone();
                sess.relay_quic_port = health.relay_quic_port;
                sess.relay_stun_ports = health.relay_stun_ports;
                sess.relay_quic_cert_pem = health.relay_quic_cert_pem.clone();
                sess.nat_discovery = health.nat_discovery.clone();
                Some(sess.clone())
            } else {
                None
            }
        };

        if let Some(updated) = updated_to_persist
            && let Ok(encoded) = serde_json::to_vec(&updated)
            && let Err(err) = self
                .vault
                .store_secret(MOBILE_ACCOUNT_VAULT_KEY, &encoded)
                .await
        {
            self.diagnostics
                .record("account", format!("持久化刷新后的 QAD 证书提示失败：{err}"));
        }
    }

    pub(super) fn client_for_current_certs(&self) -> MobileServerClient {
        let pem = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            match &guard.session {
                Some(session) if discovered_matches_session(&guard, session) => session
                    .relay_quic_cert_pem
                    .clone()
                    .or_else(|| guard.discovered_cert_pem.clone()),
                Some(session) => session.relay_quic_cert_pem.clone(),
                None => guard.discovered_cert_pem.clone(),
            }
        };
        self.client_for_cert_pem(pem.as_deref())
    }

    /// 注册中继只使用 staged 值或同服本地地址，避免把会话 A 的中继注册到服务器 B。
    fn registration_relay_url(
        &self,
        stored: &StoredMobileAccount,
        local_addr: &PeerAddress,
    ) -> Option<String> {
        if let Some(relay_url) = &stored.relay_url {
            return Some(relay_url.clone());
        }
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let may_use_local = match &guard.session {
            Some(session) => same_server_url(&session.server_url, &stored.server_url),
            None => guard
                .discovered_server_url
                .as_deref()
                .is_none_or(|url| same_server_url(url, &stored.server_url)),
        };
        if may_use_local {
            local_addr.relay_url.clone()
        } else {
            None
        }
    }

    /// 同步使用 staged account 的证书；只有同服且 staged 没有证书时才回退到 discovered 元数据。
    pub(super) fn client_for_stored_account(
        &self,
        stored: &StoredMobileAccount,
    ) -> MobileServerClient {
        let pem = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if stored.relay_quic_cert_pem.is_some() {
                stored.relay_quic_cert_pem.clone()
            } else {
                let discovered_matches = match &guard.session {
                    Some(session) => {
                        same_server_url(&session.server_url, &stored.server_url)
                            && discovered_matches_session(&guard, session)
                    }
                    None => guard
                        .discovered_server_url
                        .as_deref()
                        .is_some_and(|url| same_server_url(url, &stored.server_url)),
                };
                if discovered_matches {
                    guard.discovered_cert_pem.clone()
                } else {
                    stored.relay_quic_cert_pem.clone()
                }
            }
        };
        self.client_for_cert_pem(pem.as_deref())
    }

    fn client_for_cert_pem(&self, pem: Option<&str>) -> MobileServerClient {
        let extra_der = parse_pem_certs_to_der(pem);
        MobileServerClient::new(&extra_der).unwrap_or_else(|_| self.api.clone())
    }
}

#[cfg(test)]
pub(super) mod tests;
