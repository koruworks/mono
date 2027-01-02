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
            other => panic!("{other:?}"),
        }
    }

    fn failure(&self) -> Code {
        match self.next() {
            FromWorker::Failed { error, .. } => error.code,
            other => panic!("{other:?}"),
        }
    }

    fn recovered(&self) -> Stage {
        match self.next() {
            FromWorker::Recovered(stage) => stage,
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
    // Drawing again does not mean the event went well: the next one does.
    rig.open(FrondMockHost::empty());
    assert_eq!(rig.tree(), (1, "1/0".into()));
    rig.click(1, "b");
    assert_eq!(rig.recovered(), Stage::Run);
    assert_eq!(rig.tree(), (1, "2/0".into()));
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
    assert_eq!(
        rig.tree(),
        (2, "0/3".into()),
        "at once, not when next asked"
    );
    rig.click(2, "b");
    assert_eq!(rig.recovered(), Stage::Run);
    assert_eq!(rig.tree(), (2, "1/3".into()));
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
    assert_eq!(rig.recovered(), Stage::Load);
    assert_eq!(rig.tree().1, "0/3");
}

const CARRYING: &str = "export const onReload = (before) => ({ clicks: before.clicks + 10 });";

/// Nobody presses anything: the folder is watched.
#[test]
fn a_saved_file_is_picked_up_and_goes_on_from_the_state_before() {
    let rig = Rig::new(COUNTING);
    rig.open(FrondMockHost::small());
    rig.tree();
    rig.click(1, "b");
    rig.tree();
    rig.source
        .write("frond.js", &format!("{COUNTING}{CARRYING}"));
    assert_eq!(rig.tree(), (2, "11/3".into()));
    // Made on the tree before, and dropped with it.
    rig.click(1, "b");
    assert_eq!(rig.tree(), (2, "11/3".into()));
    // Taken away again, there is nothing to go on with.
    rig.source.write("frond.js", COUNTING);
    assert_eq!(rig.tree(), (3, "0/3".into()));
}

/// While nobody is looking the folder is left alone, and what was saved
/// meanwhile is found at the first look after.
#[test]
fn a_frond_nobody_looks_at_leaves_its_folder_alone_and_catches_up_after() {
    let rig = Rig::new(COUNTING);
    rig.open(FrondMockHost::small());
    rig.tree();
    rig.worker.set_watched(false);
    // Answered after it, so the worker has heard that nobody is looking.
    rig.click(1, "b");
    rig.tree();
    let looks = rig.source.looks();
    rig.source
        .write("frond.js", &format!("{COUNTING}{CARRYING}"));
    std::thread::sleep(LOOK_EVERY * 3);
    assert_eq!(rig.source.looks(), looks, "the folder was read");
    rig.worker.set_watched(true);
    assert_eq!(rig.tree(), (2, "11/3".into()));
}

/// A bad save changes nothing but what is said about it, for as long as it
/// is bad, and the Frond that was running goes on answering.
#[test]
fn a_file_that_cannot_run_leaves_the_one_before_running() {
    let reads = "export const init = () => ({ clicks: 0 });
                 export const onEvent = () => {};
                 export const render = (s) => ({ root: { type: 'Text', text: s.name.first } });";
    for (bad, why) in [
        ("export const = 1", Code::ScriptInvalid),
        (reads, Code::ScriptThrew),
        (&COUNTING.replace("'Text'", "'Txt'"), Code::TreeInvalid),
        (
            &COUNTING.replace("({ clicks: 0 })", "{ while (true) {} }"),
            Code::TimedOut,
        ),
    ] {
        let rig = Rig::new(COUNTING);
        rig.open(FrondMockHost::small());
        rig.tree();
        rig.source.write("frond.js", bad);
        assert_eq!(rig.failure(), why);
        rig.click(1, "b");
        assert_eq!(rig.tree(), (1, "1/3".into()), "{why:?}");
        // Put back as it was, it is the one that is running.
        rig.source.write("frond.js", COUNTING);
        assert_eq!(rig.recovered(), Stage::Load);
        rig.click(1, "b");
        assert_eq!(rig.tree(), (1, "2/3".into()), "{why:?}");
    }
}

#[test]
fn a_folder_that_goes_away_is_said_and_is_over_when_it_is_back() {
    let rig = Rig::new(COUNTING);
    rig.open(FrondMockHost::small());
    rig.tree();
    rig.source.set_gone(true);
    assert_eq!(rig.failure(), Code::SourceUnreadable);
    rig.click(1, "b");
    assert_eq!(rig.tree(), (1, "1/3".into()));
    rig.source.set_gone(false);
    assert_eq!(rig.recovered(), Stage::Load);
}

/// Each failure ends on its own terms: a good click does not mend a file.
#[test]
fn a_bad_file_and_a_bad_event_are_told_apart() {
    let rig = Rig::new(COUNTING);
    rig.open(FrondMockHost::small());
    rig.tree();
    rig.source.write("frond.js", "export const = 1");
    assert_eq!(rig.failure(), Code::ScriptInvalid);
    rig.click(1, "throw");
    assert!(matches!(
        rig.next(),
        FromWorker::Failed {
            stage: Stage::Run,
            ..
        }
    ));
    rig.tree();
    rig.click(1, "b");
    assert_eq!(rig.recovered(), Stage::Run);
    rig.tree();
}

/// The first two are started again at once; the third is one too many, and
/// then nothing runs until there is something else to run.
#[test]
fn a_frond_that_keeps_getting_stuck_is_stopped_until_it_is_mended() {
    let rig = Rig::new(COUNTING);
    rig.open(FrondMockHost::small());
    rig.tree();
    for generation in 1..=2 {
        rig.click(generation, "loop");
        assert_eq!(rig.failure(), Code::TimedOut);
        assert_eq!(rig.tree().0, generation + 1);
    }
    rig.click(3, "loop");
    assert_eq!(rig.failure(), Code::TimedOut);
    assert!(matches!(rig.next(), FromWorker::Halted));
    rig.click(3, "b");
    rig.open(FrondMockHost::empty());
    rig.source
        .write("frond.js", &COUNTING.replace("clicks: 0", "clicks: 7"));
    assert_eq!(rig.recovered(), Stage::Run, "nothing before the new file");
    assert_eq!(rig.tree(), (4, "7/0".into()));
}

/// One that cannot even start is not tried for ever, and *Retry* tries again.
#[test]
fn a_frond_that_never_starts_is_stopped_too() {
    let stuck = COUNTING.replace("({ clicks: 0 })", "{ while (true) {} }");
    let rig = Rig::new(&stuck);
    for _ in 0..3 {
        rig.open(FrondMockHost::small());
        assert_eq!(rig.failure(), Code::TimedOut);
    }
    assert!(matches!(rig.next(), FromWorker::Halted));
    rig.open(FrondMockHost::empty());
    rig.worker.reload();
    assert_eq!(rig.failure(), Code::TimedOut);
}

#[test]
fn only_faults_close_together_stop_a_frond() {
    let began = Instant::now();
    let after = |seconds| began + Duration::from_secs(seconds);
    let mut breaker = Breaker::default();
    assert!(!breaker.trips(after(0)));
    assert!(!breaker.trips(after(30)));
    assert!(!breaker.trips(after(60)), "the first is a minute ago");
    assert!(breaker.trips(after(89)));
}

#[test]
fn a_change_is_acted_on_once_it_has_settled() {
    let files = |byte: u8| Seen::Files(blake3::hash(&[byte]));
    let mut watch = Watch {
        judged: Some(files(0)),
        pending: None,
    };
    assert!(!watch.settles(files(0)));
    assert!(!watch.settles(files(1)), "still being written, perhaps");
    assert!(!watch.settles(files(2)), "it was");
    assert!(watch.settles(files(2)));
    assert!(!watch.settles(files(2)), "once");
    assert!(!watch.settles(Seen::Refused(Code::SourceUnreadable)));
    assert!(!watch.settles(files(2)), "there again before it was missed");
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
