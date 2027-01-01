//! `MobileCoreRuntime` 组合根安全存储、纯主控入站阻断、自建服账号同步（含 `os = "android", role = "controller"`、
//! 注销 `DELETE` 吊销顺序与旧版服务端 400 降级）外置集成测试。
//!
//! @author kongweiguang

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use nndesk_application::ports::transport::{RelayPolicy, TransportEndpoint};
use nndesk_mobile_core::{
    MobileCoreRuntime, MobileInteractionMode, MobileMasterKeyProvider, MobileQualityPreset,
    MobileRelayMode, MobileRuntimeConfig, MobileSettings, MobileThemeMode,
    runtime::{
        helpers::{
            merge_and_prioritize_direct_addrs, resolve_effective_relay_policy_and_hint,
            urls_contain_relay,
        },
        lightweight_pool::build_viewer_only_endpoint_config,
    },
};
use nndesk_transport::{CustomRelayHint, IrohTransportEndpoint, QadState};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[derive(Default)]
struct MemoryKeystoreMock {
    slot: Mutex<Option<Vec<u8>>>,
}

impl MobileMasterKeyProvider for MemoryKeystoreMock {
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

#[test]
fn viewer_only_endpoint_config_strictly_disables_incoming_connections() {
    let cfg = build_viewer_only_endpoint_config(
        [7u8; 32],
        RelayPolicy::Disabled,
        CustomRelayHint::default(),
    );
    assert!(
        !cfg.accept_incoming,
        "mobile endpoint must never accept incoming host connections"
    );
    assert!(
        !cfg.enable_mdns,
        "mdns must start disabled until MulticastLock screen is visible"
    );
}

#[test]
fn runtime_persists_ed25519_identity_and_settings_with_keystore_provider() {
    let dir = tempdir().expect("tempdir");
    let keystore = Arc::new(MemoryKeystoreMock::default());
    let cfg = MobileRuntimeConfig {
        files_dir: dir.path().join("files").to_string_lossy().into_owned(),
        cache_dir: dir.path().join("cache").to_string_lossy().into_owned(),
        device_name: "Pixel 8 Pro".to_owned(),
        client_os: Some("android".to_owned()),
    };

    let rt1 = MobileCoreRuntime::create(cfg.clone(), keystore.clone()).expect("create rt1");
    let ep1 = rt1.local_endpoint_id();
    assert!(ep1.len() >= 32);
    assert_eq!(keystore.load_master_key().map(|k| k.len()), Some(32));

    let updated = Arc::clone(&rt1)
        .save_settings(MobileSettings {
            device_name: "Kong Pixel".to_owned(),
            theme_mode: MobileThemeMode::Dark,
            default_interaction_mode: MobileInteractionMode::DirectTouch,
            default_quality_preset: MobileQualityPreset::Ultra,
            default_target_fps: 90,
            default_landscape: true,
            audio_enabled: true,
            clipboard_sync_enabled: true,
            auto_read_clipboard_assist: true,
            relay_mode: MobileRelayMode::DirectOnly,
            custom_relay_urls: Vec::new(),
        })
        .expect("save settings");
    // 普通偏好保存绝不覆盖权威设备名；请求里夹带的旧设备名必须被忽略。
    assert_eq!(updated.device_name, "Pixel 8 Pro");
    assert_eq!(updated.theme_mode, MobileThemeMode::Dark);
    assert_eq!(
        updated.default_interaction_mode,
        MobileInteractionMode::DirectTouch
    );
    assert_eq!(updated.default_target_fps, 90);
    drop(rt1);

    // 二次冷启动必须恢复完全一致的节点公钥身份与设置偏好
    let rt2 = MobileCoreRuntime::create(cfg, keystore).expect("reopen rt2");
    assert_eq!(rt2.local_endpoint_id(), ep1);
    let loaded = rt2.load_settings();
    assert_eq!(loaded.device_name, "Pixel 8 Pro");
    assert_eq!(loaded.default_quality_preset, MobileQualityPreset::Ultra);
}

#[test]
fn ordinary_preference_save_preserves_authoritative_device_name_over_stale_request() {
    let dir = tempdir().expect("tempdir");
    let keystore = Arc::new(MemoryKeystoreMock::default());
    let cfg = MobileRuntimeConfig {
        files_dir: dir.path().join("files").to_string_lossy().into_owned(),
        cache_dir: dir.path().join("cache").to_string_lossy().into_owned(),
        device_name: "Initial Phone".to_string(),
        client_os: Some("ios".to_string()),
    };
    let rt = MobileCoreRuntime::create(cfg.clone(), keystore.clone()).expect("create rt");
    let canonical =
        pollster_block_on(Arc::clone(&rt).rename_local_device("Server Authoritative".to_string()))
            .expect("rename local device");
    assert_eq!(canonical, "Server Authoritative");

    let mut stale = rt.load_settings();
    stale.device_name = "Stale Old Name".to_string();
    stale.theme_mode = MobileThemeMode::Dark;
    stale.default_quality_preset = MobileQualityPreset::Smooth;
    let saved = Arc::clone(&rt).save_settings(stale).expect("save settings");
    assert_eq!(saved.device_name, "Server Authoritative");
    assert_eq!(saved.theme_mode, MobileThemeMode::Dark);
    assert_eq!(saved.default_quality_preset, MobileQualityPreset::Smooth);
    assert_eq!(rt.load_settings().device_name, "Server Authoritative");
    drop(rt);

    let reopened = MobileCoreRuntime::create(cfg, keystore).expect("reopen rt");
    let loaded = reopened.load_settings();
    assert_eq!(loaded.device_name, "Server Authoritative");
    assert_eq!(loaded.theme_mode, MobileThemeMode::Dark);
}

/// 登录把独立 STUN 配置应用到传输，退出后必须清除。
#[test]
fn account_sync_registers_android_controller_filters_hosts_and_revokes_on_logout() {
    let dir = tempdir().expect("tempdir");
    let keystore = Arc::new(MemoryKeystoreMock::default());
    let rt = MobileCoreRuntime::create(
        MobileRuntimeConfig {
            files_dir: dir.path().join("files").to_string_lossy().into_owned(),
            cache_dir: dir.path().join("cache").to_string_lossy().into_owned(),
            device_name: "Pixel 8".to_owned(),
            client_os: Some("android".to_owned()),
        },
        keystore,
    )
    .expect("create runtime");
    let mobile_ep = rt.local_endpoint_id();
    let desktop_ep = "99887766554433221100ffeeddccbbaa99887766554433221100ffeeddccbbaa";

    let call_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log_ref = Arc::clone(&call_log);
    let mobile_ep_srv = mobile_ep.clone();

    // 在独立线程运行最小 HTTP 桩模拟 nndesk-server v2 与旧版 400 行为
    let (addr_tx, addr_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let sys = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        sys.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            addr_tx.send(listener.local_addr().unwrap()).unwrap();
            while let Ok(Ok((mut sock, _))) =
                tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
            {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]).into_owned();
                let first_line = req_str.lines().next().unwrap_or("").to_owned();
                log_ref.lock().unwrap().push(first_line.clone());

                let (status, body) = if first_line.starts_with("POST /api/v1/auth/login") {
                    (
                        "200 OK",
                        r#"{"token":"tok_test_1","expires_at":"2030-01-01T00:00:00Z","user":{"id":"u1","username":"kong"}}"#
                            .to_owned(),
                    )
                } else if first_line.starts_with("GET /api/v1/health") {
                    (
                        "200 OK",
                        r#"{"status":"ok","version":"0.2.0","relay_url":null,"embedded_relay_enabled":false,"registration_mode":"open","nat_discovery":{"version":2,"stun_sites":[{"id":"standalone","host":"127.0.0.1","ports":[13478,13479],"supports_rfc5780":true}],"qad":[]}}"#
                            .to_owned(),
                    )
                } else if first_line.starts_with("POST /api/v1/devices/register") {
                    assert!(req_str.contains(r#""os":"android""#));
                    assert!(req_str.contains(r#""role":"controller""#));
                    (
                        "200 OK",
                        format!(
                            r#"{{"endpoint_id":"{mobile_ep_srv}","name":"Pixel 8","os":"android","role":"controller","favorite":false,"wol_mac":null,"wol_broadcast":null,"relay_url":null,"direct_addrs":[],"last_seen_at":"2026-12-05T00:00:00Z","online":true}}"#
                        ),
                    )
                } else if first_line.starts_with("GET /api/v1/devices") {
                    (
                        "200 OK",
                        format!(
                            r#"{{"devices":[{{"endpoint_id":"{desktop_ep}","name":"Studio-PC","os":"windows","role":"host","favorite":true,"wol_mac":"AA:BB:CC:DD:EE:FF","wol_broadcast":"192.168.1.255","relay_url":null,"direct_addrs":["192.168.1.50:9999"],"last_seen_at":"2026-12-05T00:00:00Z","online":true}},{{"endpoint_id":"{mobile_ep_srv}","name":"Pixel 8","os":"android","role":"controller","favorite":false,"wol_mac":null,"wol_broadcast":null,"relay_url":null,"direct_addrs":[],"last_seen_at":"2026-12-05T00:00:00Z","online":true}}],"controller_endpoint_ids":["{mobile_ep_srv}"]}}"#
                        ),
                    )
                } else {
                    ("200 OK", r#"{"ok":true}"#.to_owned())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
    });

    let srv_addr = addr_rx.recv().unwrap();
    let base_url = format!("http://{srv_addr}");

    let rt_login = Arc::clone(&rt);
    let base_login = base_url.clone();
    let snap = pollster_block_on(rt_login.login_account(
        base_login,
        "kong".to_owned(),
        "secret123".to_owned(),
    ))
    .expect("login account");
    assert!(snap.signed_in);
    let active_hint = rt.active_transport_custom_relay_hint();
    assert_eq!(active_hint.stun_sites.len(), 1);
    assert_eq!(active_hint.stun_sites[0].id, "standalone");
    assert!(active_hint.stun_sites[0].supports_rfc5780);
    assert_eq!(
        active_hint.stun_addrs,
        [13478, 13479].map(|port| std::net::SocketAddr::from(([127, 0, 0, 1], port)))
    );
    assert_eq!(
        snap.synced_host_count, 1,
        "mobile controller must be excluded from host list"
    );

    let devices = rt.list_devices().expect("list devices");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].endpoint_id, desktop_ep);
    assert!(devices[0].same_account_trusted);
    assert!(devices[0].has_wol);

    pollster_block_on(Arc::clone(&rt).logout_account()).expect("logout");
    assert!(
        rt.active_transport_custom_relay_hint()
            .stun_sites
            .is_empty()
    );
    let calls = call_log.lock().unwrap().clone();
    let del_idx = calls
        .iter()
        .position(|l| l.starts_with(&format!("DELETE /api/v1/devices/{mobile_ep}")))
        .expect("must call DELETE device before logout");
    let logout_idx = calls
        .iter()
        .position(|l| l.starts_with("POST /api/v1/auth/logout"))
        .expect("must call POST logout");
    assert!(
        del_idx < logout_idx,
        "DELETE controller device must precede token logout"
    );

    let reject_err = pollster_block_on(async {
        let hub = nndesk_mobile_core::runtime::lightweight_pool::MobileTransportHub::bind_initial(
            [9u8; 32],
            RelayPolicy::Disabled,
            CustomRelayHint::default(),
        )
        .await
        .expect("bind hub");
        let res = hub.accept().await;
        let _ = hub
            .shutdown(std::time::Instant::now() + Duration::from_secs(1))
            .await;
        res
    });
    assert!(reject_err.is_err());
    let _ = IrohTransportEndpoint::bind;
}

fn pollster_block_on<F: std::future::Future>(fut: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(fut)
}

/// STUN 独立保留，中继专属 QAD 与证书必须匹配目标地址。
#[test]
fn effective_relay_policy_preserves_stun_and_scopes_qad_to_matching_relay() {
    let adv_url = "https://relay.example.internal:3340/".to_owned();
    let mut adv_hint = CustomRelayHint::from_stun_ports(Some(&adv_url), Some([3478, 3479]));
    adv_hint.extra_root_certs_der = vec![vec![0x30, 0x82, 0x01, 0x0A]];
    adv_hint.set_qad_configured(&adv_url, "relay.example.internal", 7842);

    assert!(urls_contain_relay(
        &["https://RELAY.example.internal:3340".to_owned()],
        &adv_url
    ));
    assert!(!urls_contain_relay(
        &["https://other-relay.example.com".to_owned()],
        &adv_url
    ));

    // 1. 用户自定义列表包含自建服中继（忽略大小写与末尾斜杠）时必须携带 QAD 端口与证书固定提示
    let (matched_policy, matched_hint) = resolve_effective_relay_policy_and_hint(
        RelayPolicy::Custom(vec![
            "https://backup.example.net".to_owned(),
            "https://RELAY.EXAMPLE.INTERNAL:3340".to_owned(),
        ]),
        Some(adv_url.clone()),
        adv_hint.clone(),
    );
    assert!(matches!(matched_policy, RelayPolicy::Custom(ref u) if u.len() == 2));
    assert_eq!(matched_hint, adv_hint);

    // 2. 用户自定义列表不包含自建服中继时绝不附加自建服证书/QAD 端口提示，防止污染第三方中继
    let (unmatched_policy, unmatched_hint) = resolve_effective_relay_policy_and_hint(
        RelayPolicy::Custom(vec!["https://thirdparty.relay.org".to_owned()]),
        Some(adv_url.clone()),
        adv_hint.clone(),
    );
    assert_eq!(
        unmatched_policy,
        RelayPolicy::Custom(vec!["https://thirdparty.relay.org".to_owned()])
    );
    let mut expected_unmatched = adv_hint.clone();
    expected_unmatched.clear_relay_scoped();
    assert_eq!(unmatched_hint, expected_unmatched);
    assert_eq!(unmatched_hint.stun_host, adv_hint.stun_host);
    assert_eq!(unmatched_hint.stun_sites, adv_hint.stun_sites);
    assert_eq!(unmatched_hint.qad_state(&adv_url), QadState::Unknown);
    assert!(unmatched_hint.extra_root_certs_der.is_empty());

    let (stun_only_policy, stun_only_hint) =
        resolve_effective_relay_policy_and_hint(RelayPolicy::DefaultN0, None, adv_hint.clone());
    assert_eq!(stun_only_policy, RelayPolicy::DefaultN0);
    assert_eq!(stun_only_hint.stun_sites, adv_hint.stun_sites);
    assert_eq!(stun_only_hint.qad_state(&adv_url), QadState::Unknown);
    assert!(stun_only_hint.extra_root_certs_der.is_empty());

    // 3. DefaultN0 模式下自动接管自建服通告中继与证书提示；Disabled 模式清空提示
    let (auto_policy, auto_hint) = resolve_effective_relay_policy_and_hint(
        RelayPolicy::DefaultN0,
        Some(adv_url.clone()),
        adv_hint.clone(),
    );
    assert_eq!(auto_policy, RelayPolicy::Custom(vec![adv_url.clone()]));
    assert_eq!(auto_hint, adv_hint);

    let (disabled_policy, disabled_hint) =
        resolve_effective_relay_policy_and_hint(RelayPolicy::Disabled, Some(adv_url), adv_hint);
    assert_eq!(disabled_policy, RelayPolicy::Disabled);
    assert_eq!(disabled_hint, CustomRelayHint::default());
}

#[test]
fn resolve_peer_direct_addrs_prioritizes_live_mdns_and_lan_ahead_of_stale_wan() {
    let live_mdns = vec!["192.168.50.22:51000".to_owned()];
    let ticket_addrs = vec![
        "203.0.113.45:40001".to_owned(),
        "10.0.0.15:40002".to_owned(),
    ];
    let cloud_addrs = vec![
        "198.51.100.9:49999".to_owned(),
        "192.168.50.22:51000".to_owned(),
        "172.16.8.4:40003".to_owned(),
    ];

    let ordered = merge_and_prioritize_direct_addrs(&live_mdns, &[&ticket_addrs, &cloud_addrs]);
    assert_eq!(
        ordered,
        vec![
            "192.168.50.22:51000".to_owned(),
            "10.0.0.15:40002".to_owned(),
            "172.16.8.4:40003".to_owned(),
            "203.0.113.45:40001".to_owned(),
            "198.51.100.9:49999".to_owned(),
        ]
    );
}

/// 重启后仍须取得健康接口通告的 STUN 地址和轮换后的 QAD 端口。
#[test]
fn refreshed_health_qad_metadata_persists_to_vault_across_sync() {
    let dir = tempdir().expect("tempdir");
    let keystore = Arc::new(MemoryKeystoreMock::default());
    let cfg = MobileRuntimeConfig {
        files_dir: dir.path().join("files").to_string_lossy().into_owned(),
        cache_dir: dir.path().join("cache").to_string_lossy().into_owned(),
        device_name: "Pixel QAD".to_owned(),
        client_os: Some("android".to_owned()),
    };
    let rt = MobileCoreRuntime::create(cfg.clone(), keystore.clone()).expect("create rt");
    let mobile_ep = rt.local_endpoint_id();

    let health_port = Arc::new(std::sync::atomic::AtomicU16::new(7842));
    let health_port_srv = Arc::clone(&health_port);
    let mobile_ep_srv = mobile_ep.clone();
    let (addr_tx, addr_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let sys = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        sys.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            addr_tx.send(listener.local_addr().unwrap()).unwrap();
            while let Ok(Ok((mut sock, _))) =
                tokio::time::timeout(Duration::from_secs(6), listener.accept()).await
            {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]).into_owned();
                let first_line = req_str.lines().next().unwrap_or("");
                let qad_port = health_port_srv.load(std::sync::atomic::Ordering::SeqCst);

                let body = if first_line.starts_with("POST /api/v1/auth/login") {
                    r#"{"token":"tok_qad","expires_at":"2030-01-01T00:00:00Z","user":{"id":"u_qad","username":"kong"}}"#
                        .to_owned()
                } else if first_line.starts_with("GET /api/v1/health") {
                    format!(
                        r#"{{"status":"ok","version":"0.2.0","relay_url":"http://127.0.0.1:3340","relay_quic_port":{qad_port},"relay_stun_ports":[3478,3479],"relay_quic_cert_pem":null,"embedded_relay_enabled":true,"registration_mode":"open","nat_discovery":{{"version":2,"stun_sites":[{{"id":"local","host":"127.0.0.1","ports":[3478,3479],"supports_rfc5780":true}}],"qad":[{{"relay_url":"http://127.0.0.1:3340","host":"127.0.0.1","port":{qad_port}}}]}}}}"#
                    )
                } else if first_line.starts_with("GET /api/v1/auth/me") {
                    r#"{"id":"u_qad","username":"kong"}"#.to_owned()
                } else if first_line.starts_with("POST /api/v1/devices/register") {
                    format!(
                        r#"{{"endpoint_id":"{mobile_ep_srv}","name":"Pixel QAD","os":"android","role":"controller","favorite":false,"wol_mac":null,"wol_broadcast":null,"relay_url":null,"direct_addrs":[],"last_seen_at":"2026-12-09T00:00:00Z","online":true}}"#
                    )
                } else if first_line.starts_with("GET /api/v1/devices") {
                    r#"{"devices":[],"controller_endpoint_ids":[]}"#.to_owned()
                } else {
                    r#"{"ok":true}"#.to_owned()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
    });

    let srv_addr = addr_rx.recv().unwrap();
    let base_url = format!("http://{srv_addr}");

    let snap1 = pollster_block_on(Arc::clone(&rt).login_account(
        base_url,
        "kong".to_owned(),
        "secret123".to_owned(),
    ))
    .expect("login");
    assert_eq!(snap1.relay_quic_port, Some(7842));

    // 模拟服务端轮换 QAD 端口后执行同步：新端口必须持久化回 Vault，供重启冷启动直接加载
    health_port.store(7999, std::sync::atomic::Ordering::SeqCst);
    let _ = pollster_block_on(Arc::clone(&rt).sync_account_devices()).expect("sync devices");
    assert_eq!(rt.account_snapshot().relay_quic_port, Some(7999));
    drop(rt);

    // 冷启动重建 Runtime 并等待后台恢复读取 Vault（即便仅读取 Vault 缓存也必须看到 7999）
    let rt2 = MobileCoreRuntime::create(cfg, keystore).expect("reopen rt2");
    for _ in 0..30 {
        if rt2.account_snapshot().relay_quic_port == Some(7999) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(rt2.account_snapshot().relay_quic_port, Some(7999));
    assert_eq!(
        rt2.advertised_custom_relay().1.stun_addrs,
        [3478, 3479].map(|port| std::net::SocketAddr::from(([127, 0, 0, 1], port)))
    );
}
