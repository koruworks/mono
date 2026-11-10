# Workspace sponsorship lifecycle vectors, v1

These public fixtures exercise the additive domain contract in
`koru-account-core::workspace_lifecycle::sponsorship`. They do not describe a
deployed endpoint or database format. Existing Cloud lifecycle V1 types are
unchanged. `cargo test -p koru-account-core workspace_lifecycle::sponsorship`
loads the fixture at compile time; tests use memory only.

Cases use a fixed workspace/incarnation, sponsor revision 1, entitlement revision
1 and cutoff 1000 milliseconds unless specified. Recovery/reconciling cases
start with the original fixed window `[1000, 2592001000)`. `next_revision`
defaults to 2 for observe/accept/retire and to 1 for reads/reconciliation (whose
receipt names stored revision 1). `next_cutoff`/`next_revision` are current fenced
billing facts, which may be newer than the stored sponsorship projection.
`availability` asserts a lifecycle ceiling, not member or resource
permission. Transition cases assert phase or typed refusal; `deadline` asserts
the exact cutoff/deadline. Unknown case fields and versions refuse in the runner.
`accept_request_digest` pins the independent SHA-256 encoding of the fixed
fixture's Accept request (workspace 1, genesis `[6;32]`, incarnation 7, operation
8, authority 30/access 20/sponsor 1, Profile 3/device `[4;16]`/binding `[5;32]`,
account `00000000-0000-4000-8000-000000000002`). Numeric UUIDs use big-endian u128.

An authoritative billing correction can shorten a recovery window. Renewal,
retries and delayed observation cannot extend it. Renewal after access expiry
but before committed retirement may reconcile the same incarnation; retirement
is terminal. Eligible renewal/transfer prevents cleanup even while reconciliation
is pending; it does not reopen the expired recovery-read window. If entitlement
lapses again before reconciliation, that original window still applies. Initial
reconciliation expiry also starts a bounded window from its authoritative cutoff.
These timing interpretations are execution recommendations available
for maintainer override before hosted integration.

The companion module tests cover request replay, commit abort/current-fence
change, target/selected-actor substitution, receipt mismatch, owner/account
separation and both orders of the cleanup/renewal race. Current billing is
explicit in cleanup, reconciliation and read inputs: an upstream renewal cannot
be lost to cleanup lag, and a revoked fact cannot be bypassed with an old receipt.
The memory port
implements only trusted internal-service commands; it does not pretend to
verify P03a binding proofs or P02b current Owner policy.

Hosted acceptance must run these cases through the real lifecycle transaction,
billing fact adapter and issuance/worker/blob consumers. Accountless membership,
conversation account policy, direct/delegated provenance and restricted AI
resource conformance remain the wider P25/P26 work, including P14/P15 contracts.
