//! Vault 会话水合与启动校验。
//!
//! @author kongweiguang

use nndesk_domain::EndpointIdentity;

use super::{MOBILE_ACCOUNT_VAULT_KEY, MobileAccountManager, StoredMobileAccount};
use crate::error::MobileError;

impl MobileAccountManager {
    /// 冷启动阶段从加密保险库同步预热已保存的账号登录态与上次校验通过的同账号免密主机集合（零网络 I/O）。
    /// 在同一状态锁下恢复中继和 NAT 发现数据，保持离线时的提示一致。
    pub async fn hydrate_cached_session_from_vault(&self) -> bool {
        let Ok(Some(raw)) = self.vault.load_secret(MOBILE_ACCOUNT_VAULT_KEY).await else {
            return false;
        };
        let Ok(stored) = serde_json::from_slice::<StoredMobileAccount>(&raw) else {
            let _ = self.vault.delete_secret(MOBILE_ACCOUNT_VAULT_KEY).await;
            return false;
        };
        if stored.user_id.trim().is_empty() {
            let _ = self.vault.delete_secret(MOBILE_ACCOUNT_VAULT_KEY).await;
            return false;
        }
        // 与操作上下文捕获使用同一提交锁，避免水合会话与设备操作读到混合代次。
        let _op = self.session_op_lock.lock().await;
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.discovered_relay_url = stored.relay_url.clone();
        guard.discovered_server_url = Some(stored.server_url.clone());
        guard.discovered_quic_port = stored.relay_quic_port;
        guard.discovered_stun_ports = stored.relay_stun_ports;
        guard.discovered_nat_discovery = stored.nat_discovery.clone();
        guard.discovered_cert_pem = stored.relay_quic_cert_pem.clone();
        guard.synced_host_count = stored.synced_host_count;
        guard.last_synced_unix_secs = stored.last_synced_unix_secs;
        guard.cloud_controllers.clear();
        guard.cloud_host_endpoints.clear();
        guard.peer_hints.clear();
        guard.trusted_host_endpoints.clear();
        for ep in &stored.trusted_host_endpoints {
            if let Ok(parsed) = EndpointIdentity::parse(ep) {
                guard
                    .trusted_host_endpoints
                    .insert(parsed.as_str().to_string());
            }
        }
        guard.session = Some(stored);
        true
    }

    /// 启动时从加密保险库静默恢复并校验已保存的账号会话、刷新 `/api/v1/health` 证书固定元数据并写回保险库。
    pub async fn restore_and_verify_saved_session(&self) -> bool {
        let generation = self.current_generation();
        let existing = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.session.clone()
        };
        let stored = match existing {
            Some(sess) => sess,
            None => {
                if !self.hydrate_cached_session_from_vault().await {
                    return false;
                }
                let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                let Some(sess) = guard.session.clone() else {
                    return false;
                };
                sess
            }
        };
        let client = self.client_for_stored_account(&stored);
        match client.me(&stored.server_url, &stored.token).await {
            Ok(_me) => {
                if self.current_generation() != generation {
                    return false;
                }
                if let Ok((health, _)) = client.health(&stored.server_url).await {
                    self.record_health_metadata_and_persist(
                        &health,
                        Some(&stored.server_url),
                        Some(generation),
                    )
                    .await;
                }
                self.current_generation() == generation
            }
            Err(MobileError::AuthFailed { .. }) => {
                if self
                    .expire_session_if_token_matches(generation, &stored.token)
                    .await
                {
                    self.diagnostics
                        .record("account", "已保存的账号令牌失效，已自动退出");
                }
                false
            }
            Err(err) => {
                self.diagnostics
                    .record("account", format!("启动恢复账号暂未连通服务器：{err}"));
                false
            }
        }
    }

    /// 若当前已登录自建服，尽力拉取最新 `/api/v1/health` 并将变更的中继 QAD 元数据持久化至保险库。
    pub async fn refresh_health_metadata_if_signed_in(&self) {
        let generation = self.current_generation();
        let server_url = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.session.as_ref().map(|s| s.server_url.clone())
        };
        let Some(server_url) = server_url else {
            return;
        };
        let client = self.client_for_current_certs();
        if let Ok((health, _)) = client.health(&server_url).await {
            self.record_health_metadata_and_persist(&health, Some(&server_url), Some(generation))
                .await;
        }
    }
}
