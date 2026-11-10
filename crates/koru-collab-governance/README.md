# Collaboration governance finite model

This dependency-free crate is P01's executable model of the collaboration
Technical plan §5.2. It projects verified immutable workspace membership facts.
It does not activate collaboration, grant real access or change stored data.
No library already in the workspace supplies these Koru-specific owner,
causal-authority and membership-generation rules; this small model makes the
candidate rules executable before Store integration rather than adding another
CRDT or generic policy framework.

## Input assumptions and boundary

P02a adds an authority-only `SetAppearance` action. It requires an Owner at
both the causal basis and current projection, changes no membership generation
or predecessor, and is not a reduction. A separate directed test compares it
with the independent oracle across three issuers, three ID assignments and six
delivery permutations alongside removal and regrant (54 schedules). The P01
finite-history counts below do not claim to cover this new action. The Store
adapter separately checks concurrent appearance selection and causal removal.

Workspace admission adds `Issue` and `Cancel` invitation-policy actions. Both
require an Owner with the exact issuer generation at the **causal basis only**,
change no membership generation or predecessor, and are not reductions.
`Projection::redeemable` answers new-redemption eligibility at the current cut:
one basis-authorized definition (two distinct facts for one instance are a
conflict, both retained), no basis-authorized Cancel, and the issuer's exact
generation still an Owner. Demotion blocks while it lasts, same-generation
re-promotion requalifies, removal or regrant never does. Rejected or pending
policy facts have no effect. Directed vectors compare this with an oracle
derived independently from the applied set across every delivery order.

- A fact's signature, Profile/device binding, workspace/domain, canonical shape
  and content-bound identity are already verified. `Profile(u64)` and
  `FactId(u64)` are finite-model symbols, **not production identifiers or a wire
  format**. A caller cannot use this model as authentication.
- A single trusted initial cut has distinct Profiles and at least one Owner.
  Initial multi-owner fixtures abstract a reachable cut; they do not authorize
  production multi-owner genesis minting or checkpointing without evidence.
- Facts and their dependency sets never change. Identical duplicate delivery is
  idempotent; conflicting contents under one ID refuse the input. Numeric ID
  order stands for an agreed stable content-ID order, never arrival time.
- Every modeled operation has one selected issuer, one target and one resource.
  No role union, account identity, creator privilege or implicit regrant exists.

## Executed reducer

Each complete acyclic fact obtains an independently projected transitive causal
basis. Rights, issuer generation, target generation and expected predecessor
must hold there. Missing ancestors remain pending. A cycle, including one in a
fact's ancestor closure, is malformed; a known cycle takes precedence over
missing dependencies. A rejected but well-formed ancestor stays in history:
depending on it does not imply that its proposed state was applied.

Replay selects **one dependency-ready fact at a time**: reductions first, then
stable fact ID. Remove/Leave reduce privileges; SetRole is reducing when its new
role is below the role at its causal basis. Re-evaluate the ready set after each
fact, including refused facts. Sorting by depth and draining an entire layer is
not this ordering. Computing basis metadata by ancestor count is only a
topological preparation step, not the projection order.

The selected fact must also pass rights and issuer/target generation and target
predecessor checks against the current projection. Only owners manage members;
Leave is available to each active member for itself. Both basis and current
checks refuse removing/demoting the last owner. Concurrent promotion that the
issuer has not observed cannot justify its last-owner Leave.

Removal closes but retains a generation. Regrant must observe and name the
closed generation and its removal predecessor; it creates a generation named
by the granting fact. Role changes preserve generation but replace predecessor.
Expected predecessor means the most recent **applied membership fact for that
target**, checked at basis and current projection. Concurrent losing edits stay
attributed with a typed reason. Old issuer authority and old target references
cannot become valid merely because the same Profile has rejoined.

Recompute from the known fact set when a late branch arrives. Earlier projected
outcomes can change; accepted immutable facts are never erased. Projection
outcomes distinguish pending, malformed, basis refusal and current refusal.
This is convergent derived governance, not irrevocable admission acknowledgement.
Downstream admission and effect fences must account for that distinction.

## Reproducible finite evidence

```sh
cargo test -p koru-collab-governance --offline
cargo fmt -p koru-collab-governance -- --check
```

The colocated tests use no disk, Store, network, browser, vault or telemetry.
The independent test interpreter enumerates all causal linearizations of each
small complete DAG and selects the least sequence of `(reduction priority, ID)`.
It recursively derives basis authority and uses separate boolean permission
predicates and state transitions; it never calls the reducer's authorization,
graph traversal, application or replay helpers. Applied prefixes are checked
for basis authority, current authority and surviving owners. Thus an
arrival-independent sorted pass alone cannot satisfy the evidence.

The generated bounds are deliberately finite:

| Generator | Bound |
| --- | --- |
| Three-owner histories | 3 existing owners; 3 facts; 15 actions per fact (all 9 issuer/target removals, 3 self-demotions to Editor, 3 self-Leaves); all 8 forward-edge DAGs on 3 slots; stable IDs `[30,10,20]`; **27,000 histories**. |
| Role/admission races | 3 existing members; all 7 nonempty Owner/Editor owner assignments; 2 facts; 42 actions per fact (all issuer/target role changes, removals, self-Leaves and owner grants to a fourth Profile); concurrent or second-observes-first; stable IDs `[20,10]`; **24,696 histories**. |
| Delivery schedules | All 6 or 2 arrival permutations per generated history: **211,392 schedules**, **584,784 nonempty arrival prefixes**. At each prefix an independent greatest-complete-subset calculation checks pending facts cannot affect state; the interpreter checks the complete subset. |

Generated authors name the predecessor visible in their causal basis. Named
adversarial vectors separately cover forged/stale preconditions, removal and
observed regrant, stale issuer and target generations, competing regrants,
missing transitive ancestors, cycles, self-cycles, cycles plus missing ancestors,
duplicate/conflicting IDs, late branches, self-demotions, mutual removals,
three-owner cycles, self-only Leave and last-owner refusal.

The tests preserve counterexample witnesses to unsafe simplifications:

- **Current authority only:** A promotes Editor B; concurrent B promotes C
  without observing it. Current-only checking would allow B's action; basis
  checking refuses it. Observing A's promotion makes B's action valid.
- **Causal authority only:** A concurrently demotes owner B while B promotes C.
  B was an owner at its basis but cannot act after the reduction is projected.
- **Layered topological replay:** A self-demotes in fact 10; B removes C in
  fact 20 dependent on 10; B concurrently promotes C in fact 30. Newly-ready
  reduction 20 must precede already-ready 30. A depth-layer pass incorrectly
  promotes C first, making the removal's predecessor stale.
- **Append-only projection:** A removes B in fact 20, then B's concurrent
  lower-ID removal of A arrives. Full replay retains B; appending the second
  event to the old projection preserves the wrong authority.
- **Profile-only authority:** remove/regrant B and then deliver B's old-generation
  action. Matching the Profile alone incorrectly restores the old authority.

No counterexample to the implemented candidate was found within these bounds.
This is finite evidence, **not a universal proof** or a claim of production
security. Independent delivery review owns the P01 disposition before P02a.

## Limits and downstream obligations

The model stores ancestor closures and repeatedly replays them. Its cost is
deliberately unsuitable for an unbounded hostile ingress or a UI thread; no
production latency/size limit has been established. The test oracle enumerates
permutations and must remain restricted to small DAGs. These tests do not prove
arbitrary graph sizes, every stable-ID ordering, cryptographic identity,
cross-resource isolation, durable admission, restart behavior, signed storage
immutability or real replica transport.

P02a must map actual verified identifiers and scoped signed facts to this
contract, preserve the model vectors, enforce input bounds and independently
verify Store persistence and projection invalidation. Wire/canonical formats,
resource genesis and authenticated initial cuts are separate integration work.
No schema, migration, signature scheme, checkpoint/pruning policy or API has
been allocated here. Native two-device, vault, old-client and crash acceptance
remain downstream; running this crate cannot establish them.
