# koru-governance-codec

The permanent guarded Loro snapshot codec for a shared workspace's governance
unit, in both directions. Store re-exports and wraps this implementation; the
auth service will use it directly. Bytes, positions, accepted inputs and
refusals are those Store had before the codec moved here.

## What it owns

- `governance`: the governance unit's Loro encoding (`meta`, `facts`,
  `references`), its complete source-history audit (immutable roots, hidden
  overwrites, deletions, shallow documents, size bounds, each fact's scope and
  format), the write primitives Store's write paths build candidates with, and
  the read paths for received bytes (`open_received`: the gate's rebuild, then
  the unit) and own bytes (`open_own`).
- `position`: the check that a governance unit is the exact cut a bootstrap
  entry names — a format 3 unit at that semantic position.

The generic machinery under it — the hostile snapshot gate, the unit staging
mechanism and the semantic position — is `koru-loro-unit`'s, which Store's
content paths use without this crate.

## Decoding grants no authority

A unit that decodes has the governance unit's shape, nothing more. Signatures,
pins and causal history are verified by `koru-auth-core`
(`governance::history::verify_pinned_history`), which this crate calls rather
than copies; formats 1 and 2 carry no references and are verified by the host
that retains their keys. Whether a verified fact may act now is the membership
model's and the host's question.

## What stays in Store

Store's `Governance` wraps `GovernanceUnit` with what needs Store: the host
`Authority` port (formats 1 and 2, `check_current`), activation receipts, the
write-path watermarks and reserve, the apply-path trial, foreign live
acceptance and rejoin merging. Store also keeps its bootstrap index (`Entry`,
`ResourceDescriptor`) and maps every error here to the code and detail its
callers saw before (`CodecError`, `PositionError`).

## Dependencies

`koru-auth-core`, `koru-loro-unit`, `loro` and `serde_json`. No Store, SQLite,
async runtime, device, gateway or Chat crate.
