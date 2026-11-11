# Collaboration governance finite model

This dependency-free crate is the executable model of workspace membership
governance: the collaboration Technical plan §5.2 as amended by amendment 2
part 1 (`docs/features/collaboration/notes/amendment-2.md`: one Owner,
Admins, transfer by offer and accept). It projects verified
immutable facts. It does not activate collaboration, grant real access or
change stored data. The Store adapts its signed facts to this model
(`koru-store-core/src/collaboration/projection.rs`) and asks it every
authorization question.

## Input assumptions and boundary

- A fact's signature, Profile/device binding, workspace/domain, canonical shape
  and content-bound identity are already verified. `Profile(u64)`,
  `FactId(u64)` and `Invitation(u64)` are finite-model symbols, **not
  production identifiers or a wire format**. A caller cannot use this model as
  authentication.
- The trusted initial cut has distinct Profiles and **exactly one Owner**;
  `Model::new` refuses anything else.
- Facts and their dependency sets never change. Identical duplicate delivery is
  idempotent; conflicting contents under one ID refuse the input. Numeric ID
  order stands for an agreed stable content-ID order, never arrival time.
- The model is at Profile level. Revoking one of the Owner's own devices, and
  accepting governance from other devices at all (Q10's ingress), are outside
  it.

## The rules

Roles, in order: **Viewer < Editor < Admin < Owner**. Every authorization
decision goes through the public capability functions; nothing compares roles
inline.

| Function | Rule |
| --- | --- |
| `can_offer_role(issuer, offered)` | Owner: Viewer, Editor, Admin. Admin: Viewer, Editor. Nobody: Owner. Governs Grant, the new role of a role change, and the role an invitation offers. |
| `can_manage_member(issuer, target)` | The same table, for the role the target holds: the Owner changes and removes Admins, Editors and Viewers; an Admin changes and removes Editors and Viewers; nobody touches the Owner. |
| `can_manage_invitations(role)` | Owner and Admin: Issue and Cancel, and the Store's signer of a redeeming Grant. |
| `can_set_appearance(role)` | Owner. |
| `can_transfer_ownership(role)` | Owner: offer and withdraw. |
| `can_leave(role)` | Everyone but the Owner. |
| `can_write_content(role)` | Editor, Admin, Owner (used by the Store, kept here with the other rules). |

**Exactly one Owner, always.** Nobody is granted or promoted to Owner; the
Owner cannot be demoted, removed or Leave. Ownership moves only by transfer,
and at every step of every replay exactly one member holds the Owner role.

**Membership facts.** Removal closes but retains a generation. Regrant must
observe and name the closed generation and its removal predecessor; it creates
a generation named by the granting fact. Role changes preserve generation but
replace predecessor. Expected predecessor is the most recent **applied
membership fact for that target**, checked at basis and current projection.
Leave is self-only. Old issuer authority and old target references never
become valid because the same Profile rejoined.

**Invitations.** `Issue` and `Cancel` are authorized at the **causal basis
only** and change no membership. `Projection::redeemable` answers
new-redemption eligibility at the current cut: one basis-authorized
definition (two distinct facts for one instance are a conflict, both
retained), no basis-authorized Cancel, no ownership dispute, and the issuer's
exact generation still holding a role that `can_offer_role` allows for the
offered role. Demotion blocks while it lasts, same-generation re-promotion
requalifies, removal or regrant never does; after a transfer the former
Owner's Admin invitations stop redeeming and its Editor ones do not.

**Transfer is offer and accept.** `OfferOwnership(generation)` by the Owner to
another current member at that member's generation; `AcceptOwnership(offer)`
by that member; `WithdrawOwnership(offer)` by the Owner before acceptance. An
acceptance applies when its offer stands and its offerer is still the Owner:
the recipient becomes Owner, the offerer takes `former_owner_role()`, both
predecessors become the acceptance, and every other standing offer lapses.

### The removal line

When a fact **ends or reduces a member's authority**, every fact that member
issued at the same generation **concurrently** with it (neither in the other's
causal closure) that needs more authority than the member keeps is recorded
`OutsideRemovalLine` and **never applied**, whatever its ID or arrival order.
"Needs more" is the permission table asked with the kept role (none after a
removal) and the target's role at the fact's own basis. Facts in the ending
fact's ancestor closure apply normally; facts that observe the ending fact are
judged by their own basis, so a re-promoted member's later facts are fine.

| Ending fact | Member | Keeps | Drawn when |
| --- | --- | --- | --- |
| Remove | the target | nothing | the removal is basis-authorized, not yielded, not itself outside a transfer line, not frozen by a dispute |
| SetRole to a lower role | the target | the new role | as above |
| An acceptance | the offerer | `former_owner_role()` | the acceptance completes a tenure, or is a claim in the dispute |

**Not covered by the line**, by rule: the member's own Leave and Yield, and
acceptances (which have their own rule below); after an acceptance, the
former Owner's offers (harmless once it is not the Owner, and the rival offer
of a double transfer must reach the dispute rule). A demoted Admin's
Editor-level behavior is unaffected: in governance that is Leave, which is
exempt; content writes are outside this model. Facts the member is still
entitled to (an Admin demoting nobody it may not; the former Owner's
Admin-level acts) are judged normally.

### Acceptances racing other facts

- **A concurrent removal of the recipient by anyone but the offerer**, or the
  recipient's own concurrent Leave, ends the membership the acceptance was
  issued under: the acceptance is outside the line and the transfer does not
  happen. This is the existing rule that a removal beats a concurrent
  promotion.
- **The offerer's own concurrent removal of the recipient** (same tenure) is a
  rival claim, not a removal: see disputes. Amendment 2's two lines read
  literally would void both facts here, which lets a former Owner regain
  ownership by backdating a removal of the new Owner; see "Where amendment 2
  needed a rule" below.
- **A concurrent withdrawal** is a former-Owner fact outside the acceptance's
  closure: void, and the acceptance stands.
- **A concurrent demotion of the recipient** does not stop the acceptance; the
  Owner's demotion of an Admin recipient is outside the transfer line, and an
  Admin's demotion of an Editor recipient commutes with it.

### Ownership disputes

Acceptances are grouped by the tenure they were issued in (the Owner and the
number of completed transfers at their basis). Walking tenures from the
initial Owner, a tenure's live acceptances (basis-authorized, not yielded, not
blocked as above) either all come from one recipient, who becomes the next
Owner, or name **two or more claimants**: rival recipients (a double
transfer), or a recipient and the offerer that concurrently removed it. That
is an **ownership dispute** and nothing after it is decided:

- the Owner the dispute started from keeps the Owner role (so there is always
  exactly one), and `Projection::dispute` names the claimants and claims;
- the claims, and every management fact (grant, role change, removal,
  invitation issue or cancel, appearance, offer, withdraw, accept) issued after
  any claim, are `OwnershipDisputed`; management whose own basis shows the
  dispute is refused there;
- Leave still applies, except for a claimant, which yields first;
- nothing picks a winner. **A claimant's `YieldOwnership`** (basis-authorized:
  it saw the dispute and is a claimant) withdraws that claimant's claims
  (`Yielded`); the projection is then recomputed without them. A yielding
  recipient becomes `yielded_claimant_role()` if still an active non-Owner
  member. If both claimants yield, no claim remains and the Owner the dispute
  started from stays Owner.

Facts concurrent with every claim, issued without knowledge of the dispute
and not depending on a claim, are judged as usual: an Admin's ordinary act
does not wait on a dispute it never saw, and the offerer's Owner-level acts
are already void under the transfer line.

### Where amendment 2 needed a rule

- **Offerer's removal of the recipient racing the acceptance.** Literally, the
  removal line voids the acceptance and the transfer line voids the removal;
  both void leaves the offerer Owner, so a former Owner who backdates
  `Remove(new Owner)` after a genuine transfer regains ownership. Picking
  either side by any fact-order rule lets the forger grind IDs. The model
  makes it an ownership dispute (vector:
  `a_former_owners_backdated_second_transfer_after_a_real_one_cannot_win_alone`).
- **Withdraw racing accept** is not settled by the amendment; the transfer
  line decides it for the acceptance.
- **A three-way knot** — the Owner demotes Admin C, C removes recipient B, B
  accepts, all concurrently — has no consistent assignment. Acceptance blocking
  is computed from basis-authorized removals before removal lines are drawn,
  so C's removal (then voided by the demotion's line) still stops the
  transfer. It grants nobody anything; the Owner offers again
  (`a_removal_outside_the_line_can_still_stop_a_concurrent_transfer_but_grants_nothing`).

### Open product questions, each one function

| Function | Default | Alternative |
| --- | --- | --- |
| `former_owner_role()` | Admin | Editor or Viewer: the former Owner keeps less, and more of its concurrent acts fall outside the transfer line. |
| `yielded_claimant_role()` | Admin | the claimant's role before the offer: a Viewer offered ownership would not gain Admin by losing a dispute. |
| `ownership_recipient_must_be_member()` | true | false lets an offer name a non-member, but no acceptance path admits one; it fails closed until designed. |

## Executed reducer

Each complete acyclic fact obtains an independently projected transitive causal
basis: the full projection of its ancestors. Rights, issuer generation, target
generation, expected predecessor, offer state and the dispute must hold there.
Missing ancestors remain pending. A cycle, including one in a fact's ancestor
closure, is malformed; a known cycle takes precedence over missing
dependencies. A rejected but well-formed ancestor stays in history.

Before replay, an order-independent classification of the known set, layered
so no rule depends on its own result: yields; blocked acceptances and rival
removals; tenures and the dispute; the freeze; the transfer line; the removal
line. Each layer reads only causal bases and earlier layers.

Replay selects **one dependency-ready fact at a time**: reductions first, then
stable fact ID. Remove, Leave and acceptances reduce privileges; SetRole is
reducing when its new role is below the target's role at its causal basis; a
Yield is reducing when its new role is below the yielder's. Re-evaluate the
ready set after each fact, including refused facts. The selected fact must
pass the same checks against the current projection, except Issue, Cancel and
Yield, which are basis-only.

Recompute from the known fact set when a late branch arrives. Earlier
outcomes can change; accepted immutable facts are never erased. Outcomes
distinguish pending, malformed, basis refusal and current refusal (including
`OutsideRemovalLine`, `OwnershipDisputed` and `Yielded`). This is convergent
derived governance, not irrevocable admission acknowledgement.

## Reproducible finite evidence

```sh
cargo test --locked -p koru-collab-governance --lib
cargo test --locked -p koru-collab-governance --lib -- --include-ignored   # with the largest bounds
cargo fmt -p koru-collab-governance -- --check
```

The colocated tests use no disk, Store, network, browser, vault or telemetry.
The independent specification in `tests.rs` is written from amendment 2 and
this page, not from the reducer: it shares only the data types (no capability
function, no check, classification, replay or traversal helper), derives every
causal basis by recursion on strict subsets, and picks the replay order by
enumerating every causal linearization and taking the least
`(reduction priority, ID)` sequence. Every generated and directed history is
checked for:

- **convergence**: the same projection from every arrival order, and every
  arrival prefix equal to the specification over its greatest complete subset;
- **agreement** with the specification on members, applied facts, standing
  offers, transfers and the dispute;
- **authority**: every applied fact permitted at its causal basis and (except
  basis-only policy and Yield) at the replayed state;
- **one Owner**: exactly one Owner role at every replay step, and a dispute
  only with two or more claimants;
- **the line**: no applied fact by a member concurrent with an applied fact
  that ended or reduced that member's authority needs more than the member
  kept — stated on applied facts, independent of the classification;
- **the freeze**: during a dispute no claim and no management fact issued
  after a claim is applied.

Generated authors name the target state and generation visible in their own
causal basis. Every generator starts from one Owner (A) and two members (B,
C) and runs over the listed role mixes of B and C. "Shapes" are forward-edge
DAGs on the slots, with IDs deliberately out of topological order. Each
history is checked under all `n!` arrival orders and every prefix of each.

| Generator | Bound | Histories | Arrival orders | Prefixes |
| --- | --- | --- | --- | --- |
| Two facts, every action | 9 mixes; 47 steps per fact: removals and role changes (Viewer, Admin) between every issuer/target pair, Leave, a grant to a newcomer, Issue, Cancel, appearance, offers, removals of the recipient, yields, accept and withdraw naming the other slot; both shapes; IDs `[20,10]` | 39,762 | 79,524 | 159,048 |
| Three facts, management | Admin+Admin, Admin+Editor, Viewer+Admin; the 33 management steps per fact; all 8 shapes; IDs `[30,10,20]` | 862,488 | 5,174,928 | 15,524,784 |
| Three facts, management, all mixes (`#[ignore]`) | as above, 9 mixes | 2,587,464 | 15,524,784 | 46,574,352 |
| Three facts, transfer | 9 mixes; 17 steps per fact: offers to B or C, the Owner's and the members' removals, Leave, Yield, appearance, accept and withdraw naming another slot; all 8 shapes; IDs `[30,10,20]` | 353,736 | 2,122,416 | 6,367,248 |
| Four facts after an accepted offer | Editor+Admin, Admin+Editor, Viewer+Viewer; slot 0 offers to B, slot 1 is B's acceptance of it, slots 2 and 3 take 20 transfer steps each; the 32 shapes in which the acceptance observes the offer; IDs `[40,10,30,20]` | 38,400 | 921,600 | 3,686,400 |
| Four facts after an accepted offer, all mixes (`#[ignore]`) | as above, 9 mixes | 115,200 | 2,764,800 | 11,059,200 |
| Five facts, double transfer | Editor+Viewer; two offers (ordered or concurrent), both accepted (the second observing the first or not), then one of 11 facts — a yield by A, B or C, B's Leave, appearance by B or A, the former Owner's removal of B, B removing C, B's next offer, A's withdrawal, C accepting the wrong offer — with every dependency subset; IDs `[10,20,30,40,25]` | 704 | 84,480 | 422,400 |

The default `cargo test` runs 1,295,090 generated histories (about two and a
half minutes in the optimized test profile); the two ignored bounds add
2,702,664, for 3,997,754 in all.

Named vectors cover: an Admin's forged removal concurrent with its own
removal in both arrival orders with the forged ID first and last; a demoted
Admin's management and its own Leave; two Admins acting on one member; an
Admin acting on another Admin; everything touching the Owner; the former
Owner's backdated Owner acts and its Admin-level acts; withdraw racing accept;
a double transfer from two devices, the freeze and a non-claimant's Leave;
yields, including both claimants yielding; a former Owner's backdated second
transfer and backdated removal of the new Owner; a transfer racing an Admin's
removal of the recipient, the recipient's own Leave and the offerer's removal;
successive tenures and lapsed offers; the three-way knot; invitation issue,
cancel, conflict and redemption under Admins, demotion, re-promotion, removal,
transfer and dispute; cycles, pending ancestors, duplicates and late branches.

No counterexample to the implemented rules was found within these bounds.
This is finite evidence, **not a universal proof** or a claim of production
security.

## Limits and downstream obligations

The model stores ancestor closures and recomputes the classification for each
fact's basis. Its cost is deliberately unsuitable for an unbounded hostile
ingress or a UI thread; no production latency or size limit has been
established. The specification enumerates permutations and must stay
restricted to small DAGs. These tests do not prove arbitrary graph sizes, every
stable-ID ordering, cryptographic identity, cross-resource isolation, durable
admission, restart behavior, signed storage immutability or real replica
transport. A real system serializes transfers through one Owner device or Koru
Cloud; the model only guarantees that it converges, safely, when that is not
the case.
