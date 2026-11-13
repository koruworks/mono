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
                    let local = local.clone(); let admission = admission.clone(); let client = client.clone();
                        let lifetime = authority::Lifetime::new(); let held = lifetime.clone();
                    let task = sessions.tasks.spawn(async move { channel::handle(state, local, admission, client, transport, deadline, lifetime).await });
                    sessions.live.insert(task.id(), held);
                }
                Err(CollaboratorError::RegistrationLost) => {
                    listening.store(false, Ordering::Release); listener = None; sessions.cancel(); register = true;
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
    while let Ok(work) = joins.try_recv() {
        drop(work);
    }
}
