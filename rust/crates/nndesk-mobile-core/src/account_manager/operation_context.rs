//! 账号身份两态与设备操作上下文：入口捕获后，等待锁、HTTP 和本地提交必须沿用同一份凭据。
//!
//! @author kongweiguang

use nndesk_domain::AccountScope;

use super::{AccountMemoryState, MobileAccountManager, StoredMobileAccount};
use crate::error::MobileError;

/// 账号身份两态：`StoredMobileAccount.user_id` 已为必填字段，不再保留身份待补齐中间态。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AccountIdentityState {
    SignedOut,
    SignedIn(AccountScope),
}

/// 设备操作入口捕获的完整身份上下文；等待锁、HTTP 和本地提交都必须沿用这一份凭据。
#[derive(Clone)]
pub(crate) struct AccountOperationContext {
    pub(crate) identity: AccountIdentityState,
    pub(crate) generation: u64,
    pub(crate) session: Option<StoredMobileAccount>,
}

/// 本地设备写操作同时持有设备锁和会话提交锁，防止校验后发生账号切换。
pub(crate) struct LocalOperationGuard<'a> {
    _sync: tokio::sync::MutexGuard<'a, ()>,
    _session_op: tokio::sync::MutexGuard<'a, ()>,
}

impl MobileAccountManager {
    /// 返回当前账号身份状态。
    pub(crate) fn account_identity_state(&self) -> AccountIdentityState {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        Self::identity_state_from(&guard)
    }

    /// 返回当前已登录的账号范围。
    pub fn active_account_scope(&self) -> Option<AccountScope> {
        match self.account_identity_state() {
            AccountIdentityState::SignedIn(scope) => Some(scope),
            AccountIdentityState::SignedOut => None,
        }
    }

    /// 在会话提交锁内一致捕获代次、身份和凭据，避免读到跨提交的混合上下文。
    pub(crate) async fn capture_operation_context(&self) -> AccountOperationContext {
        let _op = self.session_op_lock.lock().await;
        self.capture_operation_context_locked()
    }

    /// 取设备锁后再次校验原始上下文；仅本地写操作需要把两个守卫保持到提交结束。
    pub(crate) async fn lock_local_operation(
        &self,
        context: &AccountOperationContext,
    ) -> Result<LocalOperationGuard<'_>, MobileError> {
        let sync = self.sync_lock.lock().await;
        let session_op = self.session_op_lock.lock().await;
        self.ensure_operation_context_current_locked(context)?;
        Ok(LocalOperationGuard {
            _sync: sync,
            _session_op: session_op,
        })
    }

    /// 在持有 `session_op_lock` 时调用，检查代次、身份三态和令牌是否仍属于原操作。
    pub(crate) fn ensure_operation_context_current_locked(
        &self,
        context: &AccountOperationContext,
    ) -> Result<(), MobileError> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let identity_matches = Self::identity_state_from(&guard) == context.identity;
        let session_matches = match (&context.session, guard.session.as_ref()) {
            (None, None) => true,
            (Some(expected), Some(current)) => {
                expected.server_url == current.server_url
                    && expected.token == current.token
                    && expected.user_id == current.user_id
            }
            _ => false,
        };
        if self.current_generation() == context.generation && identity_matches && session_matches {
            return Ok(());
        }
        Err(MobileError::Cancelled {
            reason: "账号会话已切换或退出，已取消过期设备操作".to_string(),
        })
    }

    /// 跨挂起前校验上下文；锁顺序始终为 `sync_lock -> session_op_lock`，绝不反向嵌套。
    pub(crate) async fn ensure_operation_context_current(
        &self,
        context: &AccountOperationContext,
    ) -> Result<(), MobileError> {
        let _op = self.session_op_lock.lock().await;
        self.ensure_operation_context_current_locked(context)
    }

    /// 调用方已持有会话锁时使用，保证代次与凭据来自同一个提交边界。
    fn capture_operation_context_locked(&self) -> AccountOperationContext {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        AccountOperationContext {
            identity: Self::identity_state_from(&guard),
            generation: self.current_generation(),
            session: guard.session.clone(),
        }
    }

    /// 只根据当前会话推导身份；`user_id` 为必填字段，空白视为未登录。
    fn identity_state_from(guard: &AccountMemoryState) -> AccountIdentityState {
        let Some(session) = guard.session.as_ref() else {
            return AccountIdentityState::SignedOut;
        };
        let user_id = session.user_id.trim();
        if user_id.is_empty() {
            return AccountIdentityState::SignedOut;
        }
        AccountIdentityState::SignedIn(AccountScope::new(session.server_url.clone(), user_id))
    }
}
