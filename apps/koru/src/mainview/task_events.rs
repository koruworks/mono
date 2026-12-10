// SPDX-License-Identifier: MPL-2.0

//! A single bounded task revision wait for the active workspace. The reply
//! is a wake only; task panels continue to ask the authoritative query.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use koru_core::WorkspaceId;
use koru_store_wire::tasks::{TaskRevision, WatchTasks};

type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Scope {
    workspace: WorkspaceId,
    client_epoch: u64,
    shared_epoch: Option<u64>,
}

#[derive(Default)]
struct Desired {
    scope: Option<Scope>,
    client: Option<koru_api_client::Client>,
    generation: u64,
    changed: bool,
    stopped: bool,
}

#[derive(Default)]
pub(super) struct TaskEvents {
    desired: Arc<(Mutex<Desired>, Condvar)>,
    wake: Option<Waker>,
    running: bool,
}

impl TaskEvents {
    pub(super) fn set_waker(&mut self, wake: Waker) {
        self.wake = Some(wake);
    }

    pub(super) fn live_for(&self, workspace: Option<WorkspaceId>) -> bool {
        let Some(workspace) = workspace else {
            return false;
        };
        let (mutex, _) = &*self.desired;
        let desired = mutex.lock().unwrap_or_else(|error| error.into_inner());
        desired
            .scope
            .is_some_and(|scope| scope.workspace == workspace)
    }

    pub(super) fn maintain(
        &mut self,
        workspace: Option<WorkspaceId>,
        shared_epoch: Option<u64>,
        client_epoch: u64,
        client: Option<koru_api_client::Client>,
    ) -> Option<WorkspaceId> {
        let (mutex, signal) = &*self.desired;
        let mut desired = mutex.lock().unwrap_or_else(|error| error.into_inner());
        let scope = workspace
            .filter(|_| client.is_some())
            .map(|workspace| Scope {
                workspace,
                client_epoch,
                shared_epoch,
            });
        if scope != desired.scope {
            desired.scope = scope;
            desired.client = client;
            desired.generation = desired.generation.wrapping_add(1);
            desired.changed = false;
            signal.notify_one();
        }
        let changed = std::mem::take(&mut desired.changed)
            .then(|| desired.scope.map(|scope| scope.workspace))
            .flatten();
        drop(desired);
        if !self.running
            && scope.is_some()
            && let Some(wake) = self.wake.clone()
        {
            let desired = self.desired.clone();
            self.running = std::thread::Builder::new()
                .name("koru-task-watch".into())
                .spawn(move || run(desired, wake))
                .is_ok();
        }
        changed
    }
}

impl Drop for TaskEvents {
    fn drop(&mut self) {
        let (mutex, signal) = &*self.desired;
        mutex
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .stopped = true;
        signal.notify_one();
    }
}

fn run(shared: Arc<(Mutex<Desired>, Condvar)>, wake: Waker) {
    let (mutex, signal) = &*shared;
    let mut observed: Option<TaskRevision> = None;
    let mut generation = None;
    loop {
        let desired = signal
            .wait_while(
                mutex.lock().unwrap_or_else(|error| error.into_inner()),
                |desired| desired.scope.is_none() && !desired.stopped,
            )
            .unwrap_or_else(|error| error.into_inner());
        if desired.stopped {
            return;
        }
        let (Some(scope), Some(client)) = (desired.scope, desired.client.clone()) else {
            continue;
        };
        let original = desired.generation;
        if generation != Some(original) {
            generation = Some(original);
            observed = None;
        }
        drop(desired);

        let answer = client.store().watch_tasks(&WatchTasks {
            workspace: koru_store_core::WorkspaceId::from_uuid(scope.workspace.as_uuid()),
            after: observed,
        });
        let mut desired = mutex.lock().unwrap_or_else(|error| error.into_inner());
        if desired.generation != original || desired.stopped {
            continue;
        }
        match answer {
            Ok(answer) => {
                if observed.replace(answer.revision) != Some(answer.revision) {
                    desired.changed = true;
                    drop(desired);
                    wake();
                }
            }
            Err(_) => {
                if observed.take().is_some() {
                    desired.changed = true;
                    drop(desired);
                    wake();
                    desired = mutex.lock().unwrap_or_else(|error| error.into_inner());
                }
                // Existing panel refresh remains a safety net. Back off the
                // watch when the local endpoint restarts or refuses access.
                let _wait = signal
                    .wait_timeout_while(desired, Duration::from_secs(2), |desired| {
                        desired.generation == original && !desired.stopped
                    })
                    .unwrap_or_else(|error| error.into_inner());
            }
        }
    }
}
