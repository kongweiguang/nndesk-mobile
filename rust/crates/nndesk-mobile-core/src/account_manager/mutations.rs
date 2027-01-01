//! 账号范围的服务器优先写回：PATCH/DELETE 成功后才更新 `account_devices` 与内存提示。
//!
//! @author kongweiguang

use chrono::Utc;
use nndesk_application::ports::transport::PeerAddress;
use nndesk_domain::{AccountScope, Device, EndpointIdentity, WakeOnLanConfig};

use super::{
    AccountIdentityState, AccountOperationContext, MobileAccountManager, StoredMobileAccount,
    device_sync::mapping::host_snapshot,
};
use crate::{
    error::MobileError,
    server_client::{MobileServerClient, PatchMobileDeviceRequest, ServerDeviceDto},
};

struct MutationContext {
    operation: AccountOperationContext,
    session: StoredMobileAccount,
    scope: AccountScope,
    client: MobileServerClient,
}

impl MobileAccountManager {
    /// 重命名账号主机：取锁后校验入口上下文，全程使用原会话凭据，成功后才增量更新本地行。
    pub(crate) async fn rename_synced_device(
        &self,
        endpoint_id: &str,
        new_name: String,
        context: &AccountOperationContext,
    ) -> Result<Device, MobileError> {
        let endpoint = EndpointIdentity::parse(endpoint_id)?;
        let _sync = self.sync_lock.lock().await;
        let ctx = self.begin_mutation(context).await?;
        let request = PatchMobileDeviceRequest {
            name: Some(new_name),
            ..PatchMobileDeviceRequest::default()
        };
        let dto = self.patch_remote(&ctx, &endpoint, &request).await?;
        self.commit_patched_host(&ctx, &endpoint, &dto).await
    }

    /// 切换收藏置顶：收藏状态始终以原账号服务端返回值为唯一真值。
    pub(crate) async fn set_synced_device_favorite(
        &self,
        endpoint_id: &str,
        favorite: bool,
        context: &AccountOperationContext,
    ) -> Result<Device, MobileError> {
        let endpoint = EndpointIdentity::parse(endpoint_id)?;
        let _sync = self.sync_lock.lock().await;
        let ctx = self.begin_mutation(context).await?;
        let request = PatchMobileDeviceRequest {
            favorite: Some(favorite),
            ..PatchMobileDeviceRequest::default()
        };
        let dto = self.patch_remote(&ctx, &endpoint, &request).await?;
        self.commit_patched_host(&ctx, &endpoint, &dto).await
    }

    /// 配置或清除主机 WoL：清除时显式发送 JSON `null`，成功后才更新原账号设备行。
    pub(crate) async fn configure_synced_device_wol(
        &self,
        endpoint_id: &str,
        wol: Option<WakeOnLanConfig>,
        context: &AccountOperationContext,
    ) -> Result<Device, MobileError> {
        let endpoint = EndpointIdentity::parse(endpoint_id)?;
        let _sync = self.sync_lock.lock().await;
        let ctx = self.begin_mutation(context).await?;
        let request = match &wol {
            Some(config) => PatchMobileDeviceRequest {
                wol_mac: Some(Some(config.mac_address.to_string())),
                wol_broadcast: Some(Some(config.broadcast_addr.clone())),
                wol_port: Some(Some(config.port)),
                ..PatchMobileDeviceRequest::default()
            },
            None => PatchMobileDeviceRequest {
                wol_mac: Some(None),
                wol_broadcast: Some(None),
                wol_port: Some(None),
                ..PatchMobileDeviceRequest::default()
            },
        };
        let dto = self.patch_remote(&ctx, &endpoint, &request).await?;
        self.commit_patched_host(&ctx, &endpoint, &dto).await
    }

    /// 删除账号主机：服务端 DELETE 成功且上下文仍有效时，才移除原账号关联与信任提示。
    pub(crate) async fn delete_synced_device(
        &self,
        endpoint_id: &str,
        context: &AccountOperationContext,
    ) -> Result<bool, MobileError> {
        let endpoint = EndpointIdentity::parse(endpoint_id)?;
        let _sync = self.sync_lock.lock().await;
        let ctx = self.begin_mutation(context).await?;
        if let Err(err) = ctx
            .client
            .delete_host_device(
                &ctx.session.server_url,
                &ctx.session.token,
                endpoint.as_str(),
            )
            .await
        {
            self.expire_if_auth_failed(&ctx, &err).await;
            return Err(err);
        }
        let _op = self.session_op_lock.lock().await;
        self.ensure_operation_context_current_locked(&ctx.operation)?;
        // 保留同一会话内较新的健康元数据，但范围必须来自入口上下文，绝不能回退读取新账号。
        let mut updated_session = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard
                .session
                .clone()
                .ok_or_else(|| MobileError::Cancelled {
                    reason: "账号会话已失效，已丢弃过期删除结果".to_string(),
                })?
        };
        let scope = ctx.scope.clone();
        let existed_in_scope = self
            .device_repo
            .is_device_in_account_scope(&scope, &endpoint)
            .await
            .unwrap_or(false);
        let matched_trusted = updated_session
            .trusted_host_endpoints
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(endpoint.as_str()));
        updated_session
            .trusted_host_endpoints
            .retain(|candidate| !candidate.eq_ignore_ascii_case(endpoint.as_str()));
        if matched_trusted || existed_in_scope {
            updated_session.synced_host_count = updated_session.synced_host_count.saturating_sub(1);
        }
        let removed = self
            .persist_deleted_account_host(&scope, &endpoint, &updated_session)
            .await?;
        {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.session = Some(updated_session);
            guard.synced_host_count = guard
                .session
                .as_ref()
                .map(|session| session.synced_host_count)
                .unwrap_or(0);
            guard.trusted_host_endpoints.remove(endpoint.as_str());
            guard.peer_hints.remove(endpoint.as_str());
            guard
                .cloud_host_endpoints
                .retain(|candidate| candidate != &endpoint);
        }
        Ok(removed)
    }

    /// 在已持有 `sync_lock` 时由原始上下文构造请求，不在锁后重新读取可能已切换的新会话。
    async fn begin_mutation(
        &self,
        context: &AccountOperationContext,
    ) -> Result<MutationContext, MobileError> {
        self.ensure_operation_context_current(context).await?;
        let session = context
            .session
            .clone()
            .ok_or_else(|| MobileError::AuthFailed {
                reason: "尚未登录自建服务器账号".to_string(),
            })?;
        let scope = match &context.identity {
            AccountIdentityState::SignedIn(scope) => scope.clone(),
            AccountIdentityState::SignedOut => {
                return Err(MobileError::AuthFailed {
                    reason: "尚未登录自建服务器账号".to_string(),
                });
            }
        };
        let client = self.client_for_stored_account(&session);
        Ok(MutationContext {
            operation: context.clone(),
            session,
            scope,
            client,
        })
    }

    /// HTTP 请求只使用 `MutationContext` 中捕获的旧会话地址与令牌。
    async fn patch_remote(
        &self,
        ctx: &MutationContext,
        endpoint: &EndpointIdentity,
        request: &PatchMobileDeviceRequest,
    ) -> Result<ServerDeviceDto, MobileError> {
        match ctx
            .client
            .patch_device(
                &ctx.session.server_url,
                &ctx.session.token,
                endpoint.as_str(),
                request,
            )
            .await
        {
            Ok(dto) => Ok(dto),
            Err(err) => {
                self.expire_if_auth_failed(ctx, &err).await;
                Err(err)
            }
        }
    }

    /// 仅原会话自己的 401 可以失效对应代次，延迟错误不得清理新登录。
    async fn expire_if_auth_failed(&self, ctx: &MutationContext, err: &MobileError) {
        if matches!(err, MobileError::AuthFailed { .. }) {
            self.expire_session_if_token_matches(ctx.operation.generation, &ctx.session.token)
                .await;
        }
    }

    /// 本地提交前在会话锁内再次校验完整上下文，并始终写入原始 `AccountScope`。
    async fn commit_patched_host(
        &self,
        ctx: &MutationContext,
        endpoint: &EndpointIdentity,
        dto: &ServerDeviceDto,
    ) -> Result<Device, MobileError> {
        let response_endpoint = EndpointIdentity::parse(&dto.endpoint_id)?;
        if response_endpoint != *endpoint {
            return Err(MobileError::Protocol {
                reason: "服务端返回的设备标识与写回目标不一致".to_string(),
            });
        }
        let host = host_snapshot(dto, endpoint.clone());
        let _op = self.session_op_lock.lock().await;
        self.ensure_operation_context_current_locked(&ctx.operation)?;
        let now = Utc::now();
        let device = self
            .device_repo
            .upsert_single_account_host(&ctx.scope, &host, now)
            .await?;
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let endpoint_key = endpoint.as_str().to_string();
        guard.peer_hints.insert(
            endpoint_key.clone(),
            PeerAddress {
                endpoint_id: endpoint.clone(),
                direct_addrs: host.direct_addrs,
                relay_url: host.relay_url.or_else(|| ctx.session.relay_url.clone()),
            },
        );
        guard.trusted_host_endpoints.insert(endpoint_key);
        if !guard
            .cloud_host_endpoints
            .iter()
            .any(|candidate| candidate == endpoint)
        {
            guard.cloud_host_endpoints.push(endpoint.clone());
        }
        Ok(device)
    }
}
