# koru-loro-unit

The Loro machinery every independently stored Loro document shares, whatever
it holds. Store's content, manifest, backup and live-edit paths and its
Profile and root-catalog units use it directly; `koru-governance-codec` builds
the governance unit on it. Bytes, limits, accepted inputs and refusals are
those Store had before this moved out of Store.

## What it owns

- `gate`: the snapshot gate every received Loro document passes — resource
  limits on peers, changes, operations, decoded size, nesting and tree depth;
  header frontiers and clocks checked against the changes; a rebuild from the
  changes so only Loro's own export is kept; the update path for a
  collaborator's live edits with its change bounds and budget; Loro panics
  contained on a thread of its own, with poisoned documents leaked rather than
  dropped. Its refusals are `GateError`; each caller maps them to its own
  codes.
- `unit_doc`: the validated staging mechanism every independently addressed
  Loro unit uses — fresh lineage, load (no missing ancestors), the
  compatibility gate (`UnitAddress::Compatibility: Writability`, so each
  caller keeps its own format answer) and the staged import that never touches
  the held unit.
- `position`: the semantic entries of a version vector and the position that
  names one exact cut. Whether given entries are canonical is the signed
  format's rule (`koru_auth_core::governance::check_semantic_version`), which
  its callers apply.

What a valid document of a given kind holds is not this crate's question: it
is Store's auditors' and, for the governance unit, `koru-governance-codec`'s.

## Dependencies

`loro` and `blake3`. No Store, auth, governance, SQLite, async runtime or host
crate: reading a snapshot safely never needs the auth side. The
`test-vectors` feature exposes the gate's hostile snapshot vectors
(`gate::crafted`) to other crates' tests.
