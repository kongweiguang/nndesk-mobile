//! 移动端跨语言安全密钥库（Android Keystore / iOS Keychain）主密钥提供器适配层、移动端补充偏好存储与脱敏诊断日志缓冲。
//!
//! @author kongweiguang

use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use chrono::Utc;
use nndesk_infrastructure::{InfraError, MasterKeyProvider, storage::atomic::atomic_write_file};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    error::MobileError,
    types::{MobileInteractionMode, MobileMasterKeyProvider, MobileQualityPreset},
};

/// Vault 主密钥固定字节长度（256-bit）。
const MASTER_KEY_LEN: usize = 32;
/// 内存脱敏诊断日志环形缓冲最大保留行数。
const MAX_DIAGNOSTIC_LINES: usize = 400;

/// 将 UniFFI 注入的 `MobileMasterKeyProvider`（底层由 Android Keystore 或 iOS Keychain 安全封装）
/// 适配为 `nndesk-infrastructure::MasterKeyProvider`。
pub struct ForeignKeystoreMasterKeyAdapter {
    foreign: Arc<dyn MobileMasterKeyProvider>,
}

impl ForeignKeystoreMasterKeyAdapter {
    /// 包装外层宿主语言注入的主密钥提供器。
    pub fn new(foreign: Arc<dyn MobileMasterKeyProvider>) -> Self {
        Self { foreign }
    }
}

impl MasterKeyProvider for ForeignKeystoreMasterKeyAdapter {
    /// 从宿主安全密钥库读取解封后的 32 字节主密钥并立即装入 `Zeroizing` 擦除容器。
    fn load_master_key(&self) -> Result<Option<Zeroizing<[u8; MASTER_KEY_LEN]>>, InfraError> {
        let Some(raw) = self.foreign.load_master_key() else {
            return Ok(None);
        };
        let raw = Zeroizing::new(raw);
        if raw.len() != MASTER_KEY_LEN {
            return Err(InfraError::VaultCorrupt {
                reason: format!(
                    "宿主安全密钥库返回的主密钥长度异常：期望 {MASTER_KEY_LEN} 字节，实际 {} 字节",
                    raw.len()
                ),
            });
        }
        let mut key = Zeroizing::new([0u8; MASTER_KEY_LEN]);
        key.copy_from_slice(&raw);
        Ok(Some(key))
    }

    /// 将 32 字节主密钥交给宿主安全密钥库加密封装落盘，并在写入后回读校验确保未静默丢写。
    fn store_master_key(&self, key: &[u8; MASTER_KEY_LEN]) -> Result<(), InfraError> {
        self.foreign.store_master_key(key.to_vec());
        match self.foreign.load_master_key() {
            Some(roundtrip) => {
                let roundtrip = Zeroizing::new(roundtrip);
                if roundtrip.as_slice() == key.as_slice() {
                    Ok(())
                } else {
                    Err(InfraError::Keyring {
                        reason: "宿主安全密钥库主密钥回读校验不一致".to_owned(),
                    })
                }
            }
            None => Err(InfraError::Keyring {
                reason: "宿主安全密钥库未能持久化主密钥".to_owned(),
            }),
        }
    }

    /// 删除宿主安全密钥库中保存的主密钥记录。
    fn delete_master_key(&self) -> Result<(), InfraError> {
        self.foreign.delete_master_key();
        Ok(())
    }

    fn provider_name(&self) -> &'static str {
        "mobile-keystore-foreign"
    }
}

/// 补充保存移动端专属 UI 偏好（不改动桌面共享 `settings.toml` schema，避免双端 schema 分叉）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileExtraPrefs {
    pub default_interaction_mode: String,
    pub default_quality_preset: String,
    pub default_landscape: bool,
    pub auto_read_clipboard_assist: bool,
    pub custom_relay_urls: Vec<String>,
}

impl Default for MobileExtraPrefs {
    fn default() -> Self {
        Self {
            default_interaction_mode: "mouse_pointer".to_owned(),
            default_quality_preset: "auto".to_owned(),
            default_landscape: true,
            auto_read_clipboard_assist: false,
            custom_relay_urls: Vec::new(),
        }
    }
}

/// 串行化 `mobile_prefs.json` 写入，避免并发保存争抢同一目标文件。
static MOBILE_EXTRA_PREFS_SAVE_LOCK: Mutex<()> = Mutex::new(());

impl MobileExtraPrefs {
    /// 从数据根目录读取移动端专属偏好，文件不存在或损坏时安全回退默认值。
    pub fn load(data_root: &Path) -> Self {
        let path = Self::file_path(data_root);
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    /// 原子保存移动端专属偏好（经基础设施唯一临时文件原子落盘，并在进程内串行化写入）。
    pub fn save(&self, data_root: &Path) -> Result<(), MobileError> {
        let _guard = MOBILE_EXTRA_PREFS_SAVE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = Self::file_path(data_root);
        let payload = serde_json::to_vec_pretty(self)
            .map_err(|err| MobileError::storage(format!("序列化移动端偏好失败：{err}")))?;
        atomic_write_file(&path, &payload)
            .map_err(|err| MobileError::storage(format!("保存移动端偏好文件失败：{err}")))
    }

    /// 解析保存的操控模式枚举（完整覆盖指针、触屏、触控滚动与只读观看四态）。
    pub fn interaction_mode(&self) -> MobileInteractionMode {
        match self.default_interaction_mode.as_str() {
            "direct_touch" => MobileInteractionMode::DirectTouch,
            "touch_scroll" => MobileInteractionMode::TouchScroll,
            "view_only" => MobileInteractionMode::ViewOnly,
            _ => MobileInteractionMode::MousePointer,
        }
    }

    /// 写入操控模式字符串标签（保证 `TouchScroll` 1:1 落盘，绝不退化为 `DirectTouch`）。
    pub fn set_interaction_mode(&mut self, mode: MobileInteractionMode) {
        self.default_interaction_mode = match mode {
            MobileInteractionMode::MousePointer => "mouse_pointer",
            MobileInteractionMode::DirectTouch => "direct_touch",
            MobileInteractionMode::TouchScroll => "touch_scroll",
            MobileInteractionMode::ViewOnly => "view_only",
        }
        .to_owned();
    }

    /// 解析保存的画质预设枚举。
    pub fn quality_preset(&self) -> MobileQualityPreset {
        match self.default_quality_preset.as_str() {
            "ultra" => MobileQualityPreset::Ultra,
            "high" => MobileQualityPreset::High,
            "smooth" => MobileQualityPreset::Smooth,
            _ => MobileQualityPreset::Auto,
        }
    }

    /// 写入画质预设字符串标签。
    pub fn set_quality_preset(&mut self, preset: MobileQualityPreset) {
        self.default_quality_preset = match preset {
            MobileQualityPreset::Auto => "auto",
            MobileQualityPreset::Ultra => "ultra",
            MobileQualityPreset::High => "high",
            MobileQualityPreset::Smooth => "smooth",
        }
        .to_owned();
    }

    fn file_path(data_root: &Path) -> PathBuf {
        data_root.join("mobile_prefs.json")
    }
}

/// 线程安全的内存环形脱敏诊断日志收集器，供「我的 -> 导出诊断日志」直接生成可读排查报告。
#[derive(Default)]
pub struct DiagnosticLogBuffer {
    lines: Mutex<VecDeque<String>>,
}

impl DiagnosticLogBuffer {
    /// 创建空的诊断日志缓冲。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一条带 UTC 时间戳的诊断记录（调用方不得传入明文 Token、密码或 PIN）。
    pub fn record(&self, category: &str, message: impl AsRef<str>) {
        let entry = format!(
            "[{}] [{}] {}",
            Utc::now().to_rfc3339(),
            category,
            message.as_ref()
        );
        let mut guard = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        if guard.len() >= MAX_DIAGNOSTIC_LINES {
            guard.pop_front();
        }
        guard.push_back(entry);
    }

    /// 导出包含版本、平台与最近事件序列的完整脱敏诊断文本。
    pub fn export_report(&self, local_endpoint_short: &str, relay_summary: &str) -> String {
        let guard = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = String::new();
        out.push_str("=== nnDesk Mobile Diagnostic Report ===\n");
        out.push_str(&format!("version: {}\n", env!("CARGO_PKG_VERSION")));
        out.push_str(&format!("target_os: {}\n", std::env::consts::OS));
        out.push_str(&format!("target_arch: {}\n", std::env::consts::ARCH));
        out.push_str(&format!("endpoint: {local_endpoint_short}\n"));
        out.push_str(&format!("relay: {relay_summary}\n"));
        out.push_str("--- recent events ---\n");
        for line in guard.iter() {
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}
