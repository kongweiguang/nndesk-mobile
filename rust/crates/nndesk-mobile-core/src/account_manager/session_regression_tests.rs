//! 登出远端清理的确定性并发回归：注册交错、DELETE 500/超时与离线结果。
//!
//! @author kongweiguang

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use super::{
    device_sync::tests::{
        FakeDeviceRepo, FakeVault, account, block_on, local_peer_addr, manager_with,
    },
    session_test_support::{spawn_stateful_server, stop_server, wait_until},
};
use crate::error::MobileError;

/// 注册响应被闸门暂停时，断言 DELETE 必须等旧同步结束，且最终信任与令牌均撤销。
#[test]
fn logout_waits_for_inflight_registration_then_revokes_old_trust_and_token() {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (base, server_state, stop, server) =
        spawn_stateful_server(4, 200, Duration::ZERO, Some(started_tx), Some(release_rx));
    let repo = Arc::new(FakeDeviceRepo::default());
    let manager = Arc::new(manager_with(repo.clone(), Arc::new(FakeVault::default())));
    let mut stored = account();
    stored.server_url = base.clone();
    manager.state.lock().unwrap().session = Some(stored);

    let sync_manager = Arc::clone(&manager);
    let sync_thread = std::thread::spawn(move || {
        let local_addr = local_peer_addr();
        block_on(sync_manager.sync_devices_internal("Phone", &local_addr))
    });
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("register should be in flight");

    let logout_manager = Arc::clone(&manager);
    let logout_thread = std::thread::spawn(move || block_on(logout_manager.logout()));
    wait_until(|| manager.state.lock().unwrap().session.is_none());
    assert!(
        !server_state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "DELETE must wait until the old registration releases sync_lock"
    );

    release_tx.send(()).expect("release register");
    let sync_result = sync_thread.join().expect("sync thread");
    let logout = logout_thread
        .join()
        .expect("logout thread")
        .expect("logout result");
    stop_server(&base, &stop, server);

    assert!(matches!(sync_result, Err(MobileError::Cancelled { .. })));
    assert!(logout.local_cleared);
    assert!(logout.remote_unbind_succeeded);
    assert!(logout.token_logout_succeeded);
    assert_eq!(repo.reconcile_calls.load(Ordering::SeqCst), 0);
    let final_state = server_state.lock().unwrap();
    assert!(!final_state.registered);
    assert!(!final_state.token_valid);
    let delete_index = final_state
        .requests
        .iter()
        .position(|request| request.starts_with("DELETE "))
        .expect("DELETE request");
    let logout_index = final_state
        .requests
        .iter()
        .position(|request| request.starts_with("POST /api/v1/auth/logout"))
        .expect("token logout request");
    assert!(delete_index < logout_index);
    assert!(
        final_state.requests[delete_index]
            .to_ascii_lowercase()
            .contains("authorization: bearer token-a")
    );
}

/// DELETE 500 时保留服务端注册状态，并断言结构化结果不得假报解绑成功。
#[test]
fn logout_reports_delete_500_and_preserves_unconfirmed_registration_state() {
    let (base, server_state, stop, server) =
        spawn_stateful_server(2, 500, Duration::ZERO, None, None);
    let manager = manager_with(
        Arc::new(FakeDeviceRepo::default()),
        Arc::new(FakeVault::default()),
    );
    let mut stored = account();
    stored.server_url = base.clone();
    manager.state.lock().unwrap().session = Some(stored);

    let result = block_on(manager.logout()).expect("structured logout result");
    stop_server(&base, &stop, server);

    assert!(result.local_cleared);
    assert!(result.remote_unbind_attempted);
    assert!(!result.remote_unbind_succeeded);
    assert!(result.remote_unbind_error.is_some());
    assert!(result.token_logout_attempted);
    assert!(result.token_logout_succeeded);
    let final_state = server_state.lock().unwrap();
    assert!(
        final_state.registered,
        "failed DELETE must not fake revocation"
    );
    assert!(!final_state.token_valid);
}

/// 超时错误必须跨 FFI 保留，不能退化成静默成功。
#[test]
fn logout_reports_delete_timeout_instead_of_discarding_error() {
    // 比客户端默认的 6s 请求超时长 1s，确定覆盖真实超时路径，而非依赖调度巧合。
    let (base, server_state, stop, server) =
        spawn_stateful_server(2, 500, Duration::from_secs(7), None, None);
    let manager = manager_with(
        Arc::new(FakeDeviceRepo::default()),
        Arc::new(FakeVault::default()),
    );
    let mut stored = account();
    stored.server_url = base.clone();
    manager.state.lock().unwrap().session = Some(stored);

    let result = block_on(manager.logout()).expect("structured logout result");
    stop_server(&base, &stop, server);

    assert!(!result.remote_unbind_succeeded);
    let error = result
        .remote_unbind_error
        .expect("timeout error must be returned")
        .to_ascii_lowercase();
    assert!(
        error.contains("timed out") || error.contains("timeout") || error.contains("超时"),
        "expected DELETE timeout, got {error}"
    );
    assert!(result.token_logout_succeeded);
    assert!(server_state.lock().unwrap().registered);
}

/// 离线时本地会话仍退出，但解绑与令牌注销必须分别返回未确认。
#[test]
fn logout_offline_returns_local_and_both_remote_failures() {
    let manager = manager_with(
        Arc::new(FakeDeviceRepo::default()),
        Arc::new(FakeVault::default()),
    );
    let mut stored = account();
    stored.server_url = "http://127.0.0.1:1".to_owned();
    manager.state.lock().unwrap().session = Some(stored);

    let result = block_on(manager.logout()).expect("structured offline logout result");

    assert!(result.local_cleared);
    assert!(result.remote_unbind_attempted && !result.remote_unbind_succeeded);
    assert!(result.remote_unbind_error.is_some());
    assert!(result.token_logout_attempted && !result.token_logout_succeeded);
    assert!(result.token_logout_error.is_some());
    assert!(manager.state.lock().unwrap().session.is_none());
}
