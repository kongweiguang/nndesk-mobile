//! 账号同步提交边界、服务端真值映射与会话代次隔离的回归测试。
//!
//! @author kongweiguang

mod nat_discovery;

use std::{
    future::Future,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use chrono::Utc;
use nndesk_application::{
    AppError,
    ports::{
        storage::{DeviceRepository, SecretVault},
        transport::PeerAddress,
    },
};
use nndesk_domain::{
    AccountHostSnapshot, AccountScope, Device, DeviceId, DeviceOs, EndpointIdentity,
    LocalDeviceProvenance, MacAddress,
};

use super::mapping::host_snapshot as map_host_snapshot;
use crate::{
    account_manager::{
        AccountMemoryState, AccountOperationContext, LocalDeviceNameStore,
        MOBILE_ACCOUNT_VAULT_KEY, MobileAccountManager, StoredMobileAccount,
    },
    error::MobileError,
    security_adapter::DiagnosticLogBuffer,
    server_client::{MobileServerClient, ServerDeviceDto, ServerHealthDto},
};

#[derive(Default)]
pub(crate) struct FakeDeviceRepo {
    pub(crate) devices: Mutex<Vec<Device>>,
    fail_reconcile: AtomicBool,
    pub(crate) reconcile_calls: AtomicUsize,
    pub(crate) clear_scope_calls: AtomicUsize,
}

#[async_trait::async_trait]
impl DeviceRepository for FakeDeviceRepo {
    async fn list_devices(&self) -> Result<Vec<Device>, AppError> {
        Ok(self.devices.lock().unwrap().clone())
    }

    async fn get_device(&self, id: DeviceId) -> Result<Option<Device>, AppError> {
        Ok(self
            .devices
            .lock()
            .unwrap()
            .iter()
            .find(|device| device.id == id)
            .cloned())
    }

    async fn find_by_endpoint(
        &self,
        endpoint_id: &EndpointIdentity,
    ) -> Result<Option<Device>, AppError> {
        Ok(self
            .devices
            .lock()
            .unwrap()
            .iter()
            .find(|device| device.endpoint_id == *endpoint_id)
            .cloned())
    }

    async fn save_device(&self, device: &Device) -> Result<(), AppError> {
        let mut devices = self.devices.lock().unwrap();
        if let Some(existing) = devices
            .iter_mut()
            .find(|saved| saved.id == device.id || saved.endpoint_id == device.endpoint_id)
        {
            *existing = device.clone();
        } else {
            devices.push(device.clone());
        }
        Ok(())
    }

    async fn delete_device(&self, id: DeviceId) -> Result<bool, AppError> {
        let mut devices = self.devices.lock().unwrap();
        let before = devices.len();
        devices.retain(|device| device.id != id);
        Ok(before != devices.len())
    }

    async fn update_device_default_profile(
        &self,
        endpoint_id: &EndpointIdentity,
        profile: &nndesk_domain::StreamProfile,
    ) -> Result<bool, AppError> {
        let mut devices = self.devices.lock().unwrap();
        if let Some(device) = devices
            .iter_mut()
            .find(|saved| saved.endpoint_id == *endpoint_id)
        {
            device.default_profile = profile.clone();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn reconcile_account_hosts(
        &self,
        _scope: &AccountScope,
        hosts: &[AccountHostSnapshot],
        now: chrono::DateTime<Utc>,
    ) -> Result<Vec<Device>, AppError> {
        self.reconcile_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_reconcile.load(Ordering::SeqCst) {
            return Err(AppError::Internal("injected reconcile failure".to_owned()));
        }
        let mut devices = self.devices.lock().unwrap();
        for host in hosts {
            if let Some(existing) = devices
                .iter_mut()
                .find(|device| device.endpoint_id == host.endpoint_id)
            {
                existing.name = host.name.clone();
                existing.os = host.os;
                existing.favorite = host.favorite;
                existing.wol = host.wol.clone();
                existing.status = if host.online {
                    nndesk_domain::DeviceStatus::Online
                } else {
                    nndesk_domain::DeviceStatus::Offline
                };
                existing.updated_at = now;
            } else {
                let mut device =
                    Device::new(host.name.clone(), host.endpoint_id.clone(), host.os, now)
                        .map_err(|err| AppError::Internal(err.to_string()))?;
                device.favorite = host.favorite;
                device.wol = host.wol.clone();
                devices.push(device);
            }
        }
        Ok(devices.clone())
    }

    async fn list_account_devices(&self, _scope: &AccountScope) -> Result<Vec<Device>, AppError> {
        Ok(self.devices.lock().unwrap().clone())
    }

    async fn get_account_device(
        &self,
        scope: &AccountScope,
        device_id: DeviceId,
    ) -> Result<Option<Device>, AppError> {
        Ok(self
            .list_account_devices(scope)
            .await?
            .into_iter()
            .find(|device| device.id == device_id))
    }

    async fn list_local_devices(&self) -> Result<Vec<Device>, AppError> {
        Ok(self.devices.lock().unwrap().clone())
    }

    async fn clear_account_scope(&self, _scope: &AccountScope) -> Result<(), AppError> {
        self.clear_scope_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn upsert_single_account_host(
        &self,
        _scope: &AccountScope,
        host: &AccountHostSnapshot,
        now: chrono::DateTime<Utc>,
    ) -> Result<Device, AppError> {
        self.reconcile_account_hosts(_scope, std::slice::from_ref(host), now)
            .await?;
        self.devices
            .lock()
            .unwrap()
            .iter()
            .find(|device| device.endpoint_id == host.endpoint_id)
            .cloned()
            .ok_or_else(|| AppError::Internal("host not found".to_owned()))
    }

    async fn remove_single_account_host(
        &self,
        _scope: &AccountScope,
        _endpoint_id: &EndpointIdentity,
    ) -> Result<bool, AppError> {
        Ok(false)
    }

    async fn set_device_provenance(
        &self,
        _id: DeviceId,
        _provenance: LocalDeviceProvenance,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn is_device_in_account_scope(
        &self,
        _scope: &AccountScope,
        endpoint_id: &EndpointIdentity,
    ) -> Result<bool, AppError> {
        Ok(self
            .devices
            .lock()
            .unwrap()
            .iter()
            .any(|device| device.endpoint_id == *endpoint_id))
    }
}

#[derive(Default)]
pub(crate) struct FakeLocalNameStore {
    pub(crate) persisted: Mutex<Vec<String>>,
    fail: AtomicBool,
}

#[async_trait::async_trait]
impl LocalDeviceNameStore for FakeLocalNameStore {
    async fn persist_local_device_name(&self, name: &str) -> Result<(), MobileError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(MobileError::storage("injected local name store failure"));
        }
        self.persisted.lock().unwrap().push(name.to_owned());
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct FakeVault {
    value: Mutex<Option<Vec<u8>>>,
    store_calls: AtomicUsize,
    fail_on_store: AtomicUsize,
}

#[async_trait::async_trait]
impl SecretVault for FakeVault {
    async fn store_secret(&self, key: &str, secret: &[u8]) -> Result<(), AppError> {
        assert_eq!(key, MOBILE_ACCOUNT_VAULT_KEY);
        let call = self.store_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_on_store.load(Ordering::SeqCst) == call {
            return Err(AppError::Internal(
                "injected Vault write failure".to_owned(),
            ));
        }
        *self.value.lock().unwrap() = Some(secret.to_vec());
        Ok(())
    }

    async fn load_secret(&self, key: &str) -> Result<Option<Vec<u8>>, AppError> {
        assert_eq!(key, MOBILE_ACCOUNT_VAULT_KEY);
        Ok(self.value.lock().unwrap().clone())
    }

    async fn delete_secret(&self, key: &str) -> Result<(), AppError> {
        assert_eq!(key, MOBILE_ACCOUNT_VAULT_KEY);
        *self.value.lock().unwrap() = None;
        Ok(())
    }
}

pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

pub(crate) fn manager_with(
    repo: Arc<FakeDeviceRepo>,
    vault: Arc<FakeVault>,
) -> MobileAccountManager {
    MobileAccountManager {
        api: MobileServerClient::new(&[]).expect("server client"),
        vault,
        device_repo: repo,
        diagnostics: Arc::new(DiagnosticLogBuffer::new()),
        local_endpoint: EndpointIdentity::parse("1".repeat(32)).expect("local endpoint"),
        client_os: "android".to_owned(),
        sync_lock: tokio::sync::Mutex::new(()),
        session_op_lock: tokio::sync::Mutex::new(()),
        lifecycle_lock: tokio::sync::Mutex::new(()),
        session_generation: AtomicU64::new(0),
        state: Mutex::new(AccountMemoryState::default()),
        local_name_store: None,
    }
}

pub(crate) fn operation_context(manager: &MobileAccountManager) -> AccountOperationContext {
    block_on(manager.capture_operation_context())
}

pub(crate) fn manager_with_name_store(
    repo: Arc<FakeDeviceRepo>,
    vault: Arc<FakeVault>,
    store: Arc<FakeLocalNameStore>,
) -> MobileAccountManager {
    manager_with(repo, vault).with_local_device_name_store(store)
}

/// 默认使用旧版会话记录，确保新增 NAT 字段保持向后兼容。
pub(crate) fn account() -> StoredMobileAccount {
    StoredMobileAccount {
        server_url: "https://a.example".to_owned(),
        user_id: "u-a".to_owned(),
        username: "kong".to_owned(),
        token: "token-a".to_owned(),
        relay_url: Some("https://relay-a.example".to_owned()),
        relay_quic_port: Some(7842),
        relay_stun_ports: Some([3478, 3479]),
        relay_quic_cert_pem: None,
        nat_discovery: None,
        synced_host_count: 0,
        last_synced_unix_secs: None,
        trusted_host_endpoints: Vec::new(),
    }
}

pub(crate) fn device(channel: char, name: &str) -> Device {
    Device::new(
        name,
        EndpointIdentity::parse(channel.to_string().repeat(32)).expect("endpoint"),
        DeviceOs::Windows,
        Utc::now(),
    )
    .expect("device")
}

fn host_snapshot(name: &str, channel: char, favorite: bool) -> AccountHostSnapshot {
    let endpoint = EndpointIdentity::parse(channel.to_string().repeat(32)).expect("endpoint");
    AccountHostSnapshot {
        endpoint_id: endpoint,
        name: name.to_owned(),
        os: DeviceOs::Windows,
        favorite,
        wol: None,
        relay_url: None,
        direct_addrs: Vec::new(),
        online: true,
        last_seen_at: Some(Utc::now()),
    }
}

fn health(relay_url: &str, port: u16) -> ServerHealthDto {
    ServerHealthDto {
        status: "ok".to_owned(),
        version: "0.2.0".to_owned(),
        relay_url: Some(relay_url.to_owned()),
        embedded_relay_enabled: true,
        registration_mode: "open".to_owned(),
        relay_quic_port: Some(port),
        relay_stun_ports: Some([3478, 3479]),
        relay_quic_cert_pem: None,
        nat_discovery: None,
    }
}

fn server_dto(name: &str, channel: char, favorite: bool) -> ServerDeviceDto {
    ServerDeviceDto {
        endpoint_id: channel.to_string().repeat(32),
        name: name.to_owned(),
        os: "windows".to_owned(),
        role: None,
        favorite,
        wol_mac: None,
        wol_broadcast: None,
        wol_port: None,
        relay_url: None,
        direct_addrs: Vec::new(),
        last_seen_at: Utc::now().to_rfc3339(),
        online: true,
        host_endpoint_id: None,
        client_kind: None,
    }
}

#[test]
fn vault_write_failure_never_touches_account_devices() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    *vault.value.lock().unwrap() = Some(b"old-vault".to_vec());
    vault.fail_on_store.store(1, Ordering::SeqCst);
    let manager = manager_with(repo.clone(), vault.clone());
    let hosts = vec![host_snapshot("first", '2', false)];

    let err = block_on(manager.persist_synced_account(
        &AccountScope::new("https://a.example", "u-a"),
        &hosts,
        &account(),
        Utc::now(),
    ))
    .expect_err("Vault failure must fail the whole sync");
    assert!(err.to_string().contains("Vault"));
    assert!(repo.devices.lock().unwrap().is_empty());
    assert_eq!(repo.reconcile_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        vault.value.lock().unwrap().as_deref(),
        Some(&b"old-vault"[..])
    );
}

#[test]
fn reconcile_failure_restores_previous_vault() {
    let repo = Arc::new(FakeDeviceRepo::default());
    repo.fail_reconcile.store(true, Ordering::SeqCst);
    let vault = Arc::new(FakeVault::default());
    *vault.value.lock().unwrap() = Some(b"old-vault".to_vec());
    let manager = manager_with(repo.clone(), vault.clone());

    let err = block_on(manager.persist_synced_account(
        &AccountScope::new("https://a.example", "u-a"),
        &[host_snapshot("first", '2', false)],
        &account(),
        Utc::now(),
    ))
    .expect_err("reconcile failure must fail the whole sync");
    assert!(err.to_string().contains("reconcile"));
    assert_eq!(
        vault.value.lock().unwrap().as_deref(),
        Some(&b"old-vault"[..])
    );
}

#[test]
fn server_favorite_false_and_missing_wol_clear_local_values() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let mut previous = device('2', "old-name");
    previous.favorite = true;
    previous.wol = Some(nndesk_domain::WakeOnLanConfig::new(
        MacAddress::parse("aa:bb:cc:dd:ee:ff").unwrap(),
    ));
    repo.devices.lock().unwrap().push(previous);
    let vault = Arc::new(FakeVault::default());
    let manager = manager_with(repo.clone(), vault);

    block_on(manager.persist_synced_account(
        &AccountScope::new("https://a.example", "u-a"),
        &[host_snapshot("server-name", '2', false)],
        &account(),
        Utc::now(),
    ))
    .expect("sync should commit exact server truth");

    let devices = repo.devices.lock().unwrap();
    assert_eq!(devices.len(), 1);
    assert!(!devices[0].favorite);
    assert!(devices[0].wol.is_none());
    assert_eq!(devices[0].name, "server-name");
}

#[test]
fn custom_wol_port_round_trips_from_server_snapshot() {
    let dto = ServerDeviceDto {
        wol_mac: Some("aa:bb:cc:dd:ee:ff".to_owned()),
        wol_broadcast: Some("192.168.1.255".to_owned()),
        wol_port: Some(7),
        ..server_dto("studio", '2', false)
    };
    let endpoint = EndpointIdentity::parse(&dto.endpoint_id).unwrap();
    let snapshot = map_host_snapshot(&dto, endpoint);
    let wol = snapshot.wol.expect("wol should parse");
    assert_eq!(wol.port, 7);
    assert_eq!(wol.broadcast_addr, "192.168.1.255");

    let cleared = map_host_snapshot(
        &server_dto("studio", '2', false),
        EndpointIdentity::parse("2".repeat(32)).unwrap(),
    );
    assert!(cleared.wol.is_none());
}

#[test]
fn stale_health_generation_cannot_restore_state_after_logout() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let manager = manager_with(repo, vault);
    {
        let mut guard = manager.state.lock().unwrap();
        guard.session = Some(account());
        guard.discovered_server_url = Some("https://a.example".to_owned());
        guard.discovered_relay_url = Some("https://relay-a.example".to_owned());
        guard.cloud_controllers.clear();
    }
    let stale_generation = manager.current_generation();
    assert!(block_on(
        manager.expire_session_if_token_matches(stale_generation, "token-a")
    ));
    assert!(manager.state.lock().unwrap().session.is_none());
    assert!(manager.current_generation() > stale_generation);

    block_on(manager.record_health_metadata_and_persist(
        &health("https://relay-a.example", 7842),
        Some("https://a.example"),
        Some(stale_generation),
    ));
    let guard = manager.state.lock().unwrap();
    assert!(guard.session.is_none());
    assert!(guard.discovered_server_url.is_none());
    assert!(guard.discovered_relay_url.is_none());
}

/// 跨服探测不得污染当前会话与后续注册的中继提示。
#[test]
fn cross_server_health_metadata_cannot_replace_active_session_relay() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let manager = manager_with(repo, vault.clone());
    {
        let mut guard = manager.state.lock().unwrap();
        guard.session = Some(account());
        guard.discovered_server_url = Some("https://a.example".to_owned());
        guard.discovered_relay_url = Some("https://relay-a.example".to_owned());
        guard.discovered_quic_port = Some(7842);
        guard.discovered_stun_ports = Some([3478, 3479]);
    }

    block_on(manager.record_health_metadata_and_persist(
        &health("https://relay-b.example", 9999),
        Some("https://b.example"),
        None,
    ));

    let guard = manager.state.lock().unwrap();
    assert_eq!(
        guard.discovered_server_url.as_deref(),
        Some("https://a.example")
    );
    assert_eq!(
        guard.discovered_relay_url.as_deref(),
        Some("https://relay-a.example")
    );
    assert_eq!(guard.discovered_quic_port, Some(7842));
    assert_eq!(
        guard
            .session
            .as_ref()
            .and_then(|session| session.relay_url.as_deref()),
        Some("https://relay-a.example")
    );
    drop(guard);
    assert_eq!(vault.store_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        manager.advertised_custom_relay().0.as_deref(),
        Some("https://relay-a.example")
    );
    assert_eq!(
        manager.snapshot().advertised_relay_url.as_deref(),
        Some("https://relay-a.example")
    );
    assert_eq!(
        manager.staged_health_fallback("https://b.example"),
        (None, None, None, None, None)
    );

    let staged_b = StoredMobileAccount {
        server_url: "https://b.example".to_owned(),
        relay_url: None,
        relay_quic_port: None,
        relay_stun_ports: None,
        relay_quic_cert_pem: None,
        ..account()
    };
    let local_a = PeerAddress {
        endpoint_id: EndpointIdentity::parse("1".repeat(32)).expect("endpoint"),
        direct_addrs: Vec::new(),
        relay_url: Some("https://relay-a.example".to_owned()),
    };
    assert_eq!(manager.registration_relay_url(&staged_b, &local_a), None);
}

#[test]
fn delayed_account_a_sync_cannot_overwrite_after_logout() {
    use crate::account_manager::session_test_support::{spawn_stateful_server, stop_server};

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (base, _server_state, stop, server) =
        spawn_stateful_server(4, 200, Duration::ZERO, Some(started_tx), Some(release_rx));

    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let manager = Arc::new(manager_with(repo.clone(), vault));
    let mut stored = account();
    stored.server_url = base.clone();
    {
        let mut guard = manager.state.lock().unwrap();
        guard.session = Some(stored);
    }
    let local_addr = PeerAddress {
        endpoint_id: EndpointIdentity::parse("1".repeat(32)).unwrap(),
        direct_addrs: Vec::new(),
        relay_url: None,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (sync_result, logout_result) = runtime.block_on(async {
        let sync_mgr = Arc::clone(&manager);
        let sync_addr = local_addr.clone();
        let sync_task =
            tokio::spawn(async move { sync_mgr.sync_devices_internal("Phone", &sync_addr).await });
        // 等待注册请求真正抵达服务端后再发起登出，并同步释放阻塞闸门，杜绝 sleep 竞态。
        tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)))
            .await
            .expect("join waiter")
            .expect("register request must arrive");
        let logout_mgr = Arc::clone(&manager);
        let logout_task = tokio::spawn(async move { logout_mgr.logout().await });
        // 确认登出已推进会话代次后再放行旧注册响应，确保取消语义确定触发。
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while manager.current_generation() == 0 && std::time::Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert!(manager.current_generation() > 0);
        let _ = release_tx.send(());
        let sync_res = sync_task.await.expect("sync task");
        let logout_res = logout_task.await.expect("logout task");
        (sync_res, logout_res)
    });
    stop_server(&base, &stop, server);
    logout_result.expect("logout should finish");
    assert!(matches!(
        sync_result,
        Err(crate::error::MobileError::Cancelled { .. })
    ));
    assert!(manager.state.lock().unwrap().session.is_none());
    assert!(repo.devices.lock().unwrap().is_empty());
    assert_eq!(repo.reconcile_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn server_first_rename_failure_leaves_account_device_untouched() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let manager = manager_with(repo.clone(), vault);
    let mut stored = account();
    stored.server_url = "http://127.0.0.1:1".to_owned();
    {
        let mut guard = manager.state.lock().unwrap();
        guard.session = Some(stored);
    }
    let existing = device('2', "old-name");
    repo.devices.lock().unwrap().push(existing.clone());

    let context = operation_context(&manager);
    let err = block_on(manager.rename_synced_device(
        existing.endpoint_id.as_str(),
        "new-name".to_string(),
        &context,
    ))
    .expect_err("network failure must surface");
    assert!(matches!(err, crate::error::MobileError::Network { .. }));
    let devices = repo.devices.lock().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "old-name");
}

#[test]
fn server_first_rename_success_updates_account_device_from_response() {
    let endpoint_id = "2".repeat(32);
    let response_endpoint = endpoint_id.clone();
    let (base, server) = spawn_http_server(1, move |request| {
        assert!(request.starts_with("PATCH /api/v1/devices/"));
        assert!(request.contains("\"name\":\"Renamed\""));
        let body = format!(
            r#"{{"endpoint_id":"{response_endpoint}","name":"Renamed","os":"windows","favorite":true,"last_seen_at":"2030-01-01T00:00:00Z","online":true}}"#
        );
        (200, body)
    });

    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let manager = manager_with(repo.clone(), vault);
    let mut stored = account();
    stored.server_url = base;
    {
        let mut guard = manager.state.lock().unwrap();
        guard.session = Some(stored);
    }
    let existing = device('2', "old-name");
    repo.devices.lock().unwrap().push(existing.clone());

    let context = operation_context(&manager);
    let updated = block_on(manager.rename_synced_device(
        existing.endpoint_id.as_str(),
        "Renamed".to_string(),
        &context,
    ))
    .expect("successful PATCH should commit");
    server.join().expect("server thread");
    assert_eq!(updated.name, "Renamed");
    assert!(updated.favorite);
    let devices = repo.devices.lock().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "Renamed");
    assert!(devices[0].favorite);
}

pub(crate) fn read_http_request(socket: &mut std::net::TcpStream) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if std::time::Instant::now() >= deadline {
            break;
        }
        match socket.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some(header_end) = text.find("\r\n\r\n") {
                    let content_length = text[..header_end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if buf.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn spawn_http_server<F>(
    expected_requests: usize,
    handler: F,
) -> (String, std::thread::JoinHandle<()>)
where
    F: Fn(&str) -> (u16, String) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = std::thread::spawn(move || {
        for _ in 0..expected_requests {
            let (mut socket, _) = listener.accept().expect("accept");
            let request = read_http_request(&mut socket);
            let (status, body) = handler(&request);
            let reason = match status {
                200 => "OK",
                400 => "Bad Request",
                401 => "Unauthorized",
                403 => "Forbidden",
                404 => "Not Found",
                422 => "Unprocessable Entity",
                500 => "Internal Server Error",
                _ => "OK",
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes());
        }
    });
    (format!("http://{addr}"), handle)
}

pub(crate) fn local_peer_addr() -> PeerAddress {
    PeerAddress {
        endpoint_id: EndpointIdentity::parse("1".repeat(32)).expect("endpoint"),
        direct_addrs: Vec::new(),
        relay_url: None,
    }
}

pub(crate) fn server_dto_json(endpoint_id: &str, name: &str) -> String {
    format!(
        r#"{{"endpoint_id":"{endpoint_id}","name":"{name}","os":"android","role":"controller","favorite":false,"wol_mac":null,"wol_broadcast":null,"wol_port":null,"relay_url":null,"direct_addrs":[],"last_seen_at":"2030-01-01T00:00:00Z","online":true}}"#
    )
}

#[test]
fn sync_pulls_authoritative_local_name_from_register_response_without_extra_writeback() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let store = Arc::new(FakeLocalNameStore::default());
    let manager = manager_with_name_store(repo, vault, store.clone());
    let local_ep = manager.local_endpoint.as_str().to_owned();
    let register_ep = local_ep.clone();
    let (base, server) = spawn_http_server(2, move |req| {
        if req.starts_with("POST /api/v1/devices/register") {
            (200, server_dto_json(&register_ep, "Register Authoritative"))
        } else {
            assert!(req.starts_with("GET /api/v1/devices"));
            (200, r#"{"devices":[]}"#.to_owned())
        }
    });
    let mut stored = account();
    stored.server_url = base;
    manager.state.lock().unwrap().session = Some(stored);

    block_on(manager.sync_devices_internal("Local Phone", &local_peer_addr()))
        .expect("sync should succeed");
    server.join().expect("server thread");

    assert_eq!(
        store.persisted.lock().unwrap().as_slice(),
        &["Register Authoritative".to_owned()]
    );
    assert!(
        manager
            .state
            .lock()
            .unwrap()
            .trusted_host_endpoints
            .is_empty()
    );
}

#[test]
fn sync_pulls_authoritative_local_name_from_host_list_when_register_body_is_empty() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let store = Arc::new(FakeLocalNameStore::default());
    let manager = manager_with_name_store(repo, vault, store.clone());
    let local_ep = manager.local_endpoint.as_str().to_owned();
    let list_ep = local_ep.clone();
    let (base, server) = spawn_http_server(2, move |req| {
        if req.starts_with("POST /api/v1/devices/register") {
            (200, "{}".to_owned())
        } else {
            assert!(req.starts_with("GET /api/v1/devices"));
            (
                200,
                format!(
                    r#"{{"devices":[{}]}}"#,
                    server_dto_json(&list_ep, "List Authoritative")
                ),
            )
        }
    });
    let mut stored = account();
    stored.server_url = base;
    manager.state.lock().unwrap().session = Some(stored);

    block_on(manager.sync_devices_internal("Local Phone", &local_peer_addr()))
        .expect("sync should succeed");
    server.join().expect("server thread");

    assert_eq!(
        store.persisted.lock().unwrap().as_slice(),
        &["List Authoritative".to_owned()]
    );
    assert!(
        manager
            .state
            .lock()
            .unwrap()
            .trusted_host_endpoints
            .is_empty()
    );
}

#[test]
fn rename_local_device_signed_in_uses_server_canonical_name_and_persists_only_after_success() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let store = Arc::new(FakeLocalNameStore::default());
    let manager = manager_with_name_store(repo, vault, store.clone());
    let local_ep = manager.local_endpoint.as_str().to_owned();
    let response_ep = local_ep.clone();
    let (base, server) = spawn_http_server(1, move |req| {
        assert!(req.starts_with(&format!("PATCH /api/v1/devices/{local_ep}")));
        assert!(req.contains(r#""name":"Requested""#));
        (200, server_dto_json(&response_ep, "Server Canonical"))
    });
    let mut stored = account();
    stored.server_url = base;
    manager.state.lock().unwrap().session = Some(stored);

    let canonical = block_on(manager.rename_local_device("  Requested  ".to_owned()))
        .expect("rename should succeed");
    server.join().expect("server thread");
    assert_eq!(canonical, "Server Canonical");
    assert_eq!(
        store.persisted.lock().unwrap().as_slice(),
        &["Server Canonical".to_owned()]
    );
}

#[test]
fn rename_local_device_server_failure_preserves_old_local_name() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let store = Arc::new(FakeLocalNameStore::default());
    let manager = manager_with_name_store(repo, vault, store.clone());
    let (base, server) = spawn_http_server(1, |req| {
        assert!(req.starts_with("PATCH /api/v1/devices/"));
        (
            500,
            r#"{"error":{"code":"internal","message":"boom"}}"#.to_owned(),
        )
    });
    let mut stored = account();
    stored.server_url = base;
    manager.state.lock().unwrap().session = Some(stored);

    let err = block_on(manager.rename_local_device("Requested".to_owned()))
        .expect_err("server failure must surface");
    server.join().expect("server thread");
    assert!(matches!(err, MobileError::Network { .. }));
    assert!(store.persisted.lock().unwrap().is_empty());
    assert!(manager.state.lock().unwrap().session.is_some());
}

#[test]
fn rename_local_device_401_expires_session_without_updating_local_name() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    *vault.value.lock().unwrap() = Some(b"stored-session".to_vec());
    let store = Arc::new(FakeLocalNameStore::default());
    let manager = manager_with_name_store(repo.clone(), vault.clone(), store.clone());
    let (base, server) = spawn_http_server(1, |req| {
        assert!(req.starts_with("PATCH /api/v1/devices/"));
        (
            401,
            r#"{"error":{"code":"unauthorized","message":"token expired"}}"#.to_owned(),
        )
    });
    let mut stored = account();
    stored.server_url = base;
    let stale_generation = manager.current_generation();
    manager.state.lock().unwrap().session = Some(stored);

    let err = block_on(manager.rename_local_device("Requested".to_owned()))
        .expect_err("401 must surface as auth failure");
    server.join().expect("server thread");
    assert!(matches!(err, MobileError::AuthFailed { .. }));
    assert!(manager.state.lock().unwrap().session.is_none());
    assert!(vault.value.lock().unwrap().is_none());
    assert_eq!(repo.clear_scope_calls.load(Ordering::SeqCst), 1);
    assert!(manager.current_generation() > stale_generation);
    assert!(store.persisted.lock().unwrap().is_empty());
}

#[test]
fn rename_local_device_signed_out_persists_clean_name_locally() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let store = Arc::new(FakeLocalNameStore::default());
    let manager = manager_with_name_store(repo, vault, store.clone());

    let name = block_on(manager.rename_local_device("  New Phone  ".to_owned()))
        .expect("signed-out rename should persist locally");
    assert_eq!(name, "New Phone");
    assert_eq!(
        store.persisted.lock().unwrap().as_slice(),
        &["New Phone".to_owned()]
    );
    let blank = block_on(manager.rename_local_device("   ".to_owned()))
        .expect_err("blank name must be rejected");
    assert!(matches!(blank, MobileError::InvalidArgument { .. }));
    assert_eq!(store.persisted.lock().unwrap().len(), 1);
}

#[test]
fn sync_401_on_register_expires_vault_memory_session_and_account_devices() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    *vault.value.lock().unwrap() = Some(b"stored-session".to_vec());
    let manager = manager_with(Arc::clone(&repo), Arc::clone(&vault));
    let (base, server) = spawn_http_server(1, |req| {
        assert!(req.starts_with("POST /api/v1/devices/register"));
        (
            401,
            r#"{"error":{"code":"unauthorized","message":"expired"}}"#.to_owned(),
        )
    });
    let mut stored = account();
    stored.server_url = base;
    let expected_generation = manager.current_generation();
    manager.state.lock().unwrap().session = Some(stored);

    let err = block_on(manager.sync_devices_internal("Phone", &local_peer_addr()))
        .expect_err("401 on register must fail sync");
    server.join().expect("server thread");
    assert!(matches!(err, MobileError::AuthFailed { .. }));
    assert!(manager.state.lock().unwrap().session.is_none());
    assert!(vault.value.lock().unwrap().is_none());
    assert_eq!(repo.clear_scope_calls.load(Ordering::SeqCst), 1);
    assert!(manager.current_generation() > expected_generation);
}

#[test]
fn sync_401_on_list_expires_vault_memory_session_and_account_devices() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    *vault.value.lock().unwrap() = Some(b"stored-session".to_vec());
    let manager = manager_with(Arc::clone(&repo), Arc::clone(&vault));
    let (base, server) = spawn_http_server(2, |req| {
        if req.starts_with("POST /api/v1/devices/register") {
            (200, "{}".to_owned())
        } else {
            assert!(req.starts_with("GET /api/v1/devices"));
            (
                401,
                r#"{"error":{"code":"unauthorized","message":"expired"}}"#.to_owned(),
            )
        }
    });
    let mut stored = account();
    stored.server_url = base;
    let expected_generation = manager.current_generation();
    manager.state.lock().unwrap().session = Some(stored);

    let err = block_on(manager.sync_devices_internal("Phone", &local_peer_addr()))
        .expect_err("401 on list must fail sync");
    server.join().expect("server thread");
    assert!(matches!(err, MobileError::AuthFailed { .. }));
    assert!(manager.state.lock().unwrap().session.is_none());
    assert!(vault.value.lock().unwrap().is_none());
    assert_eq!(repo.clear_scope_calls.load(Ordering::SeqCst), 1);
    assert!(manager.current_generation() > expected_generation);
}

#[test]
fn delete_synced_device_updates_vault_trusted_endpoints_and_count_for_restart() {
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let store = Arc::new(FakeLocalNameStore::default());
    let manager = manager_with_name_store(repo.clone(), vault.clone(), store);
    let ep_keep = EndpointIdentity::parse("2".repeat(32)).unwrap();
    let ep_del = EndpointIdentity::parse("3".repeat(32)).unwrap();
    let deleted_endpoint = ep_del.as_str().to_owned();
    let deleted_for_server = deleted_endpoint.clone();
    let (base, server) = spawn_http_server(1, move |req| {
        assert!(req.starts_with(&format!("DELETE /api/v1/devices/{deleted_for_server}")));
        (200, "{}".to_owned())
    });
    let mut stored = account();
    stored.server_url = base;
    stored.trusted_host_endpoints = vec![ep_keep.as_str().to_owned(), deleted_endpoint.clone()];
    stored.synced_host_count = 2;
    repo.devices
        .lock()
        .unwrap()
        .push(device('3', "Deleted Host"));
    {
        let mut guard = manager.state.lock().unwrap();
        guard
            .trusted_host_endpoints
            .insert(ep_keep.as_str().to_owned());
        guard
            .trusted_host_endpoints
            .insert(deleted_endpoint.clone());
        guard.synced_host_count = 2;
        guard.session = Some(stored);
    }

    let context = operation_context(&manager);
    block_on(manager.delete_synced_device(ep_del.as_str(), &context))
        .expect("delete should succeed");
    server.join().expect("server thread");
    assert_eq!(manager.snapshot().synced_host_count, 1);
    {
        let guard = manager.state.lock().unwrap();
        assert!(!guard.trusted_host_endpoints.contains(ep_del.as_str()));
        assert!(guard.trusted_host_endpoints.contains(ep_keep.as_str()));
        assert_eq!(guard.synced_host_count, 1);
    }
    let persisted: StoredMobileAccount = serde_json::from_slice(
        vault
            .value
            .lock()
            .unwrap()
            .as_deref()
            .expect("vault should contain updated session"),
    )
    .expect("persisted session json");
    assert_eq!(
        persisted.trusted_host_endpoints,
        vec![ep_keep.as_str().to_owned()]
    );
    assert_eq!(persisted.synced_host_count, 1);

    let rebooted = manager_with_name_store(
        Arc::new(FakeDeviceRepo::default()),
        vault,
        Arc::new(FakeLocalNameStore::default()),
    );
    assert!(block_on(rebooted.hydrate_cached_session_from_vault()));
    let guard = rebooted.state.lock().unwrap();
    assert!(!guard.trusted_host_endpoints.contains(ep_del.as_str()));
    assert!(guard.trusted_host_endpoints.contains(ep_keep.as_str()));
    assert_eq!(guard.synced_host_count, 1);
}
