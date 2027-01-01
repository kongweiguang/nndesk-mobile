//! 移动端组合根与全局运行时（`MobileCoreRuntime`）：
//! 统一暴露给 Kotlin `bridge/` 层的 UniFFI 顶层入口，内部实现委托给 `bootstrap`、`helpers` 与 `control_rpc` 子模块。
//!
//! @author kongweiguang

pub mod bootstrap;
pub mod control_rpc;
mod device_mutations;
pub mod diagnostics;
pub mod diagnostics_local;
pub mod helpers;
pub mod lightweight_pool;
pub(crate) mod lightweight_pump;
pub mod tool_dispatch;
pub mod transport_hub;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64},
    },
};

use nndesk_application::{
    build_more_device_info_items, directory::DeviceDirectoryService, ports::storage::AppSettings,
};
use nndesk_domain::{DeviceInfoItem, DeviceInfoKind};
use nndesk_infrastructure::{DataDirLayout, SqliteDeviceRepository, TomlSettingsStore};

use crate::{
    account_manager::MobileAccountManager,
    assist_parser::{RecentPeersStore, parse_assist_input_standalone},
    error::MobileError,
    runtime::lightweight_pool::{LightweightTransportPool, MobileTransportHub},
    security_adapter::{DiagnosticLogBuffer, MobileExtraPrefs},
    session::MobileRemoteSession,
    tools::{
        MobileFileTransferClient, MobilePortForwardClient, MobileTerminalClient,
        port_forward_client::check_local_tcp_port_standalone,
    },
    types::{
        MobileAccountSnapshot, MobileConnectRequest, MobileDeviceInfoItem, MobileDeviceItem,
        MobileDeviceOs, MobileDeviceSnapshotDto, MobileLinkDiagnosis, MobileLocalPortCheck,
        MobileLogoutResult, MobileMasterKeyProvider, MobileParsedAssistInput,
        MobilePortForwardListener, MobileRecentPeer, MobileRemoteAppItem, MobileRuntimeConfig,
        MobileServerProbe, MobileSessionListener, MobileSettings, MobileTerminalListener,
        MobileToolTarget, MobileTransferListener, default_mobile_device_name,
    },
};

/// 移动端核心运行时句柄（UniFFI 导出对象）。
#[derive(uniffi::Object)]
pub struct MobileCoreRuntime {
    pub(crate) tokio_rt: Arc<tokio::runtime::Runtime>,
    pub(crate) layout: DataDirLayout,
    pub(crate) cache_dir: PathBuf,
    pub(crate) client_os: String,
    pub(crate) settings_store: Arc<TomlSettingsStore>,
    pub(crate) cached_settings: Arc<Mutex<AppSettings>>,
    pub(crate) extra_prefs: Mutex<MobileExtraPrefs>,
    pub(crate) device_repo: Arc<SqliteDeviceRepository>,
    pub(crate) directory: Arc<DeviceDirectoryService>,
    pub(crate) recent_peers: Arc<RecentPeersStore>,
    pub(crate) diagnostics: Arc<DiagnosticLogBuffer>,
    pub(crate) transport_hub: Arc<MobileTransportHub>,
    pub(crate) account: Arc<MobileAccountManager>,
    pub(crate) lightweight_pool: Arc<LightweightTransportPool>,
    pub(crate) active_sessions: Mutex<BTreeMap<i64, Weak<MobileRemoteSession>>>,
    /// 单飞合并切网通知代次与就绪唤醒器：防止连续 `notify_network_changed` 并发重绑互相打断。
    pub(crate) network_change_epoch: AtomicU64,
    pub(crate) network_rebound_epoch: AtomicU64,
    pub(crate) network_change_in_flight: AtomicBool,
    pub(crate) network_ready_notify: Arc<tokio::sync::Notify>,
}

#[uniffi::export]
impl MobileCoreRuntime {
    /// 创建并初始化移动端共享内核：加载或生成持久 Ed25519 身份、绑定纯主控 QUIC 端点并后台恢复登录态。
    #[uniffi::constructor]
    pub fn create(
        config: MobileRuntimeConfig,
        key_provider: Arc<dyn MobileMasterKeyProvider>,
    ) -> Result<Arc<Self>, MobileError> {
        Self::bootstrap_instance(config, key_provider)
    }

    /// 返回本机持久 Iroh 节点 `EndpointIdentity` 字符串。
    pub fn local_endpoint_id(&self) -> String {
        self.transport_hub
            .local_peer_address()
            .endpoint_id
            .as_str()
            .to_owned()
    }

    /// 返回宿主注入的临时缓存目录路径（供文件下载分享与上传暂存使用）。
    pub fn cache_dir_path(&self) -> String {
        self.cache_dir.to_string_lossy().into_owned()
    }

    /// 返回当前运行时生效的移动端操作系统标识（`"ios"` 或 `"android"`）。
    pub fn client_os(&self) -> String {
        self.client_os.clone()
    }

    /// 供 Android `ConnectivityManager` 在 Wi-Fi ↔ 5G 切网时主动调用，重绑端点并触发会话平滑重连。
    pub fn notify_network_changed(self: Arc<Self>) {
        self.handle_network_changed_bg();
    }

    /// 动态开关 Wi-Fi 局域网被动 mDNS 发现（仅在「远程协助」页可见且持有 `MulticastLock` 时开启）。
    pub fn set_lan_discovery_enabled(self: Arc<Self>, enabled: bool) {
        self.set_lan_discovery_bg(enabled);
    }

    /// 返回合并后的「设备」与局域网受控主机列表（收藏置顶 -> 在线优先，绝不含本机自身）。
    pub fn list_devices(&self) -> Result<Vec<MobileDeviceItem>, MobileError> {
        self.tokio_rt.block_on(self.collect_merged_devices())
    }

    /// 异步返回完整设备快照：在 Tokio Reactor 上等待 SQLite 与 LAN 发现，避免宿主线程 `block_on` 卡顿。
    pub async fn load_device_snapshot_async(
        self: Arc<Self>,
    ) -> Result<MobileDeviceSnapshotDto, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.load_device_snapshot_inner().await })
            .await
    }

    /// 返回“更多”页只读设备信息：本机固定居首，再列出云端主控与委托控制端。
    pub fn list_more_devices(&self) -> Vec<MobileDeviceInfoItem> {
        let local = self.transport_hub.local_peer_address();
        let configured = self.current_device_name();
        let local_name = if configured.trim().is_empty() {
            default_mobile_device_name(&self.client_os).to_owned()
        } else {
            configured
        };
        let local_item = DeviceInfoItem {
            endpoint_id: local.endpoint_id.clone(),
            name: local_name,
            kind: DeviceInfoKind::LocalController,
            platform: self.client_os.clone(),
            online: Some(true),
            last_seen_at: Some(chrono::Utc::now()),
            relay_url: local.relay_url.clone(),
            direct_addrs: local.direct_addrs.clone(),
            is_local: true,
            service_mode_summary: None,
        };
        let (host_endpoints, controllers) = self.account.more_projection_snapshot();
        build_more_device_info_items(
            local_item,
            std::slice::from_ref(&local.endpoint_id),
            &host_endpoints,
            &controllers,
        )
        .into_iter()
        .map(MobileDeviceInfoItem::from)
        .collect()
    }

    /// 智能拆填单框或剪贴板中的 `nnd1:` 分享口令与 6 位临时 PIN。
    pub fn parse_assist_input(&self, raw_text: String) -> MobileParsedAssistInput {
        parse_assist_input_standalone(raw_text)
    }

    /// 查询最近连接胶囊列表。
    pub fn list_recent_peers(&self) -> Vec<MobileRecentPeer> {
        self.recent_peers.list()
    }

    /// 保存或更新一条最近连接胶囊记录（支持切换星标）。
    pub fn save_recent_peer(
        &self,
        endpoint_id: String,
        display_name: String,
        ticket_or_id: String,
        os: MobileDeviceOs,
        starred: Option<bool>,
    ) -> Result<Vec<MobileRecentPeer>, MobileError> {
        self.recent_peers
            .upsert(&endpoint_id, &display_name, &ticket_or_id, os, starred)
    }

    /// 移除单条最近连接胶囊。
    pub fn remove_recent_peer(
        &self,
        endpoint_id: String,
    ) -> Result<Vec<MobileRecentPeer>, MobileError> {
        self.recent_peers.remove(&endpoint_id)
    }

    /// 清空全部最近连接记录。
    pub fn clear_recent_peers(&self) -> Result<(), MobileError> {
        self.recent_peers.clear()
    }

    /// 重命名本地设备簿中的指定设备。
    pub async fn rename_device(
        self: Arc<Self>,
        device_id: String,
        new_name: String,
    ) -> Result<MobileDeviceItem, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.rename_device_inner(&device_id, new_name).await })
            .await
    }

    /// 重命名本机移动设备：已登录时服务端优先 PATCH，成功后才更新本地设置；未登录时仅本地持久化。
    pub async fn rename_local_device(
        self: Arc<Self>,
        new_name: String,
    ) -> Result<String, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.account.rename_local_device(new_name).await })
            .await
    }

    /// 切换指定设备的收藏置顶状态。
    pub async fn set_device_favorite(
        self: Arc<Self>,
        device_id: String,
        favorite: bool,
    ) -> Result<MobileDeviceItem, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.set_device_favorite_inner(&device_id, favorite).await })
            .await
    }

    /// 配置或清除设备的局域网唤醒（Wake-on-LAN）MAC 与广播参数。
    pub async fn configure_device_wol(
        self: Arc<Self>,
        device_id: String,
        mac_address: Option<String>,
        broadcast_addr: Option<String>,
        port: Option<i32>,
    ) -> Result<MobileDeviceItem, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move {
            rt.configure_device_wol_inner(&device_id, mac_address, broadcast_addr, port)
                .await
        })
        .await
    }

    /// 向配置了 WoL 的离线电脑发送 102 字节唤醒魔术包。
    pub async fn wake_device(self: Arc<Self>, device_id: String) -> Result<(), MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.wake_device_inner(&device_id).await })
            .await
    }

    /// 从本地设备簿删除指定设备。
    pub async fn delete_device(self: Arc<Self>, device_id: String) -> Result<bool, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.delete_device_inner(&device_id).await })
            .await
    }

    /// 探测自建 `nndesk-server` 健康状态与网络延迟。
    pub async fn probe_server(
        self: Arc<Self>,
        server_url: String,
    ) -> Result<MobileServerProbe, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.account.probe_server(&server_url).await })
            .await
    }

    /// 登录自建服务器账号并自动同步受控主机列表与中继配置。
    pub async fn login_account(
        self: Arc<Self>,
        server_url: String,
        username: String,
        password: String,
    ) -> Result<MobileAccountSnapshot, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move {
            rt.login_account_inner(&server_url, &username, &password)
                .await
        })
        .await
    }

    /// 注册自建服务器账号并自动同步受控主机列表。
    pub async fn register_account(
        self: Arc<Self>,
        server_url: String,
        username: String,
        password: String,
        invite_code: Option<String>,
    ) -> Result<MobileAccountSnapshot, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move {
            rt.register_account_inner(&server_url, &username, &password, invite_code.as_deref())
                .await
        })
        .await
    }

    /// 退出账号登录，分别返回本地清理、服务端解绑与令牌注销结果，失败不会被静默忽略。
    pub async fn logout_account(self: Arc<Self>) -> Result<MobileLogoutResult, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.logout_account_inner().await })
            .await
    }

    /// 立即向自建服刷新本机主控状态并拉取最新受控电脑列表。
    pub async fn sync_account_devices(
        self: Arc<Self>,
    ) -> Result<Vec<MobileDeviceItem>, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.sync_account_devices_inner().await })
            .await
    }

    /// 前台 30 秒周期同步与恢复钩子；语义上等同安全刷新账号心跳和设备列表。
    pub async fn refresh_account_heartbeat_and_devices(
        self: Arc<Self>,
    ) -> Result<Vec<MobileDeviceItem>, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.sync_account_devices_inner().await })
            .await
    }

    /// 读取当前账号登录与同步状态快照。
    pub fn account_snapshot(&self) -> MobileAccountSnapshot {
        self.account.snapshot()
    }

    /// 读取当前生效的移动端偏好设置。
    pub fn load_settings(&self) -> MobileSettings {
        self.load_settings_snapshot()
    }

    /// 持久化保存设置并实时热更新底层中继策略。
    pub fn save_settings(
        self: Arc<Self>,
        settings: MobileSettings,
    ) -> Result<MobileSettings, MobileError> {
        self.save_settings_inner(settings)
    }

    /// 导出脱敏诊断报告文本。
    pub fn export_diagnostic_logs(&self) -> String {
        let short_ep = self
            .transport_hub
            .local_peer_address()
            .endpoint_id
            .short_label();
        let relay = self.transport_hub.relay_summary();
        self.diagnostics.export_report(&short_ep, &relay)
    }

    /// 发起远程桌面全功能会话并返回 `MobileRemoteSession` 控制句柄。
    pub async fn connect_session(
        self: Arc<Self>,
        req: MobileConnectRequest,
        listener: Arc<dyn MobileSessionListener>,
    ) -> Result<Arc<MobileRemoteSession>, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(
            async move { MobileRemoteSession::connect_new(rt, req, listener).await },
        )
        .await
    }

    /// 一键优雅断开全部活跃远控会话（供前台服务 `onTaskRemoved` 兜底调用）。
    pub async fn disconnect_all_sessions(self: Arc<Self>, reason: String) {
        let rt = Arc::clone(&self);
        let _ = self
            .spawn_on_tokio(async move {
                for sess in rt.live_sessions() {
                    let _ = sess.disconnect_inner(&reason).await;
                }
                rt.lightweight_pool.clear_all().await;
                Ok::<_, MobileError>(())
            })
            .await;
    }

    /// 枚举目标电脑已安装桌面应用列表（自动优先复用活跃远控会话，否则建立免视频 Plane 0 轻量连接）。
    pub async fn list_remote_apps(
        self: Arc<Self>,
        target: MobileToolTarget,
    ) -> Result<Vec<MobileRemoteAppItem>, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.list_remote_apps_inner(&target).await })
            .await
    }

    /// 枚举目标电脑增强应用目录（V2：含英文名、运行态与可见窗口标题，运行中置顶；旧版被控端自动平滑降级 V1）。
    pub async fn list_remote_apps_v2(
        self: Arc<Self>,
        target: MobileToolTarget,
    ) -> Result<Vec<MobileRemoteAppItem>, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.list_remote_apps_v2_inner(&target).await })
            .await
    }

    /// 针对指定活跃远控会话句柄执行 1.5s 无感白话链路诊断，返回 8 分支归因、直连规则与 AI 排障提示词。
    pub async fn diagnose_session_link(
        self: Arc<Self>,
        session_handle: i64,
    ) -> Result<MobileLinkDiagnosis, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move {
            rt.diagnose_session_link_by_handle_inner(session_handle)
                .await
        })
        .await
    }

    /// 针对指定远端设备执行 1.5s 无感白话链路诊断（优先复用活跃会话，否则走免视频轻量连接）。
    pub async fn diagnose_device_link(
        self: Arc<Self>,
        target: MobileToolTarget,
    ) -> Result<MobileLinkDiagnosis, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.diagnose_device_link_inner(&target).await })
            .await
    }

    /// 面向「我的」页的无目标本机网络环境体检（无需远端凭据即可检测本机 NAT/IPv6/TUN/代理并生成规则与 AI 提示词）。
    pub async fn diagnose_local_link(self: Arc<Self>) -> Result<MobileLinkDiagnosis, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.diagnose_local_link_inner().await })
            .await
    }

    /// 一键拉起目标电脑上的指定桌面应用（支持设备详情页免视频预拉起或活跃会话内启动）。
    pub async fn launch_remote_app(
        self: Arc<Self>,
        target: MobileToolTarget,
        app: MobileRemoteAppItem,
    ) -> Result<(), MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { rt.launch_remote_app_inner(&target, app).await })
            .await
    }

    /// 检测手机本地 `127.0.0.1:<preferred_port>` 是否可绑定监听，并自动推荐可用空闲端口。
    pub fn check_local_tcp_port(&self, preferred_port: i32) -> MobileLocalPortCheck {
        check_local_tcp_port_standalone(preferred_port, &BTreeSet::new())
    }

    /// 打开远程持久化终端客户端。
    pub async fn open_terminal_client(
        self: Arc<Self>,
        target: MobileToolTarget,
        listener: Arc<dyn MobileTerminalListener>,
    ) -> Result<Arc<MobileTerminalClient>, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(async move { MobileTerminalClient::open(rt, target, listener).await })
            .await
    }

    /// 打开流式双向文件浏览与传输客户端。
    pub async fn open_file_transfer_client(
        self: Arc<Self>,
        target: MobileToolTarget,
        listener: Arc<dyn MobileTransferListener>,
    ) -> Result<Arc<MobileFileTransferClient>, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(
            async move { MobileFileTransferClient::open(rt, target, listener).await },
        )
        .await
    }

    /// 打开移动端本地 TCP 端口映射客户端（Plane 3 `PortForward`）。
    pub async fn open_port_forward_client(
        self: Arc<Self>,
        target: MobileToolTarget,
        listener: Arc<dyn MobilePortForwardListener>,
    ) -> Result<Arc<MobilePortForwardClient>, MobileError> {
        let rt = Arc::clone(&self);
        self.spawn_on_tokio(
            async move { MobilePortForwardClient::open(rt, target, listener).await },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use chrono::Utc;
    use nndesk_application::ports::storage::DeviceRepository;
    use nndesk_domain::{
        AccountHostSnapshot, AccountScope, CloudControllerEntry, Device, DeviceOs,
        EndpointIdentity, MacAddress, WakeOnLanConfig,
    };

    use super::MobileCoreRuntime;
    use crate::{
        account_manager::StoredMobileAccount,
        error::MobileError,
        types::{MobileDeviceInfoKind, MobileMasterKeyProvider, MobileRuntimeConfig},
    };

    #[derive(Default)]
    struct MemoryKeyProvider {
        slot: Mutex<Option<Vec<u8>>>,
    }

    impl MobileMasterKeyProvider for MemoryKeyProvider {
        fn load_master_key(&self) -> Option<Vec<u8>> {
            self.slot.lock().unwrap().clone()
        }

        fn store_master_key(&self, key: Vec<u8>) {
            *self.slot.lock().unwrap() = Some(key);
        }

        fn delete_master_key(&self) {
            *self.slot.lock().unwrap() = None;
        }
    }

    fn runtime() -> (tempfile::TempDir, Arc<MobileCoreRuntime>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let files_dir = dir.path().join("files");
        std::fs::create_dir_all(&files_dir).expect("create files dir");
        // 预置 RelayPolicy::Disabled，避免单元测试在启动绑定时连接外部 N0 中继。
        let layout = nndesk_infrastructure::DataDirLayout::from_root(&files_dir).expect("layout");
        let settings_store = nndesk_infrastructure::TomlSettingsStore::from_layout(&layout);
        let settings = nndesk_application::ports::storage::AppSettings {
            relay_policy: nndesk_application::ports::transport::RelayPolicy::Disabled,
            ..Default::default()
        };
        let rt_init = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("init tokio");
        rt_init
            .block_on(
                nndesk_application::ports::storage::SettingsStore::save_if_revision_matches(
                    &settings_store,
                    &settings,
                    0,
                ),
            )
            .expect("seed disabled relay policy");
        let rt = MobileCoreRuntime::create(
            MobileRuntimeConfig {
                files_dir: format!("{}", files_dir.display()),
                cache_dir: format!("{}", dir.path().join("cache").display()),
                device_name: "Pixel Test".to_owned(),
                client_os: Some("android".to_owned()),
            },
            Arc::new(MemoryKeyProvider::default()),
        )
        .expect("runtime");
        (dir, rt)
    }

    #[test]
    fn more_devices_puts_local_phone_first_without_remote_hosts() {
        let (_dir, rt) = runtime();
        let items = rt.list_more_devices();
        assert_eq!(items.len(), 1);
        assert!(items[0].is_local);
        assert_eq!(items[0].kind, MobileDeviceInfoKind::LocalController);
        assert_eq!(items[0].platform, "android");
        assert_eq!(items[0].endpoint_id, rt.local_endpoint_id());
        assert_eq!(items[0].online, Some(true));
    }

    #[test]
    fn load_device_snapshot_async_matches_sync_devices_and_more_projection() {
        let (_dir, rt) = runtime();
        let snapshot = rt
            .tokio_rt
            .block_on(Arc::clone(&rt).load_device_snapshot_async())
            .expect("async snapshot");
        assert_eq!(snapshot.devices, rt.list_devices().expect("sync devices"));
        assert_eq!(snapshot.more_devices, rt.list_more_devices());
        assert_eq!(snapshot.more_devices.len(), 1);
        assert!(snapshot.more_devices[0].is_local);
    }

    #[test]
    fn configure_device_wol_rejects_out_of_range_port_and_defaults_omitted_to_9() {
        let (_dir, rt) = runtime();
        let ep = EndpointIdentity::parse("2".repeat(32)).unwrap();
        let dev = Device::new("WoL Host", ep, DeviceOs::Windows, Utc::now()).unwrap();
        rt.tokio_rt
            .block_on(rt.device_repo.save_device(&dev))
            .expect("save device");
        let id = dev.id.to_string();
        let mac = || Some("aa:bb:cc:dd:ee:ff".to_owned());
        for bad in [0, 65536, -1] {
            let err = rt
                .tokio_rt
                .block_on(rt.configure_device_wol_inner(&id, mac(), None, Some(bad)))
                .expect_err("invalid WoL port must be rejected");
            assert!(
                matches!(err, MobileError::InvalidArgument { .. }),
                "expected InvalidArgument for port {bad}, got {err:?}"
            );
        }
        let default_port = rt
            .tokio_rt
            .block_on(rt.configure_device_wol_inner(&id, mac(), None, None))
            .expect("omitted port should default to 9");
        assert_eq!(default_port.wol_port, Some(9));
        let max_port = rt
            .tokio_rt
            .block_on(rt.configure_device_wol_inner(&id, mac(), None, Some(65535)))
            .expect("max port should be accepted");
        assert_eq!(max_port.wol_port, Some(65535));
    }

    /// 同账号设备快照优先于全局本地行，避免把操作写入错误的数据域。
    #[test]
    fn mutation_resolution_prefers_account_device_snapshot_over_shared_local_row() {
        let (_dir, rt) = runtime();
        let ep = EndpointIdentity::parse("2".repeat(32)).unwrap();
        let local = Device::new("Local Name", ep.clone(), DeviceOs::Windows, Utc::now()).unwrap();
        rt.tokio_rt
            .block_on(rt.device_repo.save_device(&local))
            .expect("save local device");
        let scope = AccountScope::new("https://a.example", "u-a");
        let wol = WakeOnLanConfig::new(MacAddress::parse("aa:bb:cc:dd:ee:ff").unwrap());
        let host = AccountHostSnapshot {
            endpoint_id: ep.clone(),
            name: "Account Name".to_owned(),
            os: DeviceOs::Windows,
            favorite: true,
            wol: Some(wol),
            relay_url: None,
            direct_addrs: Vec::new(),
            online: true,
            last_seen_at: Some(Utc::now()),
        };
        rt.tokio_rt
            .block_on(
                rt.device_repo
                    .upsert_single_account_host(&scope, &host, Utc::now()),
            )
            .expect("upsert account host");
        {
            let mut guard = rt.account.state.lock().unwrap();
            guard.session = Some(StoredMobileAccount {
                server_url: "https://a.example".to_owned(),
                user_id: "u-a".to_owned(),
                username: "kong".to_owned(),
                token: "token-a".to_owned(),
                relay_url: None,
                relay_quic_port: None,
                relay_stun_ports: None,
                relay_quic_cert_pem: None,
                nat_discovery: None,
                synced_host_count: 1,
                last_synced_unix_secs: None,
                trusted_host_endpoints: vec![ep.as_str().to_owned()],
            });
        }

        let context = rt.tokio_rt.block_on(rt.account.capture_operation_context());
        let (resolved, resolved_scope) = rt
            .tokio_rt
            .block_on(rt.resolve_device_for_mutation(local.id, &context))
            .expect("resolve scoped device");
        assert_eq!(resolved_scope.as_ref(), Some(&scope));
        assert_eq!(resolved.name, "Account Name");
        assert!(resolved.favorite);
        assert_eq!(resolved.wol.as_ref().map(|wol| wol.port), Some(9));

        let stored_local = rt
            .tokio_rt
            .block_on(rt.device_repo.get_device(local.id))
            .expect("load local")
            .expect("local row preserved");
        assert_eq!(stored_local.name, "Local Name");
        assert!(!stored_local.favorite);
        assert!(stored_local.wol.is_none());
    }

    #[test]
    fn more_devices_folds_delegated_desktop_and_keeps_unpaired_controllers() {
        let (_dir, rt) = runtime();
        let host_b = EndpointIdentity::parse("b".repeat(32)).unwrap();
        let delegated = CloudControllerEntry {
            endpoint_id: EndpointIdentity::parse("d".repeat(32)).unwrap(),
            name: "Linked Desktop".to_owned(),
            platform: "windows".to_owned(),
            client_kind: Some("desktop".to_owned()),
            host_endpoint_id: Some(host_b.clone()),
            online: true,
            last_seen_at: Some(Utc::now()),
            relay_url: None,
            direct_addrs: Vec::new(),
        };
        let browser = CloudControllerEntry {
            endpoint_id: EndpointIdentity::parse("e".repeat(32)).unwrap(),
            name: "Browser Tab".to_owned(),
            platform: "web".to_owned(),
            client_kind: Some("web".to_owned()),
            host_endpoint_id: None,
            online: true,
            last_seen_at: Some(Utc::now()),
            relay_url: None,
            direct_addrs: Vec::new(),
        };
        {
            let mut guard = rt.account.state.lock().unwrap();
            guard.cloud_host_endpoints = vec![host_b];
            guard.cloud_controllers = vec![delegated, browser.clone()];
        }
        let items = rt.list_more_devices();
        assert!(items[0].is_local);
        assert!(!items.iter().any(|item| item.name == "Linked Desktop"));
        assert!(items.iter().any(|item| {
            item.endpoint_id == browser.endpoint_id.as_str()
                && item.kind == MobileDeviceInfoKind::BrowserController
        }));
        let _ = browser;
    }

    /// 构造缺省旧版 NAT 字段的会话，覆盖旧 Vault 记录的兼容路径。
    fn signed_in_session() -> StoredMobileAccount {
        StoredMobileAccount {
            server_url: "https://a.example".to_string(),
            user_id: "u-a".to_string(),
            username: "kong".to_string(),
            token: "token-a".to_string(),
            relay_url: None,
            relay_quic_port: None,
            relay_stun_ports: None,
            relay_quic_cert_pem: None,
            nat_discovery: None,
            synced_host_count: 1,
            last_synced_unix_secs: None,
            trusted_host_endpoints: Vec::new(),
        }
    }

    #[test]
    fn signed_in_mutations_never_fall_back_to_global_local_row() {
        let (_dir, rt) = runtime();
        let ep = EndpointIdentity::parse("3".repeat(32)).unwrap();
        let local = Device::new("Local Only", ep, DeviceOs::Windows, Utc::now()).unwrap();
        rt.tokio_rt
            .block_on(rt.device_repo.save_device(&local))
            .expect("save local row");
        {
            let mut guard = rt.account.state.lock().unwrap();
            guard.session = Some(signed_in_session());
        }
        let id = local.id.to_string();
        let mac = Some("aa:bb:cc:dd:ee:ff".to_string());

        let rename = rt
            .tokio_rt
            .block_on(rt.rename_device_inner(&id, "Hacked".to_string()));
        assert!(matches!(rename, Err(MobileError::NotFound { .. })));
        let favorite = rt
            .tokio_rt
            .block_on(rt.set_device_favorite_inner(&id, true));
        assert!(matches!(favorite, Err(MobileError::NotFound { .. })));
        let wol = rt
            .tokio_rt
            .block_on(rt.configure_device_wol_inner(&id, mac, None, None));
        assert!(matches!(wol, Err(MobileError::NotFound { .. })));
        let wake = rt.tokio_rt.block_on(rt.wake_device_inner(&id));
        assert!(matches!(wake, Err(MobileError::NotFound { .. })));
        let delete = rt.tokio_rt.block_on(rt.delete_device_inner(&id));
        assert!(matches!(delete, Err(MobileError::NotFound { .. })));

        let preserved = rt
            .tokio_rt
            .block_on(rt.device_repo.get_device(local.id))
            .expect("read local row")
            .expect("local row must remain untouched");
        assert_eq!(preserved.name, "Local Only");
        assert!(!preserved.favorite);
        assert!(preserved.wol.is_none());
    }

    #[test]
    fn signed_out_mutations_ignore_unlinked_account_only_rows() {
        let (_dir, rt) = runtime();
        let ep = EndpointIdentity::parse("4".repeat(32)).unwrap();
        let account_only = Device::new("Account Only", ep, DeviceOs::Windows, Utc::now()).unwrap();
        rt.tokio_rt
            .block_on(rt.device_repo.save_device(&account_only))
            .expect("save row");
        rt.tokio_rt
            .block_on(rt.device_repo.set_device_provenance(
                account_only.id,
                nndesk_domain::LocalDeviceProvenance::AccountOnly,
            ))
            .expect("mark account-only");

        let id = account_only.id.to_string();
        let rename = rt
            .tokio_rt
            .block_on(rt.rename_device_inner(&id, "Hacked".to_string()));
        assert!(matches!(rename, Err(MobileError::NotFound { .. })));
        let delete = rt.tokio_rt.block_on(rt.delete_device_inner(&id));
        assert!(matches!(delete, Err(MobileError::NotFound { .. })));
        let preserved = rt
            .tokio_rt
            .block_on(rt.device_repo.get_device(account_only.id))
            .expect("read row")
            .expect("row remains");
        assert_eq!(preserved.name, "Account Only");
    }
}
