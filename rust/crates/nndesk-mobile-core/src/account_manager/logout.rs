//! 登出生命周期：先失效本地旧会话，等待在途同步结束，再按旧凭据执行远端清理并返回分段结果。
//!
//! @author kongweiguang

use std::sync::atomic::Ordering;

use nndesk_domain::AccountScope;

use super::{MOBILE_ACCOUNT_VAULT_KEY, MobileAccountManager};
use crate::{error::MobileError, types::MobileLogoutResult};

impl MobileAccountManager {
    /// 退出账号登录：先失效旧会话并清理本地，再等待旧同步释放设备锁，最后用旧凭据远端清理。
    ///
    /// 锁顺序设计：生命周期锁串行化登录/登出；本地失效阶段持有 `session_op_lock` 但不等待
    /// `sync_lock`，随后释放会话锁再持有 `sync_lock` 执行 HTTP，避免与 `sync -> session` 提交路径死锁。
    pub async fn logout(&self) -> Result<MobileLogoutResult, MobileError> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        let (session, client, local_error) = {
            let _op = self.session_op_lock.lock().await;
            let (session, scope) = {
                let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                let session = guard.session.clone();
                let scope = session.as_ref().and_then(|sess| {
                    let id = sess.user_id.trim();
                    (!id.is_empty()).then(|| AccountScope::new(sess.server_url.clone(), id))
                });
                (session, scope)
            };
            // 必须在撤销 discovered 证书前构造旧会话客户端，远端请求全程只使用旧凭据。
            let client = session
                .as_ref()
                .map(|stored| self.client_for_stored_account(stored));
            self.revoke_memory_session();
            self.session_generation.fetch_add(1, Ordering::SeqCst);
            let mut errors = Vec::new();
            if let Err(err) = self.vault.delete_secret(MOBILE_ACCOUNT_VAULT_KEY).await {
                errors.push(format!("本地凭据清理失败：{err}"));
            }
            if let Some(scope) = &scope
                && let Err(err) = self.device_repo.clear_account_scope(scope).await
            {
                errors.push(format!("本地账号设备关联清理失败：{err}"));
            }
            let local_error = (!errors.is_empty()).then(|| errors.join("；"));
            (session, client, local_error)
        };

        // 旧注册/同步可能已在 HTTP 飞行中；必须等它完整结束，DELETE 才能成为最后一次旧会话写操作。
        let _sync = self.sync_lock.lock().await;
        let mut result = MobileLogoutResult {
            local_cleared: local_error.is_none(),
            local_error,
            ..MobileLogoutResult::default()
        };
        if let (Some(sess), Some(client)) = (session, client) {
            result.remote_unbind_attempted = true;
            match client
                .delete_device_idempotent(
                    &sess.server_url,
                    &sess.token,
                    self.local_endpoint.as_str(),
                )
                .await
            {
                Ok(()) => result.remote_unbind_succeeded = true,
                Err(err) => result.remote_unbind_error = Some(err.to_string()),
            }
            result.token_logout_attempted = true;
            match client.logout(&sess.server_url, &sess.token).await {
                Ok(()) => result.token_logout_succeeded = true,
                Err(err) => result.token_logout_error = Some(err.to_string()),
            }
        }

        let remote_confirmed = (!result.remote_unbind_attempted || result.remote_unbind_succeeded)
            && (!result.token_logout_attempted || result.token_logout_succeeded);
        if result.local_cleared && remote_confirmed {
            self.diagnostics.record(
                "account",
                "已退出自建服账号，本地清理、远端解绑和令牌注销结果均已确认",
            );
        } else {
            self.diagnostics.record(
                "account",
                "本机会话已失效，但本地清理、远端免密信任撤销或令牌注销尚未完全确认",
            );
        }
        Ok(result)
    }
}
