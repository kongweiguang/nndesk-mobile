//! 自建服健康发现到传输提示的统一转换。
//!
//! @author kongweiguang

use nndesk_transport::CustomRelayHint;

use super::same_server_url;
use crate::server_client::{ServerNatDiscoveryDto, parse_pem_certs_to_der};

/// 统一冷启动和在线提示：仅采用权威 `nat_discovery` v2 扩展，不再按绑定端口猜测 QAD 地址。
pub(super) fn discovery_hint(
    relay_url: Option<&str>,
    stun_ports: Option<[u16; 2]>,
    cert_pem: Option<&str>,
    nat_discovery: Option<&ServerNatDiscoveryDto>,
) -> CustomRelayHint {
    let mut hint = match nat_discovery {
        None => CustomRelayHint::from_stun_ports(relay_url, stun_ports),
        Some(_) => CustomRelayHint::default(),
    };
    hint.extra_root_certs_der = parse_pem_certs_to_der(cert_pem);
    match nat_discovery {
        Some(nat) if nat.version == 2 => {
            for site in nat.stun_sites.iter().take(8) {
                hint.add_stun_site_with_discovery(
                    &site.id,
                    &site.host,
                    site.ports,
                    site.supports_rfc5780,
                );
            }
            if let Some(url) = relay_url.map(str::trim).filter(|url| !url.is_empty()) {
                if let Some(qad) = nat
                    .qad
                    .iter()
                    .find(|entry| same_server_url(&entry.relay_url, url))
                {
                    hint.set_qad_configured(url, &qad.host, qad.port);
                } else {
                    hint.set_qad_disabled(url);
                }
            }
        }
        // 缺失扩展或未知版本一律保持 QAD Unknown，不从 relay_url 猜测端口语义。
        None | Some(_) => {}
    }
    hint
}
