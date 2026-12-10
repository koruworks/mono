// SPDX-License-Identifier: MPL-2.0

//! One Store-owned registration and bounded session set. Readiness events only
//! request a fresh durable outbox check; they are never authorization evidence.
use super::*;
use koru_network_edge::collaborator::CollaboratorError;
use std::sync::atomic::{AtomicBool, Ordering};

async fn recover_all(
    state: &Weak<AppState>,
    local: &Arc<LocalAuthority>,
    admission: &Arc<crate::daemon::first_share::LocalAdmission>,
    client: &crate::daemon::StoreWorkerClient,
    stop: tokio::sync::watch::Receiver<bool>,
) {
    let Some(state) = state.upgrade() else {
        return;
    };
    let read_state = state.clone();
    let workspaces = tokio::task::spawn_blocking(move || {
        // One turn names every workspace's storage; each file is looked at
        // after it, outside the Store, so a restart with many workspaces the
        // Store does not hold open keeps nobody else waiting.
        let looks = {
            let store = read_state.store.lock().map_err(|_| refused())?;
            store
                .workspaces()?
                .into_iter()
                .map(|workspace| {
                    (
                        workspace.id,
                        store.prepare_shared_authority_look(workspace.id),
                    )
                })
                .collect::<Vec<_>>()
        };
        Ok::<_, Error>(
            looks
                .into_iter()
                .filter_map(|(workspace, look)| {
                    look.and_then(|look| look())
                        .ok()
                        .filter(|shared| *shared)
                        .map(|_| workspace)
                })
                .collect::<Vec<_>>(),
        )
    })
    .await;
    let Ok(Ok(workspaces)) = workspaces else {
        return;
    };
    for workspace in workspaces {
        if *stop.borrow() {
            break;
        }
        let _ = claims::recover_workspace_owned(
            &state,
            local,
            admission.clone(),
            client.clone(),
            workspace,
            Some(stop.clone()),
        )
        .await;
    }
}

const REGISTRATION_BACKOFF_MS: [u64; 4] = [0, 250, 1000, 3000];

/// How often the live scan reads the governance position of every shared
/// workspace held here (one cheap Store turn; a capture only where it moved).
const LIVE_SCAN: std::time::Duration = std::time::Duration::from_secs(1);
/// How often the live scan lists the workspaces again without a hint
/// (catalog change, local authority change, a finished Join).
const LIVE_LIST: std::time::Duration = std::time::Duration::from_secs(10);
/// The wait before dialing a member again after a failed attempt or a lost
/// session: the n-th failure waits the n-th entry, then the last.
const LIVE_BACKOFF_S: [u64; 6] = [1, 2, 5, 10, 30, 60];
/// The side with the higher endpoint waits this long before its first dial,
/// so the two sides of a pair rarely open at the same time.
const LIVE_HIGHER_FIRST: std::time::Duration = std::time::Duration::from_secs(3);
/// Outgoing live attempts in flight at once.
const LIVE_DIALS: usize = 8;

/// Whether this side dials members on its own. Tests turn it off to drive
/// sessions by hand.
fn live_auto(live: &live::session::Shared) -> bool {
    #[cfg(test)]
    if live.hooks.manual.load(Ordering::SeqCst) {
        return false;
    }
    #[cfg(not(test))]
    let _ = live;
    join::require_internal_foreign_governance().is_ok()
}

/// One outgoing live attempt the runtime owns: its pair, its lifetime and
/// the switch that ends it at once.
struct Dial {
    key: live::session::Key,
    lifetime: Arc<authority::Lifetime>,
    cancel: tokio::sync::watch::Sender<bool>,
}

impl Dial {
    fn end(&self) {
        self.lifetime.cancel();
        self.cancel.send_replace(true);
    }
}
async fn register_cycle(
    port: Arc<dyn koru_network_edge::collaborator::CollaboratorPort>,
) -> Option<koru_network_edge::collaborator::CollaboratorListener> {
    for delay in REGISTRATION_BACKOFF_MS {
        if delay != 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        if let Ok(listener) = port.listen().await {
            return Some(listener);
        }
    }
    None
}

struct Sessions {
    tasks: tokio::task::JoinSet<Option<WorkspaceId>>,
    live: std::collections::HashMap<tokio::task::Id, Arc<authority::Lifetime>>,
    drains: tokio::task::JoinSet<()>,
}
impl Sessions {
    fn cancel(&mut self) {
        for lifetime in std::mem::take(&mut self.live).into_values() {
            lifetime.cancel();
            self.drains.spawn_blocking(move || lifetime.drain());
        }
        self.tasks.abort_all();
    }
}
impl Drop for Sessions {
    fn drop(&mut self) {
        for lifetime in self.live.values() {
            lifetime.cancel();
        }
        self.tasks.abort_all();
        self.drains.abort_all();
    }
}

pub(super) async fn serve(
    state: Weak<AppState>,
    local: Arc<LocalAuthority>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
    client: crate::daemon::StoreWorkerClient,
    listening: Arc<AtomicBool>,
    mut retries: tokio::sync::watch::Receiver<u64>,
    mut stop: tokio::sync::watch::Receiver<bool>,
    mut joins: tokio::sync::mpsc::Receiver<join::Work>,
    mut live_work: tokio::sync::mpsc::Receiver<live::session::Initiate>,
    live: Arc<live::session::Shared>,
    offline: super::Offline,
) {
    struct Clear(Arc<AtomicBool>);
    impl Drop for Clear {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _clear = Clear(listening.clone());
    let Some(port) = state.upgrade().and_then(|state| state.collaborator_port()) else {
        return;
    };
    let mut changes = local.changes();
    changes.borrow_and_update();
    retries.borrow_and_update();
    let mut catalog = match state.upgrade() {
        Some(state) => state.subscribe_catalog_changes(),
        None => return,
    };
    catalog.borrow_and_update();
    let mut listener: Option<koru_network_edge::collaborator::CollaboratorListener> = None;
    let mut registrations = tokio::task::JoinSet::new();
    let mut recovery = tokio::task::JoinSet::new();
    let mut sessions = Sessions {
        tasks: tokio::task::JoinSet::new(),
        live: Default::default(),
        drains: tokio::task::JoinSet::new(),
    };
    let mut register = true;
    let mut recover_everything = true;
    let mut pending = std::collections::BTreeSet::new();
    let mut outgoing = tokio::task::JoinSet::new();
    let mut outgoing_live =
        std::collections::HashMap::<tokio::task::Id, Arc<authority::Lifetime>>::new();
    // Live sessions: this loop is their one owner. Handshakes on either side
    // hand Ready sessions here; at most one is held per workspace and peer.
    let (owner, mut ready) = live::session::Owner::new(live.clone());
    let mut held = tokio::task::JoinSet::new();
    let mut promotions = tokio::task::JoinSet::new();
    let mut dials = tokio::task::JoinSet::new();
    let mut dial_live = std::collections::HashMap::<tokio::task::Id, Dial>::new();
    let mut dialing = std::collections::BTreeSet::<live::session::Key>::new();
    // The live scan: which shared workspaces are held here, each one's
    // members, the known endpoints the channel was last given, and when each
    // pair may be dialed again.
    let mut scans = tokio::task::JoinSet::new();
    let mut shared_workspaces = Vec::<WorkspaceId>::new();
    let mut list_due = true;
    let mut listed_at = tokio::time::Instant::now();
    let mut supplied: Option<Vec<koru_device::ReplicationEndpointId>> = None;
    let mut backoff =
        std::collections::HashMap::<live::session::Key, (usize, tokio::time::Instant)>::new();
    let mut tick = tokio::time::interval(LIVE_SCAN);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if *stop.borrow() {
            break;
        }
        if register && listener.is_none() && registrations.is_empty() {
            register = false;
            registrations.spawn(register_cycle(port.clone()));
        }
        if recovery.is_empty() && (recover_everything || !pending.is_empty()) {
            let all = std::mem::take(&mut recover_everything);
            let workspaces = std::mem::take(&mut pending);
            let state = state.clone();
            let local = local.clone();
            let admission = admission.clone();
            let client = client.clone();
            let stop = stop.clone();
            recovery.spawn(async move {
                if all {
                    recover_all(&state, &local, &admission, &client, stop).await;
                } else if let Some(state) = state.upgrade() {
                    for workspace in workspaces {
                        if *stop.borrow() {
                            break;
                        }
                        let _ = claims::recover_workspace_owned(
                            &state,
                            &local,
                            admission.clone(),
                            client.clone(),
                            workspace,
                            Some(stop.clone()),
                        )
                        .await;
                    }
                }
            });
        }
        tokio::select! {
            stopped = stop.changed() => { if stopped.is_err() || *stop.borrow() { break; } }
            registered = registrations.join_next(), if !registrations.is_empty() => {
                if let Some(Ok(Some(held))) = registered {
                    listener = Some(held); listening.store(true, Ordering::Release); register = false;
                    list_due = true;
                }
                // Exhaustion stays unavailable until a fresh readiness hint
                // or explicit managed local retry, never a periodic loop.
            }
            incoming = async { listener.as_mut().expect("guarded listener").accept().await }, if listener.is_some() => match incoming {
                Ok(transport) => {
                    let deadline = tokio::time::Instant::now() + protocol::DEADLINE;
                        if sessions.tasks.len() + sessions.drains.len() >= 8 { transport.cancel(); continue; }
                    let Some(state) = state.upgrade() else { break; };
                    let local = local.clone(); let admission = admission.clone(); let client = client.clone(); let owner = owner.clone();
                        let lifetime = authority::Lifetime::new(); let held = lifetime.clone();
                    let task = sessions.tasks.spawn(async move { channel::handle(state, local, admission, client, transport, deadline, lifetime, owner).await });
                    sessions.live.insert(task.id(), held);
                }
                Err(CollaboratorError::RegistrationLost) => {
                    listening.store(false, Ordering::Release); listener = None; sessions.cancel(); live.cancel_all(); register = true;
                    // Every live dial ends with the registration; the scan
                    // dials again once it is back, without waiting out old
                    // back-offs. The channel forgot the known set.
                    for dial in dial_live.values() { dial.end(); }
                    backoff.clear();
                    supplied = None;
                }
                // One transport canceled before its taken marker is not
                // loss of the registration and cannot stop other callers.
                Err(_) => {}
            },
            changed = changes.changed() => {
                if changed.is_err() { break; }
                changes.borrow_and_update();
                for lifetime in outgoing_live.values() { lifetime.cancel(); }
                recover_everything = true; if listener.is_none() { register = true; }
                list_due = true;
                live.hint();
            }
            retried = retries.changed() => {
                if retried.is_err() { break; }
                retries.borrow_and_update();
                if listener.is_none() { register = true; }
                recover_everything = true;
                list_due = true;
            }
            () = live.wake.notified() => {
                // An accepted change: scan now, so the rosters and known
                // endpoints follow at once.
                tick.reset_immediately();
            }
            listed = catalog.changed() => {
                if listed.is_err() { break; }
                catalog.borrow_and_update();
                list_due = true;
            }
            _ = tick.tick() => {
                if listener.is_some() && scans.is_empty() && join::require_internal_foreign_governance().is_ok() {
                    if let Some(state) = state.upgrade() {
                        let list = list_due || listed_at.elapsed() >= LIVE_LIST;
                        if list { list_due = false; listed_at = tokio::time::Instant::now(); }
                        // A Store that shares nothing only lists, now and then.
                        if list || !shared_workspaces.is_empty() {
                            // A workspace held offline is not read every
                            // second; a listing still sees it, and the scan
                            // below holds it out.
                            let held = held_offline(&offline);
                            let known: Vec<WorkspaceId> = shared_workspaces.iter().copied().filter(|workspace| !held.contains(workspace)).collect();
                            scans.spawn(live::session::scan(state, local.clone(), live.clone(), known, list));
                        }
                    }
                }
                if let Some(state) = state.upgrade() {
                    schedule(&state, &local, &live, &listener, &mut dials, &mut dial_live, &mut dialing, &mut backoff);
                }
            }
            scanned = scans.join_next(), if !scans.is_empty() => {
                if let Some(Ok(mut scan)) = scanned {
                    if let Some(listed) = scan.listed.take() { shared_workspaces = listed; }
                    // Working offline: no roster for a workspace held
                    // offline, so its sessions end, nobody is dialed and a
                    // member's Begin is refused, until it is let go.
                    scan.hold_offline(&held_offline(&offline), &live);
                    let applied = live.apply(&scan);
                    if let Some(state) = state.upgrade() {
                        for moved in live.take_reauthorize() {
                            state.reauthorize_workspace_rooms(moved);
                        }
                    }
                    if applied {
                        // A dial to a pair that is no longer a membership
                        // here ends now, not at its deadline; its back-off
                        // goes with it.
                        for dial in dial_live.values() {
                            if scan.ends(&dial.key) { dial.end(); }
                        }
                        backoff.retain(|key, _| live.names(key));
                    }
                    if join::require_internal_foreign_governance().is_ok() {
                        let known = live.known();
                        // Nothing to say until there is a member: a Store
                        // that shares nothing never sends a set.
                        let silent = supplied.is_none() && known.is_empty();
                        if !silent && supplied.as_ref() != Some(&known) && port.set_known_endpoints(known.clone()).is_ok() {
                            #[cfg(test)]
                            { *live.hooks.known.lock().unwrap() = Some(known.clone()); }
                            supplied = Some(known);
                        }
                    }
                    if let Some(state) = state.upgrade() {
                        schedule(&state, &local, &live, &listener, &mut dials, &mut dial_live, &mut dialing, &mut backoff);
                    }
                    #[cfg(test)]
                    live.hooks.scans.fetch_add(1, Ordering::SeqCst);
                }
            }
            ended = sessions.tasks.join_next_with_id(), if !sessions.tasks.is_empty() => {
                match ended {
                    Some(Ok((id, workspace))) => { sessions.live.remove(&id); if let Some(workspace) = workspace { pending.insert(workspace); } }
                        Some(Err(error)) => { if let Some(lifetime) = sessions.live.remove(&error.id()) { lifetime.cancel(); sessions.drains.spawn_blocking(move || lifetime.drain()); } }
                    None => {}
                }
            }
            _ = recovery.join_next(), if !recovery.is_empty() => {}
                _ = sessions.drains.join_next(), if !sessions.drains.is_empty() => {}
            work = joins.recv(), if outgoing.len() < 8 => {
                let Some(work) = work else { break; };
                let Some(state) = state.upgrade() else { break; };
                let local = local.clone();
                let lifetime = authority::Lifetime::new(); let held = lifetime.clone();
                let task = outgoing.spawn(async move {
                    let profile = work.profile; let operation = work.operation;
                    // The app only sees "retry"; why this attempt stopped is
                    // read from the log (code and the Store's words, no names).
                    if let Err(error) = join::execute(state, local, work, lifetime).await {
                        tracing::warn!(target: "koru::collaboration", %operation, code = error.code().as_str(), reason = error.message(), "a Join attempt stopped");
                    }
                    (profile, operation)
                });
                outgoing_live.insert(task.id(), held);
            }
            work = live_work.recv(), if dials.len() < LIVE_DIALS => {
                let Some(work) = work else { break; };
                let key = live::session::key_of(&work);
                // One outgoing attempt per pair, and none while a session for
                // the pair is held; a simultaneous incoming one is settled
                // when both reach Ready.
                if dialing.contains(&key) || live.is_ready(&key) { continue; }
                let Some(state) = state.upgrade() else { break; };
                spawn_dial(state, &local, &live, work, 0, None, &mut dials, &mut dial_live, &mut dialing);
            }
            ended = dials.join_next_with_id(), if !dials.is_empty() => {
                match ended {
                    Some(Ok((id, (work, attempt, result)))) => {
                        let key = live::session::key_of(&work);
                        let dial = dial_live.remove(&id);
                        if let Err(failure) = &result {
                            // Why a member could not be reached, once a
                            // minute per reason: the next failure to
                            // reconnect is read from the log (no names).
                            let why = match failure {
                                live::session::Failure::Unreachable => "unreachable",
                                live::session::Failure::Refused => "refused",
                            };
                            if live::session::once_a_minute(why) {
                                tracing::info!(target: "koru::collaboration", workspace = %key.0, why, attempt, "dialing a member did not open a live session");
                            }
                        }
                        match result {
                            Ok(session) => {
                                dialing.remove(&key); backoff.remove(&key); live.dialed(true);
                                live.install(session, &state, &local, &mut held, &mut promotions);
                            }
                            Err(failure) if live::session::retry(&failure, attempt) && !*stop.borrow()
                                && dial.as_ref().is_some_and(|dial| !*dial.cancel.borrow()) => {
                                if let Some(state) = state.upgrade() {
                                    spawn_dial(state, &local, &live, work, attempt + 1, dial, &mut dials, &mut dial_live, &mut dialing);
                                } else { dialing.remove(&key); live.dialed(false); }
                            }
                            Err(_) => {
                                dialing.remove(&key); live.dialed(false);
                                // A dial this side ended (a lost registration,
                                // a removed member) earns no back-off.
                                if !dial.as_ref().is_some_and(|dial| *dial.cancel.borrow()) {
                                    failed(&live, &mut backoff, key);
                                }
                            }
                        }
                    }
                    Some(Err(error)) => { if let Some(dial) = dial_live.remove(&error.id()) { dial.end(); dialing.remove(&dial.key); live.dialed(false); } }
                    None => {}
                }
            }
            session = ready.recv() => { if let Some(session) = session { live.install(session, &state, &local, &mut held, &mut promotions); } }
            ended = held.join_next(), if !held.is_empty() => {
                if let Some(Ok((key, serial, told))) = ended {
                    live.ended(key, serial);
                    let now = tokio::time::Instant::now();
                    if told {
                        // The peer said the membership is over: the longest
                        // back-off, then the roster decides.
                        let last = LIVE_BACKOFF_S.len() - 1;
                        backoff.insert(key, (last + 1, now + backoff_wait(&live, last)));
                    } else {
                        // A lost session is dialed again after the first
                        // back-off, not at once: a peer that keeps dropping it
                        // cannot make this side spin.
                        backoff.entry(key).or_insert((1, now + backoff_wait(&live, 0)));
                    }
                }
            }
            promoted = promotions.join_next(), if !promotions.is_empty() => {
                if let Some(Ok((key, serial))) = promoted { live.promote(key, serial); }
            }
            ended = outgoing.join_next_with_id(), if !outgoing.is_empty() => {
                match ended {
                    Some(Ok((id, _))) => { outgoing_live.remove(&id); }
                    Some(Err(error)) => { if let Some(lifetime) = outgoing_live.remove(&error.id()) { lifetime.cancel(); } }
                    None => {}
                }
                // A finished Join may have added a shared workspace.
                list_due = true;
                live.hint();
            }
        }
    }
    listening.store(false, Ordering::Release);
    drop(listener);
    sessions.cancel();
    live.cancel_all();
    // Every live dial ends now, its open and signer wait included: stopping
    // does not wait out a handshake deadline.
    for dial in dial_live.values() {
        dial.end();
    }
    joins.close();
    for lifetime in outgoing_live.values() {
        lifetime.cancel();
    }
    registrations.abort_all();
    promotions.abort_all();
    // Recovery observes the same stop watch. Await its blocking snapshot
    // rather than detaching that job with an abort, then cancel any reply wait.
    while sessions.tasks.join_next().await.is_some() {}
    while sessions.drains.join_next().await.is_some() {}
    while registrations.join_next().await.is_some() {}
    while recovery.join_next().await.is_some() {}
    while scans.join_next().await.is_some() {}
    while promotions.join_next().await.is_some() {}
    // Do not abort outgoing futures: each owns bounded awaited blocking turns
    // that must finish before dispatcher shutdown. Cancellation fences effects.
    while outgoing.join_next().await.is_some() {}
    while dials.join_next().await.is_some() {}
    drop(owner);
    while let Ok(session) = ready.try_recv() {
        drop(session);
    }
    while held.join_next().await.is_some() {}
    // Every session has ended; a Store turn one of them left running
    // finishes before the stop is done (bounded: a turn is milliseconds).
    live::session::turns_ended(std::time::Duration::from_secs(5)).await;
    while let Ok(work) = joins.try_recv() {
        drop(work);
    }
}

type Dials = tokio::task::JoinSet<(
    live::session::Initiate,
    usize,
    std::result::Result<live::session::Ready, live::session::Failure>,
)>;

/// Start one outgoing live attempt (or the next attempt of the same dial).
#[allow(clippy::too_many_arguments)]
fn spawn_dial(
    state: Arc<AppState>,
    local: &Arc<LocalAuthority>,
    live: &Arc<live::session::Shared>,
    work: live::session::Initiate,
    attempt: usize,
    previous: Option<Dial>,
    dials: &mut Dials,
    dial_live: &mut std::collections::HashMap<tokio::task::Id, Dial>,
    dialing: &mut std::collections::BTreeSet<live::session::Key>,
) {
    let key = live::session::key_of(&work);
    let cancel = match previous {
        Some(previous) => previous.cancel,
        None => tokio::sync::watch::channel(false).0,
    };
    let lifetime = authority::Lifetime::new();
    let task = dials.spawn(live::session::attempt(
        state,
        local.clone(),
        live.clone(),
        work,
        attempt,
        lifetime.clone(),
        cancel.subscribe(),
    ));
    dialing.insert(key);
    dial_live.insert(
        task.id(),
        Dial {
            key,
            lifetime,
            cancel,
        },
    );
}

/// The workspaces held offline now (a poisoned lock holds none).
fn held_offline(offline: &super::Offline) -> std::collections::BTreeSet<WorkspaceId> {
    offline.lock().map(|held| held.clone()).unwrap_or_default()
}

/// The `n`-th back-off: the n-th entry, then the last.
fn backoff_wait(live: &live::session::Shared, n: usize) -> std::time::Duration {
    let wait = std::time::Duration::from_secs(LIVE_BACKOFF_S[n.min(LIVE_BACKOFF_S.len() - 1)]);
    #[cfg(test)]
    if let Some(longest) = *live.hooks.longest_backoff.lock().unwrap() {
        return wait.min(longest);
    }
    #[cfg(not(test))]
    let _ = live;
    wait
}

/// A dial ended without a session: the pair waits its next back-off.
fn failed(
    live: &live::session::Shared,
    backoff: &mut std::collections::HashMap<live::session::Key, (usize, tokio::time::Instant)>,
    key: live::session::Key,
) {
    let failures = backoff.get(&key).map_or(0, |(failures, _)| *failures);
    backoff.insert(
        key,
        (
            failures + 1,
            tokio::time::Instant::now() + backoff_wait(live, failures),
        ),
    );
}

/// Dial every member of every shared workspace held here that has no
/// session, is not being dialed and is past its back-off. Internal builds
/// only, and only while registered.
#[allow(clippy::too_many_arguments)]
fn schedule(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    live: &Arc<live::session::Shared>,
    listener: &Option<koru_network_edge::collaborator::CollaboratorListener>,
    dials: &mut Dials,
    dial_live: &mut std::collections::HashMap<tokio::task::Id, Dial>,
    dialing: &mut std::collections::BTreeSet<live::session::Key>,
    backoff: &mut std::collections::HashMap<live::session::Key, (usize, tokio::time::Instant)>,
) {
    if listener.is_none() || !live_auto(live) {
        return;
    }
    let now = tokio::time::Instant::now();
    for want in live.wanted() {
        if dials.len() >= LIVE_DIALS {
            break;
        }
        if dialing.contains(&want.key) {
            continue;
        }
        let (_, due) = *backoff.entry(want.key).or_insert_with(|| {
            (
                0,
                if want.lower {
                    now
                } else {
                    now + LIVE_HIGHER_FIRST
                },
            )
        });
        if due > now {
            continue;
        }
        spawn_dial(
            state.clone(),
            local,
            live,
            live::session::Initiate {
                workspace: want.key.0,
                peer: want.key.1,
                address: want.address,
            },
            0,
            None,
            dials,
            dial_live,
            dialing,
        );
    }
}
