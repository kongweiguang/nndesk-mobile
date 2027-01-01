//! 设备修改的账号切换回归：共享 endpoint 排队、旧上下文校验与 Pending 禁止本地回退。
//!
//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use super::{
    AccountIdentityState,
    device_sync::tests::{
        FakeDeviceRepo, FakeLocalNameStore, FakeVault, account, block_on, device, manager_with,
        manager_with_name_store, operation_context,
    },
    session_test_support::{spawn_stateful_server, stop_server, switch_session},
};
use crate::error::MobileError;

/// 双账号共享 endpoint 且操作排队时切账号，断言两台 Mock 服务都不会收到旧操作 HTTP。
#[test]
fn queued_account_mutation_with_shared_endpoint_never_uses_new_account_credentials() {
    let (base_a, state_a, stop_a, server_a) =
        spawn_stateful_server(1, 200, Duration::ZERO, None, None);
    let (base_b, state_b, stop_b, server_b) =
        spawn_stateful_server(1, 200, Duration::ZERO, None, None);
    let repo = Arc::new(FakeDeviceRepo::default());
    let shared = device('2', "Shared Endpoint");
    repo.devices.lock().unwrap().push(shared.clone());
    let manager = Arc::new(manager_with(repo, Arc::new(FakeVault::default())));
    let mut stored_a = account();
    stored_a.server_url = base_a.clone();
    manager.state.lock().unwrap().session = Some(stored_a);
    let context = operation_context(&manager);
    let scope_a = match &context.identity {
        AccountIdentityState::SignedIn(scope) => scope.clone(),
        _ => panic!("account A must be signed in"),
    };
    let resolved = block_on(manager.device_repo.get_account_device(&scope_a, shared.id))
        .expect("resolve shared device")
        .expect("account A device row");
    assert_eq!(resolved.endpoint_id, shared.endpoint_id);

    let mut stored_b = account();
    stored_b.server_url = base_b.clone();
    stored_b.user_id = "u-b".to_string();
    stored_b.username = "bob".to_string();
    stored_b.token = "token-b".to_string();
    let endpoint = resolved.endpoint_id.as_str().to_string();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        let sync_guard = manager.sync_lock.lock().await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let task_manager = Arc::clone(&manager);
        let task_context = context.clone();
        let task_endpoint = endpoint.clone();
        let task = tokio::spawn(async move {
            let _ = started_tx.send(());
            task_manager
                .rename_synced_device(
                    &task_endpoint,
                    "Old Account Name".to_string(),
                    &task_context,
                )
                .await
        });
        started_rx.await.expect("mutation started");
        tokio::task::yield_now().await;
        switch_session(&manager, stored_b).await;
        drop(sync_guard);
        task.await.expect("mutation task")
    });
    stop_server(&base_a, &stop_a, server_a);
    stop_server(&base_b, &stop_b, server_b);

    assert!(matches!(result, Err(MobileError::Cancelled { .. })));
    assert!(state_a.lock().unwrap().requests.is_empty());
    assert!(
        state_b.lock().unwrap().requests.is_empty(),
        "account B must not receive account A's queued HTTP mutation"
    );
}

/// 本机改名同样在取锁后校验原始上下文，网络与本地写入必须同时取消。
#[test]
fn queued_local_rename_rechecks_context_before_http_or_local_write() {
    let (base_a, state_a, stop_a, server_a) =
        spawn_stateful_server(1, 200, Duration::ZERO, None, None);
    let (base_b, state_b, stop_b, server_b) =
        spawn_stateful_server(1, 200, Duration::ZERO, None, None);
    let store = Arc::new(FakeLocalNameStore::default());
    let manager = Arc::new(manager_with_name_store(
        Arc::new(FakeDeviceRepo::default()),
        Arc::new(FakeVault::default()),
        store.clone(),
    ));
    let mut stored_a = account();
    stored_a.server_url = base_a.clone();
    manager.state.lock().unwrap().session = Some(stored_a);
    let context = operation_context(&manager);
    let mut stored_b = account();
    stored_b.server_url = base_b.clone();
    stored_b.user_id = "u-b".to_string();
    stored_b.token = "token-b".to_string();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        let sync_guard = manager.sync_lock.lock().await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let task_manager = Arc::clone(&manager);
        let task_context = context.clone();
        let task = tokio::spawn(async move {
            let _ = started_tx.send(());
            task_manager
                .rename_local_device_with_context("Old Account Phone".to_string(), &task_context)
                .await
        });
        started_rx.await.expect("local rename started");
        tokio::task::yield_now().await;
        switch_session(&manager, stored_b).await;
        drop(sync_guard);
        task.await.expect("local rename task")
    });
    stop_server(&base_a, &stop_a, server_a);
    stop_server(&base_b, &stop_b, server_b);

    assert!(matches!(result, Err(MobileError::Cancelled { .. })));
    assert!(store.persisted.lock().unwrap().is_empty());
    assert!(state_a.lock().unwrap().requests.is_empty());
    assert!(state_b.lock().unwrap().requests.is_empty());
}

/// 会话缺少有效 user_id（空串）时一律按未登录处理，不再进入 Pending 中间态。
#[test]
fn empty_user_id_is_treated_as_signed_out() {
    let store = Arc::new(FakeLocalNameStore::default());
    let manager = manager_with_name_store(
        Arc::new(FakeDeviceRepo::default()),
        Arc::new(FakeVault::default()),
        store.clone(),
    );
    let mut stored = account();
    stored.server_url = "http://127.0.0.1:1".to_string();
    stored.user_id = String::new();
    manager.state.lock().unwrap().session = Some(stored);
    let context = operation_context(&manager);

    assert!(matches!(context.identity, AccountIdentityState::SignedOut));
    assert!(manager.active_account_scope().is_none());
}
