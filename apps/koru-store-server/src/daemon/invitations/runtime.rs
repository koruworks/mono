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
        let store = read_state.store.lock().map_err(|_| refused())?;
        Ok::<_, Error>(
            store
                .workspaces()?
                .into_iter()
                .filter_map(|workspace| {
                    store
                        .has_shared_authority(workspace.id)
                        .ok()
                        .filter(|shared| *shared)
                        .map(|_| workspace.id)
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
    let mut dials = tokio::task::JoinSet::new();
    let mut dial_live = std::collections::HashMap::<
        tokio::task::Id,
        (live::session::Key, Arc<authority::Lifetime>),
    >::new();
    let mut dialing = std::collections::BTreeSet::<live::session::Key>::new();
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
            }
            retried = retries.changed() => {
                if retried.is_err() { break; }
                retries.borrow_and_update();
                if listener.is_none() { register = true; }
                recover_everything = true;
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
                    let _ = join::execute(state, local, work, lifetime).await;
                    (profile, operation)
                });
                outgoing_live.insert(task.id(), held);
            }
            work = live_work.recv(), if dials.len() < 8 => {
                let Some(work) = work else { break; };
                let key = live::session::key_of(&work);
                // One outgoing attempt per pair, and none while a session for
                // the pair is held; a simultaneous incoming one is settled
                // when both reach Ready.
                if dialing.contains(&key) || live.is_ready(&key) { continue; }
                let Some(state) = state.upgrade() else { break; };
                dialing.insert(key);
                let lifetime = authority::Lifetime::new();
                let task = dials.spawn(live::session::attempt(state, local.clone(), work, 0, lifetime.clone()));
                dial_live.insert(task.id(), (key, lifetime));
            }
            ended = dials.join_next_with_id(), if !dials.is_empty() => {
                match ended {
                    Some(Ok((id, (work, attempt, result)))) => {
                        let key = live::session::key_of(&work);
                        dial_live.remove(&id);
                        match result {
                            Ok(session) => { dialing.remove(&key); live.dialed(true); live.install(session, &mut held); }
                            Err(failure) if live::session::retry(&failure, attempt) && !*stop.borrow() => {
                                if let Some(state) = state.upgrade() {
                                    let lifetime = authority::Lifetime::new();
                                    let task = dials.spawn(live::session::attempt(state, local.clone(), work, attempt + 1, lifetime.clone()));
                                    dial_live.insert(task.id(), (key, lifetime));
                                } else { dialing.remove(&key); live.dialed(false); }
                            }
                            Err(_) => { dialing.remove(&key); live.dialed(false); }
                        }
                    }
                    Some(Err(error)) => { if let Some((key, lifetime)) = dial_live.remove(&error.id()) { lifetime.cancel(); dialing.remove(&key); live.dialed(false); } }
                    None => {}
                }
            }
            session = ready.recv() => { if let Some(session) = session { live.install(session, &mut held); } }
            ended = held.join_next(), if !held.is_empty() => {
                if let Some(Ok((key, serial))) = ended { live.ended(key, serial); }
            }
            ended = outgoing.join_next_with_id(), if !outgoing.is_empty() => {
                match ended {
                    Some(Ok((id, _))) => { outgoing_live.remove(&id); }
                    Some(Err(error)) => { if let Some(lifetime) = outgoing_live.remove(&error.id()) { lifetime.cancel(); } }
                    None => {}
                }
            }
        }
    }
    listening.store(false, Ordering::Release);
    drop(listener);
    sessions.cancel();
    live.cancel_all();
    for (_, lifetime) in dial_live.values() {
        lifetime.cancel();
    }
    joins.close();
    for lifetime in outgoing_live.values() {
        lifetime.cancel();
    }
    registrations.abort_all();
    // Recovery observes the same stop watch. Await its blocking snapshot
    // rather than detaching that job with an abort, then cancel any reply wait.
    while sessions.tasks.join_next().await.is_some() {}
    while sessions.drains.join_next().await.is_some() {}
    while registrations.join_next().await.is_some() {}
    while recovery.join_next().await.is_some() {}
    // Do not abort outgoing futures: each owns bounded awaited blocking turns
    // that must finish before dispatcher shutdown. Cancellation fences effects.
    while outgoing.join_next().await.is_some() {}
    // Each attempt ends at its deadline at the latest; a held session ends as
    // soon as its owner let go above.
    while dials.join_next().await.is_some() {}
    drop(owner);
    while let Ok(session) = ready.try_recv() {
        drop(session);
    }
    while held.join_next().await.is_some() {}
    while let Ok(work) = joins.try_recv() {
        drop(work);
    }
}
