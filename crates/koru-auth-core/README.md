# koru-auth-core

Neutral identity values and canonical binding evidence codecs shared by Store
and device adapters. `ProfileId` and `BindingEvidenceId` have one nominal
definition here; Store's existing public paths re-export those same types.
The binding, device-vouch and withdrawal codecs preserve their existing bytes,
domains, validation errors and serde forms. The optional `schema` feature
describes those same values for wire schema generation.

This is the first auth extraction slice. These values describe claims;
decoding them grants no authority. Device adapters still verify signatures,
and Store still audits complete Profile Loro history and maps unavailable
evidence to Store errors. Governance evaluation, admission types and the
guarded permanent Loro codec have not moved yet; the remaining device/Store
dependency is deliberate until those boundaries are extracted.

This crate has no Store, Loro, database, transport or host dependency. It does
not open an auth database or change a persisted format.
