// SPDX-License-Identifier: MPL-2.0

//! Actual Workspace capture workers drive the host's actual close gate. The
//! filesystem is the revision model, paused by channels at final publication
//! flush; neither native windows nor a Store nor a disk are involved.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use koru_core::node::Node;
use koru_core::schema::{Parent, WorkspaceDoc};
use koru_workspace::Workspace;
use koru_workspace::store::link::Waker;
use koru_workspace::store::revisions::{self, Entry, RevisionFs, RevisionName, memory::MemFs};

use super::super::{PendingCloses, Work, work};

struct Gate {
    started: mpsc::SyncSender<PathBuf>,
    resume: Mutex<mpsc::Receiver<bool>>,
}

struct ControlledFs {
    memory: Arc<Mutex<MemFs>>,
    gate: Arc<Gate>,
}

impl RevisionFs for ControlledFs {
    fn create_dir(&mut self, p: &Path) -> io::Result<()> {
        self.memory.lock().unwrap().create_dir(p)
    }
    fn write_file(&mut self, p: &Path, b: &[u8]) -> io::Result<()> {
        self.memory.lock().unwrap().write_file(p, b)
    }
    fn rename(&mut self, a: &Path, b: &Path) -> io::Result<()> {
        self.memory.lock().unwrap().rename(a, b)
    }
    fn publish(&mut self, a: &Path, b: &Path) -> io::Result<()> {
        self.memory.lock().unwrap().publish(a, b)
    }
    fn sync_file(&mut self, p: &Path) -> io::Result<()> {
        if p.extension().and_then(|extension| extension.to_str()) == Some("json")
            && p.file_name()
                .and_then(|name| name.to_str())
                .and_then(RevisionName::parse)
                .is_some()
        {
            self.gate
                .started
                .send(p.to_owned())
                .map_err(|_| io::Error::other("the fixture closed"))?;
            if !self
                .gate
                .resume
                .lock()
                .unwrap()
                .recv()
                .map_err(|_| io::Error::other("the fixture closed"))?
            {
                return Err(io::Error::other("injected final capture flush failure"));
            }
        }
        self.memory.lock().unwrap().sync_file(p)
    }
    fn sync_directory(&mut self, p: &Path) -> io::Result<()> {
        self.memory.lock().unwrap().sync_directory(p)
    }
    fn remove_file(&mut self, p: &Path) -> io::Result<()> {
        self.memory.lock().unwrap().remove_file(p)
    }
    fn remove_dir(&mut self, p: &Path) -> io::Result<()> {
        self.memory.lock().unwrap().remove_dir(p)
    }
    fn read_file(&self, p: &Path) -> io::Result<Vec<u8>> {
        self.memory.lock().unwrap().read_file(p)
    }
    fn list(&self, p: &Path) -> io::Result<Vec<Entry>> {
        self.memory.lock().unwrap().list(p)
    }
}

struct Fixture {
    workspace: Workspace,
    memory: Arc<Mutex<MemFs>>,
    started: mpsc::Receiver<PathBuf>,
    resume: mpsc::SyncSender<bool>,
    wake: mpsc::Receiver<()>,
}

fn import_activity(
    fixture: &Fixture,
) -> Result<koru_workspace::testing::SharedImportActivity, String> {
    let id = fixture.workspace.ws.id().unwrap();
    koru_workspace::testing::begin_shared_import_activity(
        &fixture.workspace,
        koru_store_core::WorkspaceId::from_uuid(id.as_uuid()),
    )
}

#[test]
fn shared_import_started_after_observation_prevents_the_final_close_seal() {
    let fixture = Fixture::new();
    assert!(!fixture.workspace.is_preserving());
    let _earlier = fixture.workspace.unconfirmed();
    let activity = import_activity(&fixture).unwrap();
    assert_eq!(fixture.decision(), Work::Preserving);
    assert!(!fixture.workspace.quiesce_shared_work_for_close());
    drop(activity);
    assert!(!fixture.workspace.is_preserving());
    assert!(fixture.workspace.quiesce_shared_work_for_close());
    assert!(
        import_activity(&fixture).is_err(),
        "new shared mutation started after final close was sealed"
    );
}

#[test]
fn canceling_a_close_during_shared_import_does_not_seal_or_resurrect_it() {
    let fixture = Fixture::new();
    let window = Arc::new(());
    let mut closes = PendingCloses::default();
    let activity = import_activity(&fixture).unwrap();
    assert_eq!(fixture.decision(), Work::Preserving);
    closes.request(7u64, &window, false);
    closes.cancel(&7);
    drop(activity);
    assert!(
        closes
            .take_ready(fixture.workspace.is_preserving())
            .unwrap()
            .next()
            .is_none()
    );
    assert!(
        import_activity(&fixture).is_ok(),
        "canceling a close sealed future shared work"
    );
}

impl Fixture {
    fn new() -> Self {
        let memory = Arc::new(Mutex::new(MemFs::default()));
        let (started_tx, started) = mpsc::sync_channel(1);
        let (resume, resume_rx) = mpsc::sync_channel(1);
        let gate = Arc::new(Gate {
            started: started_tx,
            resume: Mutex::new(resume_rx),
        });
        let storage = memory.clone();
        let filesystem = Arc::new(move || {
            Box::new(ControlledFs {
                memory: storage.clone(),
                gate: gate.clone(),
            }) as Box<dyn RevisionFs + Send>
        });
        let doc = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "close fixture").unwrap();
        let mut workspace = koru_workspace::testing::pending_capture_fixture(
            doc,
            Path::new("explicit-memory-root"),
            filesystem,
        );
        let (wake_tx, wake) = mpsc::channel();
        workspace.set_store_waker(Waker::new(move || {
            let _ = wake_tx.send(());
        }));
        while wake.try_recv().is_ok() {}
        Self {
            workspace,
            memory,
            started,
            resume,
            wake,
        }
    }

    fn write(&mut self, text: &str) {
        self.workspace
            .ws
            .insert(Parent::Root, Node::paragraph(text).unwrap())
            .unwrap();
    }
    fn capture_started(&self) -> PathBuf {
        self.started
            .recv_timeout(Duration::from_secs(5))
            .expect("the capture worker reached its final flush")
    }
    fn finish(&mut self, success: bool) {
        self.resume.send(success).unwrap();
        self.wake
            .recv_timeout(Duration::from_secs(5))
            .expect("worker completion woke the host");
        self.workspace.tick();
    }
    fn decision(&self) -> Work {
        work(
            &self.workspace.unconfirmed(),
            self.workspace.is_preserving(),
        )
    }
    fn captured_doc(&self, path: &Path) -> WorkspaceDoc {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(RevisionName::parse)
            .unwrap();
        let payload = path
            .parent()
            .unwrap()
            .join(name.dir_name())
            .join(revisions::UPDATES);
        WorkspaceDoc::from_snapshot(&self.memory.lock().unwrap().read_file(&payload).unwrap())
            .unwrap()
    }
}

#[test]
fn real_f1_completion_cannot_close_or_mark_f2_saved_before_the_forced_capture() {
    let mut fixture = Fixture::new();
    let window = Arc::new(());
    let mut closes = PendingCloses::default();
    fixture.write("F1");
    let first_frontier = fixture.workspace.ws.version();
    fixture.workspace.buffer_everything_owed();
    let first = fixture.capture_started();
    fixture.write("F2 while F1 is paused");
    let second_frontier = fixture.workspace.ws.version();
    fixture.workspace.buffer_everything_owed();
    assert_eq!(fixture.decision(), Work::Preserving);
    closes.request(7u64, &window, false);
    assert!(closes.take_ready(true).is_none());
    fixture.finish(true);
    assert!(!fixture.workspace.is_preserving());
    assert!(
        fixture.workspace.unconfirmed().would_lose_work(),
        "F1 falsely saved F2"
    );
    let (id, intent) = closes.take_ready(false).unwrap().next().unwrap();
    assert!(intent.matches(&window));
    // The actual host re-enters its close gate, which buffers CURRENT work
    // before asking any question or allowing the window to disappear.
    fixture.workspace.buffer_everything_owed();
    assert_eq!(fixture.decision(), Work::Preserving);
    closes.request(id, &window, intent.for_update);
    let second = fixture.capture_started();
    assert_ne!(first, second);
    assert!(closes.take_ready(true).is_none());
    fixture.finish(true);
    assert!(!fixture.workspace.unconfirmed().would_lose_work());
    assert_eq!(fixture.decision(), Work::AskUnsent);
    let resumed: Vec<_> = closes.take_ready(false).unwrap().collect();
    assert_eq!(resumed.len(), 1);
    assert!(resumed[0].1.matches(&window));
    assert!(closes.take_ready(false).unwrap().next().is_none());
    assert_eq!(fixture.captured_doc(&first).version(), first_frontier);
    assert_eq!(fixture.captured_doc(&second).version(), second_frontier);
}

#[test]
fn a_real_capture_failure_or_cancel_never_resurrects_the_close_intent() {
    for cancel_before_completion in [false, true] {
        let mut fixture = Fixture::new();
        let window = Arc::new(());
        let mut closes = PendingCloses::default();
        fixture.write("F1");
        fixture.workspace.buffer_everything_owed();
        fixture.capture_started();
        fixture.write("F2 must remain owned");
        closes.request(7u64, &window, false);
        fixture.finish(true);
        let (id, intent) = closes.take_ready(false).unwrap().next().unwrap();
        fixture.workspace.buffer_everything_owed();
        assert_eq!(fixture.decision(), Work::Preserving);
        closes.request(id, &window, intent.for_update);
        let second = fixture.capture_started();
        if cancel_before_completion {
            closes.cancel(&id);
        }
        fixture.finish(false);
        assert!(fixture.workspace.unconfirmed().would_lose_work());
        assert_eq!(fixture.decision(), Work::AskLoss);
        let resumed: Vec<_> = closes.take_ready(false).unwrap().collect();
        assert_eq!(resumed.len(), usize::from(!cancel_before_completion));
        // A failure prompt's No/cancel consumes the retry, just like an
        // explicit cancel while the worker was paused. No later turn closes it.
        assert!(closes.take_ready(false).unwrap().next().is_none());
        fixture.workspace.tick();
        assert!(closes.take_ready(false).unwrap().next().is_none());
        assert!(fixture.workspace.ws.walk().unwrap().iter().any(|(id, _)| {
            fixture
                .workspace
                .ws
                .read(*id)
                .ok()
                .is_some_and(|node| node.content.as_text() == Some("F2 must remain owned"))
        }));
        assert!(
            fixture.memory.lock().unwrap().read_file(&second).is_ok(),
            "failed flush erased the retained file"
        );
    }
}
