// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6};

/// Vector 1: relay URL, one IPv4 and one IPv6 direct address.
const VECTOR_1: &str = "koru-invite:v1:bxwtPkpbTG2OfwobLD1OX5qLfG1eT0o7nC0eDyo7TF1af6TJ7hM4XYKnzPEWO2CFqs_0GT5jiK3S9xxBZouw1epKbGPinFIKvvVQexMuxfmVR3auvr57kkIe6mkURtIsABpodHRwczovL3JlbGF5LmV4YW1wbGUubmV0LwIEwAACChFRBiABDbgAAAAAAAAAAAAAABARUdgXguw";
/// Vector 2: no relay and no direct addresses.
const VECTOR_2: &str = "koru-invite:v1:bxwtPkpbTG2OfwobLD1OX5qLfG1eT0o7nC0eDyo7TF1af6TJ7hM4XYKnzPEWO2CFqs_0GT5jiK3S9xxBZouw1epKbGPinFIKvvVQexMuxfmVR3auvr57kkIe6mkURtIsAAAAIvLbpw";

const RELAY: &str = "https://relay.example.net/";

#[test]
fn local_join_code_text_is_canonical_zeroizing_and_redacted_on_errors() {
    let value = InvitationCodeText::parse(Zeroizing::new(format!(" \n{VECTOR_2} \t"))).unwrap();
    assert_eq!(value.as_str(), VECTOR_2);
    let encoded = serde_json::to_string(&value).unwrap();
    let decoded: InvitationCodeText = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.as_str(), VECTOR_2);
    assert!(!format!("{value:?}").contains(VECTOR_2));
    let error = serde_json::from_str::<InvitationCodeText>("\"sensitive-invalid-code\"")
        .unwrap_err()
        .to_string();
    assert!(!error.contains("sensitive-invalid-code"));
}

fn workspace() -> WorkspaceId {
    WorkspaceId::from_uuid(uuid::Uuid::from_u128(
        0x6f1c2d3e_4a5b_4c6d_8e7f_0a1b2c3d4e5f,
    ))
}

fn instance() -> AdmissionInvitationId {
    AdmissionInvitationId::from_uuid(uuid::Uuid::from_u128(
        0x9a8b7c6d_5e4f_4a3b_9c2d_1e0f2a3b4c5d,
    ))
}

fn secret_bytes() -> [u8; 32] {
    std::array::from_fn(|i| 0x5Au8.wrapping_add((i as u8).wrapping_mul(37)))
}

fn secret() -> InvitationSecret {
    InvitationSecret::from_bytes(secret_bytes()).unwrap()
}

/// Deterministic by RFC 8032: the public key of the all-sevens seed.
fn endpoint() -> [u8; 32] {
    ed25519_dalek::SigningKey::from_bytes(&[7; 32])
        .verifying_key()
        .to_bytes()
}

/// Thirty-two bytes that are not a point on the curve.
fn not_a_key() -> [u8; 32] {
    (0..=255u8)
        .map(|b| [b; 32])
        .find(|bytes| ed25519_dalek::VerifyingKey::from_bytes(bytes).is_err())
        .expect("some repeated byte is not a curve point")
}

fn v4() -> SocketAddr {
    "192.0.2.10:4433".parse().unwrap()
}

fn v6() -> SocketAddr {
    "[2001:db8::10]:4433".parse().unwrap()
}

fn vector_1() -> InvitationCode {
    let inviter = InviterAddress::new(endpoint(), Some(RELAY), &[v4(), v6()]).unwrap();
    InvitationCode::new(workspace(), instance(), secret(), inviter).unwrap()
}

fn vector_2() -> InvitationCode {
    let inviter = InviterAddress::new(endpoint(), None, &[]).unwrap();
    InvitationCode::new(workspace(), instance(), secret(), inviter).unwrap()
}

fn parse_err(text: &str) -> ParseError {
    InvitationCode::parse(text).expect_err("must refuse")
}

// ---- raw payloads, sealed with a valid checksum, for refusals at parse ----

enum Raw {
    V4([u8; 4], u16),
    V6([u8; 16], u16),
    Tag(u8, Vec<u8>),
}

fn raw_payload(
    workspace: [u8; 16],
    secret: [u8; 32],
    endpoint: [u8; 32],
    relay: &[u8],
    addresses: &[Raw],
) -> Vec<u8> {
    let mut out = workspace.to_vec();
    out.extend(instance().as_uuid().as_bytes());
    out.extend(secret);
    out.extend(endpoint);
    out.extend((relay.len() as u16).to_be_bytes());
    out.extend(relay);
    out.push(addresses.len() as u8);
    for address in addresses {
        match address {
            Raw::V4(ip, port) => {
                out.push(4);
                out.extend(ip);
                out.extend(port.to_be_bytes());
            }
            Raw::V6(ip, port) => {
                out.push(6);
                out.extend(ip);
                out.extend(port.to_be_bytes());
            }
            Raw::Tag(tag, rest) => {
                out.push(*tag);
                out.extend(rest);
            }
        }
    }
    out
}

fn good_payload(relay: &[u8], addresses: &[Raw]) -> Vec<u8> {
    raw_payload(
        *workspace().as_uuid().as_bytes(),
        secret_bytes(),
        endpoint(),
        relay,
        addresses,
    )
}

fn malformed(payload: &[u8]) -> InvalidPart {
    match parse_err(&seal(payload)) {
        ParseError::Malformed(part) => part,
        other => panic!("expected Malformed, got {other:?}"),
    }
}

fn mapped(ip: Ipv4Addr) -> [u8; 16] {
    ip.to_ipv6_mapped().octets()
}

// ---- the check ----

#[test]
fn crc_is_the_standard_crc32() {
    assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
    assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
}

/// A base64 character that straddles the last payload byte and the first
/// check byte changes bits in both. Detection is guaranteed if no error
/// confined to the last payload byte can be cancelled by an error confined to
/// the first (most significant) check byte: the linear change it makes to the
/// CRC must always reach the low 24 bits.
#[test]
fn an_error_in_the_last_payload_byte_always_reaches_the_low_check_bytes() {
    let base = crc32(&[b"koru", &[0]]);
    for d in 1..=255u8 {
        let changed = crc32(&[b"koru", &[d]]);
        assert_ne!((base ^ changed) & 0x00FF_FFFF, 0, "byte error {d:#04x}");
    }
}

// ---- frozen vectors ----

#[test]
fn vector_1_text_is_frozen() {
    let code = vector_1();
    assert_eq!(code.to_text().as_str(), VECTOR_1);
    assert_eq!(VECTOR_1.len(), 222);
    let parsed = InvitationCode::parse(VECTOR_1).unwrap();
    assert_eq!(parsed, code);
    assert_eq!(parsed.workspace(), workspace());
    assert_eq!(parsed.instance(), instance());
    assert_eq!(parsed.secret().expose(), &secret_bytes());
    assert_eq!(parsed.inviter().endpoint_id(), &endpoint());
    assert_eq!(parsed.inviter().relay_url(), Some(RELAY));
    assert_eq!(parsed.inviter().direct_addresses(), &[v4(), v6()]);
}

#[test]
fn vector_2_text_is_frozen() {
    let code = vector_2();
    assert_eq!(code.to_text().as_str(), VECTOR_2);
    assert_eq!(VECTOR_2.len(), 153);
    let parsed = InvitationCode::parse(VECTOR_2).unwrap();
    assert_eq!(parsed, code);
    assert_eq!(parsed.inviter().relay_url(), None);
    assert!(parsed.inviter().direct_addresses().is_empty());
}

/// An independent layout fixture: the payload written out field by field.
#[test]
fn vector_1_payload_layout_is_pinned() {
    let mut expected = vec![];
    expected.extend(workspace().as_uuid().as_bytes());
    expected.extend(instance().as_uuid().as_bytes());
    expected.extend(secret_bytes());
    expected.extend(endpoint());
    expected.extend([0, 26]);
    expected.extend(RELAY.as_bytes());
    expected.extend([2]);
    expected.extend([4, 192, 0, 2, 10, 0x11, 0x51]);
    expected.extend([
        6, 0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
    ]);
    expected.extend([0x11, 0x51]);
    assert_eq!(vector_1().payload().as_slice(), expected.as_slice());
    assert_eq!(seal(&expected).as_str(), VECTOR_1);
    assert!(VECTOR_1.starts_with("koru-invite:v1:"));
    let endpoint_hex: String = endpoint().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        endpoint_hex,
        "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c"
    );
}

#[test]
fn round_trips_are_exact() {
    let samples = [
        vector_1(),
        vector_2(),
        InvitationCode::new(
            WorkspaceId::new(),
            AdmissionInvitationId::new(),
            InvitationSecret::from_bytes([0xFF; 32]).unwrap(),
            InviterAddress::new(
                endpoint(),
                Some("http://127.0.0.1:3340/"),
                &[
                    "127.0.0.1:50000".parse().unwrap(),
                    "[::1]:50001".parse().unwrap(),
                ],
            )
            .unwrap(),
        )
        .unwrap(),
        largest(),
    ];
    for code in samples {
        let text = code.to_text();
        let parsed = InvitationCode::parse(&text).unwrap();
        assert_eq!(parsed, code);
        assert_eq!(parsed.to_text(), text);
    }
}

fn largest() -> InvitationCode {
    let relay = format!("{RELAY}{}", "a".repeat(MAX_RELAY_URL_BYTES - RELAY.len()));
    let direct: Vec<SocketAddr> = (1..=16u16)
        .map(|i| {
            SocketAddr::new(
                IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, i)),
                i,
            )
        })
        .collect();
    let inviter = InviterAddress::new(endpoint(), Some(&relay), &direct).unwrap();
    InvitationCode::new(workspace(), instance(), secret(), inviter).unwrap()
}

#[test]
fn the_largest_code_is_exactly_the_stated_maximum() {
    let text = largest().to_text();
    assert_eq!(text.len(), MAX_CODE_CHARS);
}

// ---- damage ----

/// Every character of both vectors replaced by every character of the
/// alphabet, by the marker's punctuation, by padding, by a non-ASCII letter
/// and by each presentation character (which amounts to deleting it): all
/// refused, none decodes to another value. Inside the base64 body a
/// substitution by another alphabet character is refused as Damaged by
/// guarantee (a change of at most 6 bits, which the CRC always detects, or
/// non-zero trailing bits). A deletion is refused by the length rule or, with
/// probability 1 - 2^-32 per case, by the checksum; this test holds all of
/// them for these vectors.
#[test]
fn every_single_character_change_is_refused() {
    let mut replacements: Vec<char> = ALPHABET.iter().map(|b| char::from(*b)).collect();
    replacements.extend([
        ':', '=', '+', '/', '.', 'é', ' ', '\n', '\t', '\u{00A0}', '\u{200B}', '\u{FEFF}',
    ]);
    let mut cases = 0;
    for vector in [VECTOR_1, VECTOR_2] {
        let original: Vec<char> = vector.chars().collect();
        for at in 0..original.len() {
            for replacement in &replacements {
                if *replacement == original[at] {
                    continue;
                }
                let mut changed = original.clone();
                changed[at] = *replacement;
                let text: String = changed.into_iter().collect();
                let Err(error) = InvitationCode::parse(&text) else {
                    panic!("position {at} -> {replacement:?} must refuse");
                };
                if at >= PREFIX.len() && ALPHABET.contains(&(*replacement as u8)) {
                    assert_eq!(error, ParseError::Damaged, "position {at}");
                }
                cases += 1;
            }
        }
    }
    assert!(cases > 25_000, "{cases}");
}

#[test]
fn truncation_at_every_length_is_refused() {
    for vector in [VECTOR_1, VECTOR_2] {
        for len in 0..vector.len() {
            let error = parse_err(&vector[..len]);
            let expected_kind = if len < MARKER.len() {
                ParseError::NotInvitationCode
            } else {
                ParseError::Damaged
            };
            assert_eq!(error, expected_kind, "length {len}");
        }
    }
}

#[test]
fn over_length_input_is_refused_before_decoding() {
    // Would otherwise be "not an invitation code": the bound is checked first.
    assert_eq!(
        parse_err(&"x".repeat(MAX_TEXT_BYTES + 1)),
        ParseError::TooLong
    );
    let padded = format!(
        "{VECTOR_1}{}",
        " ".repeat(MAX_TEXT_BYTES + 1 - VECTOR_1.len())
    );
    assert_eq!(parse_err(&padded), ParseError::TooLong);
    // Within the raw bound but longer than any v1 body.
    let long_body = format!("{PREFIX}{}", "A".repeat(MAX_CODE_CHARS - PREFIX.len() + 4));
    assert_eq!(parse_err(&long_body), ParseError::TooLong);
    // Exactly at the raw bound, presentation characters included, still parses.
    let at_bound = format!("{VECTOR_1}{}", " ".repeat(MAX_TEXT_BYTES - VECTOR_1.len()));
    assert_eq!(InvitationCode::parse(&at_bound).unwrap(), vector_1());
}

// ---- presentation ----

#[test]
fn each_tolerated_presentation_difference_is_accepted() {
    let wrapped = |every: usize, separator: &str| {
        VECTOR_1
            .as_bytes()
            .chunks(every)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect::<Vec<_>>()
            .join(separator)
    };
    let variants = [
        format!("  {VECTOR_1}  "),
        format!("\n{VECTOR_1}\r\n"),
        format!("\t{VECTOR_1}\t"),
        format!("\u{FEFF}{VECTOR_1}"),
        format!("\u{00A0}{VECTOR_1}\u{00A0}"),
        wrapped(40, "\r\n"),
        wrapped(64, "\n"),
        wrapped(7, " "),
        wrapped(20, "\u{200B}"),
        wrapped(33, "\u{000C}"),
        // A break inside the marker itself is removed like any other.
        VECTOR_1.replacen("koru-invite:", "koru-\ninvite:", 1),
    ];
    for text in variants {
        let parsed = InvitationCode::parse(&text).unwrap_or_else(|e| panic!("{text:?}: {e}"));
        assert_eq!(parsed, vector_1());
        assert_eq!(parsed.to_text().as_str(), VECTOR_1);
    }
}

#[test]
fn nothing_beyond_the_tolerated_differences_is_accepted() {
    let body = &VECTOR_1[PREFIX.len()..];
    let cases = [
        // Case is significant everywhere.
        (VECTOR_1.to_uppercase(), ParseError::NotInvitationCode),
        (
            format!("Koru-invite:v1:{body}"),
            ParseError::NotInvitationCode,
        ),
        (format!("koru-invite:V1:{body}"), ParseError::Damaged),
        (VECTOR_1.to_lowercase(), ParseError::Damaged),
        // Padding, quotes, code marks, angle brackets, a trailing full stop.
        (format!("{VECTOR_1}="), ParseError::Damaged),
        (format!("\"{VECTOR_1}\""), ParseError::NotInvitationCode),
        (format!("{VECTOR_1}\""), ParseError::Damaged),
        (format!("`{VECTOR_1}`"), ParseError::NotInvitationCode),
        (format!("<{VECTOR_1}>"), ParseError::NotInvitationCode),
        (format!("{VECTOR_1}."), ParseError::Damaged),
        // Whitespace outside the defined set.
        (format!("\u{2003}{VECTOR_1}"), ParseError::NotInvitationCode),
        (format!("{VECTOR_1}\u{3000}"), ParseError::Damaged),
        (format!("{VECTOR_1}\u{2028}"), ParseError::Damaged),
        // The standard alphabet's spelling of the URL-safe characters.
        (
            VECTOR_1
                .replace('-', "+")
                .replace('_', "/")
                .replacen("koru+invite", "koru-invite", 1),
            ParseError::Damaged,
        ),
        // A link around the code.
        (
            format!("https://koru.do/invite#{VECTOR_1}"),
            ParseError::NotInvitationCode,
        ),
    ];
    for (text, expected) in cases {
        if text == VECTOR_1 {
            continue;
        }
        assert_eq!(parse_err(&text), expected, "{text:?}");
    }
}

#[test]
fn non_zero_trailing_bits_are_refused() {
    // Vector 2's body is 138 characters for 103 bytes: the last character
    // holds 4 unused bits. Setting one keeps every byte and the checksum.
    let mut text = VECTOR_2.to_owned();
    let last = text.pop().unwrap();
    let value = base64_value(last as u8).unwrap();
    assert_eq!(value & 0b1111, 0);
    text.push(char::from(ALPHABET[(value | 1) as usize]));
    assert_eq!(parse_err(&text), ParseError::Damaged);
}

// ---- versions and other text ----

#[test]
fn a_newer_version_answers_unsupported_version() {
    let body = &VECTOR_1[PREFIX.len()..];
    assert_eq!(
        parse_err(&format!("koru-invite:v2:{body}")),
        ParseError::UnsupportedVersion { version: 2 }
    );
    // A future code need not look like a v1 body at all.
    assert_eq!(
        parse_err("koru-invite:v2:anything at all, even !!!"),
        ParseError::UnsupportedVersion { version: 2 }
    );
    assert_eq!(
        parse_err("koru-invite:v10:"),
        ParseError::UnsupportedVersion { version: 10 }
    );
    for unreadable in [
        "v0:",
        "v01:",
        "v:",
        "vx:",
        "v1",
        "1:",
        "v-1:",
        "v1234567890:",
    ] {
        assert_eq!(
            parse_err(&format!("koru-invite:{unreadable}{body}")),
            ParseError::Damaged,
            "{unreadable}"
        );
    }
}

#[test]
fn a_link_device_code_and_arbitrary_text_are_not_invitation_codes() {
    let pairing = format!("koru-pair:v1c:{}", &VECTOR_1[PREFIX.len()..]);
    let link = format!("https://koru.do/link-device#{pairing}");
    for text in [
        pairing.as_str(),
        link.as_str(),
        "",
        "   \n ",
        "hello",
        "6f1c2d3e-4a5b-4c6d-8e7f-0a1b2c3d4e5f",
        "koru-invite",
        "koru:invite:v1:AAAA",
    ] {
        assert_eq!(parse_err(text), ParseError::NotInvitationCode, "{text:?}");
    }
}

// ---- refusals at construction ----

#[test]
fn bad_parts_are_refused_at_construction() {
    assert_eq!(
        InvitationSecret::from_bytes([0; 32]).unwrap_err(),
        InvalidPart::ZeroSecret
    );
    let inviter = || InviterAddress::new(endpoint(), None, &[]).unwrap();
    let nil_workspace = WorkspaceId::from_uuid(uuid::Uuid::nil());
    let nil_instance = AdmissionInvitationId::from_uuid(uuid::Uuid::nil());
    assert_eq!(
        InvitationCode::new(nil_workspace, instance(), secret(), inviter()).unwrap_err(),
        InvalidPart::NilWorkspace
    );
    assert_eq!(
        InvitationCode::new(workspace(), nil_instance, secret(), inviter()).unwrap_err(),
        InvalidPart::NilInstance
    );
    assert_eq!(
        InviterAddress::new(not_a_key(), None, &[]).unwrap_err(),
        InvalidPart::InvalidEndpointId
    );

    let seventeen: Vec<SocketAddr> = (1..=17u16)
        .map(|port| SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), port))
        .collect();
    assert_eq!(
        InviterAddress::new(endpoint(), None, &seventeen).unwrap_err(),
        InvalidPart::TooManyAddresses
    );
    assert!(InviterAddress::new(endpoint(), None, &seventeen[..16]).is_ok());

    for (relay, expected) in relay_refusals() {
        assert_eq!(
            InviterAddress::new(endpoint(), Some(&relay), &[]).unwrap_err(),
            expected,
            "{relay}"
        );
    }
    let exactly = format!("{RELAY}{}", "a".repeat(MAX_RELAY_URL_BYTES - RELAY.len()));
    assert!(InviterAddress::new(endpoint(), Some(&exactly), &[]).is_ok());

    for address in forbidden_addresses() {
        assert_eq!(
            InviterAddress::new(endpoint(), None, &[address]).unwrap_err(),
            InvalidPart::ForbiddenAddress,
            "{address}"
        );
    }
}

fn relay_refusals() -> Vec<(String, InvalidPart)> {
    vec![
        (
            format!(
                "{RELAY}{}",
                "a".repeat(MAX_RELAY_URL_BYTES + 1 - RELAY.len())
            ),
            InvalidPart::RelayUrlTooLong,
        ),
        // Percent-encoding lengthens a short spelling past the bound.
        (
            format!("{RELAY}{}", "é".repeat(150)),
            InvalidPart::RelayUrlTooLong,
        ),
        (
            "https://user@relay.example.net/".into(),
            InvalidPart::RelayUrlUserInfo,
        ),
        (
            "https://user:secret@relay.example.net/".into(),
            InvalidPart::RelayUrlUserInfo,
        ),
        (
            "https://:secret@relay.example.net/".into(),
            InvalidPart::RelayUrlUserInfo,
        ),
        (
            "ftp://relay.example.net/".into(),
            InvalidPart::RelayUrlScheme,
        ),
        (
            "wss://relay.example.net/".into(),
            InvalidPart::RelayUrlScheme,
        ),
        ("file:///relay".into(), InvalidPart::RelayUrlScheme),
        ("relay.example.net".into(), InvalidPart::RelayUrlInvalid),
        ("".into(), InvalidPart::RelayUrlInvalid),
        ("https://".into(), InvalidPart::RelayUrlInvalid),
    ]
}

fn forbidden_addresses() -> Vec<SocketAddr> {
    let v6 = |ip: Ipv6Addr, port| SocketAddr::new(IpAddr::V6(ip), port);
    let v4 = |ip: Ipv4Addr, port| SocketAddr::new(IpAddr::V4(ip), port);
    vec![
        v4(Ipv4Addr::UNSPECIFIED, 4433),
        v4(Ipv4Addr::new(224, 0, 0, 1), 4433),
        v4(Ipv4Addr::new(239, 255, 255, 250), 4433),
        v4(Ipv4Addr::BROADCAST, 4433),
        v4(Ipv4Addr::new(192, 0, 2, 10), 0),
        v6(Ipv6Addr::UNSPECIFIED, 4433),
        v6("ff02::1".parse().unwrap(), 4433),
        v6("2001:db8::10".parse().unwrap(), 0),
        // IPv4-mapped spellings of forbidden IPv4 addresses.
        v6(Ipv4Addr::UNSPECIFIED.to_ipv6_mapped(), 4433),
        v6(Ipv4Addr::new(224, 0, 0, 1).to_ipv6_mapped(), 4433),
        v6(Ipv4Addr::BROADCAST.to_ipv6_mapped(), 4433),
        v6(Ipv4Addr::new(192, 0, 2, 10).to_ipv6_mapped(), 0),
    ]
}

#[test]
fn construction_canonicalizes_what_parsing_requires() {
    let scoped = SocketAddr::V6(SocketAddrV6::new("fe80::1".parse().unwrap(), 4433, 7, 12));
    let mapped = SocketAddr::new(
        IpAddr::V6(Ipv4Addr::new(192, 0, 2, 10).to_ipv6_mapped()),
        4433,
    );
    let inviter = InviterAddress::new(
        endpoint(),
        Some("HTTPS://Relay.Example.NET:443"),
        &[
            mapped,
            v4(),
            scoped,
            "127.0.0.1:1".parse().unwrap(),
            "[::1]:1".parse().unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(inviter.relay_url(), Some(RELAY));
    assert_eq!(
        inviter.direct_addresses(),
        &[
            v4(),
            "[fe80::1]:4433".parse().unwrap(),
            "127.0.0.1:1".parse().unwrap(),
            "[::1]:1".parse().unwrap(),
        ]
    );
    let code = InvitationCode::new(workspace(), instance(), secret(), inviter).unwrap();
    assert_eq!(InvitationCode::parse(&code.to_text()).unwrap(), code);
}

// ---- refusals at parse ----

#[test]
fn bad_parts_are_refused_at_parse() {
    let nil = [0; 16];
    let ws = *workspace().as_uuid().as_bytes();
    assert_eq!(
        malformed(&raw_payload(ws, [0; 32], endpoint(), b"", &[])),
        InvalidPart::ZeroSecret
    );
    assert_eq!(
        malformed(&raw_payload(nil, secret_bytes(), endpoint(), b"", &[])),
        InvalidPart::NilWorkspace
    );
    assert_eq!(
        malformed(&raw_payload(ws, secret_bytes(), not_a_key(), b"", &[])),
        InvalidPart::InvalidEndpointId
    );

    let seventeen: Vec<Raw> = (1..=17u16).map(|p| Raw::V4([192, 0, 2, 1], p)).collect();
    assert_eq!(
        malformed(&good_payload(b"", &seventeen)),
        InvalidPart::TooManyAddresses
    );
    assert!(InvitationCode::parse(&seal(&good_payload(b"", &seventeen[..16]))).is_ok());

    for (relay, expected) in relay_refusals() {
        if relay.is_empty() {
            continue; // Length 0 is "no relay", so it cannot be spelled.
        }
        assert_eq!(
            malformed(&good_payload(relay.as_bytes(), &[])),
            expected,
            "{relay}"
        );
    }
    for relay in [
        "https://relay.example.net",
        "HTTPS://relay.example.net/",
        "https://relay.example.net:443/",
    ] {
        assert_eq!(
            malformed(&good_payload(relay.as_bytes(), &[])),
            InvalidPart::RelayUrlNotCanonical,
            "{relay}"
        );
    }
    assert_eq!(
        malformed(&good_payload(&[0xFF, 0xFE], &[])),
        InvalidPart::RelayUrlInvalid
    );

    for address in forbidden_addresses() {
        let raw = match address {
            SocketAddr::V4(a) => Raw::V4(a.ip().octets(), a.port()),
            SocketAddr::V6(a) => Raw::V6(a.ip().octets(), a.port()),
        };
        assert_eq!(
            malformed(&good_payload(b"", &[raw])),
            InvalidPart::ForbiddenAddress,
            "{address}"
        );
    }
    // A mapped spelling of an allowed address is not the canonical one.
    assert_eq!(
        malformed(&good_payload(
            b"",
            &[Raw::V6(mapped(Ipv4Addr::new(192, 0, 2, 10)), 4433)]
        )),
        InvalidPart::NonCanonicalAddress
    );
    assert_eq!(
        malformed(&good_payload(
            b"",
            &[
                Raw::V4([192, 0, 2, 10], 4433),
                Raw::V4([192, 0, 2, 10], 4433)
            ]
        )),
        InvalidPart::DuplicateAddress
    );
    assert_eq!(
        malformed(&good_payload(
            b"",
            &[Raw::Tag(5, vec![192, 0, 2, 10, 0x11, 0x51])]
        )),
        InvalidPart::UnknownAddressKind
    );
}

#[test]
fn a_payload_that_ends_early_or_runs_on_is_refused() {
    let full = vector_1().payload().to_vec();
    for len in 0..full.len() {
        assert_eq!(
            malformed(&full[..len]),
            InvalidPart::Truncated,
            "length {len}"
        );
    }
    let mut longer = full.clone();
    longer.push(0);
    assert_eq!(malformed(&longer), InvalidPart::TrailingBytes);
    // A relay length that points past the end.
    let mut overrun = good_payload(b"", &[]);
    overrun[FIXED_BYTES..FIXED_BYTES + 2].copy_from_slice(&40u16.to_be_bytes());
    assert_eq!(malformed(&overrun), InvalidPart::Truncated);
    // A declared relay length over the bound, refused before reading it.
    let mut over = good_payload(b"", &[]);
    over[FIXED_BYTES..FIXED_BYTES + 2].copy_from_slice(&513u16.to_be_bytes());
    assert_eq!(malformed(&over), InvalidPart::RelayUrlTooLong);
}

// ---- the secret stays out of every rendering ----

fn renderings_of_secret() -> Vec<String> {
    let bytes = secret_bytes();
    let mut forms = vec![
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        bytes.iter().map(|b| format!("{b:02X}")).collect::<String>(),
    ];
    let mut base64 = String::new();
    encode_base64(&bytes, &mut base64);
    forms.push(base64[..16].to_owned());
    // Any three consecutive bytes as a Debug list would print them.
    for window in bytes.windows(3) {
        forms.push(format!("{}, {}, {}", window[0], window[1], window[2]));
        forms.push(format!(
            "{:#04x}, {:#04x}, {:#04x}",
            window[0], window[1], window[2]
        ));
    }
    forms
}

fn assert_no_secret(rendered: &str) {
    for form in renderings_of_secret() {
        assert!(!rendered.contains(&form), "{form:?} in {rendered}");
    }
}

#[test]
fn debug_and_errors_never_show_the_secret() {
    let code = vector_1();
    for rendered in [
        format!("{code:?}"),
        format!("{code:#?}"),
        format!("{:?}", code.secret()),
        format!("{:?}", code.secret().clone()),
        format!("{:?}", InvitationCode::parse(VECTOR_1)),
    ] {
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert_no_secret(&rendered);
    }
    // Every error a damaged copy of the vector can produce.
    let original: Vec<char> = VECTOR_1.chars().collect();
    for at in 0..original.len() {
        let mut changed = original.clone();
        changed[at] = if changed[at] == 'A' { 'B' } else { 'A' };
        let text: String = changed.into_iter().collect();
        let error = parse_err(&text);
        assert_no_secret(&format!("{error:?} {error}"));
    }
    for part in [
        malformed(&good_payload(b"ftp://x/", &[])),
        malformed(&raw_payload(
            *workspace().as_uuid().as_bytes(),
            [0; 32],
            endpoint(),
            b"",
            &[],
        )),
    ] {
        assert_no_secret(&format!(
            "{part:?} {part} {:?}",
            ParseError::Malformed(part)
        ));
    }
}

#[test]
fn the_secret_compares_by_value() {
    assert_eq!(secret(), secret());
    assert_eq!(secret(), secret().clone());
    for position in 0..32 {
        let mut other = secret_bytes();
        other[position] ^= 1;
        assert_ne!(secret(), InvitationSecret::from_bytes(other).unwrap());
    }
}

/// Frozen by a standalone tool hashing an independently assembled 100-byte
/// hex message through the existing BLAKE3 library, not this digest method.
/// This pins the domain/framing, not an independent hash implementation.
#[test]
fn secret_digest_v1_is_frozen_and_scoped() {
    let expected = [
        0xbb, 0x69, 0x61, 0x43, 0x76, 0xe0, 0xbb, 0x63, 0x5e, 0x9c, 0x24, 0x15, 0x85, 0x06, 0xe3,
        0xaf, 0x8f, 0x2f, 0xbc, 0x36, 0x27, 0x8b, 0x9b, 0xaa, 0x23, 0x5c, 0x1f, 0x3a, 0xe4, 0x84,
        0x83, 0xe6,
    ];
    let secret = secret();
    assert_eq!(secret.digest(workspace(), instance()), expected);
    assert!(secret.matches_digest(workspace(), instance(), &expected));
    let other_workspace =
        WorkspaceId::from_uuid(uuid::Uuid::from_u128(workspace().as_uuid().as_u128() ^ 1));
    let other_instance =
        AdmissionInvitationId::from_uuid(uuid::Uuid::from_u128(instance().as_uuid().as_u128() ^ 1));
    assert!(!secret.matches_digest(other_workspace, instance(), &expected));
    assert!(!secret.matches_digest(workspace(), other_instance, &expected));
    for position in 0..32 {
        let mut other = secret_bytes();
        other[position] ^= 1;
        assert!(
            !InvitationSecret::from_bytes(other).unwrap().matches_digest(
                workspace(),
                instance(),
                &expected
            )
        );
        let mut wrong_digest = expected;
        wrong_digest[position] ^= 1;
        assert!(!secret.matches_digest(workspace(), instance(), &wrong_digest));
    }
    let rendered = format!("{secret:?}");
    assert!(rendered.contains("<redacted>"));
    assert_no_secret(&rendered);
}

#[test]
fn debug_keeps_endpoint_and_route_counts_without_route_details() {
    let relay = "https://private-relay.example/route?credential=private-query#private-fragment";
    let inviter = InviterAddress::new(endpoint(), Some(relay), &[v4(), v6()]).unwrap();
    let code = InvitationCode::new(workspace(), instance(), secret(), inviter.clone()).unwrap();
    let prefix = endpoint()[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    for rendered in [
        format!("{inviter:?}"),
        format!("{inviter:#?}"),
        format!("{code:?}"),
        format!("{code:#?}"),
    ] {
        assert!(rendered.contains(&prefix), "{rendered}");
        assert!(rendered.contains("relay: true"), "{rendered}");
        assert!(rendered.contains("direct_addresses: 2"), "{rendered}");
        for route in [
            "private-relay",
            "private-query",
            "private-fragment",
            "credential",
            "192.0.2.10",
            "2001:db8",
            "4433",
        ] {
            assert!(!rendered.contains(route), "{route:?} in {rendered}");
        }
        assert_no_secret(&rendered);
    }
    let no_routes = format!("{:?}", InviterAddress::new(endpoint(), None, &[]).unwrap());
    assert!(no_routes.contains("relay: false"));
    assert!(no_routes.contains("direct_addresses: 0"));
}
