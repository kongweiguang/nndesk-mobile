//! `MobileCoreRuntime` 内部异步实现与设备目录/账号同步辅助逻辑（地址解析与中继推导拆入 `helpers_addr.rs`）。
//!
//! @author kongweiguang

#[path = "helpers_addr.rs"]
mod helpers_addr;

pub(crate) use self::helpers_addr::parse_device_uuid;
pub use self::helpers_addr::{
    merge_and_prioritize_direct_addrs, resolve_effective_relay_policy_and_hint, urls_contain_relay,
};

use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

use nndesk_application::ports::storage::{DeviceRepository, SettingsStore};
use nndesk_domain::{AccountScope, Device, DeviceDiscoverySource, DeviceStatus, EndpointIdentity};

use crate::{
    account_manager::{AccountIdentityState, AccountOperationContext},
    error::MobileError,
    runtime::MobileCoreRuntime,
    session::MobileRemoteSession,
    types::{
        MobileAccountSnapshot, MobileDeviceItem, MobileDeviceSnapshotDto, MobileLogoutResult,
        MobileSettings,
    },
};

impl MobileCoreRuntime {
    /// 在内部多线程 Tokio Reactor 上派发异步任务。
    pub(crate) async fn spawn_on_tokio<F, T>(&self, fut: F) -> Result<T, MobileError>
    where
        F: std::future::Future<Output = Result<T, MobileError>> + Send + 'static,
        T: Send + 'static,
    {
        self.tokio_rt
            .spawn(fut)
            .await
            .map_err(|err| MobileError::internal(format!("异步任务异常中止：{err}")))?
    }

    /// 后台单飞合并执行 Wi-Fi ↔ 5G 切网端点重绑与活跃远控会话平滑重连：
    /// 连续切网通知仅推进 `network_change_epoch`，由唯一在途任务循环收敛至最新网络，
    /// 避免并发 `force_rebind` 互相销毁新端点；重绑完成后立即经 `network_ready_notify` 0ms 唤醒等待中的重连循环。
    pub(crate) fn handle_network_changed_bg(self: Arc<Self>) {
        use std::sync::atomic::Ordering;

        struct NetworkChangeInFlightGuard {
            runtime: Arc<MobileCoreRuntime>,
            armed: bool,
        }
        impl Drop for NetworkChangeInFlightGuard {
            fn drop(&mut self) {
                if self.armed {
                    self.runtime
                        .network_change_in_flight
                        .store(false, Ordering::SeqCst);
                }
            }
        }

        // Dekker 协议双向均使用 SeqCst，避免 ARM64 StoreLoad 重排导致尾部切网通知丢失。
        self.network_change_epoch.fetch_add(1, Ordering::SeqCst);
        if self.network_change_in_flight.swap(true, Ordering::SeqCst) {
            return;
        }
        self.diagnostics.record(
            "network",
            "收到宿主网络切换通知，启动单飞端点重绑与会话平滑重连",
        );
        let rt_clone = Arc::clone(&self);
        self.tokio_rt.spawn(async move {
            let mut guard = NetworkChangeInFlightGuard {
                runtime: Arc::clone(&rt_clone),
                armed: true,
            };
            loop {
                let observed_epoch = rt_clone.network_change_epoch.load(Ordering::SeqCst);
                let pre_rebind_sessions: Vec<(
                    Arc<MobileRemoteSession>,
                    nndesk_domain::SessionGeneration,
                )> = rt_clone
                    .live_sessions()
                    .into_iter()
                    .map(|sess| {
                        let generation = sess.orchestrator.snapshot().generation;
                        (sess, generation)
                    })
                    .collect();
                rt_clone.lightweight_pool.clear_all().await;
                let (policy, hint) = rt_clone.effective_relay_policy_and_hint();
                if let Err(err) = rt_clone.transport_hub.force_rebind(policy, hint).await {
                    rt_clone
                        .diagnostics
                        .record("network", format!("切网重绑端点异常：{err}"));
                }
                // 先推进已重绑代次再唤醒等待者，消除退避循环中的 lost-wakeup 窗口。
                rt_clone
                    .network_rebound_epoch
                    .fetch_add(1, Ordering::SeqCst);
                rt_clone.network_ready_notify.notify_waiters();
                for (sess, old_gen) in pre_rebind_sessions {
                    crate::session::network_reconnect::spawn_network_auto_reconnect(
                        sess,
                        Some(old_gen),
                    );
                }
                if rt_clone.network_change_epoch.load(Ordering::SeqCst) == observed_epoch {
                    guard.armed = false;
                    rt_clone
                        .network_change_in_flight
                        .store(false, Ordering::SeqCst);
                    if rt_clone.network_change_epoch.load(Ordering::SeqCst) == observed_epoch {
                        break;
                    }
                    // 在释放单飞标志前又有新切网到来：尝试重新接管，避免尾部通知丢失。
                    if rt_clone
                        .network_change_in_flight
                        .swap(true, Ordering::SeqCst)
                    {
                        break;
                    }
                    guard.armed = true;
                }
            }
        });
    }

    /// 后台切换局域网被动 mDNS 发现开关。
    pub(crate) fn set_lan_discovery_bg(&self, enabled: bool) {
        let hub = Arc::clone(&self.transport_hub);
        let diag = Arc::clone(&self.diagnostics);
        self.tokio_rt.spawn(async move {
            if let Err(err) = hub.set_lan_discovery_enabled(enabled).await {
                diag.record("mdns", format!("切换局域网发现({enabled})失败：{err}"));
            }
        });
    }

    /// 聚合本地设备簿、自建服账号主机与实时局域网 mDNS 在线状态。
    pub(crate) async fn collect_merged_devices(
        &self,
    ) -> Result<Vec<MobileDeviceItem>, MobileError> {
        let local_ep = self.transport_hub.local_peer_address().endpoint_id;
        let identity = self.account.account_identity_state();
        let (saved, account_owned) = match identity {
            AccountIdentityState::SignedIn(scope) => {
                (self.device_repo.list_account_devices(&scope).await?, true)
            }
            AccountIdentityState::SignedOut => {
                (self.device_repo.list_local_devices().await?, false)
            }
        };
        let account_endpoints: HashSet<EndpointIdentity> = if account_owned {
            saved
                .iter()
                .map(|device| device.endpoint_id.clone())
                .collect()
        } else {
            HashSet::new()
        };
        let lan_peers = self.transport_hub.discovered_lan_peers().await;
        let mut map: BTreeMap<EndpointIdentity, Device> = BTreeMap::new();
        for dev in saved {
            if dev.endpoint_id != local_ep {
                map.insert(dev.endpoint_id.clone(), dev);
            }
        }
        for peer in lan_peers {
            if peer.endpoint_id == local_ep {
                continue;
            }
            if let Some(existing) = map.get_mut(&peer.endpoint_id) {
                // mDNS 只补充在线与局域网地址，不覆盖服务端拥有的 name/favorite/wol。
                existing.mark_online(peer.addresses, peer.discovered_at);
            } else if let Ok(mut discovered) = Device::new(
                peer.device_name,
                peer.endpoint_id.clone(),
                peer.os,
                peer.discovered_at,
            ) {
                discovered.discovery_source = DeviceDiscoverySource::LanMdns;
                discovered.status = DeviceStatus::Online;
                discovered.lan_addresses = peer.addresses;
                discovered.last_seen_at = Some(peer.discovered_at);
                map.insert(peer.endpoint_id, discovered);
            }
        }
        let mut list: Vec<Device> = map.into_values().collect();
        list.sort_by(|a, b| {
            b.favorite
                .cmp(&a.favorite)
                .then_with(|| {
                    (b.status == DeviceStatus::Online).cmp(&(a.status == DeviceStatus::Online))
                })
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(list
            .iter()
            .map(|dev| {
                let (hint, trusted) = self.account.lookup_peer_context(dev.endpoint_id.as_str());
                MobileDeviceItem::from_domain(
                    dev,
                    hint.and_then(|h| h.relay_url),
                    trusted,
                    account_endpoints.contains(&dev.endpoint_id),
                )
            })
            .collect())
    }

    /// 在 Tokio Reactor 上聚合设备列表与“更多”只读投影，供异步 UniFFI 入口一次性返回一致快照。
    pub(crate) async fn load_device_snapshot_inner(
        &self,
    ) -> Result<MobileDeviceSnapshotDto, MobileError> {
        let devices = self.collect_merged_devices().await?;
        let more_devices = self.list_more_devices();
        Ok(MobileDeviceSnapshotDto {
            devices,
            more_devices,
        })
    }

    /// 解析写回/唤醒目标：已登录时优先按当前账号范围读取服务端权威设备快照，
    /// 避免账号主机名称、收藏、在线态与 WoL 配置被共享设备簿中的旧本地行覆盖。
    pub(crate) async fn resolve_device_for_mutation(
        &self,
        id: nndesk_domain::DeviceId,
        context: &AccountOperationContext,
    ) -> Result<(Device, Option<AccountScope>), MobileError> {
        self.account
            .ensure_operation_context_current(context)
            .await?;
        match &context.identity {
            AccountIdentityState::SignedIn(scope) => {
                let device = self
                    .device_repo
                    .get_account_device(scope, id)
                    .await?
                    .ok_or_else(|| MobileError::NotFound {
                        reason: "目标设备已不在当前账号设备列表中，请刷新后重试".to_string(),
                    })?;
                Ok((device, Some(scope.clone())))
            }
            AccountIdentityState::SignedOut => Ok((self.load_local_device(id).await?, None)),
        }
    }

    /// 未登录时只解析本机来源设备，避免仅因账号绑定而创建的 `AccountOnly` 行可被离线改名或删除。
    async fn load_local_device(&self, id: nndesk_domain::DeviceId) -> Result<Device, MobileError> {
        self.device_repo
            .list_local_devices()
            .await?
            .into_iter()
            .find(|device| device.id == id)
            .ok_or_else(|| MobileError::NotFound {
                reason: "目标设备不存在".to_owned(),
            })
    }

    /// 将领域设备映射为跨语言卡片，显式保留账号归属而非用免密标记替代。
    pub(crate) fn device_item_for(
        &self,
        updated: &Device,
        account_owned: bool,
    ) -> MobileDeviceItem {
        let (hint, trusted) = self
            .account
            .lookup_peer_context(updated.endpoint_id.as_str());
        MobileDeviceItem::from_domain(
            updated,
            hint.and_then(|h| h.relay_url),
            trusted,
            account_owned,
        )
    }

    /// 登录自建服账号：健康元数据先暂存，注册、主机同步和 Vault 全部成功后才提交并重绑中继。
    pub(crate) async fn login_account_inner(
        &self,
        server_url: &str,
        username: &str,
        password: &str,
    ) -> Result<MobileAccountSnapshot, MobileError> {
        // 认证 HTTP 不持生命周期锁，登出仍可及时推进代次取消慢速登录。
        let expected_generation = self.account.current_generation();
        let dev_name = self.current_device_name();
        let staged = self
            .account
            .authenticate_login(server_url, username, password, expected_generation)
            .await?;
        // 只有进入注册/提交流程才串行化；获得锁后再次核对，旧登录不得穿插新一轮登出清理。
        let _lifecycle = self.account.lifecycle_lock.lock().await;
        if self.account.current_generation() != expected_generation {
            return Err(MobileError::Cancelled {
                reason: "账号会话已切换或退出，已丢弃过期登录请求".to_string(),
            });
        }
        let local_addr = self.transport_hub.local_peer_address();
        self.account
            .sync_staged_devices_internal(staged, &dev_name, &local_addr, expected_generation)
            .await?;
        // 只有完整提交成功后才允许新中继影响当前传输；失败路径保留原会话 A 的中继。
        self.reapply_custom_relay_if_needed().await;
        Ok(self.account.snapshot())
    }

    /// 注册自建服新账号：与登录共用同一提交边界，同步和 Vault 成功后才应用新中继。
    pub(crate) async fn register_account_inner(
        &self,
        server_url: &str,
        username: &str,
        password: &str,
        invite_code: Option<&str>,
    ) -> Result<MobileAccountSnapshot, MobileError> {
        let expected_generation = self.account.current_generation();
        let dev_name = self.current_device_name();
        let staged = self
            .account
            .authenticate_register(
                server_url,
                username,
                password,
                invite_code,
                expected_generation,
            )
            .await?;
        let _lifecycle = self.account.lifecycle_lock.lock().await;
        if self.account.current_generation() != expected_generation {
            return Err(MobileError::Cancelled {
                reason: "账号会话已切换或退出，已丢弃过期注册请求".to_string(),
            });
        }
        let local_addr = self.transport_hub.local_peer_address();
        self.account
            .sync_staged_devices_internal(staged, &dev_name, &local_addr, expected_generation)
            .await?;
        self.reapply_custom_relay_if_needed().await;
        Ok(self.account.snapshot())
    }

    /// 退出后立即解除旧中继绑定，并把本地、解绑、令牌三段结果原样返回给两端 UI。
    pub(crate) async fn logout_account_inner(&self) -> Result<MobileLogoutResult, MobileError> {
        let result = self.account.logout().await?;
        self.reapply_custom_relay_if_needed().await;
        Ok(result)
    }

    /// 刷新已登录账号设备列表：先尝试刷新健康证书元数据并热重绑自定义中继，
    /// 再采样重绑后的最新 UDP 端口与 QAD 地址上报服务端，避免上报旧套接字端口。
    pub(crate) async fn sync_account_devices_inner(
        &self,
    ) -> Result<Vec<MobileDeviceItem>, MobileError> {
        let dev_name = self.current_device_name();
        self.account.refresh_health_metadata_if_signed_in().await;
        self.reapply_custom_relay_if_needed().await;
        let local_addr = self.transport_hub.local_peer_address();
        self.account
            .sync_devices_internal(&dev_name, &local_addr)
            .await?;
        self.collect_merged_devices().await
    }

    pub(crate) fn save_settings_inner(
        self: Arc<Self>,
        settings: MobileSettings,
    ) -> Result<MobileSettings, MobileError> {
        let mut next_extra = self
            .extra_prefs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        next_extra.set_interaction_mode(settings.default_interaction_mode);
        next_extra.set_quality_preset(settings.default_quality_preset);
        next_extra.default_landscape = settings.default_landscape;
        next_extra.auto_read_clipboard_assist = settings.auto_read_clipboard_assist;
        next_extra.custom_relay_urls = settings.custom_relay_urls.clone();
        next_extra.save(self.layout.root())?;
        *self.extra_prefs.lock().unwrap_or_else(|p| p.into_inner()) = next_extra;

        let rt = Arc::clone(&self);
        self.tokio_rt.block_on(async move {
            let mut current = rt.settings_store.load().await.unwrap_or_else(|_| {
                rt.cached_settings
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
            });
            let expected_rev = current.revision;
            // 普通偏好保存只更新外观/串流/中继等设置，设备名只允许由本机重命名或服务端权威回拉修改。
            let authoritative_device_name = rt.current_device_name();
            settings.apply_to_app_settings(&mut current, &rt.client_os);
            current.device_name = authoritative_device_name;
            let saved = rt
                .settings_store
                .save_if_revision_matches(&current, expected_rev)
                .await?;
            *rt.cached_settings.lock().unwrap_or_else(|p| p.into_inner()) = saved;
            let (policy, hint) = rt.effective_relay_policy_and_hint();
            let _ = rt
                .transport_hub
                .current_transport()
                .apply_relay_policy_with_hint(policy, hint)
                .await;
            Ok::<_, MobileError>(())
        })?;
        Ok(self.load_settings())
    }

    pub(crate) fn current_device_name(&self) -> String {
        self.cached_settings
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .device_name
            .clone()
    }

    pub(crate) fn register_live_session(&self, handle: i64, session: &Arc<MobileRemoteSession>) {
        let mut guard = self
            .active_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.retain(|_, weak| weak.strong_count() > 0);
        guard.insert(handle, Arc::downgrade(session));
    }

    pub(crate) fn unregister_live_session(&self, handle: i64) {
        self.active_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&handle);
    }

    pub(crate) fn live_sessions(&self) -> Vec<Arc<MobileRemoteSession>> {
        let mut guard = self
            .active_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::new();
        guard.retain(|_, weak| {
            if let Some(strong) = weak.upgrade() {
                out.push(strong);
                true
            } else {
                false
            }
        });
        out
    }

    /// 返回传输枢纽当前端点热重绑代次（仅供生命周期诊断与外置回归测试观测，不导出至 UniFFI）。
    #[doc(hidden)]
    pub fn transport_endpoint_generation(&self) -> u64 {
        self.transport_hub.endpoint_generation()
    }

    /// 返回后台单飞切网重绑任务是否仍在途（仅供外置回归测试等待稳态，不导出至 UniFFI）。
    #[doc(hidden)]
    pub fn is_network_change_in_flight(&self) -> bool {
        self.network_change_in_flight
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 立即执行一次端点热重绑而不派发 `spawn_network_auto_reconnect`（仅供外置回归测试验证代次推进，不导出至 UniFFI）。
    #[doc(hidden)]
    pub async fn rebind_transport_for_test(&self) -> Result<(), MobileError> {
        let (policy, hint) = self.effective_relay_policy_and_hint();
        Ok(self.transport_hub.force_rebind(policy, hint).await?)
    }
}
