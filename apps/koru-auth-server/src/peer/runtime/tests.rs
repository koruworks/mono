// SPDX-License-Identifier: MPL-2.0

//! Whole runtimes over an in-memory network: two members' auths with no
//! Store keep each other's membership in step on their own; dialing backs
//! off; an offline workspace is left alone.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use koru_auth_core::governance::fixtures::{fact, member, profile};
use koru_auth_core::governance::{Action, Expected, Generation, Role, SignedFact, SignedGenesis};
use koru_auth_worker::Offer;

use super::*;
use crate::RootAuth;
use crate::peer::testing::{Set, Signer, admission, device, endpoint, pair, set, workspace};

/// Every device's inbox, by endpoint.
#[derive(Default)]
struct Network {
    inboxes: Mutex<BTreeMap<[u8; 32], mpsc::Sender<Box<dyn Transport>>>>,
}

/// One device's dialer onto the network.
struct Dial {
    network: Arc<Network>,
    me: [u8; 32],
    opens: AtomicUsize,
    reachable: AtomicBool,
}

impl Dialer for Dial {
    fn open(&self, endpoint: [u8; 32]) -> BoxFuture<'_, Option<Box<dyn Transport>>> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let inbox = self
            .reachable
            .load(Ordering::SeqCst)
            .then(|| self.network.inboxes.lock().unwrap().get(&endpoint).cloned())
            .flatten();
        let me = self.me;
        Box::pin(async move {
            let inbox = inbox?;
            let (local, remote) = pair(me, endpoint);
            inbox.send(Box::new(remote)).await.ok()?;
            Some(Box::new(local) as Box<dyn Transport>)
        })
    }
    fn set_known(&self, _: Vec<[u8; 32]>) {}
}

fn fast() -> Pace {
    Pace {
        scan: Duration::from_millis(20),
        backoff: [10, 20, 50, 100, 200, 400].map(Duration::from_millis),
        higher_first: Duration::from_millis(50),
        session: Timing {
            idle: Duration::from_millis(200),
            silence: Duration::from_secs(5),
            recheck: Duration::from_millis(10),
            answer: Duration::from_secs(2),
        },
    }
}

struct Node {
    auth: Arc<RootAuth>,
    dial: Arc<Dial>,
    offline: watch::Sender<Arc<BTreeSet<WorkspaceId>>>,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

fn node(network: &Arc<Network>, n: u128, g: &SignedGenesis, held: &Set, pace: Pace) -> Node {
    let auth = device(n, g, held);
    let (inbox, incoming) = mpsc::channel(8);
    network.inboxes.lock().unwrap().insert(endpoint(n), inbox);
    let dial = Arc::new(Dial {
        network: network.clone(),
        me: endpoint(n),
        opens: AtomicUsize::new(0),
        reachable: AtomicBool::new(true),
    });
    let (offline, offline_rx) = watch::channel(Arc::new(BTreeSet::new()));
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(run(
        auth.clone(),
        Host {
            dialer: dial.clone(),
            signer: Signer::of(n),
            offline: offline_rx,
            incoming,
            config: Config { internal: true },
            pace,
        },
        stopped,
    ));
    Node {
        auth,
        dial,
        offline,
        stop,
        task,
    }
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < until, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn holds(auth: &RootAuth, g: &SignedGenesis, fact: &SignedFact) -> bool {
    auth.view(g.body.basis.workspace)
        .is_some_and(|view| view.facts.contains_key(&fact.id().unwrap()))
}

fn committed(auth: &RootAuth, g: &SignedGenesis, held: &Set, facts: &[&SignedFact]) -> Set {
    let mut next = held.clone();
    for fact in facts {
        next.1.insert(fact.id().unwrap(), (*fact).clone());
    }
    auth.union(g, &next.0, &next.1, Offer::Committed).unwrap();
    next
}

/// P17's shape with no Store at all: a change made on one member's device
/// reaches the other member's auth through auth's own sessions, and a
/// removal reaches the removed member.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_members_auths_keep_membership_in_step_on_their_own() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let base = set(&[1, 2], &[&two]);
    let network = Arc::new(Network::default());
    let owner = node(&network, 1, &g, &base, fast());
    let editor = node(&network, 2, &g, &base, fast());
    let named = fact(&g, 1, Generation::Initial, &[], member("Owner"));
    let after = committed(&owner.auth, &g, &base, &[&named]);
    eventually("the Owner's name reaches the editor's auth", || {
        holds(&editor.auth, &g, &named)
    })
    .await;
    let removal = fact(
        &g,
        1,
        Generation::Initial,
        &[two.id().unwrap()],
        Action::Remove {
            target: profile(2),
            expected: Expected {
                generation: Generation::Granted(two.id().unwrap()),
                predecessor: Some(two.id().unwrap()),
            },
        },
    );
    committed(&owner.auth, &g, &after, &[&removal]);
    eventually("the removal reaches the removed member's auth", || {
        holds(&editor.auth, &g, &removal)
    })
    .await;
    assert_eq!(
        editor.auth.members(g.body.basis.workspace).unwrap().len(),
        1
    );
    for node in [owner, editor] {
        node.stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(5), node.task)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn an_unreachable_member_is_dialed_ever_more_slowly() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let base = set(&[1, 2], &[&two]);
    let network = Arc::new(Network::default());
    // The production pace, on a paused clock.
    let owner = node(&network, 1, &g, &base, Pace::default());
    owner.dial.reachable.store(false, Ordering::SeqCst);
    // The Owner's endpoint is the higher: its first dial waits 3 s, then
    // each failure waits 1, 2, 5 and 10 s: dials at 3, 4, 6 and 11 s.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(owner.dial.opens.load(Ordering::SeqCst), 0);
    tokio::time::sleep(Duration::from_millis(9000)).await;
    assert_eq!(owner.dial.opens.load(Ordering::SeqCst), 4);
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(owner.dial.opens.load(Ordering::SeqCst), 4);
    owner.stop.send_replace(true);
    owner.task.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offline_workspace_is_neither_dialed_nor_held() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let base = set(&[1, 2], &[&two]);
    let workspace = g.body.basis.workspace;
    let network = Arc::new(Network::default());
    let owner = node(&network, 1, &g, &base, fast());
    let editor = node(&network, 2, &g, &base, fast());
    // Offline on both sides from the start: nobody dials.
    let offline = Arc::new(BTreeSet::from([workspace]));
    owner.offline.send_replace(offline.clone());
    editor.offline.send_replace(offline);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let named = fact(&g, 1, Generation::Initial, &[], member("Owner"));
    committed(&owner.auth, &g, &base, &[&named]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!holds(&editor.auth, &g, &named));
    // Back online: the change crosses.
    owner.offline.send_replace(Arc::new(BTreeSet::new()));
    editor.offline.send_replace(Arc::new(BTreeSet::new()));
    eventually("the change crosses once back online", || {
        holds(&editor.auth, &g, &named)
    })
    .await;
    for node in [owner, editor] {
        node.stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(5), node.task)
            .await
            .unwrap()
            .unwrap();
    }
}
