# Collaboration governance finite model

This dependency-free crate is the executable model of workspace membership
governance: the collaboration Technical plan §5.2 as amended by amendment 2
part 1 (`docs/features/collaboration/notes/amendment-2.md`: one Owner, Admins)
and by the integrator's decisions recorded as Q41 (Owner precedence,
three-step transfer, the dispute's scope, what "seen by the Owner" means,
which invitations an Admin may cancel). It projects verified immutable facts.
It does not activate collaboration, grant real access or change stored data.
The Store adapts its signed facts to this model
(`koru-store-core/src/collaboration/projection.rs`) and asks it every
authorization question.

## Threat model and boundary

Every member keeps their signing key forever. A removed, demoted or
former-Owner member can sign any fact, omit dependencies to look older or
concurrent, grind the fact ID, and deliver in any order. Nobody can forge
another member's signature. Nothing outside the model serializes anything.

- A fact's signature, Profile/device binding, workspace/domain, canonical shape
  and content-bound identity are already verified. `Profile(u64)`,
  `FactId(u64)` and `Invitation(u64)` are finite-model symbols, **not
  production identifiers or a wire format**.
- The trusted initial cut has distinct Profiles and **exactly one Owner**;
  `Model::new` refuses anything else.
- Facts and their dependency sets never change. Identical duplicate delivery is
  idempotent; conflicting contents under one ID refuse the input. Numeric ID
  order stands for an agreed stable content-ID order, never arrival time.
- The model is at Profile level: revoking one of the Owner's own devices, and
  accepting governance from other devices at all, are outside it.

## The rules

Roles, in order: **Viewer < Editor < Admin < Owner**. Every authorization
decision goes through the public capability functions; nothing compares roles
inline.

| Function | Rule |
| --- | --- |
| `can_offer_role(issuer, offered)` | Owner: Viewer, Editor, Admin. Admin: Viewer, Editor. Nobody: Owner. Governs Grant, the new role of a role change, and the role an invitation offers. |
| `can_manage_member(issuer, target)` | The same table for the role the target holds: nobody touches the Owner; an Admin does not touch an Admin. |
| `can_manage_invitations(role)` | Owner and Admin: Issue and Cancel. |
| `can_cancel_invitation(canceller, offered)` | R6 (Q41): a Cancel applies only against the Issues it has seen, and only if the canceller may itself offer every role they offer. The Owner cancels any. |
| `can_set_appearance`, `can_transfer_ownership` | Owner. |
| `can_leave(role)` | Everyone but the Owner. |
| `can_write_content(role)` | Editor, Admin, Owner (used by the Store). |
| `needs_owner_authority`, `dispute_suspends` | What only the Owner may do; what an open dispute suspends (Q41, R4: by default exactly that). |

**Exactly one Owner, or a dispute naming its claimants.** Nobody is granted
or promoted to Owner; the Owner cannot be demoted, removed or Leave.
Ownership moves only by a Confirm.

**Membership facts.** Removal closes but retains a generation. Regrant must
observe and name the closed generation and its removal predecessor; it creates
a generation named by the granting fact. Role changes preserve generation but
replace predecessor. Expected predecessor is the most recent applied
membership fact for that target, checked at the fact's causal basis and when
replayed; a member's own Leave names only its generation, so a concurrent role
change never keeps it in.

### A fact that does not apply has no effect (R2)

Every line, tenure, claim and ordering below is derived only from facts that
apply. The removal line is not a static list of voided facts: it is what
replay order does. Replay picks the highest-priority pending fact and first
replays its own pending past, highest priority first, so a high-priority fact
lands as early as its past allows:

1. a fact refused at its own causal basis comes last and draws nothing
   forward;
2. **live Owner authority** — a fact by the Owner of a tenure of the settled
   chain, at that tenure, that the tenure's ending Confirm saw, or any such
   fact of the current tenure — later tenures before earlier ones, a Confirm
   first within its tenure;
3. facts by a member holding management authority at its basis;
4. everything else; within a class, reductions first, then stable fact ID.

Each replayed fact must pass the same checks against the replayed state as at
its causal basis (Yield is basis-only).

### The removal line

When the Owner removes or demotes a member, that member's facts concurrent
with the removal are replayed after it and judged with the role the member
then holds, so a fact issued under the lost authority never applies, whatever
its ID or arrival order. Facts in the removal's causal closure apply. A later
re-promotion, or a later Confirm making the member Owner again, is ordered
after the member's facts concurrent with the removal, so the window holds.

**"Seen by the Owner" (R5, Q41).** The member's facts in the closure of any
applied Owner-authority fact by the same Owner, of the same tenure,
concurrent with the removal, are replayed before the removal and apply. Not
Owner facts that come causally after the removal: a later sync never
ratifies a forgery. "Applied" is exact: the model narrows the set of such
facts to those that apply and replays again until every remaining one does.

The member's own Leave and Yield are unaffected. A demoted Admin's Editor-level
behavior is unaffected (in governance that is Leave; content writes are outside
this model).

### Owner precedence (R1)

A live Owner fact is replayed before a concurrent Admin fact, so an Admin's
removal or demotion of a member is never applied against the Owner's
concurrent promotion of that member to a role the Admin may not manage, nor
against a Confirm making that member Owner. Between issuers of equal standing
over the target, reductions first still decides.

### Transfer: Offer, Accept, Confirm (R3)

The Owner offers ownership to a current member at its generation; the member
accepts; the Owner signs a **Confirm with the acceptance in its causal
closure**. Ownership moves when the Confirm applies, and only then: the
recipient becomes Owner, the former Owner takes `former_owner_role()`, both
predecessors become the Confirm, standing offers and acceptances lapse.

- Before the Confirm nothing has changed: the Owner may withdraw, remove or
  demote the recipient. An acceptance alone gives nothing, whatever its
  dependencies claim. The Confirm is refused if its own closure shows the
  offer withdrawn, or the recipient no longer the member at the offered
  generation (a Leave the Confirm saw included).
- **The Confirm is the former Owner's own line.** The former Owner's facts
  not in the Confirm's closure are replayed after it and judged as
  `former_owner_role()`: anything needing Owner authority — a withdrawal, a
  removal or demotion of the recipient, management backdated to look
  concurrent — never applies. Admin-level acts are judged normally.
- Anyone else's concurrent removal or demotion of the recipient acts on the
  Owner (R1): never applied. The recipient's own concurrent Leave is void (the
  Owner cannot Leave).

### Ownership disputes (R4)

The only remaining conflict: **two Confirms of the same Owner tenure, neither
in the other's closure**. A rival counts only if its recipient is still a
member in the world where the other Confirm stands; a puppet whose backdated
Grant is void in that world is not a claimant, and if exactly one recipient
survives, its Confirm stands.

**This cannot be prevented inside the model: a former Owner can always sign a
second, backdated Confirm to a member they control.** Only a serializing Owner
device or Koru Cloud stops it.

While a dispute is open:

- nobody holds the Owner role and `owner()` is None; the dispute names its
  claimants (the recipients) and the Owner who signed both Confirms, who is
  judged as `former_owner_role()` once every rival Confirm is in force;
- only Owner-level authority is suspended (`dispute_suspends`): managing
  Admins, transfer steps, appearance, Admin invitations. Everything an Admin
  may do continues and is judged normally; Editors and Viewers keep their
  roles; Leave applies, except a claimant's, who yields first;
- the dispute is not retroactive below Owner level. A claimant's acts issued
  as Owner after its Confirm are suspended, not voided: they apply if and when
  it becomes the undisputed Owner, never otherwise;
- **Yield** withdraws the yielder's claim and changes no membership: the
  claimant keeps the role applied facts gave it, never higher. When one
  claimant remains it is the Owner and its suspended acts apply. **If every
  claimant yields there is no transfer: the Owner of that tenure is the Owner
  again**, the claimants' suspended acts never apply, and that Owner's own
  acts concurrent with the rival Confirms apply as the Owner's (no Confirm
  stands to draw a line).

### Open product questions, each one function

| Function | Default | Alternative |
| --- | --- | --- |
| `former_owner_role()` | Admin | Editor or Viewer: the former Owner keeps less after a Confirm and during a dispute. |
| `dispute_suspends(action, target)` | what needs Owner authority | wider (all management) or narrower; the user may widen it. |
| `can_cancel_invitation(canceller, offered)` | what the canceller may offer | any invitation for any manager. |
| `owner_sight_spans_devices()` | true (R5) | false: only the removing fact's own closure counts. |
| `ownership_recipient_must_be_member()` | true | false lets an offer name a non-member, but no acceptance path admits one; fails closed. |

## Reproducible finite evidence

```sh
cargo test --locked -p koru-collab-governance --lib
cargo test --locked -p koru-collab-governance --lib -- --ignored   # the largest bounds
cargo fmt -p koru-collab-governance -- --check
```

The colocated tests use no disk, Store, network, browser, vault or telemetry.

**The specification** in `tests.rs` shares only the data types with the
reducer and computes the replay order differently (built from the end,
placing last the lowest-priority fact nothing still unplaced must follow),
but its rule layers mirror this page. Agreement with it is therefore checked
alongside **properties that do not depend on either implementation**, on
every generated and directed history, every arrival order and every prefix:

- **P1 non-interference:** for every fact that does not apply, the history
  without its descendants projects to the same memberships, Owner or dispute,
  and invitation eligibility with and without it. Rival Confirms count as
  applied, including those a Yield later withdrew (they opened the dispute
  the Yield resolved).
- **P2 no escalation:** walking the replay, a role rises only through an
  applied fact whose issuer may then give it, and the Owner changes only by an
  applied Confirm of the Owner of that moment.
- **P3:** no applied removal or demotion whose issuer could not manage the
  target's highest role among the applied facts concurrent with it.
- **P4:** exactly one Owner, or a dispute naming at least two claimants who
  are members, with no Owner role held and no Owner-level fact applied that no
  rival Confirm saw.
- **P5** (its own generator): a member without management authority acting
  alone — any of its own backdated facts, any dependency set, its current or a
  closed generation — changes neither the Owner, nor any other member's role,
  nor the applied status of any other member's fact. The single exemption is
  a former Owner's second Confirm opening a dispute; then the test checks that
  only the dispute, the claimants' roles and the claimants' suspended acts
  differ.
- **P6 convergence:** the same projection from every arrival order; every
  prefix equal to the specification over its greatest complete subset.

Bounds actually run. Every generator starts from one Owner (A) and two members
(B, C); "shapes" are forward-edge DAGs on the slots, with IDs out of
topological order; generated authors name the target state, the generation
and the offered generation their own causal basis shows. Every history is
checked under all `n!` arrival orders and every prefix of each (P6), and for
P1 to P4.

| Generator | Bound | Histories | Orders | Prefixes |
| --- | --- | --- | --- | --- |
| Two facts, every action | 9 role mixes; 48 steps per fact (the 33 management steps below plus offers, the Owner's and members' removals, Leave, Yield, appearance, and accept, confirm and withdraw naming the other slot); both shapes | 41,472 | 82,944 | 165,888 |
| Three facts, management | Admin+Admin, Admin+Editor; per issuer: removal and role change (Viewer, Admin) of each other member, Leave, a grant to a newcomer, Issue, Cancel, appearance (33); all 8 shapes | 574,992 | 3,449,952 | 10,349,856 |
| …all mixes (`#[ignore]`) | as above, 9 mixes | 2,587,464 | 15,524,784 | 46,574,352 |
| Three facts, transfer | Editor+Admin, Admin+Editor, Viewer+Viewer; 19 steps per fact including accept, Confirm and withdraw naming another slot; all 8 shapes | 164,616 | 987,696 | 2,963,088 |
| …all mixes (`#[ignore]`) | as above, 9 mixes | 493,848 | 2,963,088 | 8,889,264 |
| Four facts after an offer and its acceptance | Editor+Admin, Admin+Editor; slots 2 and 3 take 23 transfer steps each (the Owner's Confirm among them); the 32 shapes in which the acceptance observes the offer | 33,856 | 812,544 | 3,250,176 |
| Five facts around a completed transfer | Editor+Admin; Offer, Accept, Confirm, then two of 15 steps (the new Owner removing or demoting the former Owner, granting, offering on; the former Owner removing the new Owner or a member, minting a puppet grant, offering, confirming again, renaming, withdrawing; a member removing the new Owner; Leaves), each depending on nothing, on the offer only (backdated) or on the Confirm, the last optionally on the first | 4,050 | 486,000 | 2,430,000 |
| P5: forgery by a member without authority | 5 honest histories (an Admin removed, an Admin demoted, a member removed and regranted, the former Owner removed, the former Owner demoted with an old acceptance standing); 11 forged actions × every dependency subset × current or closed generation | 3,432 | reversed | — |

The default `cargo test` runs 819,986 generated histories plus the P5 forgeries
and 40 directed tests in about five minutes in the optimized test profile; the
two ignored bounds add 3,081,312.

Named vectors cover the reviewer's nineteen attack histories (`attack_t1` …
`attack_t17`, with T2b and T7b), each asserting the outcome under these rules,
and every rule above (`r1_`, `r3_`, `r4_`, `r5_`, `r6_` and the management
vectors). Shapes larger than the generators reach — the double transfer (six
facts and more), the puppet chain (eight facts), chains of five and six facts
around a transfer — are directed vectors checked against the specification,
P1 to P4 and a fixed sample of arrival orders and prefixes, not every order.

No counterexample to the implemented rules was found within these bounds.
This is finite evidence, **not a universal proof** or a claim of production
security.

## Limits and downstream obligations

The model stores ancestor closures, recomputes the classification for each
fact's basis, evaluates a counterfactual world per rival Confirm and narrows
ratifiers by replaying again. Its cost is deliberately unsuitable for an
unbounded hostile ingress or a UI thread. Replay ordering preferences that
would form a loop (crossing removals and ratifications) fall back to the
highest-priority fact whose past is complete; no bounded run reached one.
The tests do not prove arbitrary graph sizes, every stable-ID ordering,
cryptographic identity, durable admission, restart behavior or real replica
transport. A redeeming Grant cannot be linked to the invitation it redeemed
without a marker in the signed fact, so the voiding of an invitation does not
void a Grant an honest Admin already signed for it; that is owed to the
format.
