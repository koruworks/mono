// SPDX-License-Identifier: MPL-2.0

use std::collections::HashMap;
use std::sync::Arc;

use super::*;

/// A catalog with the desktop gateway's shape, spelled literally: auth does
/// not link the crates that own these strings, and the rules must not care
/// what they say.
const POLICY: ScopePolicy = ScopePolicy {
    default: &[
        "store.read_documents",
        "store.edit_documents",
        "store.read_tasks",
        "store.manage_workspaces",
        "ai.chat",
        "events.read",
        "events.write",
        "settings.read",
        "artifacts.read",
        "artifacts.write",
        "runs.read",
        "runs.write",
    ],
    always: &[
        "sessions.metadata.read",
        "sessions.output.read",
        "sessions.control",
        "sessions.attachments.write",
        "sessions.terminate",
    ],
    requestable: &[
        "store.read_documents",
        "store.edit_documents",
        "store.read_tasks",
        "store.manage_workspaces",
        "ai.chat",
        "ai.manage_providers",
        "ai.read_usage",
        "events.read",
        "events.write",
        "settings.read",
        "settings.write",
        "artifacts.read",
        "artifacts.write",
        "runs.read",
        "runs.write",
        "gateway.control",
    ],
    vouched: &[
        "workspace.destroy",
        "workspace.migrate",
        "workspace.sharing",
    ],
};

const TTL: i64 = 3_600_000;

fn owned(scopes: &[&str]) -> Vec<String> {
    scopes.iter().map(|scope| (*scope).to_owned()).collect()
}

fn authority() -> SessionAuthority {
    SessionAuthority::new(POLICY)
}

fn assert_index_matches(authority: &SessionAuthority) {
    let sessions = authority.sessions.lock().unwrap();
    assert_eq!(sessions.by_hash.len(), sessions.by_expiry.len());
    for (hash, session) in &sessions.by_hash {
        assert!(
            sessions
                .by_expiry
                .contains(&(session.expires_at_millis, *hash))
        );
    }
}

// ------------------------------------------------------------------ scopes

const DEFAULT_SET: &[&str] = &[
    "store.read_documents",
    "store.edit_documents",
    "store.read_tasks",
    "store.manage_workspaces",
    "ai.chat",
    "events.read",
    "events.write",
    "settings.read",
    "artifacts.read",
    "artifacts.write",
    "runs.read",
    "runs.write",
    "sessions.metadata.read",
    "sessions.output.read",
    "sessions.control",
    "sessions.attachments.write",
    "sessions.terminate",
];

const MIXED_REQUEST: &[&str] = &[
    "workspace.destroy",
    "runs.write",
    "unknown.scope",
    "store.read_documents",
    "gateway.control",
    "runs.write",
    "sessions.control",
    "settings.write",
    "workspace.sharing",
    "store.read_documents",
    "workspace.migrate",
    "ai.manage_providers",
    "",
    "STORE.READ_DOCUMENTS",
    "ai.read_usage",
    "events.read",
];

#[test]
fn an_empty_request_holds_the_defaults_then_the_always_family_whatever_the_admission() {
    assert_eq!(
        POLICY.effective_scopes(&[], Admission::Ordinary),
        owned(DEFAULT_SET)
    );
    assert_eq!(
        POLICY.effective_scopes(&[], Admission::Vouched),
        owned(DEFAULT_SET)
    );
}

#[test]
fn a_named_request_filters_in_its_own_order_keeping_duplicates() {
    assert_eq!(
        POLICY.effective_scopes(&owned(MIXED_REQUEST), Admission::Ordinary),
        owned(&[
            "runs.write",
            "store.read_documents",
            "gateway.control",
            "runs.write",
            "sessions.control",
            "settings.write",
            "store.read_documents",
            "ai.manage_providers",
            "ai.read_usage",
            "events.read",
        ])
    );
    assert_eq!(
        POLICY.effective_scopes(&owned(MIXED_REQUEST), Admission::Vouched),
        owned(&[
            "workspace.destroy",
            "runs.write",
            "store.read_documents",
            "gateway.control",
            "runs.write",
            "sessions.control",
            "settings.write",
            "workspace.sharing",
            "store.read_documents",
            "workspace.migrate",
            "ai.manage_providers",
            "ai.read_usage",
            "events.read",
        ])
    );
}

#[test]
fn naming_only_what_is_refused_holds_nothing_rather_than_the_defaults() {
    let protected = owned(&[
        "workspace.destroy",
        "workspace.migrate",
        "workspace.sharing",
    ]);
    assert_eq!(
        POLICY.effective_scopes(&protected, Admission::Ordinary),
        Vec::<String>::new()
    );
    assert_eq!(
        POLICY.effective_scopes(&protected, Admission::Vouched),
        protected
    );
    let unknown = owned(&["unknown.scope", "", "Workspace.Destroy"]);
    for admission in [Admission::Ordinary, Admission::Vouched] {
        assert_eq!(
            POLICY.effective_scopes(&unknown, admission),
            Vec::<String>::new()
        );
    }
    let twice = owned(&["workspace.destroy", "workspace.destroy"]);
    assert_eq!(POLICY.effective_scopes(&twice, Admission::Vouched), twice);
}

#[test]
fn the_rules_read_only_the_catalog_they_are_given() {
    let policy = ScopePolicy {
        default: &["b", "a"],
        always: &["z"],
        requestable: &["c"],
        vouched: &["v"],
    };
    assert_eq!(
        policy.effective_scopes(&[], Admission::Ordinary),
        owned(&["b", "a", "z"])
    );
    // A default scope is not requestable unless the catalog says so.
    assert_eq!(
        policy.effective_scopes(&owned(&["a", "c", "z", "v"]), Admission::Ordinary),
        owned(&["c", "z"])
    );
    assert_eq!(
        policy.effective_scopes(&owned(&["v", "a", "c", "z", "v"]), Admission::Vouched),
        owned(&["v", "c", "z", "v"])
    );
    assert!(policy.is_vouched("v"));
    assert!(!policy.is_vouched("c"));
    assert!(!policy.is_vouched("V"));
    let empty = ScopePolicy {
        default: &[],
        always: &[],
        requestable: &[],
        vouched: &[],
    };
    assert!(empty.effective_scopes(&[], Admission::Vouched).is_empty());
    assert!(
        empty
            .effective_scopes(&owned(&["a"]), Admission::Vouched)
            .is_empty()
    );
}

#[test]
fn a_mint_grants_the_policys_scopes_under_the_label_verbatim() {
    let authority = authority();
    assert_eq!(authority.policy(), &POLICY);
    let label = "  Koru Desktop / profile 7  ";
    let (ordinary, _) = authority.mint(label, &owned(MIXED_REQUEST), 100);
    let (vouched, _) =
        authority.mint_admitted(label, &owned(MIXED_REQUEST), Admission::Vouched, 100);
    assert_eq!(
        authority.resolve(&ordinary, 101),
        Some(Principal {
            label: label.to_owned(),
            scopes: POLICY.effective_scopes(&owned(MIXED_REQUEST), Admission::Ordinary),
        })
    );
    assert_eq!(
        authority.resolve(&vouched, 101),
        Some(Principal {
            label: label.to_owned(),
            scopes: POLICY.effective_scopes(&owned(MIXED_REQUEST), Admission::Vouched),
        })
    );
    // `mint` is the ordinary admission.
    let (named, _) = authority.mint("t", &owned(&["workspace.destroy"]), 100);
    assert_eq!(
        authority.resolve(&named, 101).unwrap().scopes,
        Vec::<String>::new()
    );
}

// ---------------------------------------------------------------- sessions

#[test]
fn ttl_is_one_hour() {
    assert_eq!(SESSION_TTL_MILLIS, TTL);
}

#[test]
fn bearer_format_is_prefix_and_two_v4_uuids() {
    let authority = authority();
    let (bearer, expires) = authority.mint("t", &[], 100);
    assert_eq!(expires, 100 + TTL);
    assert_eq!(bearer.len(), "koru_api_".len() + 64);
    let rest = bearer.strip_prefix("koru_api_").unwrap();
    assert!(
        rest.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    for half in [&rest[..32], &rest[32..]] {
        assert_eq!(&half[12..13], "4", "{bearer}");
        assert!(matches!(&half[16..17], "8" | "9" | "a" | "b"), "{bearer}");
    }
    let (other, _) = authority.mint("t", &[], 100);
    assert_ne!(bearer, other);
}

#[test]
fn expiry_revocation_and_restart_invalidation_are_explicit() {
    let authority = authority();
    let (token, expires) = authority.mint("test", &[], 100);
    assert!(authority.resolve(&token, expires - 1).is_some());
    assert!(authority.resolve(&token, expires).is_none());
    let (token, _) = authority.mint("test", &[], 100);
    assert!(authority.revoke(&token));
    assert!(authority.resolve(&token, 101).is_none());
    assert!(SessionAuthority::new(POLICY).resolve(&token, 101).is_none());
}

#[test]
fn expiry_boundary_and_sweep_are_permanent() {
    let authority = authority();
    let (token, expires) = authority.mint("t", &[], 100);
    assert!(authority.resolve(&token, expires - 1).is_some());
    assert!(authority.resolve(&token, expires).is_none());
    // A clock that steps back does not bring a swept session back.
    assert!(authority.resolve(&token, expires - 1).is_none());
    // Saturation: an expiry that would overflow pins to i64::MAX.
    let (late, late_expires) = authority.mint("t", &[], i64::MAX - 5);
    assert_eq!(late_expires, i64::MAX);
    assert!(authority.resolve(&late, i64::MAX - 1).is_some());
    assert!(authority.resolve(&late, i64::MAX).is_none());
    assert_index_matches(&authority);
}

#[test]
fn a_resolve_sweeps_other_expired_sessions_and_a_mint_does_not() {
    let authority = authority();
    // Expired, never swept: revoke still finds it.
    let (stale, stale_expires) = authority.mint("t", &[], 0);
    let (_fresh, _) = authority.mint("t", &[], stale_expires + 10);
    assert!(authority.revoke(&stale));
    // Expired and swept by a resolve of a *different* bearer: revoke misses.
    let (a, a_expires) = authority.mint("t", &[], 0);
    let (b, _) = authority.mint("t", &[], 1);
    assert!(authority.resolve(&b, a_expires).is_some());
    assert!(!authority.revoke(&a));
    // A resolve whose `now` has not reached an expiry leaves it alone.
    let (c, c_expires) = authority.mint("t", &[], 0);
    assert!(authority.resolve("nobody", c_expires - 1).is_none());
    assert!(authority.revoke(&c));
    // A resolve for a later `now` sweeps an expired session even when the
    // bearer it was asked about is unknown.
    let (d, d_expires) = authority.mint("t", &[], 0);
    assert!(authority.resolve("", d_expires).is_none());
    assert!(!authority.revoke(&d));
    assert!(authority.resolve(&d, d_expires - 1).is_none());
    assert_index_matches(&authority);
}

#[test]
fn revoke_is_once_and_independent() {
    let authority = authority();
    let (one, _) = authority.mint("t", &[], 100);
    let (two, _) = authority.mint("t", &[], 100);
    assert!(authority.revoke(&one));
    assert!(!authority.revoke(&one));
    assert!(authority.resolve(&one, 101).is_none());
    assert!(authority.resolve(&two, 101).is_some());
    assert!(!authority.revoke("koru_api_unknown"));
    assert!(!authority.revoke(""));
    // Restart: a new authority knows no earlier bearer.
    assert!(SessionAuthority::new(POLICY).resolve(&two, 101).is_none());
    assert_index_matches(&authority);
}

#[test]
fn a_poisoned_table_refuses_resolve_and_revoke_and_mint_panics() {
    let authority = Arc::new(authority());
    let (token, _) = authority.mint("t", &[], 100);
    let poisoner = Arc::clone(&authority);
    let _ = std::thread::spawn(move || {
        let _held = poisoner.sessions.lock().unwrap();
        panic!("poison the session table");
    })
    .join();
    assert!(authority.resolve(&token, 101).is_none());
    assert!(!authority.revoke(&token));
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        authority.mint("t", &[], 100)
    }))
    .unwrap_err();
    let message = panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap();
    assert_eq!(message, "gateway sessions: PoisonError { .. }");
}

/// The table before the expiry index: one map, swept by a full `retain` on
/// every resolve. Kept here as the oracle the indexed table must match.
#[derive(Default)]
struct RetainModel {
    sessions: HashMap<String, i64>,
}

impl RetainModel {
    fn mint(&mut self, bearer: &str, expires: i64) {
        self.sessions.insert(bearer.to_owned(), expires);
    }

    fn resolve(&mut self, bearer: &str, now: i64) -> bool {
        self.sessions.retain(|_, expires| *expires > now);
        self.sessions.contains_key(bearer)
    }

    fn revoke(&mut self, bearer: &str) -> bool {
        self.sessions.remove(bearer).is_some()
    }
}

/// **The expiry index answers exactly what a full sweep answered.** A fixed
/// pseudo-random sequence of mints, resolves (including unknown bearers and a
/// clock that jumps forward and steps back) and revokes, run against the
/// table and against the old `retain` table; every answer and the final live
/// set must agree.
#[test]
fn the_expiry_index_answers_exactly_as_a_full_sweep_did() {
    let authority = authority();
    let mut model = RetainModel::default();
    let mut bearers: Vec<String> = Vec::new();
    let mut expiries: Vec<i64> = Vec::new();
    let mut seed: u64 = 0x5eed_0f_a07b;
    let mut next = move |bound: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % bound
    };
    let mut now: i64 = 1_000;
    for _ in 0..20_000 {
        match next(10) {
            0..=2 => {
                let (bearer, expires) = authority.mint("t", &[], now);
                model.mint(&bearer, expires);
                bearers.push(bearer);
                expiries.push(expires);
            }
            3..=6 => {
                let bearer = if bearers.is_empty() || next(8) == 0 {
                    "koru_api_unknown".to_owned()
                } else {
                    bearers[next(bearers.len() as u64) as usize].clone()
                };
                assert_eq!(
                    authority.resolve(&bearer, now).is_some(),
                    model.resolve(&bearer, now),
                    "resolve at {now}"
                );
            }
            7 if !bearers.is_empty() => {
                let bearer = bearers[next(bearers.len() as u64) as usize].clone();
                assert_eq!(authority.revoke(&bearer), model.revoke(&bearer));
            }
            _ => {
                // Often onto a minted expiry or either side of it, so the
                // `>` boundary is exercised; otherwise mostly forward by up
                // to a third of a TTL, and sometimes back.
                let step = next(TTL as u64 / 3) as i64;
                now = if !expiries.is_empty() && next(3) == 0 {
                    let expiry = expiries[next(expiries.len() as u64) as usize];
                    expiry + next(3) as i64 - 1
                } else if next(6) == 0 {
                    now.saturating_sub(step)
                } else {
                    now.saturating_add(step)
                };
            }
        }
    }
    for bearer in &bearers {
        assert_eq!(authority.revoke(bearer), model.revoke(bearer));
    }
    assert_index_matches(&authority);
    assert!(authority.sessions.lock().unwrap().by_hash.is_empty());
}

/// Resolve latency against the number of live sessions. Run with
/// `cargo test -p koru-auth-core --lib session::tests::resolve_latency -- --ignored --nocapture`.
#[test]
#[ignore = "timing measurement, not a check"]
fn resolve_latency() {
    for live in [10usize, 1_000, 10_000] {
        let authority = authority();
        let mut bearers = Vec::with_capacity(live);
        for _ in 0..live {
            bearers.push(authority.mint("t", &[], 0).0);
        }
        let iterations = 2_000;
        for bearer in bearers.iter().take(100) {
            assert!(authority.resolve(bearer, 1).is_some());
        }
        let start = std::time::Instant::now();
        for index in 0..iterations {
            let bearer = &bearers[index % live];
            assert!(authority.resolve(bearer, 1).is_some());
        }
        let hit = start.elapsed() / iterations as u32;
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            assert!(authority.resolve("koru_api_unknown", 1).is_none());
        }
        let miss = start.elapsed() / iterations as u32;
        println!("P5 resolve latency: live={live} hit={hit:?} miss={miss:?}");
    }
}
