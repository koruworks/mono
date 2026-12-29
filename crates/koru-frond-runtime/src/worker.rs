// SPDX-License-Identifier: MPL-2.0

//! The thread a Frond runs on. **The window never waits for a script**: it
//! sends what a person did, keeps drawing the last tree, and is woken when
//! there is another.
//!
//! One worker belongs to one window, on one workspace of one profile. The
//! owner names that pair in [`Scope`] and the worker only carries it, so a
//! message can be checked against the window it reaches.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use crate::error::FrondError;
use crate::event::{FrondEvent, HostCommand};
use crate::host_data::FrondWorkspaceSnapshot;
use crate::runtime::FrondEngine;
use crate::source::{Bundle, FrondSource};
use crate::tree::{FrondTree, TreeCounts};

/// The profile and workspace a worker is for, as the owner spells them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub profile: String,
    pub workspace: String,
}

/// One finished `render`.
#[derive(Clone, Debug)]
pub struct FrondSnapshot {
    /// Which load of the Frond drew it. An event names the one it was made on.
    pub generation: u64,
    pub name: String,
    pub tree: FrondTree,
    pub timings: Timings,
}

/// What a turn cost: for `KORU_FROND_DEBUG`, and nothing else.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Timings {
    pub start: Option<Duration>,
    pub event: Option<Duration>,
    pub render: Duration,
    pub counts: TreeCounts,
}

#[derive(Clone, Debug)]
pub enum FromWorker {
    Snapshot(Arc<FrondSnapshot>),
    /// The Frond asked for these, in this order. Sent before the tree of the
    /// same turn, so what it shows is already on its way.
    Commands(Vec<HostCommand>),
    /// Something failed. The last tree, if there was one, still stands.
    Failed {
        generation: u64,
        error: FrondError,
    },
}

enum ToWorker {
    Data(Arc<FrondWorkspaceSnapshot>),
    Event(u64, FrondEvent),
    /// Read the folder again and start over.
    Reload,
}

/// The window's end. Dropping it stops the thread, whatever it is doing.
pub struct FrondWorker {
    scope: Scope,
    tx: Option<Sender<ToWorker>>,
    rx: Receiver<FromWorker>,
    cancel: Arc<AtomicBool>,
    ended: Receiver<()>,
}

/// How long closing a window waits for its script to stop. Nearly always
/// nothing; a built-in that loops on its own cannot be interrupted, and the
/// window does not hang for it.
const STOP_WAIT: Duration = Duration::from_millis(250);

impl FrondWorker {
    /// Start the thread. It runs nothing until the first
    /// [`Self::set_data`], and calls `wake` after each message it sends.
    pub fn spawn(
        scope: Scope,
        source: Box<dyn FrondSource>,
        wake: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, inbox) = channel();
        let (out, rx) = channel();
        let (end, ended) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        std::thread::Builder::new()
            .name("koru-frond".into())
            // The engine's own stack limit is 512 KiB of this.
            .stack_size(4 * 1024 * 1024)
            .spawn(move || {
                let _end = end;
                Turn {
                    source,
                    cancel: stop,
                    out,
                    wake: Box::new(wake),
                    data: None,
                    engine: None,
                    generation: 0,
                }
                .run(&inbox);
            })?;
        Ok(Self {
            scope,
            tx: Some(tx),
            rx,
            cancel,
            ended,
        })
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    fn send(&self, message: ToWorker) {
        if let Some(tx) = &self.tx {
            // A thread that has ended has nothing to be told.
            let _ = tx.send(message);
        }
    }

    pub fn set_data(&self, data: Arc<FrondWorkspaceSnapshot>) {
        self.send(ToWorker::Data(data));
    }

    /// What a person did to the tree of `generation`.
    pub fn event(&self, generation: u64, event: FrondEvent) {
        self.send(ToWorker::Event(generation, event));
    }

    pub fn reload(&self) {
        self.send(ToWorker::Reload);
    }

    /// Everything said since the last call. Never waits.
    pub fn drain(&self) -> Vec<FromWorker> {
        self.rx.try_iter().collect()
    }
}

impl Drop for FrondWorker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.tx = None;
        // The thread drops its end as it leaves, which is what this hears.
        let _: Result<(), RecvTimeoutError> = self.ended.recv_timeout(STOP_WAIT);
    }
}

struct Turn {
    source: Box<dyn FrondSource>,
    cancel: Arc<AtomicBool>,
    out: Sender<FromWorker>,
    wake: Box<dyn Fn()>,
    data: Option<Arc<FrondWorkspaceSnapshot>>,
    engine: Option<(String, FrondEngine)>,
    generation: u64,
}

impl Turn {
    fn run(&mut self, inbox: &Receiver<ToWorker>) {
        while let Ok(first) = inbox.recv() {
            // Everything already waiting is one turn: a listing that changed
            // ten times is read once, and one tree is drawn after the last.
            let mut data = None;
            let mut reload = false;
            let mut events = Vec::new();
            for message in std::iter::once(first).chain(inbox.try_iter()) {
                match message {
                    ToWorker::Data(new) => data = Some(new),
                    ToWorker::Event(generation, event) => {
                        // Typing goes faster than some scripts: only what the
                        // field holds now is news.
                        if let FrondEvent::Input { id, .. } = &event
                            && let Some((at, FrondEvent::Input { id: last, .. })) = events.last()
                            && *at == generation
                            && last == id
                        {
                            events.pop();
                        }
                        events.push((generation, event));
                    }
                    ToWorker::Reload => reload = true,
                }
            }
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            self.turn(data, reload, events);
        }
    }

    fn say(&self, message: FromWorker) {
        // The window went first: there is nobody to tell.
        if self.out.send(message).is_ok() {
            (self.wake)();
        }
    }

    fn fail(&mut self, error: FrondError) {
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        if error.code.poisons_the_engine() {
            self.engine = None;
        }
        self.say(FromWorker::Failed {
            generation: self.generation,
            error,
        });
    }

    fn turn(
        &mut self,
        data: Option<Arc<FrondWorkspaceSnapshot>>,
        reload: bool,
        events: Vec<(u64, FrondEvent)>,
    ) {
        if let Some(data) = data {
            if let Some((_, engine)) = &mut self.engine {
                engine.set_data(data.clone());
            }
            self.data = Some(data);
        }
        let mut timings = Timings::default();
        if reload || self.engine.is_none() {
            let began = Instant::now();
            match self.start() {
                Ok(()) => timings.start = Some(began.elapsed()),
                Err(None) => return,
                Err(Some(error)) => return self.fail(error),
            }
        }
        for (generation, event) in events {
            // Made on a tree this load did not draw: its ids may mean other
            // things now.
            if generation != self.generation {
                continue;
            }
            let Some((_, engine)) = &mut self.engine else {
                break;
            };
            let began = Instant::now();
            if let Err(error) = engine.event(&event) {
                self.fail(error);
                continue;
            }
            *timings.event.get_or_insert_default() += began.elapsed();
        }
        let commands = self
            .engine
            .as_mut()
            .map_or_else(Vec::new, |(_, engine)| engine.take_commands());
        if !commands.is_empty() {
            self.say(FromWorker::Commands(commands));
        }
        let Some((name, engine)) = &mut self.engine else {
            return;
        };
        let began = Instant::now();
        match engine.render() {
            Ok((tree, counts)) => {
                timings.render = began.elapsed();
                timings.counts = counts;
                let snapshot = FrondSnapshot {
                    generation: self.generation,
                    name: name.clone(),
                    tree,
                    timings,
                };
                self.say(FromWorker::Snapshot(Arc::new(snapshot)));
            }
            Err(error) => self.fail(error),
        }
    }

    /// Load the Frond afresh. `Err(None)` while there is no workspace yet.
    fn start(&mut self) -> Result<(), Option<FrondError>> {
        let data = self.data.clone().ok_or(None)?;
        self.generation += 1;
        let bundle = Arc::new(Bundle::load(&*self.source)?);
        let name = bundle.manifest.name.clone();
        let engine = FrondEngine::start(bundle, data, self.cancel.clone())?;
        self.engine = Some((name, engine));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
