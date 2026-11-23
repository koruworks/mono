# koru-auth-core

The neutral core of Koru's identity and access: values and pure evaluation
that Store, device adapters and (later) the auth worker share. Every type here
has one nominal definition; Store's existing public paths re-export the same
types, so callers did not change. Bytes, domains, serde forms, schema names
and descriptions are those Store had.

## What it holds

- `ids`: `ProfileId`, `WorkspaceId`, `DocumentId`, `AdmissionInvitationId`,
  `AdmissionTransferId` (permissive UUID readers, prefixed Debug) and
  `BindingEvidenceId`.
- `binding`, `vouch`: the own-Profile binding reference, device-vouch and
  withdrawal codecs.
- `origin`: the zero-edge origin check, "this device is the Profile's
  origin". One implementation: `koru-device`'s own-Profile resolver checks it
  against the origin its host trusts, and governance pins check it against
  the origin the pinned reference names itself. This was the device → Store
  cycle; Store no longer carries a copy.
- `admission`: the `Digest` and `Mode` a signed invitation policy names.
- `name`: the one name rule (trimmed, 1 to 200 characters) that workspace and
  member names in signed facts obey; Store's `validate_name` is this rule.
- `governance`: the signed genesis and facts (formats 1, 2 and 3, including
  the optional signed member `icon`, omitted when absent), their canonical
  bytes and full blake3 ids, the canonical semantic manifest version a sealed
  genesis signs, and the role rules, each a view of the
  `koru-collab-governance` reducer rather than a second policy.
  - `pins`: which references can be a pin (a zero-edge origin only; linked and
    account-vouched references are refused, not dropped) and the strict
    Ed25519 check under a generation's pin.
  - `history`: the size bounds, the canonical causal order and format 3's
    verification of a whole history from its genesis, facts and reference map.
  - `projection`: the projection through the reducer, interning full ids into
    its temporary symbols and back.
  - `members`: planning a role change, removal, Leave, member profile or
    appearance as the one body to sign, or the refusal a person reads.

Errors are this crate's own (`GovernanceError`, `PinError`, `NameError`,
`OriginError`, the codec errors). Store maps them to the codes and details its
callers saw before (`InvalidRequest`, `PayloadTooLarge`, `Forbidden`,
`VersionUnavailable`).

## What is elsewhere, and why

- The governance unit's Loro encoding, its complete-history audit and the
  governance cut check are in `koru-governance-codec`, the permanent guarded
  snapshot codec: they are Loro, which this crate does not depend on. The
  codec calls this crate's `history::verify_pinned_history` for every
  signature and pin; the dependency runs codec → core, never back.
- The generic Loro machinery under it — the hostile-input snapshot gate, the
  unit staging mechanism and the semantic position — is in `koru-loro-unit`,
  which depends on no auth or Store crate. The canonical rule for a semantic
  version's entries stays here (`check_semantic_version`), because a sealed
  genesis signs them.

Store still holds, deliberately:

- `Governance`, a wrapper over the codec's unit with the write paths, the
  staged/foreign/rejoin acceptance rules and the Store errors.
- The host `Authority` port and formats 1 and 2's host-verified history: the
  port answers with Store's activation evidence (`creation::Seal`) and errors.
- Activation and resources: `ActivationEvidence`, `ActivationReceipt`,
  `ActivationCommit` (`UpdateBatch`), `ResourceDescriptor`, `descriptors_for`
  and the shared manifest format.
- `SemanticVersion`'s Loro conversions and `manifest_head` (a Loro version
  vector); only the canonical byte rule lives here.
- The apply-path trial (`Governance::would_apply`) that a planned body is put
  to before signing, `ended_membership` (Store's `MembershipEnded`), and the
  write-path refusals `HistoryFull`, `names_full` and the unit size bound map
  to.

These values describe claims; evaluating them grants nothing by itself.
Device adapters still verify device chains and account statements against
their trust views and service keys.

This crate has no Store, Loro, database, transport, async runtime or host
dependency. It does not open an auth database or change a persisted format.
The optional `schema` feature describes the schema-bearing values for wire
schema generation.
