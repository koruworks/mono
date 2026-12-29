// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::error::Code;
use crate::mock_host::FrondMockHost;
use crate::source::MemoryFrondSource;
use crate::tree::Node;

const MANIFEST: &str = r#"{"manifest_version":1,"id":"koru.test","name":"T","version":"1","entry":"frond.js","capabilities":["docs:read","host:document_editor"]}"#;

/// Says how many clicks it saw and how many documents there are.
const COUNTING: &str = "
    export const init = () => ({ clicks: 0 });
    export const onEvent = (s, e) => {
        if (e.id === 'loop') while (true) {}
        if (e.id === 'throw') throw new Error('no');
        s.clicks += 1;
    };
    export const render = (s, koru) => ({ root: { type: 'Text', text: `${s.clicks}/${koru.documents().length}` } });";

/// A worker and the wake it gives, with a wait that cannot hang a test.
struct Rig {
    worker: FrondWorker,
    source: MemoryFrondSource,
    woken: Receiver<()>,
    held: std::cell::RefCell<std::collections::VecDeque<FromWorker>>,
}

impl Rig {
    fn new(script: &str) -> Self {
        let source = MemoryFrondSource::new([("manifest.json", MANIFEST), ("frond.js", script)]);
        let (wake, woken) = channel();
        let worker = FrondWorker::spawn(
            Scope {
                profile: "p".into(),
                workspace: "w".into(),
            },
            Box::new(source.clone()),
            move || {
                let _ = wake.send(());
            },
        )
        .unwrap();
        Self {
            worker,
            source,
            woken,
            held: Default::default(),
        }
    }

    fn next(&self) -> FromWorker {
        loop {
            if let Some(message) = self.held.borrow_mut().pop_front() {
                return message;
            }
            self.woken
                .recv_timeout(Duration::from_secs(30))
                .expect("the worker said something");
            self.held.borrow_mut().extend(self.worker.drain());
        }
    }

    fn tree(&self) -> (u64, String) {
        match self.next() {
            FromWorker::Snapshot(snapshot) => match &snapshot.tree.root {
                Node::Text(text) => (snapshot.generation, text.text.clone()),
                other => panic!("{other:?}"),
            },
            FromWorker::Failed { error, .. } => panic!("{error}"),
            FromWorker::Commands(asked) => panic!("{asked:?}"),
        }
    }

    fn failure(&self) -> Code {
        match self.next() {
            FromWorker::Failed { error, .. } => error.code,
            other => panic!("{other:?}"),
        }
    }

    fn open(&self, host: FrondMockHost) {
        self.worker.set_data(Arc::new(host.snapshot()));
    }

    fn click(&self, generation: u64, id: &str) {
        self.worker
            .event(generation, FrondEvent::Click { id: id.into() });
    }
}

#[test]
fn a_frond_draws_when_there_is_a_workspace_and_again_when_it_changes() {
    let rig = Rig::new(COUNTING);
    rig.open(FrondMockHost::small());
    assert_eq!(rig.tree(), (1, "0/3".into()));
    rig.click(1, "b");
    assert_eq!(rig.tree(), (1, "1/3".into()));
    rig.open(FrondMockHost::empty());
    assert_eq!(rig.tree(), (1, "1/0".into()));
}

#[test]
fn an_error_in_an_event_keeps_the_state_and_says_so() {
    let rig = Rig::new(COUNTING);
    rig.open(FrondMockHost::small());
    rig.tree();
    rig.click(1, "b");
    rig.tree();
    rig.click(1, "throw");
    assert_eq!(rig.failure(), Code::ScriptThrew);
    assert_eq!(rig.tree(), (1, "1/3".into()));
}

/// A script that was cut off mid-call may be half changed, so what follows
/// runs in a new engine.
#[test]
fn a_script_that_never_ends_is_replaced_by_a_clean_one() {
    let rig = Rig::new(COUNTING);
    rig.open(FrondMockHost::small());
    rig.tree();
    rig.click(1, "loop");
    assert_eq!(rig.failure(), Code::TimedOut);
    rig.open(FrondMockHost::small());
    assert_eq!(rig.tree(), (2, "0/3".into()));
}

#[test]
fn a_reload_starts_over_and_drops_what_was_done_to_the_old_tree() {
    let rig = Rig::new(COUNTING);
    rig.open(FrondMockHost::small());
    rig.tree();
    rig.source.write(
        "frond.js",
        &COUNTING.replace("${s.clicks}", "new ${s.clicks}"),
    );
    rig.worker.reload();
    assert_eq!(rig.tree(), (2, "new 0/3".into()));
    rig.click(1, "b");
    assert_eq!(rig.tree(), (2, "new 0/3".into()));
}

#[test]
fn a_frond_that_cannot_start_says_why_and_can_be_retried() {
    let rig = Rig::new("export const = 1");
    rig.open(FrondMockHost::small());
    assert_eq!(rig.failure(), Code::ScriptInvalid);
    rig.source.write("frond.js", COUNTING);
    rig.worker.reload();
    assert_eq!(rig.tree().1, "0/3");
}

/// Closing the window ends its thread in the middle of a script, and another
/// can be opened after it.
#[test]
fn dropping_a_worker_ends_its_thread_even_mid_script() {
    for _ in 0..2 {
        let rig = Rig::new(COUNTING);
        rig.open(FrondMockHost::small());
        rig.tree();
        rig.click(1, "loop");
        let Rig { worker, source, .. } = rig;
        // The thread holds the only other handle on the source.
        assert_eq!(source.handles(), 2);
        drop(worker);
        assert_eq!(source.handles(), 1, "the thread is gone");
    }
}

/// Asked for in `init` and in an event, and said before the tree of the turn.
#[test]
fn what_a_frond_asks_for_arrives_before_its_tree() {
    let rig = Rig::new(
        "export const init = (koru) => { koru.openDocument('page-1'); return {}; };
         export const onEvent = (s, e, koru) => {
             koru.openDocument('page-2');
             if (e.id === 'throw') throw new Error('no');
         };
         export const render = () => ({ root: { type: 'Text', text: '' } });",
    );
    let asked = |id: &str| vec![HostCommand::OpenDocument(id.into())];
    rig.open(FrondMockHost::small());
    assert!(matches!(rig.next(), FromWorker::Commands(c) if c == asked("page-1")));
    rig.tree();
    rig.click(1, "b");
    assert!(matches!(rig.next(), FromWorker::Commands(c) if c == asked("page-2")));
    rig.tree();
    rig.click(1, "throw");
    assert_eq!(rig.failure(), Code::ScriptThrew);
    rig.tree();
}
