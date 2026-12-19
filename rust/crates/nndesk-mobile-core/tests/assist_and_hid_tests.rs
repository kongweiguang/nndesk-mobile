//! 协助口令（`nnd1:` + 6 位 PIN）智能拆填、最近连接持久化、HID 键码与自适应虚拟屏分辨率单元测试。
//!
//! @author kongweiguang

use chrono::Utc;
use nndesk_application::{
    host::auth::{DefaultHostAuthVerifier, HostAuthVerifier},
    ports::transport::PeerAddress,
    viewer::handshake::compute_auth_proof_digest,
};
use nndesk_domain::{DeviceOs, EndpointIdentity, TemporaryPin};
use nndesk_mobile_core::{
    MobileAuthKind, MobileDeviceOs, ascii_char_to_hid_combo,
    assist_parser::RecentPeersStore,
    fallback_auth_kind_after_pin_failure, lookup_hid_usage_by_name, parse_assist_input_standalone,
    resolve_auth_wire_credential,
    session::controls::{
        build_hid_key_event, compute_adaptive_mobile_virtual_resolution, expand_key_combo_events,
    },
};
use nndesk_protocol::{AuthMethod, AuthProof, KeyState, ReliableInputEvent, hid::usage};
use nndesk_transport::build_share_ticket;
use tempfile::tempdir;

fn sample_share_ticket() -> (String, String) {
    let ep_raw = iroh::SecretKey::from_bytes(&[42u8; 32])
        .public()
        .to_string();
    let ep = EndpointIdentity::parse(&ep_raw).expect("valid endpoint");
    let mut addr = PeerAddress::from_endpoint(ep);
    addr.direct_addrs = vec!["192.168.1.88:12345".to_owned()];
    addr.relay_url = Some("https://relay.example.com/".to_owned());
    let ticket = build_share_ticket(
        addr,
        Some("Workstation-Pro".to_owned()),
        Some(DeviceOs::Windows),
    )
    .expect("build ticket");
    (ticket, ep_raw.to_owned())
}

#[test]
fn smart_assist_parser_extracts_ticket_and_pin_from_chinese_clipboard_text() {
    let (ticket, ep_raw) = sample_share_ticket();
    let raw = format!("【nnDesk远程协助】设备口令：{ticket}，临时PIN码：839201（请勿泄露给他人）");
    let parsed = parse_assist_input_standalone(raw);

    assert!(parsed.valid);
    assert_eq!(parsed.endpoint_id.as_deref(), Some(ep_raw.as_str()));
    assert_eq!(parsed.device_name.as_deref(), Some("Workstation-Pro"));
    assert_eq!(parsed.os, MobileDeviceOs::Windows);
    assert_eq!(parsed.extracted_pin.as_deref(), Some("839201"));
    assert_eq!(parsed.direct_addrs, vec!["192.168.1.88:12345".to_owned()]);
}

#[test]
fn smart_assist_parser_never_mistakes_digits_inside_endpoint_for_pin() {
    // 搜索一个公钥十六进制串中天然包含连续数字或验证纯合法节点公钥不误提取 PIN
    let ep_with_digits = (1u8..=250)
        .map(|seed| {
            iroh::SecretKey::from_bytes(&[seed; 32])
                .public()
                .to_string()
        })
        .next()
        .expect("valid ed25519 endpoint");
    let parsed = parse_assist_input_standalone(ep_with_digits.clone());

    assert!(parsed.valid, "err={:?}", parsed.error_message);
    assert_eq!(parsed.endpoint_id.as_deref(), Some(ep_with_digits.as_str()));
    assert_eq!(parsed.extracted_pin, None);
}

#[test]
fn recent_peers_store_orders_starred_first_and_persists_across_reopen() {
    let dir = tempdir().expect("tempdir");
    let store = RecentPeersStore::open(dir.path());
    let ep1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ep2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    store
        .upsert(ep1, "Office PC", ep1, MobileDeviceOs::Windows, Some(false))
        .expect("upsert 1");
    store
        .upsert(ep2, "Home Mac", ep2, MobileDeviceOs::MacOs, Some(true))
        .expect("upsert 2");

    let reopened = RecentPeersStore::open(dir.path());
    let list = reopened.list();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].endpoint_id, ep2);
    assert!(list[0].starred);

    let after_rm = reopened.remove(ep2).expect("remove");
    assert_eq!(after_rm.len(), 1);
    reopened.clear().expect("clear");
    assert!(reopened.list().is_empty());
}

#[test]
fn hid_key_mapping_and_combo_release_order_are_strictly_paired() {
    assert_eq!(
        lookup_hid_usage_by_name("escape".to_owned()),
        Some(i32::from(usage::ESCAPE))
    );
    assert_eq!(
        lookup_hid_usage_by_name("arrow_up".to_owned()),
        Some(i32::from(usage::ARROW_UP))
    );

    let tilde = ascii_char_to_hid_combo("~".to_owned()).expect("tilde combo");
    assert_eq!(tilde.hid_usage, i32::from(usage::GRAVE));
    assert!(tilde.with_shift);

    let slash = ascii_char_to_hid_combo("/".to_owned()).expect("slash combo");
    assert!(!slash.with_shift);

    // 验证扩展方向键携带 0xE000 Set-1 扫描码前缀
    let up_ev = build_hid_key_event(usage::ARROW_UP, true, 0);
    if let ReliableInputEvent::Key {
        scancode, state, ..
    } = up_ev
    {
        assert_eq!(state, KeyState::Pressed);
        assert_eq!(scancode & 0xE000, 0xE000);
    } else {
        panic!("expected ReliableInputEvent::Key");
    }

    // 验证 Ctrl+C 严格先按 Ctrl -> 按 C -> 松 C -> 松 Ctrl
    let combo = expand_key_combo_events(&[i32::from(usage::CONTROL_LEFT), i32::from(usage::A + 2)]);
    assert_eq!(combo.len(), 4);
    match (&combo[0], &combo[1], &combo[2], &combo[3]) {
        (
            ReliableInputEvent::Key {
                hid_usage: Some(k0),
                state: KeyState::Pressed,
                ..
            },
            ReliableInputEvent::Key {
                hid_usage: Some(k1),
                state: KeyState::Pressed,
                ..
            },
            ReliableInputEvent::Key {
                hid_usage: Some(k2),
                state: KeyState::Released,
                ..
            },
            ReliableInputEvent::Key {
                hid_usage: Some(k3),
                state: KeyState::Released,
                ..
            },
        ) => {
            assert_eq!(*k0, usage::CONTROL_LEFT);
            assert_eq!(*k1, usage::A + 2);
            assert_eq!(*k2, usage::A + 2);
            assert_eq!(*k3, usage::CONTROL_LEFT);
        }
        other => panic!("unexpected combo sequence: {other:?}"),
    }
}

#[test]
fn adaptive_mobile_virtual_resolution_is_8px_aligned_and_bounded() {
    let (w, h) = compute_adaptive_mobile_virtual_resolution(2400, 1080);
    assert_eq!(w % 8, 0);
    assert_eq!(h % 8, 0);
    assert!((1280..=2560).contains(&w));
    assert!((720..=1440).contains(&h));
    assert!(w > h);
}

#[test]
fn smart_assist_parser_supports_space_and_hyphen_grouped_six_digit_pins() {
    let (ticket, ep_raw) = sample_share_ticket();

    // 1. 桌面端标准复制格式：3+3 空格分组 PIN（"验证码：847 291"）
    let desktop_copy = format!("【nnDesk 远程协助】连接票据：{ticket} 验证码：847 291");
    let parsed_space = parse_assist_input_standalone(desktop_copy);
    assert!(parsed_space.valid);
    assert_eq!(parsed_space.endpoint_id.as_deref(), Some(ep_raw.as_str()));
    assert_eq!(parsed_space.extracted_pin.as_deref(), Some("847291"));

    // 2. 连字符 3-3 分组 PIN（"验证码：847-291"）
    let hyphen_copy = format!("【nnDesk 远程协助】连接票据：{ticket} 验证码：847-291");
    let parsed_hyphen = parse_assist_input_standalone(hyphen_copy);
    assert!(parsed_hyphen.valid);
    assert_eq!(parsed_hyphen.extracted_pin.as_deref(), Some("847291"));

    // 3. 中文紧贴无空格包裹的 3-3 分组 PIN
    let wrapped_copy = format!("设备口令 {ticket} PIN码847-291请勿泄露");
    let parsed_wrapped = parse_assist_input_standalone(wrapped_copy);
    assert!(parsed_wrapped.valid);
    assert_eq!(parsed_wrapped.extracted_pin.as_deref(), Some("847291"));
}

#[test]
fn auth_wire_credential_matches_host_verifier_for_trusted_peer_and_grouped_pin() {
    let verifier = DefaultHostAuthVerifier;
    let peer =
        EndpointIdentity::parse(iroh::SecretKey::from_bytes(&[7u8; 32]).public().to_string())
            .expect("valid peer");
    let server_nonce = [0xA5u8; 32];
    let client_nonce = [0x3Cu8; 16];
    let now = Utc::now();

    // 1. TrustedPeer 即使 UI 传空串，线缆密钥也必须产出 b"trusted-peer" 并通过被控端挑战核验
    let trusted_secret = resolve_auth_wire_credential(MobileAuthKind::TrustedPeer, "");
    assert_eq!(trusted_secret, b"trusted-peer");
    let trusted_proof = AuthProof {
        method: AuthMethod::TrustedPeerKey,
        proof_bytes: compute_auth_proof_digest(&server_nonce, &client_nonce, &trusted_secret),
        client_nonce,
    };
    assert!(verifier.verify_proof(&peer, &server_nonce, &trusted_proof, None, None, now));

    // 2. TemporaryPin 手输带空格或连字符（"847 291" / "847-291"）归一化后必须通过被控端核验
    let active_pin = TemporaryPin::generate_from_entropy(847_291u64.to_le_bytes(), now, 300, false)
        .expect("pin");
    assert_eq!(active_pin.code(), "847291");
    for raw_pin in ["847 291", "847-291", " 847291 "] {
        let pin_secret = resolve_auth_wire_credential(MobileAuthKind::TemporaryPin, raw_pin);
        assert_eq!(pin_secret, b"847291");
        let pin_proof = AuthProof {
            method: AuthMethod::TemporaryPin,
            proof_bytes: compute_auth_proof_digest(&server_nonce, &client_nonce, &pin_secret),
            client_nonce,
        };
        assert!(verifier.verify_proof(
            &peer,
            &server_nonce,
            &pin_proof,
            Some(&active_pin),
            None,
            now
        ));
    }
}

/// 回归：6 位纯数字无人值守密码被手机端按外形归为 `TemporaryPin`、被控端鉴权失败后，
/// 必须以同一串以 `UnattendedPassword` 重试（对齐桌面主控端 6 位数字回退）；其他形态不回退。
#[test]
fn six_digit_credential_falls_back_to_unattended_password_after_pin_failure() {
    assert_eq!(
        fallback_auth_kind_after_pin_failure(MobileAuthKind::TemporaryPin, "131466"),
        Some(MobileAuthKind::UnattendedPassword)
    );
    // 带分组符/首尾空白的 6 位数字规范化后同样是“外形 6 位纯数字”
    assert_eq!(
        fallback_auth_kind_after_pin_failure(MobileAuthKind::TemporaryPin, "131 466"),
        Some(MobileAuthKind::UnattendedPassword)
    );
    // 非 6 位或含字母的凭据不触发回退
    assert_eq!(
        fallback_auth_kind_after_pin_failure(MobileAuthKind::TemporaryPin, "131466a"),
        None
    );
    assert_eq!(
        fallback_auth_kind_after_pin_failure(MobileAuthKind::TemporaryPin, "12345"),
        None
    );
    // 已按无人值守密码提交或免密场景无需回退
    assert_eq!(
        fallback_auth_kind_after_pin_failure(MobileAuthKind::UnattendedPassword, "131466"),
        None
    );
    assert_eq!(
        fallback_auth_kind_after_pin_failure(MobileAuthKind::TrustedPeer, ""),
        None
    );
}
