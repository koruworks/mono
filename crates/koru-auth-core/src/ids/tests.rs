// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn profile_readers_preserve_full_identity_and_legacy_uuid_spellings() {
    let storage = "01234567-89ab-cdef-0123-456789abcdef";
    let profile = ProfileId::parse(storage).unwrap();
    assert_eq!(profile.to_storage(), storage);
    assert_eq!(profile.to_string(), storage);
    assert_eq!(format!("{profile:?}"), "prof:01234567");
    assert_eq!(
        profile.as_uuid().as_bytes(),
        &[
            1, 35, 69, 103, 137, 171, 205, 239, 1, 35, 69, 103, 137, 171, 205, 239,
        ]
    );
    for spelling in [
        "01234567-89AB-CDEF-0123-456789ABCDEF",
        "0123456789abcdef0123456789abcdef",
    ] {
        assert_eq!(ProfileId::parse(spelling), Some(profile));
    }
    assert_eq!(
        ProfileId::parse("00000000-0000-0000-0000-000000000000"),
        Some(ProfileId::from_uuid(Uuid::nil()))
    );
    assert!(ProfileId::parse("prof:01234567").is_none());
    let another = ProfileId::parse("01234567-89ab-cdef-0123-456789abcdee").unwrap();
    assert_eq!(format!("{another:?}"), format!("{profile:?}"));
    assert_ne!(profile, another);
    assert_eq!(
        serde_json::to_string(&profile).unwrap(),
        "\"01234567-89ab-cdef-0123-456789abcdef\""
    );
    assert_eq!(
        serde_json::from_str::<ProfileId>("\"0123456789ABCDEF0123456789ABCDEF\"").unwrap(),
        profile
    );
    assert_eq!(
        serde_json::from_value::<ProfileId>(serde_json::json!("invalid"))
            .unwrap_err()
            .to_string(),
        "not a ProfileId"
    );
}

#[test]
fn binding_evidence_is_a_full_byte_array_in_json() {
    let bytes = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 255,
    ];
    let json =
        "[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,255]";
    assert_eq!(
        serde_json::to_string(&BindingEvidenceId(bytes)).unwrap(),
        json
    );
    assert_eq!(
        serde_json::from_str::<BindingEvidenceId>(json).unwrap().0,
        bytes
    );
    assert!(serde_json::from_str::<BindingEvidenceId>("\"000102\"").is_err());
    assert!(serde_json::from_str::<BindingEvidenceId>("[0,1]").is_err());
}

#[cfg(feature = "schema")]
#[test]
fn profile_schema_preserves_the_existing_wire_description() {
    use schemars::JsonSchema;
    assert_eq!(ProfileId::schema_name(), "ProfileId");
    let schema = ProfileId::json_schema(&mut schemars::SchemaGenerator::default());
    assert_eq!(
        serde_json::to_value(schema).unwrap(),
        serde_json::json!({
            "type": "string",
            "format": "uuid",
            "description": "ProfileId — a client-minted v4 UUID, hyphenated and lowercase. Immutable, and never derived from a name or a path."
        })
    );
    let evidence = BindingEvidenceId::json_schema(&mut schemars::SchemaGenerator::default());
    let evidence = serde_json::to_value(evidence).unwrap();
    assert_eq!(evidence["type"], "array");
    assert_eq!(evidence["minItems"], 32);
    assert_eq!(evidence["maxItems"], 32);
    assert_eq!(
        evidence["description"],
        "The blake3 hash of a binding reference's canonical bytes\n(`profile_units::binding`). In governance format 3 the reference itself\ntravels in the unit's reference map under this id, and each membership\npins one. Never a local trust revision, new participant identity, or a\nclaim that workspace custody proves Profile trust."
    );
}

#[test]
fn governance_ids_keep_their_store_prefixes_and_permissive_readers() {
    let storage = "01234567-89ab-cdef-0123-456789abcdef";
    let uuid = Uuid::parse_str(storage).unwrap();
    fn check<T: fmt::Debug + fmt::Display + Serialize>(id: T, prefix: &str, storage: &str) {
        assert_eq!(format!("{id:?}"), format!("{prefix}:01234567"));
        assert_eq!(id.to_string(), storage);
        assert_eq!(
            serde_json::to_string(&id).unwrap(),
            format!("\"{storage}\"")
        );
    }
    check(WorkspaceId::from_uuid(uuid), "ws", storage);
    check(DocumentId::from_uuid(uuid), "doc", storage);
    check(
        AdmissionInvitationId::from_uuid(uuid),
        "invitation",
        storage,
    );
    check(
        AdmissionTransferId::from_uuid(uuid),
        "admission-transfer",
        storage,
    );
    // Not the strict v4 reader: an uppercase or simple spelling still reads.
    assert_eq!(
        WorkspaceId::parse("0123456789ABCDEF0123456789ABCDEF"),
        Some(WorkspaceId::from_uuid(uuid))
    );
    assert_eq!(DocumentId::parse("Mein Arbeitsbereich"), None);
    assert_eq!(
        serde_json::from_value::<DocumentId>(serde_json::json!("invalid"))
            .unwrap_err()
            .to_string(),
        "not a DocumentId"
    );
}

#[cfg(feature = "schema")]
#[test]
fn governance_id_schemas_keep_their_names_and_descriptions() {
    use schemars::JsonSchema;
    fn description<T: JsonSchema>() -> serde_json::Value {
        let schema = T::json_schema(&mut schemars::SchemaGenerator::default());
        serde_json::to_value(schema).unwrap()["description"].clone()
    }
    assert_eq!(WorkspaceId::schema_name(), "WorkspaceId");
    assert_eq!(
        description::<WorkspaceId>(),
        "WorkspaceId — a client-minted v4 UUID, hyphenated and lowercase. Immutable, and never derived from a name or a path."
    );
    assert_eq!(DocumentId::schema_name(), "DocumentId");
    assert_eq!(
        AdmissionInvitationId::schema_name(),
        "AdmissionInvitationId"
    );
    assert_eq!(AdmissionTransferId::schema_name(), "AdmissionTransferId");
}
