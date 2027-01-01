//! 移动端自建服务器账号会话管理与受控主机同步协调器（`MobileAccountManager`）：
//! - 通过 `EncryptedSecretVault` 加密保存与恢复 Bearer Token 及 QAD 证书固定信息；
//! - 登录/同步时自动上报 `os = "ios" | "android", role = "controller"`；
//! - 设备列表同步、过滤与 Vault 凭据持久化辅助逻辑拆入 `account_manager/device_sync.rs`，保持单文件 <= 490 行。
//!
//! @author kongweiguang

mod device_sync;
mod discovery;
mod local_device;
mod logout;
mod mutations;
mod operation_context;
mod recovery;
#[cfg(test)]
mod session_mutation_regression_tests;
#[cfg(test)]
mod session_regression_tests;
#[cfg(test)]
mod session_test_support;

pub(crate) use local_device::{LocalDeviceNameStore, RuntimeLocalDeviceNameStore};
pub(crate) use operation_context::{AccountIdentityState, AccountOperationContext};

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use discovery::discovery_hint;
use nndesk_application::ports::{
    storage::{DeviceRepository, SecretVault},
    transport::PeerAddress,
};
use nndesk_domain::{AccountScope, CloudControllerEntry, EndpointIdentity};
use nndesk_infrastructure::{EncryptedSecretVault, SqliteDeviceRepository};
use nndesk_transport::CustomRelayHint;
use serde::{Deserialize, Serialize};

use crate::{
    error::MobileError,
    security_adapter::DiagnosticLogBuffer,
    server_client::{MobileServerClient, ServerNatDiscoveryDto, normalize_registration_mode},
    types::{MobileAccountSnapshot, MobileServerProbe},
};

pub(super) const MOBILE_ACCOUNT_VAULT_KEY: &str = "nndesk/mobile/account/session/v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredMobileAccount {
    pub(super) server_url: String,
    pub(super) user_id: String,
    pub(super) username: String,
    pub(super) token: String,
    pub(super) relay_url: Option<String>,
    #[serde(default)]
    pub(super) relay_quic_port: Option<u16>,
    #[serde(default)]
    pub(super) relay_stun_ports: Option<[u16; 2]>,
    #[serde(default)]
    pub(super) relay_quic_cert_pem: Option<String>,
    #[serde(default)]
    pub(super) nat_discovery: Option<ServerNatDiscoveryDto>,
    #[serde(default)]
    pub(super) synced_host_count: usize,
    #[serde(default)]
    pub(super) last_synced_unix_secs: Option<i64>,
    #[serde(default)]
    pub(super) trusted_host_endpoints: Vec<String>,
}

#[derive(Default)]
pub(super) struct AccountMemoryState {
    pub(super) session: Option<StoredMobileAccount>,
    /// 健康元数据所属的自建服；禁止把另一台服务器的中继混入当前会话。
    pub(super) discovered_server_url: Option<String>,
    pub(super) discovered_relay_url: Option<String>,
    pub(super) discovered_quic_port: Option<u16>,
    pub(super) discovered_stun_ports: Option<[u16; 2]>,
    pub(super) discovered_nat_discovery: Option<ServerNatDiscoveryDto>,
    pub(super) discovered_cert_pem: Option<String>,
    pub(super) last_synced_unix_secs: Option<i64>,
    pub(super) synced_host_count: usize,
    pub(super) peer_hints: HashMap<String, PeerAddress>,
    pub(super) trusted_host_endpoints: HashSet<String>,
    pub(super) cloud_controllers: Vec<CloudControllerEntry>,
    pub(super) cloud_host_endpoints: Vec<EndpointIdentity>,
}

/// 比较自建服 URL 时忽略首尾空白及末尾斜杠，避免同服元数据被误判为跨服数据。
pub(super) fn same_server_url(left: &str, right: &str) -> bool {
    left.trim()
        .trim_end_matches('/')
        .eq_ignore_ascii_case(right.trim().trim_end_matches('/'))
}

/// 只有健康元数据与当前会话属于同一自建服时，才允许它作为当前会话的补充中继提示。
pub(super) fn discovered_matches_session(
    state: &AccountMemoryState,
    session: &StoredMobileAccount,
) -> bool {
    state
        .discovered_server_url
        .as_deref()
        .is_some_and(|url| same_server_url(url, &session.server_url))
}

/// 移动端账号同步与云端节点寻址提示协调器。
pub struct MobileAccountManager {
    pub(super) api: MobileServerClient,
    pub(super) vault: Arc<dyn SecretVault>,
    pub(super) device_repo: Arc<dyn DeviceRepository>,
    pub(super) diagnostics: Arc<DiagnosticLogBuffer>,
    pub(super) local_endpoint: EndpointIdentity,
    pub(super) client_os: String,
    /// 同一管理器内的设备/Vault 补偿事务串行执行，避免并发同步覆盖彼此的回滚快照。
    pub(super) sync_lock: tokio::sync::Mutex<()>,
    /// 串行化会话提交、登出与健康元数据持久化，阻止延迟响应覆盖新账号。
    pub(super) session_op_lock: tokio::sync::Mutex<()>,
    /// 仅串行化登录、注册、恢复和登出生命周期，确保新登录等待旧会话远端清理完成。
    pub(crate) lifecycle_lock: tokio::sync::Mutex<()>,
    pub(super) session_generation: AtomicU64,
    pub(super) state: Mutex<AccountMemoryState>,
    /// 本机设备名持久化端口；由运行时注入以同步 `settings.toml` 与内存缓存，轻量测试可缺省。
    pub(super) local_name_store: Option<Arc<dyn LocalDeviceNameStore>>,
}

impl MobileAccountManager {
    /// 创建绑定指定主控操作系统标签（`"ios"` 或 `"android"`）的账号管理器实例。
    pub fn new(
        vault: Arc<EncryptedSecretVault>,
        device_repo: Arc<SqliteDeviceRepository>,
        diagnostics: Arc<DiagnosticLogBuffer>,
        local_endpoint: EndpointIdentity,
        client_os: String,
    ) -> Result<Self, MobileError> {
        Ok(Self {
            api: MobileServerClient::new(&[])?,
            vault,
            device_repo,
            diagnostics,
            local_endpoint,
            client_os,
            sync_lock: tokio::sync::Mutex::new(()),
            session_op_lock: tokio::sync::Mutex::new(()),
            lifecycle_lock: tokio::sync::Mutex::new(()),
            session_generation: AtomicU64::new(0),
            state: Mutex::new(AccountMemoryState::default()),
            local_name_store: None,
        })
    }

    /// 注入运行时设置存储适配器，使本机重命名与权威名称回拉可原子更新 `settings.device_name`。
    pub(crate) fn with_local_device_name_store(
        mut self,
        store: Arc<dyn LocalDeviceNameStore>,
    ) -> Self {
        self.local_name_store = Some(store);
        self
    }

    /// 读取当前会话代次；登出、401 失效与新账号提交都会推进代次。
    pub(crate) fn current_generation(&self) -> u64 {
        self.session_generation.load(Ordering::SeqCst)
    }

    /// 返回当前账号设备与云端主控条目的只读副本，供“更多”页纯展示折叠。
    pub fn more_projection_snapshot(&self) -> (Vec<EndpointIdentity>, Vec<CloudControllerEntry>) {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        (
            guard.cloud_host_endpoints.clone(),
            guard.cloud_controllers.clone(),
        )
    }

    /// 冷启动阶段直接从加密保险库读取上次已登录账号缓存的自建中继 URL 与 QAD 证书固定提示，
    /// 供 `MobileTransportHub::bind_initial` 在首次绑定 UDP 端点前注入，避免冷启动首轮 QAD TLS 握手失败。
    /// 冷启动按缓存的中继地址还原 STUN 提示，兼容缺少端口的旧账号记录。
    pub(crate) async fn load_cached_relay_from_vault(
        vault: &EncryptedSecretVault,
    ) -> (Option<String>, CustomRelayHint) {
        let Ok(Some(raw)) = vault.load_secret(MOBILE_ACCOUNT_VAULT_KEY).await else {
            return (None, CustomRelayHint::default());
        };
        let Ok(stored) = serde_json::from_slice::<StoredMobileAccount>(&raw) else {
            return (None, CustomRelayHint::default());
        };
        let hint = discovery_hint(
            stored.relay_url.as_deref(),
            stored.relay_stun_ports,
            stored.relay_quic_cert_pem.as_deref(),
            stored.nat_discovery.as_ref(),
        );
        (stored.relay_url, hint)
    }

    /// 返回当前账号登录与同步状态只读快照。
    pub fn snapshot(&self) -> MobileAccountSnapshot {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(sess) = &guard.session else {
            return MobileAccountSnapshot::default();
        };
        let mode_note = "同账号免密已就绪";
        let use_discovered = discovered_matches_session(&guard, sess);
        let relay_url = sess.relay_url.clone().or_else(|| {
            if use_discovered {
                guard.discovered_relay_url.clone()
            } else {
                None
            }
        });
        let relay_quic_port = sess.relay_quic_port.or(if use_discovered {
            guard.discovered_quic_port
        } else {
            None
        });
        MobileAccountSnapshot {
            signed_in: true,
            username: Some(sess.username.clone()),
            server_url: sess.server_url.clone(),
            sync_summary: format!("已同步 {} 台电脑 · {}", guard.synced_host_count, mode_note),
            synced_host_count: guard.synced_host_count as i32,
            last_synced_unix_secs: guard.last_synced_unix_secs,
            advertised_relay_url: relay_url,
            relay_quic_port: relay_quic_port.map(i32::from),
        }
    }

    /// 提取自建服务器通告的自定义中继 URL 与 QAD 证书提示，供 Iroh 端点热切换使用。
    /// STUN 域名留给端点绑定时解析，避免在账号状态锁内等待 DNS。
    pub fn advertised_custom_relay(&self) -> (Option<String>, CustomRelayHint) {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (relay_url, stun_ports, cert_pem, nat_discovery) = if let Some(session) = &guard.session
        {
            if discovered_matches_session(&guard, session) {
                (
                    session
                        .relay_url
                        .clone()
                        .or_else(|| guard.discovered_relay_url.clone()),
                    session.relay_stun_ports.or(guard.discovered_stun_ports),
                    session
                        .relay_quic_cert_pem
                        .as_deref()
                        .or(guard.discovered_cert_pem.as_deref()),
                    session.nat_discovery.as_ref(),
                )
            } else {
                (
                    session.relay_url.clone(),
                    session.relay_stun_ports,
                    session.relay_quic_cert_pem.as_deref(),
                    session.nat_discovery.as_ref(),
                )
            }
        } else {
            (
                guard.discovered_relay_url.clone(),
                guard.discovered_stun_ports,
                guard.discovered_cert_pem.as_deref(),
                guard.discovered_nat_discovery.as_ref(),
            )
        };
        let hint = discovery_hint(relay_url.as_deref(), stun_ports, cert_pem, nat_discovery);
        (relay_url, hint)
    }

    /// 查询某远端节点是否属于当前已登录账号下的受信任主机，以及其云端缓存寻址提示。
    pub fn lookup_peer_context(&self, endpoint_id: &str) -> (Option<PeerAddress>, bool) {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let hint = guard.peer_hints.get(endpoint_id).cloned();
        let trusted = guard
            .session
            .as_ref()
            .is_some_and(|session| !session.user_id.trim().is_empty())
            && guard.trusted_host_endpoints.contains(endpoint_id);
        (hint, trusted)
    }

    /// 探测自建服务器 `/api/v1/health` 连通性与延迟，并缓存及按需持久化发现的中继证书提示。
    pub async fn probe_server(&self, server_url: &str) -> Result<MobileServerProbe, MobileError> {
        let normalized = MobileServerClient::normalize_base_url(server_url)?;
        let generation = self.current_generation();
        let client = self.client_for_current_certs();
        let (health, latency_ms) = client.health(&normalized).await?;
        self.record_health_metadata_and_persist(&health, Some(&normalized), Some(generation))
            .await;
        let relay_status = match (&health.relay_url, health.relay_quic_port) {
            (Some(url), Some(port)) => format!("中继就绪：{url}（QAD UDP {port}）"),
            (Some(url), None) => format!("中继就绪：{url}"),
            (None, _) => "纯目录模式（未开启内嵌中继）".to_owned(),
        };
        Ok(MobileServerProbe {
            latency_ms: latency_ms.min(i32::MAX as u32) as i32,
            server_version: health.version,
            registration_mode: normalize_registration_mode(&health.registration_mode).to_owned(),
            relay_status,
            relay_url: health.relay_url,
            relay_quic_port: health.relay_quic_port.map(i32::from),
        })
    }

    /// 登录自建服账号并暂存凭据；只有后续注册、同步和 Vault 持久化全部成功才提交会话。
    pub(crate) async fn authenticate_login(
        &self,
        server_url: &str,
        username: &str,
        password: &str,
        expected_generation: u64,
    ) -> Result<StoredMobileAccount, MobileError> {
        let clean_url = MobileServerClient::normalize_base_url(server_url)?;
        if self.current_generation() != expected_generation {
            return Err(MobileError::Cancelled {
                reason: "账号会话已切换或退出，已丢弃过期登录请求".to_owned(),
            });
        }
        let client = self.client_for_current_certs();
        let auth = client.login_account(&clean_url, username, password).await?;
        self.stage_authenticated_account(&clean_url, auth, expected_generation)
            .await
    }

    /// 注册自建服新账号并暂存凭据；提交时机与登录共用同一条事务边界。
    pub(crate) async fn authenticate_register(
        &self,
        server_url: &str,
        username: &str,
        password: &str,
        invite_code: Option<&str>,
        expected_generation: u64,
    ) -> Result<StoredMobileAccount, MobileError> {
        let clean_url = MobileServerClient::normalize_base_url(server_url)?;
        if self.current_generation() != expected_generation {
            return Err(MobileError::Cancelled {
                reason: "账号会话已切换或退出，已丢弃过期注册请求".to_owned(),
            });
        }
        let client = self.client_for_current_certs();
        let auth = client
            .register_account(&clean_url, username, password, invite_code)
            .await?;
        self.stage_authenticated_account(&clean_url, auth, expected_generation)
            .await
    }

    /// 立即清空全部会话相关内存态，但保留设备簿中的本地设备与来源标记。
    pub(super) fn revoke_memory_session(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.session = None;
        guard.discovered_server_url = None;
        guard.discovered_relay_url = None;
        guard.discovered_quic_port = None;
        guard.discovered_stun_ports = None;
        guard.discovered_nat_discovery = None;
        guard.discovered_cert_pem = None;
        guard.synced_host_count = 0;
        guard.last_synced_unix_secs = None;
        guard.peer_hints.clear();
        guard.trusted_host_endpoints.clear();
        guard.cloud_controllers.clear();
        guard.cloud_host_endpoints.clear();
    }

    /// 当前代次仍有效时立即撤销内存会话、Vault 凭据与账号设备关联缓存；调用方须持有 `session_op_lock`。
    async fn expire_session_locked(&self, scope: Option<AccountScope>) {
        self.revoke_memory_session();
        self.session_generation.fetch_add(1, Ordering::SeqCst);
        if let Some(scope) = &scope
            && let Err(err) = self.device_repo.clear_account_scope(scope).await
        {
            self.diagnostics
                .record("account", format!("清理失效账号设备关联失败：{err}"));
        }
        let _ = self.vault.delete_secret(MOBILE_ACCOUNT_VAULT_KEY).await;
    }

    /// 仅当代次与令牌仍匹配时将 401 会话判为失效，防止延迟 401 清除新登录账号。
    pub(super) async fn expire_session_if_token_matches(
        &self,
        generation: u64,
        token: &str,
    ) -> bool {
        let _op = self.session_op_lock.lock().await;
        if self.current_generation() != generation {
            return false;
        }
        let scope = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let Some(session) = guard.session.as_ref().filter(|s| s.token == token) else {
                return false;
            };
            let id = session.user_id.trim();
            (!id.is_empty()).then(|| AccountScope::new(session.server_url.clone(), id))
        };
        self.expire_session_locked(scope).await;
        true
    }

    /// 同步请求收到 401 时按发起时捕获的代次失效当前会话，防止延迟响应误伤已切换的新登录。
    pub(crate) async fn expire_session_if_generation(&self, expected_generation: u64) -> bool {
        let _op = self.session_op_lock.lock().await;
        if self.current_generation() != expected_generation {
            return false;
        }
        let scope = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let Some(session) = guard.session.as_ref() else {
                return false;
            };
            let id = session.user_id.trim();
            (!id.is_empty()).then(|| AccountScope::new(session.server_url.clone(), id))
        };
        self.expire_session_locked(scope).await;
        true
    }
}
