// SPDX-License-Identifier: MPL-2.0

use super::*;

fn id(n: u32) -> Uuid {
    Uuid::parse_str(&format!("{n:08x}-0000-4000-8000-000000000000")).unwrap()
}
fn hex(value: &str) -> Vec<u8> {
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn independently_generated_signature_and_canonical_vector() {
    // Independently encoded with Python struct/UUID and cryptography 42.0.8
    // Ed25519, fixture secret [7;32]; no Rust serializer/signing helper used.
    let allocation = Allocation {
        operation: id(1),
        issuer: DeviceIdentity {
            device: *id(2).as_bytes(),
            public_key: hex("ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c")
                .try_into()
                .unwrap(),
            endpoint: [8; 32],
        },
        request_digest: [9; 32],
        workspace: WorkspaceId::from_uuid(id(4)),
        manifest: DocumentId::from_uuid(id(5)),
        placement: id(6),
        created_at_ms: 123,
    };
    assert_eq!(
        allocation.canonical().unwrap(),
        hex(concat!(
            "6b6f72753a776f726b73706163652d6372656174696f6e2d7365616c3a763100",
            "0000000100004000800000000000000000000002000040008000000000000000",
            "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c",
            "0808080808080808080808080808080808080808080808080808080808080808",
            "0909090909090909090909090909090909090909090909090909090909090909",
            "0000000400004000800000000000000000000005000040008000000000000000",
            "00000006000040008000000000000000000000000000007b"
        ))
    );
    let seal = Seal {
        allocation,
        signature: hex(concat!(
            "c6d3e37a788dc5d5d48e868cff19767a5847425989ca2986e656d979580d5fe6d",
            "d9c44273f08397bc683a628a6c70e40aed87821a3427d08318b5e4416888205"
        )),
    };
    seal.verify().unwrap();
    let mut altered = seal.clone();
    altered.allocation.created_at_ms += 1;
    assert!(altered.verify().is_err());
    altered = seal.clone();
    altered.allocation.issuer.endpoint[0] ^= 1;
    assert!(altered.verify().is_err());
    altered = seal;
    altered.signature.push(0);
    assert!(altered.verify().is_err());
}

#[test]
fn request_pins_variant_every_semantic_field_and_option_presence() {
    let mut request = Intent {
        profile: ProfileId::from_uuid(id(3)),
        welcome: None,
        workspace: WorkspaceFields {
            name: "A".into(),
            icon: None,
            color: None,
        },
    };
    assert_eq!(
        request.canonical().unwrap(),
        [
            b"koru:workspace-creation-request:v1\0".as_slice(),
            id(3).as_bytes(),
            &[0, 0, 0, 0, 1, b'A', 0, 0],
        ]
        .concat()
    );
    let ordinary = request.digest().unwrap();
    request.workspace.icon = Some(String::new());
    assert_ne!(ordinary, request.digest().unwrap());
    request.workspace.icon = None;
    request.welcome = Some(ProfileFields {
        name: "P".into(),
        collaboration_display_name: Some("Person".into()),
        locale: "en".into(),
        purpose: None,
        avatar: None,
        icon: None,
        color: None,
    });
    let welcome = request.digest().unwrap();
    assert_ne!(ordinary, welcome);
    let original = request.clone();
    for index in 0..7 {
        let mut changed = original.clone();
        let p = changed.welcome.as_mut().unwrap();
        match index {
            0 => p.name.push('x'),
            1 => p.collaboration_display_name = None,
            2 => p.locale = "fr".into(),
            3 => p.purpose = Some("work".into()),
            4 => p.avatar = Some("a".into()),
            5 => p.icon = Some("i".into()),
            _ => p.color = Some("red".into()),
        }
        assert_ne!(welcome, changed.digest().unwrap());
    }
    request.workspace.name = "x".repeat(MAX_REQUEST_BYTES + 1);
    assert!(request.canonical().is_err());
}

/// The retained request bytes read back exactly, and nothing else does: the
/// Agent reads its own issuances through this to find the Profiles it
/// created, so a byte it cannot read must refuse rather than guess.
#[test]
fn canonical_request_bytes_decode_exactly_and_only_canonical_bytes_decode() {
    let plain = Intent {
        profile: ProfileId::from_uuid(id(3)),
        welcome: None,
        workspace: WorkspaceFields {
            name: "A".into(),
            icon: Some(String::new()),
            color: None,
        },
    };
    let welcome = Intent {
        welcome: Some(ProfileFields {
            name: "P".into(),
            collaboration_display_name: Some("Person".into()),
            locale: "en".into(),
            purpose: Some("work".into()),
            avatar: None,
            icon: Some("i".into()),
            color: Some("color:purple".into()),
        }),
        ..plain.clone()
    };
    for intent in [&plain, &welcome] {
        let bytes = intent.canonical().unwrap();
        assert_eq!(&Intent::from_canonical(&bytes).unwrap(), intent);
        // Every strict prefix, a trailing byte, and every single-byte flip of
        // a flag or the domain are refused.
        for cut in 0..bytes.len() {
            assert!(
                Intent::from_canonical(&bytes[..cut]).is_err(),
                "prefix {cut}"
            );
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(Intent::from_canonical(&longer).is_err());
        let mut domain = bytes.clone();
        domain[0] ^= 1;
        assert!(Intent::from_canonical(&domain).is_err());
        let mut flag = bytes.clone();
        flag[REQUEST_DOMAIN.len() + 16] = 2;
        assert!(Intent::from_canonical(&flag).is_err());
    }
    // The Welcome flag sits right after the domain and the Profile.
    assert_eq!(
        welcome.canonical().unwrap()[REQUEST_DOMAIN.len() + 16],
        1,
        "the Welcome flag moved; the Agent's issuance read depends on it"
    );
    // A name the encoder would refuse (padding) is not decodable either.
    let mut padded = welcome.canonical().unwrap();
    let at = REQUEST_DOMAIN.len() + 16 + 1;
    padded.splice(at..at + 5, [0, 0, 0, 2, b' ', b'P']);
    assert!(Intent::from_canonical(&padded).is_err());
    // Over the budget refuses before reading.
    assert_eq!(
        Intent::from_canonical(&vec![0; MAX_REQUEST_BYTES + 1])
            .unwrap_err()
            .code,
        Code::PayloadTooLarge
    );
}

#[test]
fn complete_optional_payload_accepts_exact_budget_and_refuses_one_more_byte() {
    let mut intent = Intent {
        profile: ProfileId::from_uuid(id(3)),
        welcome: None,
        workspace: WorkspaceFields {
            name: "A".into(),
            icon: None,
            color: Some(String::new()),
        },
    };
    let overhead = intent.canonical().unwrap().len();
    intent.workspace.color = Some("x".repeat(MAX_REQUEST_BYTES - overhead));
    assert_eq!(intent.canonical().unwrap().len(), MAX_REQUEST_BYTES);
    intent.workspace.color.as_mut().unwrap().push('x');
    assert!(intent.canonical().is_err());
}

#[test]
fn publication_requires_exactly_one_effect_even_if_provider_claims_success() {
    struct Broken(u8);
    impl PublicationAuthority for Broken {
        fn with_current(
            &self,
            _: &Allocation,
            effect: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            for _ in 0..self.0 {
                let _ = effect();
            }
            Ok(())
        }
    }
    let allocation = Allocation {
        operation: id(1),
        issuer: DeviceIdentity {
            device: *id(2).as_bytes(),
            public_key: [3; 32],
            endpoint: [4; 32],
        },
        request_digest: [5; 32],
        workspace: WorkspaceId::from_uuid(id(4)),
        manifest: DocumentId::from_uuid(id(5)),
        placement: id(6),
        created_at_ms: 7,
    };
    for count in [0, 1, 2] {
        let mutations = std::cell::Cell::new(0);
        let result = publish_once(&Broken(count), &allocation, || {
            mutations.set(mutations.get() + 1);
            Ok(42)
        });
        assert_eq!(mutations.get(), usize::from(count > 0));
        assert_eq!(result.is_ok(), count == 1);
    }
}
