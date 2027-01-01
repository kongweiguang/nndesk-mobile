//! 无 user_id 的旧 Vault 拒绝加载并清理，显式本地设备行保留且不影响离线使用。
//!
//! @author kongweiguang

use std::{
    fs,
    sync::{Arc, Mutex},
};

use nndesk_application::ports::storage::{DeviceRepository, SecretVault};
use nndesk_domain::{Device, DeviceOs, EndpointIdentity, LocalDeviceProvenance};
use nndesk_infrastructure::{
    DataDirLayout, EncryptedSecretVault, HybridMasterKeyProvider, LocalSealedKeyFileProvider,
    SqliteDeviceRepository,
};
use nndesk_mobile_core::{
    MobileCoreRuntime, MobileError, MobileMasterKeyProvider, MobileRuntimeConfig,
    security_adapter::ForeignKeystoreMasterKeyAdapter,
};
use tempfile::tempdir;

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

fn pollster_block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

/// 无 user_id 的旧 Vault 启动时不恢复为登录态并被安全清除，显式本地设备行保持原样。
#[test]
fn vault_without_user_id_is_rejected_while_explicit_local_device_is_preserved() {
    let dir = tempdir().expect("tempdir");
    let layout = DataDirLayout::from_root(dir.path().join("files")).expect("data layout");
    fs::create_dir_all(layout.root()).expect("create data dir");
    let keystore = Arc::new(MemoryKeystoreMock::default());

    let old_vault_json = r#"{"server_url":"http://127.0.0.1:1","username":"legacy","token":"legacy-token","relay_url":null}"#;
    let primary = Arc::new(ForeignKeystoreMasterKeyAdapter::new(keystore.clone()));
    let fallback = Arc::new(LocalSealedKeyFileProvider::new(
        layout.local_vault_key_path(),
    ));
    let vault = EncryptedSecretVault::new(
        layout.vault_path(),
        Arc::new(HybridMasterKeyProvider::new(primary, fallback)),
    );
    pollster_block_on(vault.store_secret(
        "nndesk/mobile/account/session/v1",
        old_vault_json.as_bytes(),
    ))
    .expect("write legacy vault");
    let local_pc = Device::new(
        "Explicit Local PC",
        EndpointIdentity::parse("ab".repeat(32)).expect("local endpoint"),
        DeviceOs::Windows,
        chrono::Utc::now(),
    )
    .expect("local device");
    let local_id = local_pc.id;
    {
        let repo = SqliteDeviceRepository::open(layout.devices_db_path()).expect("open db");
        pollster_block_on(repo.save_device(&local_pc)).expect("save local row");
        pollster_block_on(
            repo.set_device_provenance(local_id, LocalDeviceProvenance::ExplicitLocal),
        )
        .expect("mark explicit local row");
    }

    let rt = MobileCoreRuntime::create(
        MobileRuntimeConfig {
            files_dir: layout.root().to_string_lossy().into_owned(),
            cache_dir: dir.path().join("cache").to_string_lossy().into_owned(),
            device_name: "Legacy iPhone".to_string(),
            client_os: Some("ios".to_string()),
        },
        keystore,
    )
    .expect("create runtime");
    let snapshot = rt.account_snapshot();
    assert!(!snapshot.signed_in);
    let devices = rt.list_devices().expect("read local devices");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "Explicit Local PC");
    assert!(!devices[0].account_owned);
    drop(rt);

    let repo = SqliteDeviceRepository::open(layout.devices_db_path()).expect("verify db");
    let preserved = pollster_block_on(repo.get_device(local_id))
        .expect("read preserved local row")
        .expect("local row must remain");
    assert_eq!(preserved.name, "Explicit Local PC");
    assert!(
        pollster_block_on(vault.load_secret("nndesk/mobile/account/session/v1"))
            .expect("load vault")
            .is_none(),
        "incompatible vault entry without user_id must be purged"
    );
    let _ = MobileError::Conflict {
        reason: String::new(),
    };
}
