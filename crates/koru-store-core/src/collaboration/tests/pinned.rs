// SPDX-License-Identifier: MPL-2.0

//! Governance format 3: pins, the reference map, member profiles and the caps,
//! at the unit. The Store paths over real SQLite are in koru-store-sqlite.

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
            name: "".into(),
            color: None,
        },
        MemberProfile {
            name: " Ada".into(),
            color: None,
        },
        MemberProfile {
            name: "x".repeat(201),
            color: None,
        },
        MemberProfile {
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
        name: "é".repeat(200),
        color: Some("x".repeat(4096)),
    };
    assert!(edge.validate().is_ok());
    // A member's name never reaches a log.
    let secret = Action::SetMemberProfile(MemberProfile {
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
        let projection = holding(&x, &arrival, peer).project(&Evidence).unwrap();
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

// --------------------------------------------------------------- the caps

/// Small caps, so a test reaches them with a handful of facts. The same code
/// runs at [`Caps::DEFAULT`] in the Store.
const SMALL: Caps = Caps {
    owner_membership: 4,
    member_membership: 2,
    membership_pool: 3,
    owner_profile: 2,
    member_profile: 2,
    profile_pool: 3,
};

/// A unit holding exactly these facts, written raw (the caps are a
/// projection rule, not a history rule).
fn holding(x: &Fx, facts: &[&SignedFact], peer: u64) -> Governance {
    let doc = raw(&x.create(peer));
    for f in facts {
        put_fact(&doc, f);
        if let Action::Grant {
            target,
            pin: Some(pin),
            ..
        } = &f.body.action
        {
            let reference = if *pin == pinned(n_of(*target)).binding {
                reference(n_of(*target))
            } else {
                panic!("fixture pins origins only")
            };
            put_ref(&doc, &reference);
        }
        doc.commit();
    }
    reopen(&doc, &x.g).unwrap()
}

#[test]
fn a_fact_over_a_cap_changes_nothing_and_every_order_agrees_which_it_is() {
    let x = Fx::pinned();
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    // The Admin admits members 10, 11, 12: its own cap is 2.
    let by_admin: Vec<SignedFact> = (10..13)
        .map(|n| x.fact(2, Generation::Granted(a), &[a], grant(n, Role::Viewer)))
        .collect();
    let mut all = vec![&admin];
    all.extend(by_admin.iter());
    let unit = holding(&x, &all, 7);
    let projection = unit.project_with(&Evidence, SMALL).unwrap();
    let over: Vec<_> = projection
        .outcomes
        .iter()
        .filter(|(_, outcome)| **outcome == Outcome::OverCap)
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(over.len(), 1);
    // Concurrent facts are taken smallest id first.
    let mut admitted: Vec<_> = by_admin.iter().map(|f| f.id().unwrap()).collect();
    admitted.sort();
    assert_eq!(over, vec![admitted[2]]);
    // Exactly the projection without that fact.
    let without: Vec<&SignedFact> = all
        .iter()
        .copied()
        .filter(|f| f.id().unwrap() != over[0])
        .collect();
    let reference_projection = holding(&x, &without, 8)
        .project_with(&Evidence, SMALL)
        .unwrap();
    assert_eq!(projection.members, reference_projection.members);
    assert_eq!(projection.pins, reference_projection.pins);
    let mut outcomes = projection.outcomes.clone();
    outcomes.remove(&over[0]);
    assert_eq!(outcomes, reference_projection.outcomes);
    // Every arrival order accepts the same facts.
    let mut reversed = all.clone();
    reversed.reverse();
    let other = holding(&x, &reversed, 9)
        .project_with(&Evidence, SMALL)
        .unwrap();
    assert_eq!(other.outcomes, projection.outcomes);
    assert_eq!(other.members, projection.members);
    // Appended last, it is the one over the cap: the Store's write paths
    // commit only an applied fact, so they refuse it.
    let late = all.iter().find(|f| f.id().unwrap() == over[0]).unwrap();
    let candidate = x.add(&holding(&x, &without, 10), late).unwrap();
    assert_eq!(
        candidate.project_with(&Evidence, SMALL).unwrap().outcomes[&over[0]],
        Outcome::OverCap
    );
}

#[test]
fn a_hostile_member_filling_the_pool_cannot_lock_the_owner_out() {
    let x = Fx::pinned();
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let other = x.fact(1, Generation::Initial, &[a], grant(3, Role::Admin));
    let o = other.id().unwrap();
    // Admins 2 and 3 fill the non-Owner pool with junk renames (refused at
    // their basis, but counted), each with no dependencies so they sort
    // early.
    let mut junk: Vec<SignedFact> = Vec::new();
    for (n, generation, count) in [(2, a, 2), (3, o, 1)] {
        for i in 0..count {
            junk.push(x.fact(
                n,
                Generation::Granted(generation),
                &[generation],
                Action::SetAppearance(appearance(&format!("junk {n} {i}"))),
            ));
        }
    }
    // An honest act by Admin 3, within its own allowance but after the pool
    // is full, is over the cap ...
    let seen: Vec<FactId> = junk.iter().map(|f| f.id().unwrap()).collect();
    let honest = x.fact(3, Generation::Granted(o), &seen, grant(20, Role::Viewer));
    // ... but the Owner, having seen all of it, still removes Admin 2.
    let mut heads: Vec<FactId> = junk.iter().map(|f| f.id().unwrap()).collect();
    heads.push(honest.id().unwrap());
    let remove = x.fact(
        1,
        Generation::Initial,
        &heads,
        Action::Remove {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Granted(a),
                predecessor: Some(a),
            },
        },
    );
    let mut all = vec![&admin, &other];
    all.extend(junk.iter());
    all.push(&honest);
    all.push(&remove);
    let projection = holding(&x, &all, 7).project_with(&Evidence, SMALL).unwrap();
    assert_eq!(projection.outcomes[&honest.id().unwrap()], Outcome::OverCap);
    assert_eq!(projection.outcomes[&remove.id().unwrap()], Outcome::Applied);
    assert_eq!(projection.active_role(actor(2).profile), None);
}

#[test]
fn member_profiles_have_their_own_bound() {
    let x = Fx::pinned();
    let (unit, a, e) = team(&x);
    // Member 3 states three names: only the first two (in the canonical
    // order) count, and membership facts are untouched by them.
    let mut last = e;
    let mut stated = Vec::new();
    for name in ["One", "Two", "Three"] {
        let f = x.fact(3, Generation::Granted(e), &[last], named(name));
        last = f.id().unwrap();
        stated.push(f);
    }
    let mut held = unit;
    for f in &stated {
        held = x.add(&held, f).unwrap();
    }
    let admin_act = x.fact(2, Generation::Granted(a), &[last], grant(21, Role::Viewer));
    held = x.add(&held, &admin_act).unwrap();
    let projection = held.project_with(&Evidence, SMALL).unwrap();
    assert_eq!(
        projection.outcomes[&stated[2].id().unwrap()],
        Outcome::OverCap
    );
    assert_eq!(projection.profiles[&actor(3).profile].name, "Two");
    assert_eq!(
        projection.outcomes[&admin_act.id().unwrap()],
        Outcome::Applied
    );
}

/// Four Admins by the Owner, then `per_admin` facts by each, every fact
/// depending on the one before (the costliest shape: every basis is every
/// earlier fact). Admin facts admit Viewers; the Owner then changes those
/// Viewers' roles back and forth, each change a reduction or a promotion the
/// model must judge against every line.
fn chained(x: &Fx, per_admin: usize, owner_changes: usize) -> Vec<SignedFact> {
    let mut facts: Vec<SignedFact> = Vec::new();
    let mut last: Vec<FactId> = vec![];
    let mut admins = Vec::new();
    for n in 2..6 {
        let f = x.fact(1, Generation::Initial, &last, grant(n, Role::Admin));
        last = vec![f.id().unwrap()];
        admins.push((n, f.id().unwrap()));
        facts.push(f);
    }
    let mut viewers: Vec<(u128, FactId, FactId, Role)> = Vec::new();
    let mut next = 100;
    for _ in 0..per_admin {
        for (n, generation) in &admins {
            let f = x.fact(
                *n,
                Generation::Granted(*generation),
                &last,
                grant(next, Role::Viewer),
            );
            let id = f.id().unwrap();
            last = vec![id];
            viewers.push((next, id, id, Role::Viewer));
            next += 1;
            facts.push(f);
        }
    }
    for i in 0..owner_changes {
        let slot = i % viewers.len();
        let (n, generation, predecessor, role) = viewers[slot];
        let role_next = if role == Role::Viewer {
            Role::Editor
        } else {
            Role::Viewer
        };
        let f = x.fact(
            1,
            Generation::Initial,
            &last,
            Action::SetRole {
                target: actor(n).profile,
                expected: Expected {
                    generation: Generation::Granted(generation),
                    predecessor: Some(predecessor),
                },
                role: role_next,
            },
        );
        let id = f.id().unwrap();
        last = vec![id];
        viewers[slot] = (n, generation, id, role_next);
        facts.push(f);
    }
    facts
}

#[test]
fn at_the_real_caps_hostile_admins_fill_the_pool_and_the_owner_still_removes_one() {
    let x = Fx::pinned();
    let caps = Caps::DEFAULT;
    let mut facts: Vec<SignedFact> = Vec::new();
    let mut admins = Vec::new();
    for n in 2..2 + (caps.membership_pool / caps.member_membership) as u128 {
        let f = x.fact(1, Generation::Initial, &[], grant(n, Role::Admin));
        admins.push((n, f.id().unwrap()));
        facts.push(f);
    }
    // Each Admin spends its whole allowance on junk refused at its basis.
    let mut junk = Vec::new();
    for (n, generation) in &admins {
        for i in 0..caps.member_membership {
            let f = x.fact(
                *n,
                Generation::Granted(*generation),
                &[*generation],
                Action::SetAppearance(appearance(&format!("junk {n} {i}"))),
            );
            junk.push(f.id().unwrap());
            facts.push(f);
        }
    }
    // The first Admin's honest act after it, and the Owner's removal of the
    // first Admin having seen everything.
    let (first, generation) = admins[0];
    let honest = x.fact(
        first,
        Generation::Granted(generation),
        &junk,
        grant(90, Role::Viewer),
    );
    let remove = x.fact(
        1,
        Generation::Initial,
        &[honest.id().unwrap()],
        Action::Remove {
            target: actor(first).profile,
            expected: Expected {
                generation: Generation::Granted(generation),
                predecessor: Some(generation),
            },
        },
    );
    let (h, r) = (honest.id().unwrap(), remove.id().unwrap());
    facts.push(honest);
    facts.push(remove);
    let all: Vec<&SignedFact> = facts.iter().collect();
    let projection = holding(&x, &all, 7).project(&Evidence).unwrap();
    assert_eq!(projection.outcomes[&h], Outcome::OverCap);
    assert_eq!(projection.outcomes[&r], Outcome::Applied);
    assert_eq!(projection.active_role(actor(first).profile), None);
    assert_eq!(
        projection
            .outcomes
            .values()
            .filter(|outcome| **outcome != Outcome::OverCap)
            .count(),
        admins.len() + caps.membership_pool + 1
    );
}

/// The projection's cost at the caps, on this machine. Run in a release
/// build: `cargo test --release -p koru-store-core --lib projection_cost_at
/// -- --ignored --nocapture`.
#[test]
#[ignore = "measurement; run in release with --ignored --nocapture"]
fn projection_cost_at_the_caps() {
    let x = Fx::pinned();
    let caps = Caps::DEFAULT;
    let per_admin = caps.member_membership;
    let owner_changes = caps.owner_membership - 4;
    let facts = chained(&x, per_admin, owner_changes);
    let all: Vec<&SignedFact> = facts.iter().collect();
    let report = |label: &str, facts: &[&SignedFact]| {
        let unit = holding(&x, facts, 7);
        let mut verify = Vec::new();
        let mut project = Vec::new();
        for _ in 0..5 {
            let started = std::time::Instant::now();
            unit.verify(&Evidence).unwrap();
            verify.push(started.elapsed());
            let started = std::time::Instant::now();
            let projection = unit.project(&Evidence).unwrap();
            project.push(started.elapsed() - verify[verify.len() - 1]);
            assert_eq!(projection.owner(), actor(1).profile);
        }
        verify.sort();
        project.sort();
        println!(
            "{label:<52} facts={:<5} verify median={:>8.1}ms projection (incl. caps, model) median={:>8.1}ms max={:>8.1}ms",
            facts.len(),
            verify[2].as_secs_f64() * 1e3,
            project[2].as_secs_f64() * 1e3,
            project[4].as_secs_f64() * 1e3,
        );
    };
    report("128 accepted membership facts, one causal chain", &all);
    // Plus junk over the caps: 512 facts by the four Admins, each depending
    // on the chain's head, so each is over its Admin's allowance.
    let head = facts.last().unwrap().id().unwrap();
    let mut over = Vec::new();
    for i in 0..512 {
        let n = 2 + (i % 4) as u128;
        let generation = facts[(n - 2) as usize].id().unwrap();
        over.push(x.fact(
            n,
            Generation::Granted(generation),
            &[head],
            Action::SetAppearance(appearance(&format!("over {i}"))),
        ));
    }
    let mut with_over = all.clone();
    with_over.extend(over.iter());
    report("... plus 512 facts over the caps", &with_over);
    // Member profiles at their pool bound.
    let mut stated = Vec::new();
    for i in 0..caps.profile_pool {
        let n = 2 + (i % 4) as u128;
        let generation = facts[(n - 2) as usize].id().unwrap();
        stated.push(x.fact(
            n,
            Generation::Granted(generation),
            &[head],
            named(&format!("Name {i}")),
        ));
    }
    let mut with_profiles = all.clone();
    with_profiles.extend(stated.iter());
    report("... plus 256 member-profile facts", &with_profiles);
}
