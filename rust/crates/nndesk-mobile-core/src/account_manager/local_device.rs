//! 本机移动设备名称的服务端优先写回与本地持久化协调：
//! - 已登录时先 `PATCH /api/v1/devices/{local_endpoint}`，仅成功后落盘本地 `settings.device_name`；
//! - 注册/同步返回服务端权威名称时只单向拉回本地设置，不反向触发注册或同步形成回写环。
//!
//! @author kongweiguang

use std::sync::{Arc, Mutex};

use nndesk_application::{
    AppError, is_placeholder_device_name,
    ports::storage::{AppSettings, SettingsStore},
};
use nndesk_infrastructure::TomlSettingsStore;

use super::{AccountIdentityState, AccountOperationContext, MobileAccountManager};
use crate::{error::MobileError, server_client::PatchMobileDeviceRequest};

/// 本地设备名称持久化端口：隔离账号层与 `MobileCoreRuntime` 的 TOML 设置缓存，便于测试注入。
#[async_trait::async_trait]
pub(crate) trait LocalDeviceNameStore: Send + Sync {
    /// 将已经过规范化校验的本机名称原子写入设置并刷新运行时缓存，不触发任何服务端回写。
    async fn persist_local_device_name(&self, name: &str) -> Result<(), MobileError>;
}

/// 运行时设置存储适配器：通过乐观 `revision` CAS 仅更新 `settings.device_name` 并同步内存缓存。
pub(crate) struct RuntimeLocalDeviceNameStore {
    settings_store: Arc<TomlSettingsStore>,
    cached_settings: Arc<Mutex<AppSettings>>,
}

impl RuntimeLocalDeviceNameStore {
    /// 绑定共享的 TOML 设置存储与运行时设置缓存。
    pub(crate) fn new(
        settings_store: Arc<TomlSettingsStore>,
        cached_settings: Arc<Mutex<AppSettings>>,
    ) -> Self {
        Self {
            settings_store,
            cached_settings,
        }
    }
}

#[async_trait::async_trait]
impl LocalDeviceNameStore for RuntimeLocalDeviceNameStore {
    /// 仅修改设备名并原子保存；遇到其他设置并发保存导致的版本冲突时重读重试，避免覆盖他人偏好。
    async fn persist_local_device_name(&self, name: &str) -> Result<(), MobileError> {
        let clean = normalize_required_local_device_name(name)?;
        for attempt in 0..3 {
            let mut current = match self.settings_store.load().await {
                Ok(settings) => settings,
                Err(_) => self
                    .cached_settings
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone(),
            };
            if current.device_name == clean {
                *self
                    .cached_settings
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = current;
                return Ok(());
            }
            let expected_revision = current.revision;
            current.device_name = clean.clone();
            match self
                .settings_store
                .save_if_revision_matches(&current, expected_revision)
                .await
            {
                Ok(saved) => {
                    *self
                        .cached_settings
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = saved;
                    return Ok(());
                }
                Err(AppError::Conflict(_)) if attempt < 2 => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Err(MobileError::Conflict {
            reason: "本机设备名称保存时设置版本持续冲突，请稍后重试".to_owned(),
        })
    }
}

/// 校验显式重命名的本机设备名：去除首尾空白，拒绝空串和超过 64 字符的输入。
pub(crate) fn normalize_required_local_device_name(raw: &str) -> Result<String, MobileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MobileError::invalid_arg("本机设备名称不能为空"));
    }
    if trimmed.chars().count() > 64 {
        return Err(MobileError::invalid_arg("本机设备名称不能超过 64 个字符"));
    }
    Ok(trimmed.to_string())
}

/// 服务端权威名称仅在非空且非占位名（UUID/短码/默认占位）时允许回拉，防止占位值污染本地设置。
pub(super) fn authoritative_pulled_device_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_placeholder_device_name(trimmed) {
        return None;
    }
    Some(trimmed.chars().take(64).collect())
}

impl MobileAccountManager {
    /// 统一持久化本机设备名；未注入设置存储（如轻量单元测试）时保持无副作用成功。
    pub(crate) async fn persist_local_device_name(&self, name: &str) -> Result<(), MobileError> {
        let Some(store) = self.local_name_store.as_ref() else {
            return Ok(());
        };
        store.persist_local_device_name(name).await
    }

    /// 将服务端在注册/设备列表中返回的权威本机名称单向写回本地设置，失败只记诊断不破坏账号同步。
    pub(crate) async fn persist_pulled_local_device_name(&self, name: &str) {
        if let Err(err) = self.persist_local_device_name(name).await {
            self.diagnostics
                .record("account", format!("回写服务端权威本机设备名失败：{err}"));
        }
    }

    /// 在操作入口捕获本机改名上下文，之后等待锁、PATCH 和本地持久化都使用同一会话。
    pub async fn rename_local_device(&self, new_name: String) -> Result<String, MobileError> {
        let clean_name = normalize_required_local_device_name(&new_name)?;
        let context = self.capture_operation_context().await;
        self.rename_local_device_with_context(clean_name, &context)
            .await
    }

    /// 已捕获上下文的本机改名实现；取锁后双重校验，Pending 身份绝不回退本地写分支。
    pub(crate) async fn rename_local_device_with_context(
        &self,
        clean_name: String,
        context: &AccountOperationContext,
    ) -> Result<String, MobileError> {
        let _sync = self.sync_lock.lock().await;
        self.ensure_operation_context_current(context).await?;
        match &context.identity {
            AccountIdentityState::SignedOut => {
                let _op = self.session_op_lock.lock().await;
                self.ensure_operation_context_current_locked(context)?;
                self.persist_local_device_name(&clean_name).await?;
                return Ok(clean_name);
            }
            AccountIdentityState::SignedIn(_) => {}
        }

        let session = context
            .session
            .clone()
            .ok_or_else(|| MobileError::AuthFailed {
                reason: "尚未登录自建服务器账号".to_string(),
            })?;
        let client = self.client_for_stored_account(&session);
        let request = PatchMobileDeviceRequest {
            name: Some(clean_name.clone()),
            ..PatchMobileDeviceRequest::default()
        };
        let dto = match client
            .patch_device(
                &session.server_url,
                &session.token,
                self.local_endpoint.as_str(),
                &request,
            )
            .await
        {
            Ok(dto) => dto,
            Err(err) => {
                if matches!(err, MobileError::AuthFailed { .. }) {
                    self.expire_session_if_token_matches(context.generation, &session.token)
                        .await;
                }
                return Err(err);
            }
        };
        let _op = self.session_op_lock.lock().await;
        self.ensure_operation_context_current_locked(context)?;
        let canonical = {
            let server_name = dto.name.trim();
            if server_name.is_empty() {
                clean_name
            } else {
                server_name.chars().take(64).collect()
            }
        };
        self.persist_local_device_name(&canonical).await?;
        Ok(canonical)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_required_name_trims_rejects_blank_and_over_64_chars() {
        assert_eq!(
            normalize_required_local_device_name("  My Phone  ").unwrap(),
            "My Phone"
        );
        assert!(matches!(
            normalize_required_local_device_name("   "),
            Err(MobileError::InvalidArgument { .. })
        ));
        assert_eq!(
            normalize_required_local_device_name(&"机".repeat(64))
                .unwrap()
                .chars()
                .count(),
            64
        );
        assert!(matches!(
            normalize_required_local_device_name(&"机".repeat(65)),
            Err(MobileError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn authoritative_pullback_skips_blank_placeholder_and_truncates() {
        assert_eq!(
            authoritative_pulled_device_name("  Studio Phone "),
            Some("Studio Phone".to_owned())
        );
        assert_eq!(authoritative_pulled_device_name("   "), None);
        assert_eq!(authoritative_pulled_device_name("NNDesk-Host"), None);
        assert_eq!(authoritative_pulled_device_name("未命名设备"), None);
        assert!(!authoritative_pulled_device_name(&"a".repeat(32)).is_some());
        assert_eq!(
            authoritative_pulled_device_name(&"名".repeat(80))
                .unwrap()
                .chars()
                .count(),
            64
        );
    }
}
