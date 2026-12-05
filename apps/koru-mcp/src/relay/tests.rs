// SPDX-License-Identifier: MPL-2.0

use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use koru_mcp_server::relay_wire::{
    PROTOCOL_VERSION, RelayFrame, WorkerDoctorReport, WorkerGreeting,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

use super::*;

struct FakeLink {
    inbound: Arc<Mutex<Vec<RelayFrame>>>,
    outbound: Arc<Mutex<VecDeque<Result<Option<RelayFrame>, String>>>>,
    drop_on_call: bool,
}

impl RelayLink for FakeLink {
    fn send_frame<'a>(&'a mut self, frame: RelayFrame) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let is_call =
                matches!(&frame, RelayFrame::Message { line } if line.contains("\"tools/call\""));
            let is_init =
                matches!(&frame, RelayFrame::Message { line } if line.contains("\"initialize\""));
            self.inbound.lock().unwrap().push(frame);
            if is_init {
                self.outbound
                    .lock()
                    .unwrap()
                    .push_back(Ok(Some(RelayFrame::Message {
                        line: json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": "2025-06-18"}}).to_string(),
                    })));
            } else if is_call && self.drop_on_call {
                // Simulate worker generation exit mid-call without acknowledging.
                self.outbound.lock().unwrap().push_back(Ok(None));
            } else if is_call {
                self.outbound
                    .lock()
                    .unwrap()
                    .push_back(Ok(Some(RelayFrame::Message {
                        line: json!({"jsonrpc": "2.0", "id": 3, "result": {"isError": false}})
                            .to_string(),
                    })));
            }
            Ok(())
        })
    }

    fn recv_frame<'a>(&'a mut self) -> BoxFuture<'a, Result<Option<RelayFrame>, String>> {
        Box::pin(async move {
            loop {
                if let Some(next) = self.outbound.lock().unwrap().pop_front() {
                    return next;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
    }
}

struct FakeConnector {
    fail_first: AtomicUsize,
    refuse_version: bool,
    ensures: AtomicUsize,
    hellos: Mutex<Vec<ClientHello>>,
    generation: AtomicUsize,
    gen_frames: Mutex<Vec<Arc<Mutex<Vec<RelayFrame>>>>>,
}

impl FakeConnector {
    fn new(fail_first: usize, refuse_version: bool) -> Self {
        Self {
            fail_first: AtomicUsize::new(fail_first),
            refuse_version,
            ensures: AtomicUsize::new(0),
            hellos: Mutex::new(Vec::new()),
            generation: AtomicUsize::new(0),
            gen_frames: Mutex::new(Vec::new()),
        }
    }
}

impl RelayConnector for FakeConnector {
    fn open_session<'a>(
        &'a self,
        hello: &'a ClientHello,
    ) -> BoxFuture<'a, Result<(WorkerGreeting, Box<dyn RelayLink>), ConnectError>> {
        Box::pin(async move {
            self.hellos.lock().unwrap().push(hello.clone());
            if self.refuse_version {
                return Err(ConnectError::Refused {
                    code: "incompatible_protocol".into(),
                    message: "version mismatch".into(),
                });
            }
            let remaining = self.fail_first.load(Ordering::Acquire);
            if remaining > 0 {
                self.fail_first.fetch_sub(1, Ordering::AcqRel);
                return Err(ConnectError::NotRunning("starting".into()));
            }
            let generation = self.generation.fetch_add(1, Ordering::AcqRel);
            let inbound = Arc::new(Mutex::new(Vec::new()));
            self.gen_frames.lock().unwrap().push(inbound.clone());
            let greeting = WorkerGreeting::SessionReady {
                protocol_version: PROTOCOL_VERSION,
                worker_version: "0.0.3".into(),
                launch_id: Uuid::new_v4(),
                enabled_toolsets: vec!["core".into(), "docs".into()],
                bots_available: false,
            };
            let link = FakeLink {
                inbound,
                outbound: Arc::new(Mutex::new(VecDeque::new())),
                drop_on_call: generation == 0,
            };
            Ok((greeting, Box::new(link) as Box<dyn RelayLink>))
        })
    }

    fn probe_doctor<'a>(
        &'a self,
        _: &'a ClientHello,
    ) -> BoxFuture<'a, Result<WorkerDoctorReport, ConnectError>> {
        Box::pin(async { Err(ConnectError::NotRunning("unused".into())) })
    }

    fn ensure_agent<'a>(&'a self) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.ensures.fetch_add(1, Ordering::AcqRel);
            Ok(())
        })
    }
}

fn config(explicit_root: Option<PathBuf>) -> RelayConfig {
    RelayConfig {
        segment: "nightly".into(),
        client_version: "0.0.3".into(),
        explicit_root,
        toolsets: Some(vec!["docs".into()]),
        tool_pages: Some(false),
        client_label: None,
        internal: false,
        init_wait: Duration::from_millis(200),
        retry_interval: Duration::from_millis(5),
    }
}

#[tokio::test]
async fn no_root_auto_starts_agent_and_recovers_from_late_start() {
    let connector = FakeConnector::new(2, false);
    let cfg = config(None);
    let (greeting, _) = connect_with_recovery(&connector, &cfg)
        .await
        .expect("late-start worker succeeds");
    assert!(matches!(greeting, WorkerGreeting::SessionReady { .. }));
    assert_eq!(connector.ensures.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn explicit_root_never_auto_starts_or_falls_back() {
    let connector = FakeConnector::new(50, false);
    let cfg = config(Some(PathBuf::from("/isolated/root")));
    let err = connect_with_recovery(&connector, &cfg).await.err().unwrap();
    assert!(matches!(err, ConnectError::NotRunning(_)));
    assert_eq!(
        connector.ensures.load(Ordering::Acquire),
        0,
        "explicit --root must never auto-start or guess another installation"
    );
}

#[tokio::test]
async fn incompatible_protocol_refusal_fails_closed_immediately() {
    let connector = FakeConnector::new(0, true);
    let cfg = config(None);
    let err = connect_with_recovery(&connector, &cfg).await.err().unwrap();
    assert!(matches!(
        err,
        ConnectError::Refused { code, .. } if code == "incompatible_protocol"
    ));
    assert_eq!(connector.hellos.lock().unwrap().len(), 1);
    assert_eq!(connector.ensures.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn reconnect_reinitializes_with_original_narrowing_and_never_replays_mutations() {
    let connector = Arc::new(FakeConnector::new(0, false));
    let cfg = config(Some(PathBuf::from("/isolated/root")));

    let (mut client_tx, relay_rx) = tokio::io::duplex(8192);
    let (relay_tx, client_rx) = tokio::io::duplex(8192);

    let conn_clone = connector.clone();
    let cfg_clone = cfg.clone();
    let task = tokio::spawn(async move {
        run_stdio_relay(
            conn_clone.as_ref(),
            &cfg_clone,
            BufReader::new(relay_rx),
            relay_tx,
        )
        .await
    });

    let mut reader = BufReader::new(client_rx);
    let mut line = String::new();

    // 1. Initialize on generation 0.
    client_tx
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n")
        .await
        .unwrap();
    client_tx
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    client_tx.flush().await.unwrap();

    reader.read_line(&mut line).await.unwrap();
    let init_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(init_resp["id"], 1);

    // 2. Call a mutation on generation 0, which drops mid-call without acknowledging.
    line.clear();
    client_tx
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"edit_document\",\"arguments\":{}}}\n")
        .await
        .unwrap();
    client_tx.flush().await.unwrap();

    reader.read_line(&mut line).await.unwrap();
    let drop_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(drop_resp["id"], 2);
    assert_eq!(drop_resp["error"]["code"], -32001);

    // 3. Subsequent call succeeds on generation 1 without restarting the bridge.
    line.clear();
    client_tx
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"read_document\",\"arguments\":{}}}\n")
        .await
        .unwrap();
    client_tx.flush().await.unwrap();

    reader.read_line(&mut line).await.unwrap();
    let next_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(next_resp["id"], 3);
    assert_eq!(next_resp["result"]["isError"], false);

    // Close stdin cleanly.
    drop(client_tx);
    task.await.unwrap().unwrap();

    // Verify generation 1 replayed initialize + initialized with original toolsets,
    // and NEVER replayed the unacknowledged id=2 edit_document call.
    let hellos = connector.hellos.lock().unwrap();
    assert_eq!(hellos.len(), 2);
    assert_eq!(hellos[0], hellos[1]);

    let gen1_frames = connector.gen_frames.lock().unwrap()[1]
        .lock()
        .unwrap()
        .clone();
    let gen1_lines: Vec<String> = gen1_frames
        .into_iter()
        .filter_map(|f| match f {
            RelayFrame::Message { line } => Some(line),
            RelayFrame::Close => None,
        })
        .collect();
    assert!(gen1_lines.iter().any(|l| l.contains("\"initialize\"")));
    assert!(
        gen1_lines
            .iter()
            .any(|l| l.contains("\"notifications/initialized\""))
    );
    assert!(
        !gen1_lines.iter().any(|l| l.contains("edit_document")),
        "unacknowledged mutation must NEVER be replayed automatically: {gen1_lines:?}"
    );
    assert!(gen1_lines.iter().any(|l| l.contains("read_document")));
}
