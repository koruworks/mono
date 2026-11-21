// SPDX-License-Identifier: MPL-2.0

//! Governance format 3 at the unit: pins, the reference map, member profiles,
//! the structural rules and the size bounds. The Store paths over real SQLite
//! are in koru-store-sqlite.

use super::*;
use crate::profile_units::binding::{EdgeReference, GrantKind, evidence_key};
use koru_collab_governance::Refusal;

/// A host that answers nothing: no key, no current actor, no activation. A
/// format 3 unit must verify and project through it.
struct NoHost;
impl Authority for NoHost {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
        Err(Error::new(Code::Forbidden, "no host history"))
    }
    fn check_current(&self, _: WorkspaceId, _: &Actor) -> Result<()> {
        Err(Error::new(Code::Forbidden, "no host"))
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Err(Error::new(Code::Forbidden, "no host"))
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        _: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        Err(Error::new(Code::Forbidden, "no host"))
    }
}

fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: actor(target).profile,
        expected: None,
        role,
        pin: None,
    }
}
fn named(name: &str) -> Action {
    Action::SetMemberProfile(MemberProfile {
        icon: None,
        name: name.into(),
        color: Some(format!("color:{name}")),
    })
}
fn reopen(doc: &LoroDoc, g: &SignedGenesis) -> Result<Governance> {
    Governance::from_snapshot(
        &doc.export(ExportMode::Snapshot).unwrap(),
        &receipt(g),
        &NoHost,
    )
}
fn put_fact(doc: &LoroDoc, f: &SignedFact) {
    doc.get_map("facts")
        .insert(&f.id().unwrap().key(), serde_json::to_string(f).unwrap())
        .unwrap();
}
fn put_reference(doc: &LoroDoc, key: &str, text: &str) {
    doc.get_map("references").insert(key, text).unwrap();
}
fn put_ref(doc: &LoroDoc, reference: &BindingReference) {
    put_reference(
        doc,
        &evidence_key(reference.id().unwrap()),
        &reference.storage().unwrap(),
    );
}
fn refusal_of(result: Result<Governance>) -> String {
    match result {
        Ok(_) => panic!("the unit verified"),
        Err(error) => error.to_string(),
    }
}
fn says(result: Result<Governance>, pin: PinError) {
    let text = refusal_of(result);
    assert!(text.contains(&pin.to_string()), "{text} is not {pin:?}");
}
/// The Owner admits member 2 as Admin; the Admin admits member 3 as Editor.
fn team(x: &Fx) -> (Governance, FactId, FactId) {
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let editor = x.fact(2, Generation::Granted(a), &[a], grant(3, Role::Editor));
    let e = editor.id().unwrap();
    (x.add(&unit, &editor).unwrap(), a, e)
}

// -------------------------------------------------------------- vectors

#[test]
fn pinned_genesis_grant_reference_and_member_profile_are_fixed_vectors() {
    // Member 1's origin reference: seed [1; 32], device [1; 16], endpoint
    // [0x5b; 32]. The codec is frozen; these pin what governance stores.
    let owner = reference(1);
    assert_eq!(
        owner.storage().unwrap(),
        concat!(
            "6b6f72753a6f776e2d70726f66696c652d62696e64696e673a76320001",
            "00000000000000000000000000000001",
            "01010101010101010101010101010101",
            "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
            "5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b",
            "01010101010101010101010101010101",
            "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
            "5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b",
            "00"
        )
    );
    let pin = owner.id().unwrap();
    assert_eq!(evidence_key(pin), OWNER_PIN);
    // The format 3 genesis pins it as its activating actor's binding; the
    // genesis body and domain are unchanged, only the binding is now a real
    // reference id.
    let g = pinned_genesis();
    let binding = serde_json::to_string(&pin).unwrap();
    let literal = format!(
        "koru:workspace-governance:genesis:v3\0{}",
        concat!(
            r#"{"basis":{"workspace":"00000000-0000-0000-0000-00000000000a","authority_id":[9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9],"actor":{"profile":"00000000-0000-0000-0000-000000000001","device":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"binding":BINDING}},"request_id":[8,8,8,8,8,8,8,8,8,8,8,8,8,8,8,8],"manifest":"00000000-0000-0000-0000-00000000000b","governance":"00000000-0000-0000-0000-00000000000c","manifest_version":[91,93],"appearance":{"name":"Original","icon":null,"color":null},"initial_attachments":{"mode":"current_state_with_trash_v1","digest":[5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5,5],"resources":0,"hashes":0},"invitations":{"version":1}}"#
        )
        .replace("BINDING", &binding)
    );
    assert_eq!(
        SignedGenesis::signing_bytes(&g.body).unwrap(),
        literal.as_bytes()
    );
    assert_eq!(g.id().unwrap().key(), GENESIS_ID);
    // The unit's first change carries exactly one map entry: the pin's id in
    // lowercase hex, the reference's canonical bytes in lowercase hex.
    let unit = Governance::create_pinned(&g, &owner, 7).unwrap();
    let doc = raw(&unit);
    let entries = crate::unit_doc::entries(&doc.get_map("references"));
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, OWNER_PIN);
    assert!(matches!(
        &entries[0].1,
        loro::ValueOrContainer::Value(loro::LoroValue::String(text))
            if text.as_str() == owner.storage().unwrap()
    ));
    // A Grant's pin is a trailing field, absent in formats 1 and 2.
    let admit = signed_with(&g, 1, 1, Generation::Initial, &[], grant(2, Role::Editor));
    let pin2 = serde_json::to_string(&reference(2).id().unwrap()).unwrap();
    assert_eq!(
        serde_json::to_string(&admit.body.action).unwrap(),
        format!(
            r#"{{"Grant":{{"target":"00000000-0000-0000-0000-000000000002","expected":null,"role":"Editor","pin":{pin2}}}}}"#
        )
    );
    assert_eq!(admit.id().unwrap().key(), GRANT_ID);
    // The member-profile fact's action.
    assert_eq!(
        serde_json::to_string(&named("Ada")).unwrap(),
        r#"{"SetMemberProfile":{"name":"Ada","color":"color:Ada"}}"#
    );
    // And a Grant without a pin keeps the bytes formats 1 and 2 signed.
    assert_eq!(
        serde_json::to_string(&grant(2, Role::Editor)).unwrap(),
        r#"{"Grant":{"target":"00000000-0000-0000-0000-000000000002","expected":null,"role":"Editor"}}"#
    );
}

const OWNER_PIN: &str = "62fa965c5bf2102d21084d22590e6e1e2b1b4506046143784eed255ef5ee381c";
const GENESIS_ID: &str = "531df295346f577ba5f8a3280b69c0976c9eacf4331d8d5260ad612142273d6e";
const GRANT_ID: &str = "56a4c6e400ef60d51b8d00f58aea20f4d744b805ee25740b7ad389a4b0525a5d";

// ------------------------------------------------- verification from the unit

#[test]
fn a_device_that_knows_nobody_verifies_and_projects_the_same_from_the_bytes() {
    let x = Fx::pinned();
    let (unit, a, e) = team(&x);
    let profile = x.fact(3, Generation::Granted(e), &[e], named("Ada"));
    let unit = x.add(&unit, &profile).unwrap();
    let rename = x.fact(1, Generation::Initial, &[a], named("Owner"));
    let unit = x.add(&unit, &rename).unwrap();
    let held = unit.project(&Evidence).unwrap();
    // Another device: the unit's bytes only; a host that refuses everything.
    let elsewhere =
        Governance::from_snapshot(&unit.snapshot().unwrap(), &receipt(&x.g), &NoHost).unwrap();
    let seen = elsewhere.project(&NoHost).unwrap();
    assert_eq!(seen.members, held.members);
    assert_eq!(seen.outcomes, held.outcomes);
    assert_eq!(seen.pins, held.pins);
    assert_eq!(seen.profiles, held.profiles);
    assert_eq!(seen.member_views(), held.member_views());
    let views = seen.member_views();
    assert_eq!(views.len(), 3);
    for view in &views {
        assert_eq!(view.pin, pinned(n_of(view.profile)).binding);
        assert_eq!(view.pin_kind, PinKind::Origin);
    }
    assert_eq!(views[2].name.as_deref(), Some("Ada"));
    assert_eq!(views[0].name.as_deref(), Some("Owner"));
    assert_eq!(views[1].name, None);
    // But acting needs the host: nothing is appended through it.
    let late = x.fact(1, Generation::Initial, &[], named("Again"));
    assert!(elsewhere.with_fact(&late, &NoHost).is_err());
}

// ------------------------------------------------------------- refusals

#[test]
fn a_fact_signed_under_anything_but_its_generations_pin_refuses() {
    let x = Fx::pinned();
    let (unit, a, _) = team(&x);
    // The Owner's second device (seed 11) is current for the Profile on its
    // own device, but it is not the genesis pin.
    let other = signed_with(&x.g, 1, 11, Generation::Initial, &[], named("Other"));
    let doc = raw(&unit);
    put_fact(&doc, &other);
    put_ref(&doc, &reference_with(1, 11));
    says(reopen(&doc, &x.g), PinError::NotThePin);
    // The Admin's fact naming the Owner's initial generation.
    let forged = signed_with(&x.g, 2, 2, Generation::Initial, &[a], named("Forged"));
    let doc = raw(&unit);
    put_fact(&doc, &forged);
    says(reopen(&doc, &x.g), PinError::UnknownGeneration);
    // A generation that is someone else's Grant.
    let stolen = signed_with(&x.g, 3, 3, Generation::Granted(a), &[a], named("Stolen"));
    let doc = raw(&unit);
    put_fact(&doc, &stolen);
    says(reopen(&doc, &x.g), PinError::UnknownGeneration);
    // Through the append path too.
    assert!(unit.with_fact(&other, &Evidence).is_err());
}

#[test]
fn a_pinned_id_must_be_in_the_map_and_the_map_must_hold_exactly_its_bytes() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admit = x.fact(1, Generation::Initial, &[], grant(2, Role::Editor));
    // The Grant without its reference.
    let doc = raw(&unit);
    put_fact(&doc, &admit);
    says(reopen(&doc, &x.g), PinError::MissingReference);
    assert!(unit.with_fact(&admit, &Evidence).is_err());
    // Bytes that do not hash to their key.
    let key = evidence_key(reference(2).id().unwrap());
    let doc = raw(&unit);
    put_fact(&doc, &admit);
    put_reference(&doc, &key, &reference(4).storage().unwrap());
    assert!(reopen(&doc, &x.g).is_err());
    // Bytes that do not decode; uppercase hex is not canonical.
    for text in [
        "zz".to_string(),
        reference(2).storage().unwrap().to_uppercase(),
        format!("{}00", reference(2).storage().unwrap()),
    ] {
        let doc = raw(&unit);
        put_fact(&doc, &admit);
        put_reference(&doc, &key, &text);
        assert!(reopen(&doc, &x.g).is_err());
    }
    // A key that is not lowercase hex of the id.
    let doc = raw(&unit);
    put_fact(&doc, &admit);
    put_reference(&doc, &key.to_uppercase(), &reference(2).storage().unwrap());
    assert!(reopen(&doc, &x.g).is_err());
    // The Grant pins member 2, so a reference for member 4 is the wrong one.
    assert!(
        unit.with_grant(&admit, &reference(4), &Evidence)
            .err()
            .unwrap()
            .to_string()
            .contains(&PinError::ProfileMismatch.to_string())
    );
    // Correctly: the Grant and its reference, in one change.
    x.add(&unit, &admit).unwrap();
}

#[test]
fn the_pinned_key_must_have_signed_the_fact() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let mut admit = x.fact(1, Generation::Initial, &[], grant(2, Role::Editor));
    admit.signature = ed_sign(99, &SignedFact::signing_bytes(&admit.body).unwrap());
    let doc = raw(&unit);
    put_fact(&doc, &admit);
    put_ref(&doc, &reference(2));
    says(reopen(&doc, &x.g), PinError::Signature);
    assert!(x.add(&unit, &admit).is_err());
    // The genesis too: a genesis signed by another key never forms a unit.
    let mut g = pinned_genesis();
    g.signature = ed_sign(99, &SignedGenesis::signing_bytes(&g.body).unwrap());
    assert!(
        Governance::create_pinned(&g, &reference(1), 7)
            .err()
            .unwrap()
            .to_string()
            .contains(&PinError::Signature.to_string())
    );
    // Nor with a reference that is not the one the genesis pins.
    assert!(Governance::create_pinned(&pinned_genesis(), &reference_with(1, 11), 7).is_err());
    // Nor through the legacy constructor, which a format 3 genesis refuses.
    assert!(Governance::create(&pinned_genesis(), 7, &Evidence).is_err());
}

#[test]
fn a_zero_edge_reference_whose_anchor_is_not_its_actor_never_enters_the_map() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let admit = x.fact(1, Generation::Initial, &[], grant(2, Role::Editor));
    // The canonical bytes with the anchor's key changed: decode refuses.
    let mut bytes: Vec<u8> = (0..reference(2).storage().unwrap().len() / 2)
        .map(|i| {
            u8::from_str_radix(&reference(2).storage().unwrap()[2 * i..2 * i + 2], 16).unwrap()
        })
        .collect();
    bytes[125 + 16] ^= 1;
    let text: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let key: String = blake3::hash(&bytes)
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(BindingReference::from_storage(&text).is_err());
    let doc = raw(&unit);
    put_fact(&doc, &admit);
    put_ref(&doc, &reference(2));
    put_reference(&doc, &key, &text);
    assert!(reopen(&doc, &x.g).is_err());
}

fn linked(n: u128) -> BindingReference {
    BindingReference::device_chain(
        actor(n).profile,
        identity_with(n, 40),
        identity_with(n, n as u8),
        vec![EdgeReference {
            forward_kind: GrantKind::Profile,
            reverse_kind: GrantKind::Profile,
            relationship: [1; 16],
            forward_grant: [2; 16],
            reverse_grant: [3; 16],
        }],
    )
    .unwrap()
}
fn vouched(n: u128) -> BindingReference {
    use crate::profile_units::vouch::{DeviceVouchId, DeviceVouchV1, VouchedDevice};
    let device = identity_with(n, 41);
    BindingReference::account_vouched(
        actor(n).profile,
        device,
        DeviceVouchV1 {
            statement_id: DeviceVouchId([1; 16]),
            profile: actor(n).profile,
            device: VouchedDevice {
                device: device.device,
                public_key: device.public_key,
                endpoint: device.endpoint,
            },
            issued_at_millis: 1,
            signer: [7; 32],
            signature: [9; 64],
        },
    )
    .unwrap()
}

#[test]
fn a_linked_device_or_an_account_vouched_reference_cannot_be_a_pin() {
    assert_eq!(check_pin_reference(&reference(2)), Ok(()));
    assert_eq!(check_pin_reference(&linked(2)), Err(PinError::LinkedDevice));
    assert_eq!(
        check_pin_reference(&vouched(2)),
        Err(PinError::AccountVouched)
    );
    assert_eq!(PinKind::of(&linked(2)), PinKind::LinkedDevice);
    assert_eq!(PinKind::of(&vouched(2)), PinKind::Account);
    let x = Fx::pinned();
    let unit = x.create(7);
    for (offered, error) in [
        (linked(2), PinError::LinkedDevice),
        (vouched(2), PinError::AccountVouched),
    ] {
        let admit = x.fact(
            1,
            Generation::Initial,
            &[],
            Action::Grant {
                target: actor(2).profile,
                expected: None,
                role: Role::Editor,
                pin: Some(offered.id().unwrap()),
            },
        );
        // Offered with the Grant: refused with the typed reason.
        assert!(
            unit.with_grant(&admit, &offered, &Evidence)
                .err()
                .unwrap()
                .to_string()
                .contains(&error.to_string())
        );
        // Carried in raw history: the map refuses it.
        let doc = raw(&unit);
        put_fact(&doc, &admit);
        put_ref(&doc, &offered);
        assert!(reopen(&doc, &x.g).is_err());
    }
    // Nor can the Owner be one at genesis.
    let mut prep = pinned_genesis();
    prep.body.basis.actor.binding = vouched(1).id().unwrap();
    assert!(Governance::create_pinned(&prep, &vouched(1), 7).is_err());
}

#[test]
fn a_format_three_grant_needs_a_pin_and_a_map_entry_needs_a_fact_that_pins_it() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let bare = signed_with(&x.g, 1, 1, Generation::Initial, &[], grant(2, Role::Editor));
    let mut body = bare.body.clone();
    body.action = grant(2, Role::Editor);
    let unpinned = SignedFact {
        signature: ed_sign(1, &SignedFact::signing_bytes(&body).unwrap()),
        body,
    };
    assert!(
        unit.with_fact(&unpinned, &Evidence)
            .err()
            .unwrap()
            .to_string()
            .contains(&PinError::PinRequired.to_string())
    );
    let doc = raw(&unit);
    put_fact(&doc, &unpinned);
    says(reopen(&doc, &x.g), PinError::PinRequired);
    // A valid reference no fact pins.
    let doc = raw(&unit);
    put_ref(&doc, &reference(5));
    says(reopen(&doc, &x.g), PinError::Unpinned);
    // A reference offered with a fact that pins nothing.
    let rename = x.fact(1, Generation::Initial, &[], named("Owner"));
    assert!(unit.with_grant(&rename, &reference(5), &Evidence).is_err());
}

#[test]
fn a_map_entry_is_never_overwritten_or_deleted_even_if_restored() {
    let x = Fx::pinned();
    let unit = x
        .add(
            &x.create(7),
            &x.fact(1, Generation::Initial, &[], grant(2, Role::Editor)),
        )
        .unwrap();
    let key = evidence_key(reference(2).id().unwrap());
    let good = reference(2).storage().unwrap();
    for attack in 0..3 {
        let doc = raw(&unit);
        let map = doc.get_map("references");
        match attack {
            0 => map.insert(&key, reference(4).storage().unwrap()).unwrap(),
            1 => map.delete(&key).unwrap(),
            _ => map.insert(&key, 7).unwrap(),
        }
        doc.commit();
        map.insert(&key, good.as_str()).unwrap();
        doc.commit();
        assert!(reopen(&doc, &x.g).is_err(), "attack {attack}");
    }
    // The Owner's own entry is just as immutable.
    let doc = raw(&unit);
    doc.get_map("references").delete(OWNER_PIN).unwrap();
    doc.commit();
    assert!(reopen(&doc, &x.g).is_err());
    // And formats 1 and 2 carry no map at all.
    let legacy = Fx::sealed_legacy().create(7);
    let doc = raw(&legacy);
    put_ref(&doc, &reference(2));
    doc.commit();
    assert!(
        Governance::from_snapshot(
            &doc.export(ExportMode::Snapshot).unwrap(),
            &receipt(&Fx::sealed_legacy().g),
            &Evidence
        )
        .is_err()
    );
}

#[test]
fn a_regrant_pins_its_own_device_and_the_ended_generations_device_cannot_act() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let first = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let g1 = first.id().unwrap();
    let unit = x.add(&unit, &first).unwrap();
    let remove = x.fact(
        1,
        Generation::Initial,
        &[g1],
        Action::Remove {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Granted(g1),
                predecessor: Some(g1),
            },
        },
    );
    let r = remove.id().unwrap();
    let unit = unit.with_fact(&remove, &Evidence).unwrap();
    // Member 2 comes back on another device (seed 12): the new generation
    // pins that device.
    let regrant = x.fact(
        1,
        Generation::Initial,
        &[r],
        Action::Grant {
            target: actor(2).profile,
            expected: Some(Expected {
                generation: Generation::Granted(g1),
                predecessor: Some(r),
            }),
            role: Role::Editor,
            pin: Some(pinned_with(2, 12).binding),
        },
    );
    let g2 = regrant.id().unwrap();
    let unit = unit
        .with_grant(&regrant, &reference_with(2, 12), &Evidence)
        .unwrap();
    let projection = unit.project(&Evidence).unwrap();
    assert_eq!(
        projection.pin(actor(2).profile),
        Some(pinned_with(2, 12).binding)
    );
    assert_eq!(projection.active_role(actor(2).profile), Some(Role::Editor));
    // The old device signing for the new generation: not its pin.
    let old_for_new = signed_with(&x.g, 2, 2, Generation::Granted(g2), &[g2], named("Old"));
    let doc = raw(&unit);
    put_fact(&doc, &old_for_new);
    says(reopen(&doc, &x.g), PinError::NotThePin);
    // The old device signing for its own, ended generation, after the
    // removal: it verifies (it is that generation's pin) and changes nothing.
    let after = signed_with(
        &x.g,
        2,
        2,
        Generation::Granted(g1),
        &[g2],
        grant(6, Role::Viewer),
    );
    let unit2 = x.add(&unit, &after).unwrap();
    let projection = unit2.project(&Evidence).unwrap();
    assert!(matches!(
        projection.outcomes[&after.id().unwrap()],
        Outcome::RejectedAtBasis(_)
    ));
    assert_eq!(projection.active_role(actor(6).profile), None);
    // ... and backdated to before the removal it is outside the line.
    let backdated = signed_with(
        &x.g,
        2,
        2,
        Generation::Granted(g1),
        &[g1],
        grant(7, Role::Viewer),
    );
    let projection = x
        .add(&unit, &backdated)
        .unwrap()
        .project(&Evidence)
        .unwrap();
    assert_eq!(
        projection.outcomes[&backdated.id().unwrap()],
        Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
    );
    assert_eq!(projection.active_role(actor(7).profile), None);
    // The new device acts for the new generation.
    let fresh = signed_with(&x.g, 2, 12, Generation::Granted(g2), &[g2], named("Back"));
    let projection = unit
        .with_fact(&fresh, &Evidence)
        .unwrap()
        .project(&Evidence)
        .unwrap();
    assert_eq!(projection.outcomes[&fresh.id().unwrap()], Outcome::Applied);
    assert_eq!(projection.profiles[&actor(2).profile].name, "Back");
}

#[test]
fn a_dependency_the_unit_lacks_refuses_instead_of_pending_forever() {
    let x = Fx::pinned();
    let (unit, a, _) = team(&x);
    // An Admin's fact naming a dependency that was never a fact: honest
    // signers name only facts they hold, and Loro delivers those first.
    let fabricated = x.fact(
        2,
        Generation::Granted(a),
        &[a, FactId([0; 32])],
        named("Ghost"),
    );
    assert!(x.add(&unit, &fabricated).is_err());
    let doc = raw(&unit);
    put_fact(&doc, &fabricated);
    assert!(reopen(&doc, &x.g).is_err());
    // So no honest fact that observes it can be left pending by it.
}

// ------------------------------------------------------------- squatting

#[test]
fn a_second_reference_for_a_members_profile_cannot_act_join_or_replace_the_pin() {
    let x = Fx::pinned();
    let (unit, a, e) = team(&x);
    // A squatter holds another reference for member 3's ProfileId: another
    // device (seed 33), or an account the service attached to it.
    for squatter in [reference_with(3, 33), vouched(3)] {
        let device = squatter.actor();
        let actor = Actor {
            profile: actor(3).profile,
            device: device.device,
            binding: squatter.id().unwrap(),
        };
        let mut body = x.fact(3, Generation::Granted(e), &[e], named("Squat")).body;
        body.actor = actor;
        let seed = if squatter == vouched(3) { 41 } else { 33 };
        let fact = SignedFact {
            signature: ed_sign(seed, &SignedFact::signing_bytes(&body).unwrap()),
            body,
        };
        // Acting as member 3: not the pin.
        let doc = raw(&unit);
        put_fact(&doc, &fact);
        put_ref(&doc, &squatter);
        assert!(reopen(&doc, &x.g).is_err());
    }
    // An Editor (member 3, not admitting) pins a squatter for newcomer 4:
    // it verifies as history, but the Grant is refused at its basis and the
    // squatter can do nothing; the Store's write path refuses it outright.
    let squat = x.fact(
        3,
        Generation::Granted(e),
        &[e],
        Action::Grant {
            target: actor(4).profile,
            expected: None,
            role: Role::Editor,
            pin: Some(pinned_with(4, 44).binding),
        },
    );
    let sid = squat.id().unwrap();
    let unit2 = unit
        .with_grant(&squat, &reference_with(4, 44), &Evidence)
        .unwrap();
    let as_squatter = signed_with(
        &x.g,
        4,
        44,
        Generation::Granted(sid),
        &[sid],
        named("Squat"),
    );
    let projection = unit2
        .with_fact(&as_squatter, &Evidence)
        .unwrap()
        .project(&Evidence)
        .unwrap();
    assert_eq!(
        projection.outcomes[&sid],
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
    assert_eq!(projection.active_role(actor(4).profile), None);
    assert!(!projection.profiles.contains_key(&actor(4).profile));
    // Replacing member 3's pin needs a regrant the model allows. The Editor
    // cannot; the Admin's attempt on an active member is refused too.
    for (by, generation, seed_dep) in [
        (3, Generation::Granted(e), e),
        (2, Generation::Granted(a), e),
    ] {
        let replace = x.fact(
            by,
            generation,
            &[seed_dep],
            Action::Grant {
                target: actor(3).profile,
                expected: Some(Expected {
                    generation: Generation::Granted(e),
                    predecessor: Some(e),
                }),
                role: Role::Editor,
                pin: Some(pinned_with(3, 33).binding),
            },
        );
        let projection = unit
            .with_grant(&replace, &reference_with(3, 33), &Evidence)
            .unwrap()
            .project(&Evidence)
            .unwrap();
        assert_ne!(
            projection.outcomes[&replace.id().unwrap()],
            Outcome::Applied
        );
        assert_eq!(projection.pin(actor(3).profile), Some(pinned(3).binding));
    }
}

// --------------------------------------------------------- member profiles

#[test]
fn a_member_profile_is_the_signers_own_and_is_validated() {
    let x = Fx::pinned();
    let (unit, _, e) = team(&x);
    // No target: member 3 can only state member 3. Signing member 2's
    // profile with member 3's key is not member 2's pin.
    let mut body = x.fact(3, Generation::Granted(e), &[e], named("Two")).body;
    body.actor = pinned(2);
    let forged = SignedFact {
        signature: ed_sign(3, &SignedFact::signing_bytes(&body).unwrap()),
        body,
    };
    assert!(x.add(&unit, &forged).is_err());
    // Names are confirmed names; colors are bounded tokens.
    for invalid in [
        MemberProfile {
            icon: None,
            name: "".into(),
            color: None,
        },
        MemberProfile {
            icon: None,
            name: " Ada".into(),
            color: None,
        },
        MemberProfile {
            icon: None,
            name: "x".repeat(201),
            color: None,
        },
        MemberProfile {
            icon: None,
            name: "Ada".into(),
            color: Some("x".repeat(4097)),
        },
    ] {
        let body = FactBody {
            action: Action::SetMemberProfile(invalid.clone()),
            ..x.fact(3, Generation::Granted(e), &[e], named("Ada")).body
        };
        assert!(SignedFact::signing_bytes(&body).is_err());
        // Carried raw, the unit refuses.
        let encoded = serde_json::to_string(&SignedFact {
            body: body.clone(),
            signature: vec![0; 64],
        })
        .unwrap();
        let doc = raw(&unit);
        doc.get_map("facts")
            .insert(&FactId([3; 32]).key(), encoded)
            .unwrap();
        assert!(reopen(&doc, &x.g).is_err());
    }
    let edge = MemberProfile {
        icon: None,
        name: "é".repeat(200),
        color: Some("x".repeat(4096)),
    };
    assert!(edge.validate().is_ok());
    // A member's name never reaches a log.
    let secret = Action::SetMemberProfile(MemberProfile {
        icon: None,
        name: "Secret".into(),
        color: Some("color:teal".into()),
    });
    assert!(!format!("{secret:?}").contains("Secret"));
}

#[test]
fn concurrent_member_profiles_converge_and_an_ended_membership_drops_its_name() {
    let x = Fx::pinned();
    let (unit, _, e) = team(&x);
    let facts = unit.facts().unwrap();
    let team_facts: Vec<&SignedFact> = facts.values().collect();
    let a = x.fact(3, Generation::Granted(e), &[e], named("First"));
    let b = x.fact(3, Generation::Granted(e), &[e], named("Second"));
    let winner = if a.id().unwrap() > b.id().unwrap() {
        "First"
    } else {
        "Second"
    };
    let mut seen = Vec::new();
    for (peer, order) in [(8, [&a, &b]), (9, [&b, &a])] {
        let mut arrival = team_facts.clone();
        arrival.extend(order);
        let projection = holding(&x, &arrival, peer)
            .unwrap()
            .project(&Evidence)
            .unwrap();
        assert_eq!(projection.profiles[&actor(3).profile].name, winner);
        seen.push((projection.outcomes, projection.profiles));
    }
    assert_eq!(seen[0], seen[1]);
    // A later statement wins over both, whatever its id.
    let both = x.add(&x.add(&unit, &a).unwrap(), &b).unwrap();
    let later = x.fact(
        3,
        Generation::Granted(e),
        &[a.id().unwrap(), b.id().unwrap()],
        named("Later"),
    );
    let both = x.add(&both, &later).unwrap();
    assert_eq!(
        both.project(&Evidence).unwrap().profiles[&actor(3).profile].name,
        "Later"
    );
    // Removed: the name is gone, and the outcome says why.
    let projection = both.project(&Evidence).unwrap();
    let (generation, predecessor, _) = projection.members[&actor(3).profile];
    let remove = x.fact(
        1,
        Generation::Initial,
        &[later.id().unwrap()],
        Action::Remove {
            target: actor(3).profile,
            expected: Expected {
                generation,
                predecessor,
            },
        },
    );
    let projection = x.add(&both, &remove).unwrap().project(&Evidence).unwrap();
    assert_eq!(projection.active_role(actor(3).profile), None);
    assert!(!projection.profiles.contains_key(&actor(3).profile));
    assert_eq!(
        projection.outcomes[&later.id().unwrap()],
        Outcome::RejectedAtProjection(Refusal::IssuerInactive)
    );
    assert!(
        projection
            .member_views()
            .iter()
            .all(|view| view.profile != actor(3).profile)
    );
}

// -------------------------------------------------- structural rules (B)

/// A unit holding exactly these facts, written raw, with the reference of
/// every Grant's pin among the target's known devices.
fn holding(x: &Fx, facts: &[&SignedFact], peer: u64) -> Result<Governance> {
    let doc = raw(&x.create(peer));
    for f in facts {
        put_fact(&doc, f);
        if let Action::Grant {
            target,
            pin: Some(pin),
            ..
        } = &f.body.action
        {
            for seed in [n_of(*target) as u8, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4] {
                let candidate = reference_with(n_of(*target), seed);
                if candidate.id().unwrap() == *pin {
                    put_ref(&doc, &candidate);
                }
            }
        }
        doc.commit();
    }
    reopen(&doc, &x.g)
}

/// Rule 2. A member pins a key of its own making for the Owner's ProfileId:
/// refused outright, whoever signs it, so nobody can ever sign as the Owner
/// under a second pin.
#[test]
fn a_grant_naming_the_owner_refuses_the_unit_whoever_signs_it() {
    let x = Fx::pinned();
    let (unit, a, e) = team(&x);
    let squat = reference_with(1, 0xA1);
    for (by, generation) in [(3, Generation::Granted(e)), (2, Generation::Granted(a))] {
        let pin_owner = x.fact(
            by,
            generation,
            &[e],
            Action::Grant {
                target: actor(1).profile,
                expected: None,
                role: Role::Viewer,
                pin: Some(squat.id().unwrap()),
            },
        );
        let doc = raw(&unit);
        put_fact(&doc, &pin_owner);
        put_ref(&doc, &squat);
        says(reopen(&doc, &x.g), PinError::OwnerTarget);
        assert!(unit.with_grant(&pin_owner, &squat, &Evidence).is_err());
    }
}

/// Rule 3. A fact naming a generation whose Grant is not in its causal past
/// refuses: an honest member's detached fact, and a squatter's facts
/// backdated before the Grant that gave it its pin.
#[test]
fn a_fact_naming_a_generation_outside_its_causal_past_refuses() {
    let x = Fx::pinned();
    let (unit, _, e) = team(&x);
    let detached = x.fact(3, Generation::Granted(e), &[], named("Detached"));
    let doc = raw(&unit);
    put_fact(&doc, &detached);
    says(reopen(&doc, &x.g), PinError::GenerationNotInPast);
    // A squatter pinned for newcomer 9 by Editor 3's Grant (which the model
    // refuses), then signing as 9 backdated before that Grant.
    let squat = reference_with(9, 0xA2);
    let pin = x.fact(
        3,
        Generation::Granted(e),
        &[e],
        Action::Grant {
            target: actor(9).profile,
            expected: None,
            role: Role::Editor,
            pin: Some(squat.id().unwrap()),
        },
    );
    let backdated = signed_with(
        &x.g,
        9,
        0xA2,
        Generation::Granted(pin.id().unwrap()),
        &[e],
        named("Backdated"),
    );
    let doc = raw(&unit);
    put_fact(&doc, &pin);
    put_ref(&doc, &squat);
    put_fact(&doc, &backdated);
    says(reopen(&doc, &x.g), PinError::GenerationNotInPast);
}

/// Rule 5. A pin source is valid only by the same rules: a Grant signed by a
/// key of the attacker's own making, claiming member 3, is not member 3's
/// pin, so neither it nor anything signed under the pin it names enters.
#[test]
fn a_grant_by_a_device_that_is_not_its_signers_pin_is_no_pin_source() {
    let x = Fx::pinned();
    let (unit, _, e) = team(&x);
    let puppet = reference_with(9, 0xA3);
    let forged = signed_with(
        &x.g,
        3,
        0xA4,
        Generation::Granted(e),
        &[e],
        Action::Grant {
            target: actor(9).profile,
            expected: None,
            role: Role::Editor,
            pin: Some(puppet.id().unwrap()),
        },
    );
    let as_puppet = signed_with(
        &x.g,
        9,
        0xA3,
        Generation::Granted(forged.id().unwrap()),
        &[forged.id().unwrap()],
        named("Puppet"),
    );
    let doc = raw(&unit);
    put_fact(&doc, &forged);
    put_ref(&doc, &reference_with(3, 0xA4));
    put_ref(&doc, &puppet);
    put_fact(&doc, &as_puppet);
    says(reopen(&doc, &x.g), PinError::NotThePin);
}

/// Rule 5, what it leaves: an Editor's Grant verifies (its signer held its
/// generation by structure), the model refuses it, and everything its target
/// signs, with a key of the attacker's own making, verifies and changes
/// nothing: no member, role, pin, name or appearance.
#[test]
fn a_refused_grants_target_signs_facts_that_cost_time_and_change_nothing() {
    let x = Fx::pinned();
    let (unit, a, e) = team(&x);
    let before = unit.project(&Evidence).unwrap();
    let squat = reference_with(9, 0xA0);
    let mint = x.fact(
        3,
        Generation::Granted(e),
        &[e],
        Action::Grant {
            target: actor(9).profile,
            expected: None,
            role: Role::Editor,
            pin: Some(squat.id().unwrap()),
        },
    );
    let m = mint.id().unwrap();
    let generation = Generation::Granted(m);
    let junk = [
        signed_with(&x.g, 9, 0xA0, generation, &[m], grant(10, Role::Viewer)),
        signed_with(
            &x.g,
            9,
            0xA0,
            generation,
            &[m],
            Action::Remove {
                target: actor(3).profile,
                expected: Expected {
                    generation: Generation::Granted(e),
                    predecessor: Some(e),
                },
            },
        ),
        signed_with(
            &x.g,
            9,
            0xA0,
            generation,
            &[m],
            Action::Leave {
                expected: Expected {
                    generation,
                    predecessor: Some(m),
                },
            },
        ),
        signed_with(&x.g, 9, 0xA0, generation, &[m, a], named("Admin")),
        signed_with(
            &x.g,
            9,
            0xA0,
            generation,
            &[m],
            Action::SetAppearance(appearance("Taken")),
        ),
    ];
    let held = unit.facts().unwrap();
    let mut all: Vec<&SignedFact> = held.values().collect();
    all.push(&mint);
    all.extend(junk.iter());
    let after = holding(&x, &all, 9).unwrap().project(&Evidence).unwrap();
    assert_eq!(after.members, before.members);
    assert_eq!(after.pins, before.pins);
    assert_eq!(after.profiles, before.profiles);
    assert_eq!(after.appearance, before.appearance);
    for f in std::iter::once(&mint).chain(junk.iter()) {
        assert_ne!(after.outcomes[&f.id().unwrap()], Outcome::Applied);
    }
}

// ---------------------------------------------------- size bounds (C)

#[test]
fn a_unit_beyond_its_size_bounds_is_invalid_before_any_signature_is_checked() {
    let x = Fx::pinned();
    let unit = x.create(7);
    // More facts than a unit may hold of both kinds: refused on the count of
    // keys, before a value is even read.
    let doc = raw(&unit);
    for i in 0..=MAX_FACTS + MAX_MEMBER_PROFILES {
        doc.get_map("facts")
            .insert(&format!("{i:064x}"), "not read")
            .unwrap();
    }
    assert_eq!(
        reopen(&doc, &x.g).err().unwrap().code(),
        Code::PayloadTooLarge
    );
    // More membership facts than a unit may hold, each signed by nobody:
    // refused on the bound, not on a signature.
    let doc = raw(&unit);
    for i in 0..=MAX_FACTS {
        let mut f = x.fact(
            1,
            Generation::Initial,
            &[],
            Action::SetAppearance(appearance(&format!("Name {i}"))),
        );
        f.signature = vec![0; 64];
        put_fact(&doc, &f);
    }
    assert_eq!(
        reopen(&doc, &x.g).err().unwrap().code(),
        Code::PayloadTooLarge
    );
    // A fact naming more dependencies than a fact may, with a signature
    // nobody made: refused on the bound, not on the signature.
    let deps: Vec<FactId> = (0..=MAX_DEPENDENCIES as u8)
        .map(|i| FactId([i; 32]))
        .collect();
    let mut wide = x.fact(1, Generation::Initial, &deps, named("Wide"));
    wide.signature = vec![0; 64];
    let doc = raw(&unit);
    put_fact(&doc, &wide);
    assert_eq!(
        reopen(&doc, &x.g).err().unwrap().code(),
        Code::PayloadTooLarge
    );
    // More member-profile facts than a unit may hold.
    let doc = raw(&unit);
    for i in 0..=MAX_MEMBER_PROFILES {
        let mut f = x.fact(1, Generation::Initial, &[], named(&format!("Name {i}")));
        f.signature = vec![0; 64];
        put_fact(&doc, &f);
    }
    assert_eq!(
        reopen(&doc, &x.g).err().unwrap().code(),
        Code::PayloadTooLarge
    );
    // A snapshot larger than a unit may be: refused before it is decoded.
    let refused =
        Governance::from_snapshot(&vec![0; MAX_UNIT_BYTES + 1], &receipt(&x.g), &Evidence)
            .err()
            .unwrap();
    assert_eq!(refused.code(), Code::PayloadTooLarge);
    assert_eq!(MAX_FACTS, 2 * FACT_WATERMARK);
    assert_eq!(MAX_MEMBER_PROFILES, 2 * MEMBER_PROFILE_WATERMARK);
}

#[test]
fn the_stores_write_paths_stop_at_half_the_bound_with_history_full() {
    let x = Fx::pinned();
    let doc = raw(&x.create(7));
    // The Owner's own member-profile statements, up to their watermark.
    for i in 0..MEMBER_PROFILE_WATERMARK {
        put_fact(
            &doc,
            &x.fact(1, Generation::Initial, &[], named(&format!("Owner {i}"))),
        );
    }
    let held = reopen(&doc, &x.g).unwrap();
    let full = held
        .with_fact(
            &x.fact(1, Generation::Initial, &[], named("One more")),
            &Evidence,
        )
        .err()
        .unwrap();
    assert_eq!(full.code(), Code::PayloadTooLarge);
    assert!(full.to_string().contains(&HistoryFull.to_string()));
    // A membership fact still fits.
    held.with_fact(
        &x.fact(
            1,
            Generation::Initial,
            &[],
            Action::SetAppearance(appearance("Still")),
        ),
        &Evidence,
    )
    .unwrap();
    // Membership facts up to their watermark, then nothing more.
    for i in 0..FACT_WATERMARK {
        put_fact(
            &doc,
            &x.fact(
                1,
                Generation::Initial,
                &[],
                Action::SetAppearance(appearance(&format!("Name {i}"))),
            ),
        );
    }
    let held = reopen(&doc, &x.g).unwrap();
    let full = held
        .with_fact(
            &x.fact(
                1,
                Generation::Initial,
                &[],
                Action::SetAppearance(appearance("More")),
            ),
            &Evidence,
        )
        .err()
        .unwrap();
    assert!(full.to_string().contains(&HistoryFull.to_string()));
    // The unit itself stays valid and readable.
    held.project(&Evidence).unwrap();
}

// ------------------------------------------------------- measurements

/// One Admin, acting alone, at growing sizes, in the shapes that cost the
/// membership model most that a non-Owner can sign: (1) junk refused at its
/// basis, every fact a chain link; (2) Grants of sockpuppet Viewers the Admin
/// controls (self-claimed references), every one applied and chained, then
/// every puppet's own Leave, which is lawful and so draws a line the model
/// must judge. Prints verify and projection time per size. Run in a release
/// build: `cargo test --release -p koru-store-core --lib projection_cost_of_one_admin
/// -- --ignored --nocapture`. Edit `sizes` below to measure other sizes.
#[test]
#[ignore = "measurement; run in release with --ignored --nocapture"]
fn projection_cost_of_one_admin_acting_alone() {
    // No environment variable: every variable the tree reads must be
    // declared in koru-env, and a measurement knob does not belong there.
    let sizes: Vec<usize> = vec![128, 256, 512, 1024, MAX_FACTS - 4];
    let x = Fx::pinned();
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    for &n in &sizes {
        for shape in ["junk chain", "puppets then leaves"] {
            let mut facts = vec![admin.clone()];
            let mut last = a;
            if shape == "junk chain" {
                for i in 0..n {
                    let f = x.fact(
                        2,
                        Generation::Granted(a),
                        &[last],
                        Action::SetAppearance(appearance(&format!("junk {i}"))),
                    );
                    last = f.id().unwrap();
                    facts.push(f);
                }
            } else {
                let mut puppets = Vec::new();
                for i in 0..n / 2 {
                    let target = 1000 + i as u128;
                    let f = x.fact(
                        2,
                        Generation::Granted(a),
                        &[last],
                        grant(target, Role::Viewer),
                    );
                    last = f.id().unwrap();
                    puppets.push((target, last));
                    facts.push(f);
                }
                for (target, generation) in puppets {
                    let f = x.fact(
                        target,
                        Generation::Granted(generation),
                        &[last],
                        Action::Leave {
                            expected: Expected {
                                generation: Generation::Granted(generation),
                                predecessor: Some(generation),
                            },
                        },
                    );
                    last = f.id().unwrap();
                    facts.push(f);
                }
            }
            let all: Vec<&SignedFact> = facts.iter().collect();
            let unit = holding(&x, &all, 7).unwrap();
            let started = std::time::Instant::now();
            unit.verify(&Evidence).unwrap();
            let verify = started.elapsed();
            let started = std::time::Instant::now();
            let projection = unit.project(&Evidence).unwrap();
            let project = started.elapsed().saturating_sub(verify);
            println!(
                "{shape:<22} facts={:<5} verify={:>9.1}ms projection={:>10.1}ms per fact={:>7.3}ms members={}",
                facts.len(),
                verify.as_secs_f64() * 1e3,
                project.as_secs_f64() * 1e3,
                (verify + project).as_secs_f64() * 1e3 / facts.len() as f64,
                projection.members.len(),
            );
        }
    }
}

// ------------------------------------------- the signer's pre-signing check

/// An authority that vouches for every signature, so a test can show format
/// 3 does not ask it.
struct VouchesForEverything;
impl Authority for VouchesForEverything {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
        Ok(())
    }
    fn check_current(&self, _: WorkspaceId, _: &Actor) -> Result<()> {
        Ok(())
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Ok(())
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        effect()
    }
}

/// The unsigned form of `f`, as a signer holds it before signing.
fn unsigned(f: &SignedFact) -> FactBody {
    f.body.clone()
}

#[test]
fn unsigned_trial_does_not_publish_a_fact_in_any_supported_format() {
    for x in Fx::every() {
        let unit = x.create(7);
        // Loro can choose another snapshot encoding without changing its
        // history. Check the semantic position and every authority map.
        let state = |unit: &Governance| {
            (
                unit.version(),
                unit.frontiers(),
                unit.facts().unwrap(),
                unit.references().unwrap(),
                unit.genesis().unwrap(),
            )
        };
        let before = state(&unit);
        let fact = x.fact(
            1,
            Generation::Initial,
            &[],
            Action::SetAppearance(Appearance {
                name: "Trial".into(),
                icon: None,
                color: None,
            }),
        );
        unit.would_apply(&fact.body, None, &Evidence).unwrap();
        assert_eq!(state(&unit), before);
        assert!(!unit.facts().unwrap().contains_key(&fact.id().unwrap()));
        let mut placeholder = fact.clone();
        placeholder.signature = vec![0; 64];
        assert!(unit.with_fact(&placeholder, &Evidence).is_err());
        assert_eq!(state(&unit), before);
        unit.verify(&Evidence).unwrap();
    }
}

#[test]
fn unsigned_trial_id_is_the_real_signed_facts_id_for_projection_ordering() {
    for x in Fx::every() {
        let unit = x.create(7);
        let fact = x.fact(
            1,
            Generation::Initial,
            &[],
            Action::SetAppearance(Appearance {
                name: "Candidate".into(),
                icon: None,
                color: None,
            }),
        );
        let placeholder = SignedFact {
            body: fact.body.clone(),
            signature: vec![0; 64],
        };
        assert_eq!(placeholder.id().unwrap(), fact.id().unwrap());
        unit.would_apply(&placeholder.body, None, &Evidence)
            .unwrap();
        let committed = unit.with_fact(&fact, &Evidence).unwrap();
        let projection = committed.project(&Evidence).unwrap();
        assert_eq!(
            projection.outcomes.get(&placeholder.id().unwrap()),
            Some(&Outcome::Applied)
        );
        assert_eq!(projection.appearance.name, "Candidate");
    }
}

#[test]
fn unsigned_trial_never_replaces_a_held_fact_by_its_unsigned_twin() {
    for x in Fx::every() {
        let unit = x.create(7);
        let fact = x.fact(
            1,
            Generation::Initial,
            &[],
            Action::SetAppearance(Appearance {
                name: "Held".into(),
                icon: None,
                color: None,
            }),
        );
        let unit = unit.with_fact(&fact, &Evidence).unwrap();
        let before = (unit.version(), unit.frontiers(), unit.facts().unwrap());
        assert_eq!(
            unit.would_apply(&fact.body, None, &Evidence)
                .unwrap_err()
                .code(),
            Code::IdempotencyConflict
        );
        assert_eq!(
            (unit.version(), unit.frontiers(), unit.facts().unwrap()),
            before
        );
        assert_eq!(unit.facts().unwrap().get(&fact.id().unwrap()), Some(&fact));
        unit.verify(&Evidence).unwrap();
    }
}

#[test]
fn unsigned_trial_cannot_make_a_forged_preexisting_fact_loadable() {
    for x in Fx::every() {
        let unit = x.create(7);
        let fact = x.fact(
            1,
            Generation::Initial,
            &[],
            Action::SetAppearance(Appearance {
                name: "Forged".into(),
                icon: None,
                color: None,
            }),
        );
        unit.would_apply(&fact.body, None, &Evidence).unwrap();
        let doc = raw(&unit);
        let placeholder = SignedFact {
            body: fact.body,
            signature: vec![0; 64],
        };
        put_fact(&doc, &placeholder);
        doc.commit();
        assert!(
            Governance::from_snapshot(
                &doc.export(ExportMode::Snapshot).unwrap(),
                &receipt(&x.g),
                &Evidence
            )
            .is_err()
        );
        assert!(unit.facts().unwrap().is_empty());
    }
}

/// The signer's question (`Governance::would_apply`) answers what the apply
/// path would, without the signature: a pinned Grant and a fact the model
/// applies pass; a Viewer's Grant, a Grant naming the Owner, a Grant without
/// its reference, a fact naming a dependency the unit lacks, a fact naming a
/// generation outside its past, a fact under another binding than its pin,
/// and a fact the unit already holds refuse. The unit is never changed. And
/// the same candidate with a placeholder signature is refused by the apply
/// path itself even through an authority that vouches for everything, which
/// is why the signer cannot ask with a placeholder: format 3 checks
/// signatures from the unit alone.
#[test]
fn would_apply_answers_the_apply_path_without_the_signature() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let before = unit.snapshot().unwrap();

    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    unit.would_apply(&unsigned(&admin), Some(&reference(2)), &Evidence)
        .expect("the Owner's pinned Grant would apply");
    assert!(
        unit.would_apply(&unsigned(&admin), None, &Evidence)
            .is_err(),
        "a pinned Grant without its reference"
    );
    let mut placeholder = admin.clone();
    placeholder.signature = vec![0; 64];
    assert!(
        unit.with_grant(&placeholder, &reference(2), &VouchesForEverything)
            .is_err(),
        "the apply path accepted a placeholder signature"
    );
    assert_eq!(unit.snapshot().unwrap(), before, "the check wrote");

    // Owner, Admin 2, Viewer 3.
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let viewer = x.fact(2, Generation::Granted(a), &[a], grant(3, Role::Viewer));
    let v = viewer.id().unwrap();
    let unit = x.add(&unit, &viewer).unwrap();
    let rename = x.fact(1, Generation::Initial, &[v], named("Owner"));
    unit.would_apply(&unsigned(&rename), None, &Evidence)
        .expect("the Owner's own name would apply");
    for (what, body, with) in [
        (
            "a Viewer's Grant",
            unsigned(&x.fact(3, Generation::Granted(v), &[v], grant(4, Role::Editor))),
            Some(reference(4)),
        ),
        (
            "a Grant naming the Owner",
            unsigned(&x.fact(2, Generation::Granted(a), &[v], grant(1, Role::Owner))),
            Some(reference(1)),
        ),
        (
            "a dependency the unit lacks",
            unsigned(&x.fact(1, Generation::Initial, &[FactId([9; 32])], named("Owner"))),
            None,
        ),
        (
            "a generation outside its past",
            unsigned(&x.fact(3, Generation::Granted(v), &[], named("Viewer"))),
            None,
        ),
        (
            "another binding than the pin",
            {
                let mut body = unsigned(&rename);
                body.actor = pinned_with(1, 99);
                body
            },
            None,
        ),
        ("a fact already held", unsigned(&viewer), None),
    ] {
        assert!(
            unit.would_apply(&body, with.as_ref(), &Evidence).is_err(),
            "{what} would apply"
        );
    }
}

/// At the Store's write watermark the signer's question refuses, as the
/// apply path does: a fact is never signed that the Store would not write.
#[test]
fn would_apply_refuses_at_the_write_watermark() {
    let x = Fx::pinned();
    let unit = x.create(7);
    let viewer = x.fact(1, Generation::Initial, &[], grant(4, Role::Viewer));
    let v = viewer.id().unwrap();
    let unit = x.add(&unit, &viewer).unwrap();
    let doc = raw(&unit);
    let mut last = v;
    for i in 0..FACT_WATERMARK - 1 {
        let f = x.fact(
            4,
            Generation::Granted(v),
            &[last],
            Action::SetAppearance(appearance(&format!("junk {i}"))),
        );
        last = f.id().unwrap();
        put_fact(&doc, &f);
    }
    doc.commit();
    let held = reopen(&doc, &x.g).unwrap();
    let rename = x.fact(1, Generation::Initial, &[last], named("Owner"));
    // A member-profile fact is counted against its own watermark: it fits.
    held.would_apply(&unsigned(&rename), None, &Evidence)
        .expect("a name fits under its own watermark");
    let remove = x.fact(
        1,
        Generation::Initial,
        &[last],
        Action::Remove {
            target: actor(4).profile,
            expected: Expected {
                generation: Generation::Granted(v),
                predecessor: Some(v),
            },
        },
    );
    let refused = held
        .would_apply(&unsigned(&remove), None, &Evidence)
        .expect_err("a membership fact past the watermark would apply");
    assert!(refused.to_string().contains(&HistoryFull.to_string()));
}
