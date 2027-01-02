// SPDX-License-Identifier: MPL-2.0

//! The thread a Frond runs on. **The window never waits for a script**: it
//! sends what a person did, keeps drawing the last tree, and is woken when
//! there is another.
//!
//! **It also watches the folder.** A Frond that is edited is loaded beside the
//! one that is running, and takes its place only once it has drawn; until
//! then, and if it cannot, the one before goes on.
//!
//! One worker belongs to one window, on one workspace of one profile. The
//! owner names that pair in [`Scope`] and the worker only carries it, so a
//! message can be checked against the window it reaches.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use crate::error::{Code, FrondError};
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
    /// Something failed. The last tree, if there was one, still stands, and a
    /// tree that follows does not mean it is over: [`Self::Recovered`] does.
    Failed {
        generation: u64,
        stage: Stage,
        error: FrondError,
    },
    /// What last failed at this stage is behind us.
    Recovered(Stage),
    /// It was cut off too often, and runs no more until its folder changes or
    /// [`FrondWorker::reload`]. Follows the failure that was one too many.
    Halted,
}

/// Where a Frond failed. The two are kept apart because each has its own end:
/// a folder that cannot be loaded stays so however well the Frond that is
/// still running answers.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Reading the folder, starting what is in it, and its first tree.
    Load,
    /// Answering an event, or drawing, once it runs.
    Run,
}

enum ToWorker {
    Data(Arc<FrondWorkspaceSnapshot>),
    Event(u64, FrondEvent),
    /// Read the folder again and start over.
    Reload,
    /// Whether anybody is looking. The folder is not read while nobody is.
    Watched(bool),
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

/// How often the folder is looked at. What is found is acted on when it is
/// the same twice, so files are not read while they are being written.
const LOOK_EVERY: Duration = Duration::from_millis(250);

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
                    running: None,
                    generation: 0,
                    watch: Watch::default(),
                    unwatched: false,
                    load_failed: false,
                    run_failed: None,
                    breaker: Breaker::default(),
                    halted: false,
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

    /// Whether the window this draws is on screen. **While it is not, the
    /// folder is not read**: a hidden app costs a sleeping thread and nothing
    /// else. A change saved meanwhile is found at the first look after.
    pub fn set_watched(&self, watched: bool) {
        self.send(ToWorker::Watched(watched));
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

/// What a look at the folder found.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Seen {
    Files(blake3::Hash),
    Refused(Code),
}

/// Notices that the folder changed.
#[derive(Default)]
struct Watch {
    /// What the last load, or the last refusal, was about.
    judged: Option<Seen>,
    /// Something else, seen once.
    pending: Option<Seen>,
}

impl Watch {
    /// Whether `now` is news: not what was judged, and seen twice in a row.
    fn settles(&mut self, now: Seen) -> bool {
        if self.judged == Some(now) {
            self.pending = None;
            return false;
        }
        if self.pending != Some(now) {
            self.pending = Some(now);
            return false;
        }
        self.judged = Some(now);
        self.pending = None;
        true
    }
}

fn look(source: &dyn FrondSource) -> (Seen, Option<FrondError>) {
    match Bundle::digest_of(source) {
        Ok(digest) => (Seen::Files(digest), None),
        Err(error) => (Seen::Refused(error.code), Some(error)),
    }
}

/// A script cut off this often in [`BREAKER_WINDOW`] is not started again by
/// itself. One that throws is not counted: that costs nobody anything.
const BREAKER_FAULTS: usize = 3;
const BREAKER_WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Breaker(VecDeque<Instant>);

impl Breaker {
    /// A script was cut off at `now`. Whether that is one too many.
    fn trips(&mut self, now: Instant) -> bool {
        self.0.push_back(now);
        while self
            .0
            .front()
            .is_some_and(|at| now.duration_since(*at) >= BREAKER_WINDOW)
        {
            self.0.pop_front();
        }
        self.0.len() >= BREAKER_FAULTS
    }
}

/// The load that is answering.
struct Running {
    name: String,
    digest: blake3::Hash,
    engine: FrondEngine,
}

/// Which call of a running Frond failed last.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Call {
    Event,
    Render,
}

struct Turn {
    source: Box<dyn FrondSource>,
    cancel: Arc<AtomicBool>,
    out: Sender<FromWorker>,
    wake: Box<dyn Fn()>,
    data: Option<Arc<FrondWorkspaceSnapshot>>,
    running: Option<Running>,
    generation: u64,
    watch: Watch,
    /// Nobody is looking, so the folder is left alone.
    unwatched: bool,
    /// What the window was told of and not yet told is over.
    load_failed: bool,
    run_failed: Option<Call>,
    breaker: Breaker,
    halted: bool,
}

impl Turn {
    fn run(&mut self, inbox: &Receiver<ToWorker>) {
        let mut look_at = Instant::now() + LOOK_EVERY;
        loop {
            // Nothing is loaded before there is a workspace, so there is
            // nothing to look after either.
            let first = if self.data.is_none() || self.unwatched {
                match inbox.recv() {
                    Ok(message) => Some(message),
                    Err(_) => return,
                }
            } else {
                match inbox.recv_timeout(look_at.saturating_duration_since(Instant::now())) {
                    Ok(message) => Some(message),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            };
            if let Some(first) = first {
                let was = self.unwatched;
                self.hear(std::iter::once(first).chain(inbox.try_iter()));
                // Looked at again: what was saved meanwhile is found now, and
                // acted on at the look after, as any change is.
                if was && !self.unwatched {
                    look_at = Instant::now();
                }
            }
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            if !self.unwatched && self.data.is_some() && Instant::now() >= look_at {
                self.look();
                look_at = Instant::now() + LOOK_EVERY;
            }
        }
    }

    /// Everything already waiting is one turn: a listing that changed ten
    /// times is read once, and one tree is drawn after the last.
    fn hear(&mut self, messages: impl Iterator<Item = ToWorker>) {
        let mut data = None;
        let mut reload = false;
        let mut events = Vec::new();
        let mut work = false;
        for message in messages {
            work |= !matches!(message, ToWorker::Watched(_));
            match message {
                ToWorker::Watched(watched) => self.unwatched = !watched,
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
        // Being looked at or not is nothing to draw again for.
        if self.cancel.load(Ordering::Relaxed) || !work {
            return;
        }
        if let Some(data) = data {
            if let Some(running) = &mut self.running {
                running.engine.set_data(data.clone());
            }
            self.data = Some(data);
        }
        self.turn(reload, events);
    }

    fn say(&self, message: FromWorker) {
        // The window went first: there is nobody to tell.
        if self.out.send(message).is_ok() {
            (self.wake)();
        }
    }

    fn fail(&mut self, stage: Stage, error: FrondError) {
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        self.say(FromWorker::Failed {
            generation: self.generation,
            stage,
            error,
        });
    }

    fn load_failed(&mut self, error: FrondError) {
        self.load_failed = true;
        let code = error.code;
        self.fail(Stage::Load, error);
        self.count(code);
    }

    /// Stop for good if this was cut off once too often.
    fn count(&mut self, code: Code) {
        if self.cancel.load(Ordering::Relaxed)
            || !code.poisons_the_engine()
            || !self.breaker.trips(Instant::now())
        {
            return;
        }
        self.halted = true;
        self.running = None;
        self.say(FromWorker::Halted);
    }

    /// A call of the running Frond failed. One that was cut off in the middle
    /// may have left anything half done, so that engine is not used again.
    fn call_failed(&mut self, call: Call, error: FrondError) {
        let code = error.code;
        if code.poisons_the_engine() {
            self.running = None;
        }
        self.run_failed = Some(call);
        self.fail(Stage::Run, error);
        self.count(code);
    }

    fn load_recovered(&mut self) {
        if std::mem::take(&mut self.load_failed) {
            self.say(FromWorker::Recovered(Stage::Load));
        }
    }

    fn run_recovered(&mut self) {
        if self.run_failed.take().is_some() {
            self.say(FromWorker::Recovered(Stage::Run));
        }
    }

    /// See whether the folder holds something else now, and load that.
    fn look(&mut self) {
        let (seen, error) = look(&*self.source);
        if !self.watch.settles(seen) {
            return;
        }
        if let Some(error) = error {
            // Gone, or past reading. What runs is in memory and goes on.
            self.load_failed(error);
        } else if self
            .running
            .as_ref()
            .is_some_and(|running| Seen::Files(running.digest) == seen)
        {
            // Put back as it was.
            self.load_recovered();
        } else {
            self.load(true);
        }
    }

    fn turn(&mut self, reload: bool, events: Vec<(u64, FrondEvent)>) {
        // A new load has seen none of the events, and its ids may mean other
        // things: they go with the tree they were made on.
        if (reload || self.running.is_none()) && self.load(reload) {
            return;
        }
        let mut timings = Timings::default();
        let mut failed = false;
        for (generation, event) in events {
            if generation != self.generation {
                continue;
            }
            let Some(running) = &mut self.running else {
                break;
            };
            let began = Instant::now();
            if let Err(error) = running.engine.event(&event) {
                failed = true;
                self.call_failed(Call::Event, error);
                continue;
            }
            *timings.event.get_or_insert_default() += began.elapsed();
        }
        let Some(running) = &mut self.running else {
            // Cut off just now. Start clean at once, or the next thing the
            // person does would be lost to a tree nobody answers for.
            if failed {
                self.load(false);
            }
            return;
        };
        let commands = running.engine.take_commands();
        if !commands.is_empty() {
            self.say(FromWorker::Commands(commands));
        }
        let Some(running) = &mut self.running else {
            return;
        };
        match draw(running, timings) {
            Ok(snapshot) => {
                let answered = timings.event.is_some() && !failed;
                if self.run_failed == Some(Call::Render) || answered {
                    self.run_recovered();
                }
                self.show(snapshot);
            }
            Err(error) => self.call_failed(Call::Render, error),
        }
    }

    fn show(&self, (name, tree, timings): (String, FrondTree, Timings)) {
        self.say(FromWorker::Snapshot(Arc::new(FrondSnapshot {
            generation: self.generation,
            name,
            tree,
            timings,
        })));
    }

    /// Load what the folder holds, **beside** whatever is running, and change
    /// over once it has drawn. Whether it did. `asked` when that is because of
    /// the folder or the person, and not to replace an engine that was cut off.
    fn load(&mut self, asked: bool) -> bool {
        if asked {
            // Something else to run, or a person who wants to see it again.
            self.breaker = Breaker::default();
        } else if self.halted {
            return false;
        }
        let Some(data) = self.data.clone() else {
            return false;
        };
        // Looked at first: a file saved after this is still news.
        self.watch = Watch {
            judged: Some(look(&*self.source).0),
            pending: None,
        };
        let began = Instant::now();
        let carried = self
            .running
            .as_ref()
            .and_then(|running| running.engine.carry());
        let loaded = Bundle::load(&*self.source).and_then(|bundle| {
            let (name, digest) = (bundle.manifest.name.clone(), bundle.digest);
            let engine =
                FrondEngine::start_from(Arc::new(bundle), data, self.cancel.clone(), carried)?;
            let start = Some(began.elapsed());
            let mut running = Running {
                name,
                digest,
                engine,
            };
            let commands = running.engine.take_commands();
            let drawn = draw(
                &mut running,
                Timings {
                    start,
                    ..Timings::default()
                },
            )?;
            Ok((running, commands, drawn))
        });
        match loaded {
            Ok((running, commands, drawn)) => {
                self.running = Some(running);
                self.halted = false;
                self.generation += 1;
                self.load_recovered();
                // A Frond that was mended has not failed at anything yet. One
                // that was only started again has, and nobody has had time to
                // read why.
                if asked || self.run_failed == Some(Call::Render) {
                    self.run_recovered();
                }
                if !commands.is_empty() {
                    self.say(FromWorker::Commands(commands));
                }
                self.show(drawn);
                true
            }
            Err(error) => {
                self.load_failed(error);
                false
            }
        }
    }
}

/// Run `render`, and count.
fn draw(
    running: &mut Running,
    mut timings: Timings,
) -> Result<(String, FrondTree, Timings), FrondError> {
    let began = Instant::now();
    let (tree, counts) = running.engine.render()?;
    timings.render = began.elapsed();
    timings.counts = counts;
    Ok((running.name.clone(), tree, timings))
}

#[cfg(test)]
mod tests;
