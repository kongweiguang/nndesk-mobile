//! 服务端 NAT 发现契约、账号切换和并发提交回归。
//!
//! @author kongweiguang

use super::*;
use crate::runtime::helpers::resolve_effective_relay_policy_and_hint;
use nndesk_application::ports::transport::RelayPolicy;
use nndesk_transport::QadState;

/// 服务端 v2 使用公开 QAD 端口；没有扩展的旧服才可回退绑定端口。
#[test]
fn server_shaped_v2_discovery_overrides_legacy_and_respects_disabled() {
    let body = r#"{
        "status":"ok","version":"0.2.0","relay_url":"https://relay.example/",
        "embedded_relay_enabled":true,"registration_mode":"open",
        "relay_quic_port":7842,"relay_stun_ports":[3478,3479],
        "nat_discovery":{"version":2,"stun_sites":[{"id":"public","host":"stun.example",
          "ports":[13478,13479],"supports_rfc5780":true}],
          "qad":[{"relay_url":"https://RELAY.example","host":"qad.example","port":17842}]}
    }"#;
    let health: ServerHealthDto = serde_json::from_str(body).expect("server v2 JSON");
    let nat = health.nat_discovery.as_ref().expect("v2 extension");
    assert_eq!(nat.version, 2);
    assert_eq!(nat.qad[0].host, "qad.example");
    assert_eq!(nat.qad[0].port, 17842);
    assert!(nat.stun_sites[0].supports_rfc5780);

    let manager = manager_with(
        Arc::new(FakeDeviceRepo::default()),
        Arc::new(FakeVault::default()),
    );
    block_on(manager.record_health_metadata_and_persist(&health, Some("https://a.example"), None));
    let (_, hint) = manager.advertised_custom_relay();
    assert_eq!(
        hint.qad_state("https://relay.example"),
        QadState::Configured {
            host: "qad.example".to_owned(),
            port: 17842,
        }
    );
    assert_eq!(hint.stun_sites.len(), 1);
    assert_eq!(hint.stun_sites[0].ports, [13478, 13479]);
    assert!(hint.stun_sites[0].supports_rfc5780);

    let mut disabled = health.clone();
    disabled.nat_discovery.as_mut().unwrap().qad.clear();
    block_on(manager.record_health_metadata_and_persist(
        &disabled,
        Some("https://a.example"),
        None,
    ));
    assert_eq!(
        manager
            .advertised_custom_relay()
            .1
            .qad_state("https://relay.example"),
        QadState::Disabled
    );

    let mut unknown = health.clone();
    unknown.nat_discovery.as_mut().unwrap().version = 3;
    block_on(manager.record_health_metadata_and_persist(&unknown, Some("https://a.example"), None));
    assert_eq!(
        manager
            .advertised_custom_relay()
            .1
            .qad_state("https://relay.example"),
        QadState::Unknown
    );

    let mut legacy_json: serde_json::Value = serde_json::from_str(body).unwrap();
    legacy_json.as_object_mut().unwrap().remove("nat_discovery");
    let legacy: ServerHealthDto = serde_json::from_value(legacy_json.clone()).unwrap();
    assert!(legacy.nat_discovery.is_none());
    block_on(manager.record_health_metadata_and_persist(&legacy, Some("https://a.example"), None));
    let legacy_hint = manager.advertised_custom_relay().1;
    // 无 nat_discovery 扩展时不再按绑定端口猜测 QAD，保持 Unknown。
    assert_eq!(
        legacy_hint.qad_state("https://relay.example"),
        QadState::Unknown
    );
    assert_eq!(legacy_hint.stun_sites[0].ports, [3478, 3479]);
    legacy_json["nat_discovery"] = serde_json::Value::Null;
    assert!(
        serde_json::from_value::<ServerHealthDto>(legacy_json)
            .unwrap()
            .nat_discovery
            .is_none()
    );
}

/// 发现站点与中继选择解耦，同时避免把 QAD 与证书交给第三方中继。
#[test]
fn v2_stun_sites_survive_absent_and_unmatched_relay_policies() {
    let body = r#"{"status":"ok","version":"0.2.0","relay_url":null,
      "embedded_relay_enabled":false,"registration_mode":"open",
      "nat_discovery":{"version":2,"stun_sites":[{"id":"standalone","host":"stun.example",
      "ports":[13478,13479],"supports_rfc5780":true}],"qad":[]}}"#;
    let health: ServerHealthDto = serde_json::from_str(body).unwrap();
    let manager = manager_with(
        Arc::new(FakeDeviceRepo::default()),
        Arc::new(FakeVault::default()),
    );
    block_on(manager.record_health_metadata_and_persist(&health, Some("https://a.example"), None));
    let (advertised, hint) = manager.advertised_custom_relay();
    assert!(advertised.is_none());
    for policy in [
        RelayPolicy::DefaultN0,
        RelayPolicy::Custom(vec!["https://other.example".to_owned()]),
    ] {
        let (_, effective) =
            resolve_effective_relay_policy_and_hint(policy, advertised.clone(), hint.clone());
        assert_eq!(effective.stun_sites.len(), 1);
        assert_eq!(effective.stun_sites[0].host, "stun.example");
        assert!(effective.stun_sites[0].supports_rfc5780);
    }

    let mut with_relay = health;
    with_relay.relay_url = Some("https://relay.example".to_owned());
    block_on(manager.record_health_metadata_and_persist(
        &with_relay,
        Some("https://a.example"),
        None,
    ));
    let (advertised, hint) = manager.advertised_custom_relay();
    let (_, effective) = resolve_effective_relay_policy_and_hint(
        RelayPolicy::Custom(vec!["https://other.example".to_owned()]),
        advertised,
        hint,
    );
    assert_eq!(effective.stun_sites[0].id, "standalone");
    assert_eq!(
        effective.qad_state("https://relay.example"),
        QadState::Unknown
    );
    assert!(effective.extra_root_certs_der.is_empty());
}

/// 登录与注册共用同一暂存边界；切服后不得恢复旧服务器的 STUN 站点。
#[test]
fn login_then_registration_replaces_and_persists_server_nat_metadata() {
    let a_health = r#"{"status":"ok","version":"0.2.0","relay_url":"https://relay-a.example",
      "embedded_relay_enabled":true,"registration_mode":"open","relay_quic_port":7842,
      "nat_discovery":{"version":2,"stun_sites":[{"id":"a","host":"stun-a.example","ports":[3478,3479]}],
      "qad":[{"relay_url":"https://relay-a.example","host":"qad-a.example","port":17842}]}}"#;
    let b_health = r#"{"status":"ok","version":"0.2.0","relay_url":null,
      "embedded_relay_enabled":false,"registration_mode":"open",
      "nat_discovery":{"version":2,"stun_sites":[{"id":"b","host":"stun-b.example","ports":[4478,4479]}],"qad":[]}}"#;
    let (server_a, thread_a) = auth_health_server(a_health);
    let (server_b, thread_b) = auth_health_server(b_health);
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let manager = manager_with(repo.clone(), vault.clone());
    block_on(async {
        let generation = manager.current_generation();
        let staged = manager
            .authenticate_login(&server_a, "kong", "secret", generation)
            .await
            .unwrap();
        assert_eq!(staged.nat_discovery.as_ref().unwrap().qad[0].port, 17842);
        manager
            .sync_staged_devices_internal(staged, "phone", &local_peer_addr(), generation)
            .await
            .unwrap();
        assert_eq!(manager.advertised_custom_relay().1.stun_sites[0].id, "a");

        let generation = manager.current_generation();
        let staged = manager
            .authenticate_register(&server_b, "kong", "secret", None, generation)
            .await
            .unwrap();
        assert_eq!(staged.nat_discovery.as_ref().unwrap().stun_sites[0].id, "b");
        assert_eq!(manager.advertised_custom_relay().1.stun_sites[0].id, "a");
        manager
            .sync_staged_devices_internal(staged, "phone", &local_peer_addr(), generation)
            .await
            .unwrap();
        let (url, hint) = manager.advertised_custom_relay();
        assert!(url.is_none());
        assert_eq!(hint.stun_sites.len(), 1);
        assert_eq!(hint.stun_sites[0].id, "b");
        assert_eq!(
            manager
                .state
                .lock()
                .unwrap()
                .discovered_nat_discovery
                .as_ref()
                .unwrap()
                .stun_sites[0]
                .id,
            "b"
        );

        let restored = manager_with(repo, vault.clone());
        assert!(restored.hydrate_cached_session_from_vault().await);
        assert_eq!(restored.advertised_custom_relay().1.stun_sites[0].id, "b");
        let legacy: ServerHealthDto = serde_json::from_str(
            r#"{"status":"ok","version":"0.1.0",
          "relay_url":null,"embedded_relay_enabled":false,"registration_mode":"open"}"#,
        )
        .unwrap();
        restored
            .record_health_metadata_and_persist(&legacy, Some(&server_b), None)
            .await;
        assert!(restored.advertised_custom_relay().1.stun_sites.is_empty());
        let stored: StoredMobileAccount =
            serde_json::from_slice(vault.value.lock().unwrap().as_ref().unwrap()).unwrap();
        assert!(stored.nat_discovery.is_none());
    });
    thread_a.join().unwrap();
    thread_b.join().unwrap();
}

/// 在途设备同步必须保留其开始之后完成的同服健康刷新。
#[test]
fn device_sync_does_not_overwrite_newer_health_discovery() {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (server, server_thread) = spawn_http_server(2, move |request| {
        if request.starts_with("POST /api/v1/devices/register") {
            started_tx.send(()).unwrap();
            release_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("release sync");
            (200, server_dto_json(&"1".repeat(32), "phone"))
        } else {
            assert!(request.starts_with("GET /api/v1/devices"));
            (
                200,
                format!(
                    r#"{{"devices":[{{"endpoint_id":"{}","name":"host","os":"windows","role":"host","favorite":false,"relay_url":null,"last_seen_at":"2030-01-01T00:00:00Z","online":true}}]}}"#,
                    "2".repeat(32)
                ),
            )
        }
    });
    let repo = Arc::new(FakeDeviceRepo::default());
    let vault = Arc::new(FakeVault::default());
    let manager = Arc::new(manager_with(repo, vault.clone()));
    let mut session = account();
    session.server_url = server.clone();
    manager.state.lock().unwrap().session = Some(session);
    let health: ServerHealthDto = serde_json::from_str(r#"{"status":"ok","version":"0.2.0",
      "relay_url":"https://relay-new.example","embedded_relay_enabled":true,"registration_mode":"open",
      "relay_quic_port":7842,"nat_discovery":{"version":2,
      "stun_sites":[{"id":"new","host":"stun-new.example","ports":[4478,4479]}],
      "qad":[{"relay_url":"https://relay-new.example","host":"qad-new.example","port":17842}]}}"#).unwrap();
    block_on(async {
        let syncing = manager.clone();
        let task = tokio::spawn(async move {
            syncing
                .sync_devices_internal("phone", &local_peer_addr())
                .await
        });
        tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)))
            .await
            .unwrap()
            .expect("sync started");
        manager
            .record_health_metadata_and_persist(&health, Some(&server), None)
            .await;
        release_tx.send(()).unwrap();
        task.await.unwrap().expect("sync completes");
        let (_, hint) = manager.advertised_custom_relay();
        assert_eq!(hint.stun_sites[0].id, "new");
        assert_eq!(
            hint.qad_state("https://relay-new.example"),
            QadState::Configured {
                host: "qad-new.example".to_owned(),
                port: 17842,
            }
        );
        assert_eq!(
            manager
                .lookup_peer_context(&"2".repeat(32))
                .0
                .unwrap()
                .relay_url
                .as_deref(),
            Some("https://relay-new.example")
        );
        let stored: StoredMobileAccount =
            serde_json::from_slice(vault.value.lock().unwrap().as_ref().unwrap()).unwrap();
        assert_eq!(stored.nat_discovery.unwrap().stun_sites[0].id, "new");
    });
    server_thread.join().unwrap();
}

/// 最小鉴权与同步 HTTP 桩确保测试经过真实健康暂存和提交入口。
fn auth_health_server(health_body: &'static str) -> (String, std::thread::JoinHandle<()>) {
    spawn_http_server(4, move |request| {
        let body = if request.starts_with("POST /api/v1/auth/") {
            r#"{"token":"token","expires_at":"2030-01-01T00:00:00Z","user":{"id":"u","username":"kong"}}"#.to_owned()
        } else if request.starts_with("GET /api/v1/health") {
            health_body.to_owned()
        } else if request.starts_with("POST /api/v1/devices/register") {
            server_dto_json(&"1".repeat(32), "phone")
        } else {
            assert!(request.starts_with("GET /api/v1/devices"));
            r#"{"devices":[]}"#.to_owned()
        };
        (200, body)
    })
}
