//! 移动端自建 `nndesk-server` 异步 HTTP/JSON 客户端：
//! - 统一采用 `rustls`（`ring` 加密引擎 + `webpki-roots` Mozilla 根证书库 + 可选服务器自签 PEM 固定）构造 `tls_backend_preconfigured`，
//!   彻底根治 Android 无 `rustls-platform-verifier` Java 类导致的 HTTPS 握手崩溃；
//! - 原生对接 `@server-auth` 的 `os = "ios" | "android", role = "controller"` 绑定与 `DELETE /api/v1/devices/{endpoint_id}` 退出吊销。
//!
//! @author kongweiguang

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::{
    Client, Method, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE},
};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, pem::PemObject},
};
use serde::{Deserialize, Serialize};

use crate::error::MobileError;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(6);

/// 确保当前进程已安装 `ring` 作为 `rustls` 全局默认密码学提供器（幂等安全）。
pub fn ensure_rustls_ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 将 PEM 证书文本解析为 X.509 DER 证书字节数组列表，跳过畸形块且绝不 panic。
pub fn parse_pem_certs_to_der(pem: Option<&str>) -> Vec<Vec<u8>> {
    let Some(raw) = pem.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    CertificateDer::pem_slice_iter(raw.as_bytes())
        .filter_map(Result::ok)
        .map(|cert| cert.as_ref().to_vec())
        .collect()
}

/// 构造内置 Mozilla 根证书并合并可选额外自签根证书的 `rustls::ClientConfig`。
fn build_rustls_client_config(extra_der_certs: &[Vec<u8>]) -> Result<ClientConfig, MobileError> {
    ensure_rustls_ring_provider();
    let mut root_store = RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for der in extra_der_certs {
        let cert = CertificateDer::from(der.clone());
        let _ = root_store.add(cert);
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| MobileError::network(format!("初始化 TLS 协议栈失败：{err}")))?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Ok(config)
}

/// `GET /api/v1/health` 响应体。
#[derive(Clone, Debug, Deserialize)]
pub struct ServerHealthDto {
    pub status: String,
    pub version: String,
    pub relay_url: Option<String>,
    pub embedded_relay_enabled: bool,
    #[serde(default)]
    pub registration_mode: String,
    #[serde(default)]
    pub relay_quic_port: Option<u16>,
    #[serde(default)]
    pub relay_stun_ports: Option<[u16; 2]>,
    #[serde(default)]
    pub relay_quic_cert_pem: Option<String>,
    #[serde(default)]
    pub nat_discovery: Option<ServerNatDiscoveryDto>,
}

/// 移动端镜像服务端 v2 契约；基础设施的同名 DTO 仅在 desktop feature 下可用。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerNatDiscoveryDto {
    #[serde(default)]
    pub version: u8,
    #[serde(default)]
    pub stun_sites: Vec<ServerStunSiteDto>,
    #[serde(default)]
    pub qad: Vec<ServerQadEndpointDto>,
}

/// 单个 STUN 站点发现元数据（保留 `supports_rfc5780` 能力标记）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerStunSiteDto {
    #[serde(default)]
    pub id: String,
    pub host: String,
    #[serde(default)]
    pub ports: [u16; 2],
    #[serde(default)]
    pub supports_rfc5780: bool,
}

/// 单个自建中继 QAD 的公开主机和端口，不等同于服务端绑定端口。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerQadEndpointDto {
    pub relay_url: String,
    pub host: String,
    pub port: u16,
}

/// 用户概要信息。
#[derive(Clone, Debug, Deserialize)]
pub struct ServerUserDto {
    pub id: String,
    pub username: String,
}

/// 登录/注册成功响应。
#[derive(Clone, Debug, Deserialize)]
pub struct ServerAuthDto {
    pub token: String,
    pub expires_at: String,
    pub user: ServerUserDto,
}

/// `GET /api/v1/auth/me` 响应。
#[derive(Clone, Debug, Deserialize)]
pub struct ServerMeDto {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub device_count: u64,
}

/// 服务端返回的设备视图（兼容 v1 与 v2 `role` 扩展字段）。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct ServerDeviceDto {
    pub endpoint_id: String,
    pub name: String,
    pub os: String,
    #[serde(default)]
    pub role: Option<String>,
    pub favorite: bool,
    #[serde(default)]
    pub wol_mac: Option<String>,
    #[serde(default)]
    pub wol_broadcast: Option<String>,
    #[serde(default)]
    pub wol_port: Option<u16>,
    pub relay_url: Option<String>,
    #[serde(default)]
    pub direct_addrs: Vec<String>,
    pub last_seen_at: String,
    pub online: bool,
    #[serde(default)]
    pub host_endpoint_id: Option<String>,
    #[serde(default)]
    pub client_kind: Option<String>,
}

/// `GET /api/v1/devices` 响应外层信封。
#[derive(Clone, Debug, Deserialize)]
pub struct ServerDevicesEnvelope {
    pub devices: Vec<ServerDeviceDto>,
    #[serde(default)]
    pub controller_endpoint_ids: Vec<String>,
}

/// 移动端 `POST /api/v1/devices/register` 请求体（上报 `os = "ios" | "android", role = "controller"`）。
#[derive(Clone, Debug, Serialize)]
pub struct RegisterControllerRequest {
    pub endpoint_id: String,
    pub name: String,
    pub os: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    pub direct_addrs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_kind: Option<String>,
}

/// 移动端主机字段写回请求；内层 `Option` 将 WoL 的省略、清空与设置三态编码为 JSON。
#[derive(Clone, Debug, Default, Serialize)]
pub struct PatchMobileDeviceRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favorite: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wol_mac: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wol_broadcast: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wol_port: Option<Option<u16>>,
}

#[derive(Serialize)]
struct AuthBody<'a> {
    username: &'a str,
    password: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    invite_code: Option<&'a str>,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Deserialize)]
struct ErrorBody {
    code: String,
    message: String,
    retry_after_secs: Option<u64>,
}

/// 保留 reqwest 的超时分类，避免跨 FFI 只剩无法定位原因的笼统网络错误。
fn map_request_error(err: reqwest::Error, action: &str) -> MobileError {
    if err.is_timeout() {
        MobileError::Timeout {
            reason: format!("{action}超时：{err}"),
        }
    } else {
        MobileError::network(format!("{action}失败：{err}"))
    }
}

/// 面向自建 `nndesk-server` 的移动端异步 HTTP 客户端。
#[derive(Clone)]
pub struct MobileServerClient {
    http: Client,
}

impl MobileServerClient {
    /// 创建带预配置 `rustls`（`webpki-roots` + 可选额外根证书）与短超时的 HTTP 客户端。
    pub fn new(extra_der_certs: &[Vec<u8>]) -> Result<Self, MobileError> {
        let tls_config = build_rustls_client_config(extra_der_certs)?;
        let http = Client::builder()
            .tls_backend_preconfigured(tls_config)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .build()
            .map_err(|err| MobileError::network(format!("构建 HTTP 客户端失败：{err}")))?;
        Ok(Self { http })
    }

    /// 校验并规范化服务器 URL（要求 `http://` 或 `https://`，自动裁剪末尾 `/`）。
    pub fn normalize_base_url(raw: &str) -> Result<String, MobileError> {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(MobileError::invalid_arg(
                "请填写自建服务器地址（例如 https://desk.example.com）",
            ));
        }
        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            return Err(MobileError::invalid_arg(
                "服务器地址必须以 http:// 或 https:// 开头",
            ));
        }
        Ok(trimmed.to_owned())
    }

    /// 探测 `GET /api/v1/health` 并测量真实往返延迟毫秒数。
    pub async fn health(&self, server_url: &str) -> Result<(ServerHealthDto, u32), MobileError> {
        let base = Self::normalize_base_url(server_url)?;
        let started = Instant::now();
        let dto: ServerHealthDto = self
            .send_json::<(), _>(Method::GET, &format!("{base}/api/v1/health"), None, None)
            .await?;
        let latency_ms = started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
        Ok((dto, latency_ms))
    }

    /// 调用 `POST /api/v1/auth/register` 注册新账号。
    pub async fn register_account(
        &self,
        server_url: &str,
        username: &str,
        password: &str,
        invite_code: Option<&str>,
    ) -> Result<ServerAuthDto, MobileError> {
        let base = Self::normalize_base_url(server_url)?;
        let body = AuthBody {
            username: username.trim(),
            password,
            invite_code: invite_code.map(str::trim).filter(|s| !s.is_empty()),
        };
        self.send_json(
            Method::POST,
            &format!("{base}/api/v1/auth/register"),
            None,
            Some(&body),
        )
        .await
    }

    /// 调用 `POST /api/v1/auth/login` 登录获取会话令牌。
    pub async fn login_account(
        &self,
        server_url: &str,
        username: &str,
        password: &str,
    ) -> Result<ServerAuthDto, MobileError> {
        let base = Self::normalize_base_url(server_url)?;
        let body = AuthBody {
            username: username.trim(),
            password,
            invite_code: None,
        };
        self.send_json(
            Method::POST,
            &format!("{base}/api/v1/auth/login"),
            None,
            Some(&body),
        )
        .await
    }

    /// 调用 `GET /api/v1/auth/me` 验证令牌有效性与当前用户信息。
    pub async fn me(&self, server_url: &str, token: &str) -> Result<ServerMeDto, MobileError> {
        let base = Self::normalize_base_url(server_url)?;
        self.send_json::<(), _>(
            Method::GET,
            &format!("{base}/api/v1/auth/me"),
            Some(token),
            None,
        )
        .await
    }

    /// 将本移动设备以 `os = "ios" | "android", role = "controller"` 幂等注册至自建服以注入同账号免 PIN 信任。
    ///
    /// 成功时返回服务端响应中的本机权威设备快照；若网关返回空响应或无设备体则为 `None`，
    /// 调用方可继续由随后的 `list_host_devices` 拉取权威名称。非 2xx 响应一律按结构化错误上报，
    /// 不再静默降级为只读旧服模式。
    pub async fn register_controller_device(
        &self,
        server_url: &str,
        token: &str,
        req: &RegisterControllerRequest,
    ) -> Result<Option<ServerDeviceDto>, MobileError> {
        let base = Self::normalize_base_url(server_url)?;
        let url = format!("{base}/api/v1/devices/register");
        let json_bytes = serde_json::to_vec(req).map_err(|err| MobileError::Protocol {
            reason: format!("序列化设备注册请求失败：{err}"),
        })?;
        let resp = self
            .http
            .request(Method::POST, &url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(CONTENT_TYPE, "application/json")
            .body(json_bytes)
            .send()
            .await
            .map_err(|err| MobileError::network(format!("请求自建服务器失败：{err}")))?;

        let status = resp.status();
        let body = resp.bytes().await.unwrap_or_default();
        if status.is_success() {
            let dto = if body.iter().all(u8::is_ascii_whitespace) {
                None
            } else {
                serde_json::from_slice::<Option<ServerDeviceDto>>(&body)
                    .ok()
                    .flatten()
            };
            return Ok(dto);
        }
        Err(decode_api_error(status, &body))
    }

    /// 拉取 `GET /api/v1/devices` 账号名下受控电脑列表。
    pub async fn list_host_devices(
        &self,
        server_url: &str,
        token: &str,
    ) -> Result<ServerDevicesEnvelope, MobileError> {
        let base = Self::normalize_base_url(server_url)?;
        self.send_json::<(), _>(
            Method::GET,
            &format!("{base}/api/v1/devices?include_controllers=true"),
            Some(token),
            None,
        )
        .await
    }

    /// 将名称、收藏或 WoL 字段写回当前账号下的设备。
    pub async fn patch_device(
        &self,
        server_url: &str,
        token: &str,
        endpoint_id: &str,
        req: &PatchMobileDeviceRequest,
    ) -> Result<ServerDeviceDto, MobileError> {
        let base = Self::normalize_base_url(server_url)?;
        self.send_json(
            Method::PATCH,
            &format!("{base}/api/v1/devices/{endpoint_id}"),
            Some(token),
            Some(req),
        )
        .await
    }

    /// 退出时解绑本移动主控端；404 表示早已解绑，按幂等成功处理。
    pub async fn delete_device_idempotent(
        &self,
        server_url: &str,
        token: &str,
        endpoint_id: &str,
    ) -> Result<(), MobileError> {
        self.delete_device_request(server_url, token, endpoint_id, true)
            .await
    }

    /// 显式删除账号主机；包括 404 在内的所有非 2xx 都返回对应服务端错误。
    pub async fn delete_host_device(
        &self,
        server_url: &str,
        token: &str,
        endpoint_id: &str,
    ) -> Result<(), MobileError> {
        self.delete_device_request(server_url, token, endpoint_id, false)
            .await
    }

    async fn delete_device_request(
        &self,
        server_url: &str,
        token: &str,
        endpoint_id: &str,
        not_found_is_success: bool,
    ) -> Result<(), MobileError> {
        let base = Self::normalize_base_url(server_url)?;
        let url = format!("{base}/api/v1/devices/{endpoint_id}");
        let resp = self
            .http
            .request(Method::DELETE, &url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await
            .map_err(|err| map_request_error(err, "请求解绑设备"))?;
        let status = resp.status();
        if status.is_success() || (not_found_is_success && status == StatusCode::NOT_FOUND) {
            return Ok(());
        }
        let body = resp.bytes().await.unwrap_or_default();
        Err(decode_api_error(status, &body))
    }

    /// 调用 `POST /api/v1/auth/logout` 吊销服务端会话令牌。
    pub async fn logout(&self, server_url: &str, token: &str) -> Result<(), MobileError> {
        let base = Self::normalize_base_url(server_url)?;
        let _: serde_json::Value = self
            .send_json::<(), _>(
                Method::POST,
                &format!("{base}/api/v1/auth/logout"),
                Some(token),
                None,
            )
            .await?;
        Ok(())
    }

    async fn send_json<B, R>(
        &self,
        method: Method,
        url: &str,
        token: Option<&str>,
        body: Option<&B>,
    ) -> Result<R, MobileError>
    where
        B: Serialize + ?Sized,
        R: for<'de> Deserialize<'de>,
    {
        let mut req = self.http.request(method, url);
        if let Some(bearer) = token {
            req = req.header(AUTHORIZATION, format!("Bearer {bearer}"));
        }
        if let Some(payload) = body {
            let encoded = serde_json::to_vec(payload).map_err(|err| MobileError::Protocol {
                reason: format!("序列化请求 JSON 失败：{err}"),
            })?;
            req = req.header(CONTENT_TYPE, "application/json").body(encoded);
        }
        let resp = req
            .send()
            .await
            .map_err(|err| map_request_error(err, "连接自建服务器"))?;
        let status = resp.status();
        let raw = resp
            .bytes()
            .await
            .map_err(|err| map_request_error(err, "读取服务器响应"))?;
        if status.is_success() {
            serde_json::from_slice(&raw).map_err(|err| MobileError::Protocol {
                reason: format!("解析服务器响应 JSON 失败：{err}"),
            })
        } else {
            Err(decode_api_error(status, &raw))
        }
    }
}

/// 将服务端 `registration_mode` 归一化为移动端策略枚举字符串（`open` / `invite` / `closed` / `unknown`）。
pub fn normalize_registration_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "open" => "open",
        "invite" | "invite_code" | "invite-only" | "invite_only" => "invite",
        "closed" | "disabled" | "registration_closed" | "registration_disabled" => "closed",
        _ => "unknown",
    }
}

/// 仅识别结构化注册错误码，避免耦合服务端本地化提示文案。
fn classify_registration_error(code: &str) -> Option<&'static str> {
    match code.trim().to_ascii_lowercase().as_str() {
        "invite_code_invalid" => Some("invite_code_invalid"),
        "registration_closed" | "registration_disabled" => Some("registration_closed"),
        _ => None,
    }
}

fn registration_error(kind: &str, reason: String) -> MobileError {
    if kind == "invite_code_invalid" {
        MobileError::InviteCodeInvalid { reason }
    } else {
        MobileError::RegistrationClosed { reason }
    }
}

/// 将服务端标准错误信封转换为语义明确的 `MobileError`。
fn decode_api_error(status: StatusCode, raw: &[u8]) -> MobileError {
    if let Ok(env) = serde_json::from_slice::<ErrorEnvelope>(raw) {
        let detail = match env.error.retry_after_secs {
            Some(secs) => format!("{}（请 {} 秒后重试）", env.error.message, secs),
            None => env.error.message,
        };
        if let Some(kind) = classify_registration_error(&env.error.code) {
            return registration_error(kind, detail);
        }
        return match status {
            StatusCode::UNAUTHORIZED => MobileError::AuthFailed { reason: detail },
            StatusCode::FORBIDDEN => MobileError::PermissionDenied { reason: detail },
            StatusCode::BAD_REQUEST => MobileError::InvalidArgument { reason: detail },
            StatusCode::NOT_FOUND => MobileError::NotFound { reason: detail },
            StatusCode::CONFLICT => MobileError::Conflict { reason: detail },
            _ => MobileError::Network {
                reason: format!("[{}] {}", env.error.code, detail),
            },
        };
    }
    let raw_text = String::from_utf8_lossy(raw);
    // 非 JSON 网关/代理也可能直接返回 401/404，按 HTTP 状态保持与结构化错误一致的分类。
    let detail = {
        let trimmed = raw_text.trim();
        if trimmed.is_empty() {
            format!("服务器返回 HTTP {}", status.as_u16())
        } else {
            format!("服务器返回 HTTP {}：{trimmed}", status.as_u16())
        }
    };
    match status {
        StatusCode::UNAUTHORIZED => MobileError::AuthFailed { reason: detail },
        StatusCode::FORBIDDEN => MobileError::PermissionDenied { reason: detail },
        StatusCode::BAD_REQUEST => MobileError::InvalidArgument { reason: detail },
        StatusCode::NOT_FOUND => MobileError::NotFound { reason: detail },
        StatusCode::CONFLICT => MobileError::Conflict { reason: detail },
        _ => MobileError::Network {
            reason: format!("服务器返回 HTTP {}", status.as_u16()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_mode_normalization_covers_open_invite_closed_and_legacy_unknown() {
        assert_eq!(normalize_registration_mode(" open "), "open");
        assert_eq!(normalize_registration_mode("INVITE"), "invite");
        assert_eq!(normalize_registration_mode("invite_only"), "invite");
        assert_eq!(
            normalize_registration_mode("registration_disabled"),
            "closed"
        );
        assert_eq!(normalize_registration_mode("future-mode"), "unknown");
        assert_eq!(normalize_registration_mode(""), "unknown");
    }

    #[test]
    fn structured_registration_errors_keep_specific_recovery_variants() {
        let invite = decode_api_error(
            StatusCode::BAD_REQUEST,
            br#"{"error":{"code":"invite_code_invalid","message":"bad invite"}}"#,
        );
        assert!(matches!(invite, MobileError::InviteCodeInvalid { .. }));

        let closed = decode_api_error(
            StatusCode::FORBIDDEN,
            br#"{"error":{"code":"registration_closed","message":"registration closed","retry_after_secs":30}}"#,
        );
        match closed {
            MobileError::RegistrationClosed { reason } => {
                assert!(reason.contains("registration closed"));
                assert!(reason.contains("30"));
            }
            other => panic!("expected registration closed, got {other:?}"),
        }

        // 未携带结构化错误码的 403 文本不再按中文子串猜测，统一归为权限拒绝。
        let plain_forbidden =
            decode_api_error(StatusCode::FORBIDDEN, "邀请码无效或缺失".as_bytes());
        assert!(matches!(
            plain_forbidden,
            MobileError::PermissionDenied { .. }
        ));
    }

    #[test]
    fn plain_http_401_fallback_maps_to_auth_failed() {
        let err = decode_api_error(StatusCode::UNAUTHORIZED, b"token expired");
        assert!(matches!(err, MobileError::AuthFailed { .. }));
        let empty = decode_api_error(StatusCode::UNAUTHORIZED, b"");
        assert!(matches!(empty, MobileError::AuthFailed { .. }));
        let missing = decode_api_error(StatusCode::NOT_FOUND, b"no route");
        assert!(matches!(missing, MobileError::NotFound { .. }));
    }

    #[test]
    fn devices_envelope_requires_devices_array() {
        assert!(
            serde_json::from_str::<ServerDevicesEnvelope>(r#"{"controller_endpoint_ids":[]}"#)
                .is_err()
        );
        let envelope: ServerDevicesEnvelope =
            serde_json::from_str(r#"{"devices":[]}"#).expect("valid envelope");
        assert!(envelope.devices.is_empty());
        assert!(envelope.controller_endpoint_ids.is_empty());
    }

    #[test]
    fn patch_request_serializes_wol_three_states() {
        let omitted = serde_json::to_value(PatchMobileDeviceRequest::default()).unwrap();
        assert_eq!(omitted, serde_json::json!({}));

        let cleared = serde_json::to_value(PatchMobileDeviceRequest {
            wol_mac: Some(None),
            wol_broadcast: Some(None),
            wol_port: Some(None),
            ..PatchMobileDeviceRequest::default()
        })
        .unwrap();
        assert_eq!(
            cleared,
            serde_json::json!({"wol_mac": null, "wol_broadcast": null, "wol_port": null})
        );

        let configured = serde_json::to_value(PatchMobileDeviceRequest {
            name: Some("Studio".to_owned()),
            favorite: Some(true),
            wol_mac: Some(Some("aa:bb:cc:dd:ee:ff".to_owned())),
            wol_broadcast: Some(Some("192.168.1.255".to_owned())),
            wol_port: Some(Some(17)),
        })
        .unwrap();
        assert_eq!(
            configured,
            serde_json::json!({
                "name": "Studio",
                "favorite": true,
                "wol_mac": "aa:bb:cc:dd:ee:ff",
                "wol_broadcast": "192.168.1.255",
                "wol_port": 17
            })
        );
    }

    #[test]
    fn health_without_registration_mode_defaults_to_unknown_and_rejects_null() {
        let dto: ServerHealthDto = serde_json::from_str(
            r#"{"status":"ok","version":"0.2.0","relay_url":null,"embedded_relay_enabled":false}"#,
        )
        .expect("missing registration_mode should default");
        assert_eq!(
            normalize_registration_mode(&dto.registration_mode),
            "unknown"
        );

        assert!(
            serde_json::from_str::<ServerHealthDto>(
                r#"{"status":"ok","version":"0.2.0","relay_url":null,"embedded_relay_enabled":false,"registration_mode":null}"#,
            )
            .is_err(),
            "null registration_mode is no longer silently accepted"
        );
    }
}
