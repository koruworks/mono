# Collaboration governance finite model

This dependency-free crate is the executable model of workspace membership
governance: the collaboration Technical plan §5.2 as amended by amendment 2
part 1 (`docs/features/collaboration/notes/amendment-2.md`: one Owner, Admins)
and by the integrator's decisions recorded as Q41 (Owner precedence, what
"seen by the Owner" means, which invitations an Admin may cancel). It projects
verified immutable facts. It does not activate collaboration, grant real access
or change stored data. The Store adapts its signed facts to this model
(`koru-store-core/src/collaboration/projection.rs`) and asks it every
authorization question.

## Ownership transfer is deliberately absent

The Owner of a workspace is the Profile named at genesis, for the life of the
workspace. No rule for moving ownership between members was found that a
former Owner cannot abuse when the only evidence is facts signed by that
Owner's own key: two signed ownership decisions by one key cannot be told
apart from a forgery, and every rule tried gave the forger a lever. Transfer
will come back only with an external referee whose countersignature the model
takes as an input, as its own reviewed increment.

## Threat model and boundary

Every member keeps their signing key forever. A removed, demoted or departed
member can sign any fact, omit dependencies to look older or concurrent, grind
the fact ID, and deliver in any order. Nobody can forge another member's
signature. Nothing outside the model serializes anything.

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
| `can_cancel_invitation(canceller, offered)` | R6: a Cancel applies only against the Issues it has seen, and only if the canceller may itself offer every role they offer. The Owner cancels any. |
| `can_set_appearance(role)` | Owner. |
| `can_leave(role)` | Everyone but the Owner. |
| `can_write_content(role)` | Editor, Admin, Owner (used by the Store). |
| `owner_sight_spans_devices()` | R5, below (default on). |

**The Owner** is never granted, promoted to, changed, demoted or removed, and
cannot Leave. There is exactly one Owner, the genesis Owner, in every prefix of
every history.

**Membership facts.** Removal closes but retains a generation. Regrant must
observe and name the closed generation and its removal predecessor; it creates
a generation named by the granting fact. Role changes preserve generation but
replace predecessor. Expected predecessor is the most recent applied
membership fact for that target, checked at the fact's causal basis and when
replayed. A member's own Leave names only its generation, so a concurrent role
change never keeps it in.

**Where authority is judged.** A fact's issuer must hold, at the fact's causal
basis, its exact membership generation and a role permitting the action.
During replay the issuer is judged with that same role; what can take
authority away from a fact issued under it is decided by the two rules below,
never by replay order. The target is always met as it stands when the fact is
replayed. Replay order: dependency-ready, the Owner's facts first, then
reductions, then stable fact ID — so between the Owner and another member the
Owner's ready fact always goes first, and reductions-first decides only
between equals.

### The removal line

These facts **end or reduce** a member's authority at a generation: an Owner
removal (keeps nothing), an Owner demotion (keeps the new role), and the
member's own Leave (keeps nothing). Each such fact that applies draws a line:
every fact by that member at that generation, **concurrent** with it (neither
in the other's causal closure), other than a Leave, that needs more than the
role kept, is outside the line and never applies — whatever its ID or arrival
order, and whatever happens later (a re-promotion or a regrant revives
nothing). Facts in the ending fact's own causal closure apply normally.

**Seen by the Owner (R5).** A fact otherwise outside the line of an ending
fact E is spared from that line when it is in the causal closure of an
**applied** Owner fact that is itself concurrent with E. Owner facts that come
causally after E spare nothing (a later sync never ratifies a forgery). Each
ending fact's line is judged on its own: a fact must be spared from every line
that covers it, and an Owner fact spares it only from the lines of the ending
facts it is concurrent with. So for a member removed, regranted and removed
again, a fact from the closed generation is judged only by the first removal;
for a demotion followed by a removal, an Owner fact concurrent with both
spares the fact from both, and one that came after the removal spares it from
neither the removal nor anything the removal follows.

**When ratifications cross.** Whether a fact is spared is a property of the
set of applied Owner facts, not of replay order: two Owner devices that each
removed one Admin, each having seen the other Admin's act, spare both acts.
There is one shape with no consistent answer: an applied Owner fact that saw
the member's fact also acts on that fact's target, naming its state without
the fact, so that applying the fact makes the Owner fact stale and nothing
would spare it. Then the outcome applying fewer of the removed member's facts
is taken: the fact is outside the line and the Owner fact stands.

### Owner precedence (R1)

A removal or role change (a demotion, or a lateral or upward change that
would make the Owner's fact stale) by anyone but the Owner is never applied
when an applied Owner fact concurrent with it sets the same member, at the
same generation, to a role its issuer may not manage. For changes within the
Admin's own reach, replay order decides: the Owner's ready fact goes first,
so an Admin's concurrent change meets the Owner's result; only when the
Owner's fact becomes ready later (it depends on facts not yet replayed) can an
Admin's change within its reach make it stale. Between issuers of equal
standing, reductions first.

### How the model decides which facts apply (R2)

A fact that does not apply has no effect: it draws no line, spares nothing and
takes no precedence. The facts that can draw or spare — the Owner's and
members' own Leaves — are found as a fixpoint: start from every one lawful at
its basis, replay, keep those that applied, and repeat until the set is
stable. If the sequence cycles (the crossing above), the outcome in the cycle
that applies the fewest facts by members other than the Owner is taken.

### Open product questions, each one function

| Function | Default | Alternative |
| --- | --- | --- |
| `can_cancel_invitation(canceller, offered)` | what the canceller may offer | any invitation for any manager |
| `owner_sight_spans_devices()` | true (R5) | false: only the removing fact's own closure counts |

## Reproducible finite evidence

```sh
cargo test --locked -p koru-collab-governance --lib
cargo test --locked -p koru-collab-governance --lib -- --ignored   # the largest bound
cargo fmt -p koru-collab-governance -- --check
```

The colocated tests use no disk, Store, network, browser, vault or telemetry.

**The specification** in `tests.rs` shares only the data types with the
reducer; it finds the replay order by enumerating every causal linearization
and taking the one with the lexicographically least keys, and decides each
fact's basis by recursion on strict subsets. Its rule layers mirror this page,
so agreement with it is checked alongside **properties that do not depend on
either implementation**, on every generated and directed history, every
arrival order and every prefix:

- **P1 non-interference:** for every fact that does not apply, the history
  without its descendants projects to the same memberships, invitation
  eligibility and outcomes of every other fact, with and without it.
- **P2 no escalation:** walking the replay, a role rises only through an
  applied fact whose issuer, at the standing that fact was issued with, may
  give that role.
- **P3:** no applied removal or demotion by anyone but the Owner whose issuer
  could not manage the target's highest role among the applied facts
  concurrent with it.
- **P4:** exactly one Owner, the genesis Owner.
- **The line, on applied facts:** every applied fact passes every line that
  an applied ending fact draws over it (needs no more than the role kept, or
  is in the closure of an applied Owner fact concurrent with that ending
  fact); and a fact that passes every line covering it is never refused as
  outside the line, except in the documented crossing.
- **P6 convergence:** the same projection from every arrival order; every
  prefix equal to the specification over its greatest complete subset.
- **P5** (its own test): see below.

Bounds actually run. Generated authors name the target state their own causal
basis shows; "shapes" are forward-edge DAGs on the slots with IDs out of
topological order. Every generated history is checked under all `n!` arrival
orders and every prefix of each.

| Generator | Bound | Histories | Orders | Prefixes |
| --- | --- | --- | --- | --- |
| Two facts | 9 mixes of B and C's roles; per issuer A, B, C: removal and role change (Viewer, Admin) of each other member, Leave, a grant to a newcomer, Issue, Cancel, appearance (33 steps); both shapes | 19,602 | 39,204 | 78,408 |
| Three facts | Admin+Admin, Admin+Editor; the same 33 steps; all 8 shapes | 574,992 | 3,449,952 | 10,349,856 |
| …all mixes (`#[ignore]`) | as above, 9 mixes | 2,587,464 | 15,524,784 | 46,574,352 |
| Four facts around a removal | A Owner, B and C Admins, E Editor; slot 0 the Owner removes or demotes B; slots 1–3 each one of B's grant, demotion of E or Leave, the Owner's rename (a second device that may have synced B's acts), second removal of B or promotion of E, Admin C's removal of E or of B; all 64 shapes | 65,536 | 1,572,864 | 6,291,456 |

**P5, the adversary** (`p5_a_member_without_authority_acting_alone_changes_nothing_else`,
22,220 histories, each also checked in reversed arrival). Five scenes: an
Admin the Owner removed, an Admin the Owner demoted, an Editor an Admin
removed, a member removed and regranted acting from its closed generation,
and a current Admin acting against the Owner's concurrent decisions (a
promotion beyond its reach, a demotion of another Admin, the Owner itself).
The attacker signs chains of one, two and three of its own facts (every
pair of the scene's forgeries; three-fact chains over a spread third of
them), chooses any subset of the honest facts as dependencies, takes IDs
that sort before and after every honest fact, and is run with and without a
second Owner device that synced the forged chain and signed a duplicate of an
honest Owner fact (lawful at its basis, failing in replay). The assertion:
the Owner, every other member's role and the applied status of every honest
fact are exactly as in the honest history, the synced duplicate never
applies, and nothing forged applies but the attacker's own Leave. Lawful
authority is told from backdating by construction: an attacker whose
authority ended has none to use, and the current Admin is only given acts
against the Owner's concurrent decisions, concurrent with them, so any
effect would be an override.

Named vectors cover every rule above, the crossing with no consistent
answer, and the reviewers' attack histories that do not involve transfer
(`attack_t5`, `attack_t6`, `attack_t9`, `attack_t15`, `d1_…` for N6,
`d2_…` for N7, `attack_n9` … `attack_n12`).

No counterexample to these rules was found within these bounds. This is finite
evidence, **not a universal proof** or a claim of production security.

## Limits and downstream obligations

The model stores ancestor closures, recomputes each fact's basis and replays
until the drawing set is stable. Its cost is deliberately unsuitable for an
unbounded hostile ingress or a UI thread. The tests do not prove arbitrary
graph sizes, every stable-ID ordering, cryptographic identity, durable
admission, restart behavior or real replica transport. A redeeming Grant
cannot be linked to the invitation it redeemed without a marker in the signed
fact, so voiding an invitation does not void a Grant an honest Admin already
signed for it; that is owed to the format.
