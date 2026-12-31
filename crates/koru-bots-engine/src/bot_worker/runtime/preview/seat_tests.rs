// SPDX-License-Identifier: MPL-2.0
//! A scripted helper on a loopback socket stands in for `koru-bot-session`.
use super::super::{Guest, placement};
use super::*;
use crate::messages::{Delivery, Turn};
use hmac::Mac;
use koru_session_runtime::providers::AgentControl;
use std::{
    fs,
    io::{BufRead, BufReader},
    net::{Ipv4Addr, TcpListener},
};

const SEAT3: [&str; 4] = [
    "activity-v1",
    "errors-v2",
    "query-turn-v1",
    "receipt-export-v1",
];

struct Helper {
    root: tempfile::TempDir,
    listener: TcpListener,
    ticket: Ticket,
}

fn helper() -> Helper {
    let root = tempfile::tempdir().unwrap();
    let state = koru_agent_accounts::cloud_routes::state_dir(root.path());
    fs::create_dir_all(&state).unwrap();
    let bot = Uuid::new_v4();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let ticket = json!({
        "owner": Uuid::new_v4(),
        "bot": bot,
        "thread": Uuid::new_v4(),
        "provider": "claude",
        "model": "default",
        "port": listener.local_addr().unwrap().port(),
        "key": format!("a3700001{}", "c".repeat(56)),
        "remote": true,
        "chat_models": true,
    });
    fs::write(
        state.join(format!("vm-{}.json", bot.simple())),
        serde_json::to_vec(&ticket).unwrap(),
    )
    .unwrap();
    let ticket = placement(root.path(), bot).unwrap().ticket.unwrap();
    Helper {
        root,
        listener,
        ticket,
    }
}

impl Helper {
    /// One authenticated connection, and the purpose its consumer proved.
    fn accept(&self) -> (TcpStream, &'static str) {
        let (mut socket, _) = self.listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut challenge = [0u8; 16];
        socket.read_exact(&mut challenge).unwrap();
        let challenge = Uuid::from_bytes(challenge);
        let nonce = [7u8; 32];
        socket.write_all(&nonce).unwrap();
        socket
            .write_all(
                &self
                    .ticket
                    .proof(b"operator", &challenge, &nonce)
                    .finalize()
                    .into_bytes(),
            )
            .unwrap();
        let mut proof = [0u8; 32];
        socket.read_exact(&mut proof).unwrap();
        let purpose = ["chat", "worker"]
            .into_iter()
            .find(|purpose| {
                self.ticket
                    .proof(purpose.as_bytes(), &challenge, &nonce)
                    .verify_slice(&proof)
                    .is_ok()
            })
            .unwrap();
        (socket, purpose)
    }

    /// A `chat` connection as a helper on a seat with these capabilities
    /// opens it, and the one line its consumer sent.
    fn chat(&self, caps: &[&str]) -> (TcpStream, Value) {
        let (mut socket, purpose) = self.accept();
        assert_eq!(purpose, "chat");
        socket.write_all(&[1]).unwrap();
        let carrier = if caps.is_empty() { "seat/2" } else { "seat/3" };
        writeln!(socket, "{}", json!({"carrier": carrier, "caps": caps})).unwrap();
        let request = line(&socket);
        (socket, request)
    }

    /// The acknowledgement, answered as a helper that passed it on does.
    fn acknowledged(&self) -> Value {
        let (mut socket, request) = self.chat(&SEAT3);
        writeln!(socket, "{}", json!({"ack_turn": "forwarded"})).unwrap();
        request
    }

    /// Nobody is waiting to be served.
    fn idle(&self) -> bool {
        self.listener.set_nonblocking(true).unwrap();
        let idle = self.listener.accept().is_err();
        self.listener.set_nonblocking(false).unwrap();
        idle
    }

    fn guest(&self, receipt: &Arc<Receipt>, prior: Option<Prior>) -> (Guest, AgentTurnId) {
        let turn = AgentTurnId::mint();
        let guest = Guest {
            root: Some(self.root.path().to_path_buf()),
            owner_chat: true,
            room: false,
            chat_model: None,
            full_access: Box::new(|| false),
            socket: None,
            ticket: self.ticket.clone(),
            call: None,
            outbound: None,
            announced: false,
            bot: self.ticket.bot,
            thread: self.ticket.thread,
            caps: None,
            turn: Some(turn),
            started: true,
            deadline: Instant::now() + Duration::from_secs(30),
            partial: Vec::new(),
            reply: String::new(),
            approval: None,
            resolution: None,
            done: false,
            seat: Link::new(Some(Arc::clone(receipt)), prior),
        };
        (guest, turn)
    }
}

fn line(socket: &TcpStream) -> Value {
    let mut text = String::new();
    BufReader::new(socket).read_line(&mut text).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn say(socket: &mut TcpStream, lines: &[Value]) {
    for line in lines {
        writeln!(socket, "{line}").unwrap();
    }
}

fn request(turn: AgentTurnId) -> Value {
    json!({"turn": turn.to_string(), "history": [], "text": "Hello?"})
}

/// Everything the session would see, up to the turn's end.
fn run(guest: &mut Guest) -> Result<Vec<AgentEvent>, ProviderFailure> {
    let mut events = Vec::new();
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        if let Some(event) = guest.next_event(Duration::from_millis(50))? {
            let ended = matches!(event, AgentEvent::TurnCompleted { .. });
            events.push(event);
            if ended {
                return Ok(events);
            }
        }
    }
    panic!("the turn never ended");
}

fn shape(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event {
            AgentEvent::ToolStarted { label, .. } => format!("started {label}"),
            AgentEvent::ToolCompleted { .. } => "ended".to_owned(),
            AgentEvent::MessageDelta { text, .. } => format!("text {text}"),
            AgentEvent::TurnCompleted { .. } => "completed".to_owned(),
            _ => "other".to_owned(),
        })
        .collect()
}

fn digest() -> Value {
    json!({"request_digest": "ab".repeat(32)})
}

#[test]
fn a_helper_that_does_not_know_chat_still_gets_the_turn() {
    let helper = helper();
    let receipt = Arc::new(Receipt::default());
    let (mut guest, turn) = helper.guest(&receipt, None);
    let events = std::thread::scope(|scope| {
        let older = scope.spawn(|| {
            // The released helper closes on a purpose it does not know.
            let (socket, purpose) = helper.accept();
            assert_eq!(purpose, "chat");
            drop(socket);
            let (mut socket, purpose) = helper.accept();
            assert_eq!(purpose, "worker");
            socket.write_all(&[1]).unwrap();
            let sent = line(&socket);
            say(
                &mut socket,
                &[json!({"delta": "Hi"}), json!({"complete": "Hi"})],
            );
            sent
        });
        guest.open_turn(&request(turn)).unwrap();
        let events = run(&mut guest).unwrap();
        assert_eq!(older.join().unwrap(), request(turn));
        events
    });
    assert_eq!(shape(&events), ["text Hi", "completed"]);
    // That helper is never asked or told anything more.
    assert!(!receipt.stored());
    assert!(helper.idle());
}

#[test]
fn the_seat_is_told_only_after_the_engine_stored_the_reply() {
    let helper = helper();
    let receipt = Arc::new(Receipt::default());
    let (mut guest, turn) = helper.guest(&receipt, None);
    let events = std::thread::scope(|scope| {
        let seat = scope.spawn(|| {
            let (mut socket, sent) = helper.chat(&SEAT3);
            say(
                &mut socket,
                &[
                    digest(),
                    json!({"activity": "reading"}),
                    json!({"activity": "a_label_from_a_newer_seat"}),
                    json!({"activity": "typing"}),
                    json!({"delta": "Hi"}),
                    json!({"complete": "Hi", "file": null}),
                ],
            );
            sent
        });
        guest.open_turn(&request(turn)).unwrap();
        let events = run(&mut guest).unwrap();
        assert_eq!(seat.join().unwrap(), request(turn));
        events
    });
    assert_eq!(
        shape(&events),
        [
            "started cloud_activity:reading",
            "ended",
            "text Hi",
            "completed"
        ]
    );
    // The reply has arrived and nothing is stored yet: the seat keeps it.
    assert!(helper.idle());
    std::thread::scope(|scope| {
        let seat = scope.spawn(|| helper.acknowledged());
        assert!(receipt.stored());
        assert_eq!(seat.join().unwrap(), json!({"ack_turn": turn.to_string()}));
    });
    // Once is enough.
    assert!(!receipt.stored());
    assert!(helper.idle());
}

#[test]
fn a_lost_last_line_is_asked_about_and_the_reply_still_arrives() {
    let helper = helper();
    let receipt = Arc::new(Receipt::default());
    let (mut guest, turn) = helper.guest(&receipt, None);
    let id = turn.to_string();
    let events = std::thread::scope(|scope| {
        let seat = scope.spawn(|| {
            let (mut socket, _) = helper.chat(&SEAT3);
            say(&mut socket, &[digest(), json!({"delta": "Hel"})]);
            // The connection goes before the last line does.
            drop(socket);
            let (mut socket, asked) = helper.chat(&SEAT3);
            assert_eq!(asked, json!({"query_turn": id}));
            say(
                &mut socket,
                &[json!({"turn_status": {"turn": id, "state": "accepted"}})],
            );
            drop(socket);
            let (mut socket, asked) = helper.chat(&SEAT3);
            assert_eq!(asked, json!({"query_turn": id}));
            say(
                &mut socket,
                &[json!({"turn_status": {"turn": id, "state": "completed", "reply": "Hello"}})],
            );
        });
        guest.open_turn(&request(turn)).unwrap();
        let events = run(&mut guest).unwrap();
        seat.join().unwrap();
        events
    });
    assert_eq!(shape(&events), ["text Hel", "text lo", "completed"]);
    assert!(helper.idle());
    std::thread::scope(|scope| {
        let seat = scope.spawn(|| helper.acknowledged());
        assert!(receipt.stored());
        assert_eq!(seat.join().unwrap(), json!({"ack_turn": id}));
    });
}

#[test]
fn a_seat_without_receipts_fails_a_lost_line_as_before() {
    let helper = helper();
    let receipt = Arc::new(Receipt::default());
    let (mut guest, turn) = helper.guest(&receipt, None);
    std::thread::scope(|scope| {
        let seat = scope.spawn(|| {
            let (mut socket, _) = helper.chat(&[]);
            say(&mut socket, &[json!({"delta": "Hel"})]);
        });
        guest.open_turn(&request(turn)).unwrap();
        assert!(run(&mut guest).is_err());
        seat.join().unwrap();
    });
    assert!(!receipt.stored());
    assert!(helper.idle());
}

#[test]
fn a_turn_the_seat_never_took_goes_out_once_more_and_only_once() {
    let helper = helper();
    let receipt = Arc::new(Receipt::default());
    let (mut guest, turn) = helper.guest(&receipt, None);
    let id = turn.to_string();
    std::thread::scope(|scope| {
        let seat = scope.spawn(|| {
            for _ in 0..2 {
                let (mut socket, sent) = helper.chat(&SEAT3);
                assert_eq!(sent, request(turn));
                say(&mut socket, &[digest()]);
                drop(socket);
                let (mut socket, asked) = helper.chat(&SEAT3);
                assert_eq!(asked, json!({"query_turn": id}));
                say(
                    &mut socket,
                    &[json!({"turn_status": {"turn": id, "state": "unknown"}})],
                );
            }
        });
        guest.open_turn(&request(turn)).unwrap();
        assert!(run(&mut guest).is_err());
        seat.join().unwrap();
    });
    assert!(!receipt.stored());
    assert!(helper.idle());
}

fn uncertain(turn: AgentTurnId) -> Delivery {
    Delivery {
        id: Uuid::new_v4(),
        turn: Turn {
            id: Uuid::parse_str(&turn.to_string()).unwrap(),
            session: Uuid::new_v4(),
            worker: Uuid::new_v4(),
            generation: 2,
        },
        context: vec![],
        work: vec![],
        history_boundary: 0,
        older_history_available: false,
        uncertain: true,
        continuation: true,
        resume_accepted: vec![],
    }
}

#[test]
fn a_reply_the_worker_died_before_storing_is_adopted_from_the_seat() {
    let helper = helper();
    let receipt = Arc::new(Receipt::default());
    // The newest earlier turn never reached the seat; the one before it ran.
    let (lost, ran) = (Uuid::new_v4(), Uuid::new_v4());
    let prior: Prior = Arc::new(move |_| Some(vec![lost, ran]));
    let (mut guest, turn) = helper.guest(&receipt, Some(prior));
    let events = std::thread::scope(|scope| {
        let seat = scope.spawn(|| {
            let (mut socket, asked) = helper.chat(&SEAT3);
            assert_eq!(asked, json!({"query_turn": lost}));
            say(
                &mut socket,
                &[json!({"turn_status": {"turn": lost, "state": "unknown"}})],
            );
            drop(socket);
            let (mut socket, asked) = helper.chat(&SEAT3);
            assert_eq!(asked, json!({"query_turn": ran}));
            say(
                &mut socket,
                &[json!({"turn_status": {"turn": ran, "state": "completed", "reply": "Done."}})],
            );
        });
        assert!(guest.recover(&uncertain(turn)));
        let events = run(&mut guest).unwrap();
        seat.join().unwrap();
        events
    });
    // Nothing was sent to the seat a second time, and the reply is this
    // turn's.
    assert_eq!(shape(&events), ["text Done.", "completed"]);
    std::thread::scope(|scope| {
        let seat = scope.spawn(|| helper.acknowledged());
        assert!(receipt.stored());
        // The seat is told about the turn it ran, not the one that asked.
        assert_eq!(seat.join().unwrap(), json!({"ack_turn": ran}));
    });
}

#[test]
fn earlier_turns_the_seat_never_took_leave_the_delivery_unsent() {
    let helper = helper();
    let receipt = Arc::new(Receipt::default());
    let earlier = Uuid::new_v4();
    let prior: Prior = Arc::new(move |_| Some(vec![earlier]));
    let (mut guest, turn) = helper.guest(&receipt, Some(prior));
    std::thread::scope(|scope| {
        let seat = scope.spawn(|| {
            let (mut socket, _) = helper.chat(&SEAT3);
            say(
                &mut socket,
                &[json!({"turn_status": {"turn": earlier, "state": "unknown"}})],
            );
        });
        assert!(guest.recover(&uncertain(turn)));
        assert!(run(&mut guest).is_err());
        seat.join().unwrap();
    });
    assert!(!receipt.stored());
    assert!(helper.idle());
    // A delivery with no earlier turn has nothing to ask about.
    let none: Prior = Arc::new(|_| Some(vec![]));
    let (mut guest, turn) = helper.guest(&receipt, Some(none));
    assert!(!guest.recover(&uncertain(turn)));
}

#[test]
fn a_seat_refusal_keeps_its_own_reason_and_is_acknowledged_once_recorded() {
    let helper = helper();
    let receipt = Arc::new(Receipt::default());
    let (mut guest, turn) = helper.guest(&receipt, None);
    std::thread::scope(|scope| {
        let seat = scope.spawn(|| {
            let (mut socket, _) = helper.chat(&SEAT3);
            say(
                &mut socket,
                &[digest(), json!({"error": "capability_unverified"})],
            );
        });
        guest.open_turn(&request(turn)).unwrap();
        assert!(run(&mut guest).is_err());
        seat.join().unwrap();
    });
    assert_eq!(receipt.refusal(), Some(SeatTurnError::CapabilityUnverified));
    assert!(matches!(
        receipt
            .refusal()
            .and_then(crate::configuration::SetupFailure::seat),
        Some(crate::configuration::SetupFailure::CapabilityUnverified)
    ));
    assert!(helper.idle());
    std::thread::scope(|scope| {
        let seat = scope.spawn(|| helper.acknowledged());
        assert!(receipt.stored());
        assert_eq!(seat.join().unwrap(), json!({"ack_turn": turn.to_string()}));
    });
}

#[test]
fn stop_tells_the_seat_and_a_finished_turn_is_left_alone() {
    let helper = helper();
    let receipt = Arc::new(Receipt::default());
    let (mut guest, turn) = helper.guest(&receipt, None);
    std::thread::scope(|scope| {
        let seat = scope.spawn(|| {
            let (mut socket, _) = helper.chat(&SEAT3);
            say(&mut socket, &[digest(), json!({"delta": "Hel"})]);
            let (mut stop, asked) = helper.chat(&SEAT3);
            say(&mut stop, &[json!({"interrupt": "sent"})]);
            drop(socket);
            asked
        });
        guest.open_turn(&request(turn)).unwrap();
        // The first line is the seat's receipt for the turn, which shows
        // nothing; the text follows it.
        let shown = (0..40).find_map(|_| guest.next_event(Duration::from_millis(250)).unwrap());
        assert!(matches!(shown, Some(AgentEvent::MessageDelta { .. })));
        guest.cancel(turn).unwrap();
        assert_eq!(seat.join().unwrap(), json!({"interrupt": turn.to_string()}));
    });
    // A stopped turn is not acknowledged: its receipt comes home with the Bot.
    assert!(!receipt.stored());
    // Stop after the turn ended has nothing to say.
    let (mut guest, turn) = helper.guest(&receipt, None);
    guest.done = true;
    guest.cancel(turn).unwrap();
    assert!(helper.idle());
}

#[test]
fn only_the_lines_of_the_carrier_are_read() {
    assert!(matches!(parse(br#"{"request_digest":"zz"}"#), Err(())));
    assert!(matches!(
        parse(br#"{"activity":"reading"}"#),
        Ok(Line::Activity(Some(SeatActivity::Reading)))
    ));
    assert!(matches!(
        parse(br#"{"activity":"dancing"}"#),
        Ok(Line::Activity(None))
    ));
    assert!(matches!(
        parse(br#"{"complete":"Hi","file":"notes.txt"}"#),
        Ok(Line::Frame(Frame::Complete(_)))
    ));
    assert!(matches!(parse(br#"{"complete":"Hi","extra":1}"#), Err(())));
    assert!(matches!(parse(br#"{"queued":1001}"#), Err(())));
    assert!(matches!(parse(br#"{"surprise":true}"#), Err(())));
}
