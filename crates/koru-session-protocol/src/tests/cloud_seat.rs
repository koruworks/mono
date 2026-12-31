// SPDX-License-Identifier: MPL-2.0

//! The cloud seat contract against its published fixtures. The digest
//! vectors in the file were written from the specification in another
//! language, so holding them here checks two readings of the same words.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::cloud_seat::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixtures {
    contract: String,
    notes: Vec<String>,
    alpn: Alpn,
    placement: Vec<Placement>,
    capabilities: Vec<String>,
    activities: Vec<ActivityCase>,
    turn_errors: Vec<ErrorCase>,
    startup_errors: Vec<String>,
    turn_states: Vec<String>,
    limits: Limits,
    frames: Vec<FrameCase>,
    rejected: Vec<FrameCase>,
    receipt_export: ReceiptExport,
    turn_request_digest: TurnRequestDigest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnRequestDigest {
    label: String,
    role_bytes: std::collections::BTreeMap<String, u8>,
    covered: Vec<String>,
    not_covered: Vec<String>,
    cases: Vec<DigestCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DigestCase {
    name: String,
    request: serde_json::Map<String, Value>,
    #[serde(default)]
    same_as: Option<String>,
    preimage_hex: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Alpn {
    seat_3: String,
    seat_2: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Placement {
    mode: SeatMode,
    selector: String,
    preimage: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivityCase {
    label: String,
    desktop_string: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorCase {
    code: String,
    legacy: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    line_bytes: usize,
    reply_chars: usize,
    queue_position: u16,
    activity_frames_per_turn: usize,
    capabilities: usize,
    query_turn_interval_ms: u64,
    receipt_batch_rows: usize,
    receipt_batch_bytes: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FrameCase {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    from: Option<String>,
    alpn: String,
    caps: Vec<String>,
    frame: Value,
    #[serde(default)]
    why: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptExport {
    digest_label: String,
    state_bytes: std::collections::BTreeMap<String, u8>,
    refused: String,
    exports: Vec<Export>,
    rejected_rows: Vec<RejectedRow>,
    rejected_order: RejectedOrder,
    rejected_requests: Vec<RejectedRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    name: String,
    manifest: Value,
    batches: Vec<Value>,
    header_hex: String,
    row_hex: Vec<String>,
    preimage_hex: String,
    exchange: Vec<Exchange>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    request: String,
    answer: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectedRow {
    name: String,
    row: Value,
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectedOrder {
    why: String,
    cases: Vec<OrderCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderCase {
    name: String,
    rows: Vec<SeatReceiptRow>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectedRequest {
    line: String,
    why: String,
}

fn fixtures() -> Fixtures {
    serde_json::from_str(SEAT_FIXTURES).expect("cloud seat fixtures")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Read `frame` as the type its case names, check it for the connection the
/// case describes, and write it back.
fn read(case: &FrameCase) -> Result<Value, String> {
    fn typed<T: DeserializeOwned + Serialize>(
        frame: &Value,
        check: impl FnOnce(&T) -> Result<(), &'static str>,
    ) -> Result<Value, String> {
        let value: T = serde_json::from_value(frame.clone()).map_err(|error| error.to_string())?;
        check(&value).map_err(str::to_owned)?;
        Ok(serde_json::to_value(&value).unwrap())
    }
    let seat_3 = case.alpn == "seat/3";
    let errors_v2 = case.caps.iter().any(|name| name == "errors-v2");
    let frame = &case.frame;
    match case.kind.as_str() {
        "hello" => typed::<SeatHello>(frame, |hello| hello.validate(seat_3)),
        "startup_failure" => typed::<SeatStartupFailure>(frame, |_| Ok(())),
        "queued" => typed::<SeatQueued>(frame, SeatQueued::validate),
        "delta" => typed::<SeatDelta>(frame, SeatDelta::validate),
        "activity" => typed::<SeatActivityFrame>(frame, |_| Ok(())),
        "approval_prompt" => typed::<SeatApprovalPrompt>(frame, SeatApprovalPrompt::validate),
        "approval_decision" => typed::<SeatApprovalDecision>(frame, |_| Ok(())),
        "interrupt" => typed::<SeatInterrupt>(frame, |_| Ok(())),
        "reply" => typed::<SeatReply>(frame, SeatReply::validate),
        "turn_error" => typed::<SeatTurnFailure>(frame, |failure| failure.validate(errors_v2)),
        "query_turn" => typed::<SeatQueryTurn>(frame, |_| Ok(())),
        "ack_turn" => typed::<SeatAckTurn>(frame, |_| Ok(())),
        "turn_status" => {
            typed::<SeatTurnStatusFrame>(frame, |status| status.turn_status.validate(errors_v2))
        }
        other => panic!("{}: no such frame type {other}", case.name),
    }
}

#[test]
fn the_names_and_limits_are_the_ones_the_fixtures_publish() {
    let fixtures = fixtures();
    assert_eq!(fixtures.contract, "Koru cloud seat carrier");
    assert!(!fixtures.notes.is_empty());
    assert_eq!(fixtures.alpn.seat_3.as_bytes(), SEAT_ALPN_V3);
    assert_eq!(fixtures.alpn.seat_2.as_bytes(), SEAT_ALPN_V2);
    assert_eq!(SEAT_PLACEMENT_LABEL.as_bytes(), SEAT_ALPN_V2);

    assert_eq!(
        fixtures.capabilities,
        SeatCapability::ALL.map(SeatCapability::as_str)
    );
    for capability in SeatCapability::ALL {
        assert_eq!(
            serde_json::to_value(capability).unwrap(),
            capability.as_str()
        );
        assert_eq!(SeatCapability::parse(capability.as_str()), Some(capability));
    }
    assert_eq!(SeatCapability::parse("future-thing-v9"), None);

    assert_eq!(
        fixtures
            .activities
            .iter()
            .map(|case| (case.label.as_str(), case.desktop_string.as_str()))
            .collect::<Vec<_>>(),
        SeatActivity::ALL.map(|activity| (activity.as_str(), activity.desktop_string()))
    );
    for activity in SeatActivity::ALL {
        assert_eq!(serde_json::to_value(activity).unwrap(), activity.as_str());
        assert_eq!(SeatActivity::parse(activity.as_str()), Some(activity));
    }

    assert_eq!(
        fixtures
            .turn_errors
            .iter()
            .map(|case| (case.code.as_str(), case.legacy.as_str()))
            .collect::<Vec<_>>(),
        SeatTurnError::ALL.map(|error| (error.as_str(), error.legacy().as_str()))
    );
    for error in SeatTurnError::ALL {
        assert_eq!(serde_json::to_value(error).unwrap(), error.as_str());
        assert_eq!(SeatTurnError::parse(error.as_str()), Some(error));
        // A stand-in is itself a `seat/2` code.
        assert!(error.legacy().is_legacy());
    }
    // Exactly the eight codes `seat/2` has stand for themselves.
    assert_eq!(
        SeatTurnError::ALL
            .into_iter()
            .filter(|error| error.is_legacy())
            .map(SeatTurnError::as_str)
            .collect::<Vec<_>>(),
        [
            "provider",
            "timeout",
            "signin",
            "interrupted",
            "rate_limit",
            "billing",
            "overloaded",
            "model_unavailable"
        ]
    );

    let startup: Vec<SeatStartupError> = fixtures
        .startup_errors
        .iter()
        .map(|word| serde_json::from_value(Value::String(word.clone())).unwrap())
        .collect();
    assert_eq!(startup.len(), 10);
    assert_eq!(
        serde_json::to_value(&startup).unwrap(),
        serde_json::to_value(&fixtures.startup_errors).unwrap()
    );
    assert_eq!(
        fixtures.turn_states,
        [
            SeatTurnState::Unknown,
            SeatTurnState::Accepted,
            SeatTurnState::Completed,
            SeatTurnState::Failed,
            SeatTurnState::Cancelled
        ]
        .map(|state| serde_json::to_value(state).unwrap())
    );

    let limits = &fixtures.limits;
    assert_eq!(limits.line_bytes, SEAT_MAX_LINE_BYTES);
    assert_eq!(limits.reply_chars, SEAT_MAX_REPLY_CHARS);
    assert_eq!(limits.queue_position, SEAT_MAX_QUEUE_POSITION);
    assert_eq!(limits.activity_frames_per_turn, SEAT_MAX_ACTIVITY_FRAMES);
    assert_eq!(limits.capabilities, SEAT_MAX_CAPABILITIES);
    assert_eq!(limits.query_turn_interval_ms, SEAT_QUERY_TURN_INTERVAL_MS);
    assert_eq!(limits.receipt_batch_rows, SEAT_RECEIPT_BATCH_ROWS);
    assert_eq!(limits.receipt_batch_bytes, SEAT_RECEIPT_BATCH_BYTES);

    let export = &fixtures.receipt_export;
    assert_eq!(export.digest_label.as_bytes(), SEAT_RECEIPT_DIGEST_LABEL);
    assert_eq!(export.refused, SEAT_RECEIPT_REFUSED);
    for state in [
        SeatReceiptState::Accepted,
        SeatReceiptState::Completed,
        SeatReceiptState::Failed,
        SeatReceiptState::Cancelled,
    ] {
        let word = serde_json::to_value(state).unwrap();
        assert_eq!(
            export.state_bytes[word.as_str().unwrap()],
            state.digest_byte()
        );
    }
    assert_eq!(export.state_bytes.len(), 4);
}

/// Each label stands for a string the desktop already has, so a hosted
/// Bot's activity needs no new wording. A renamed key must be renamed here.
#[test]
fn every_activity_names_a_string_the_desktop_has() {
    let strings = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../koru-i18n/src/strings.rs"),
    )
    .unwrap();
    for activity in SeatActivity::ALL {
        let key = activity.desktop_string();
        assert!(
            strings.lines().any(|line| line.trim() == format!("{key},")),
            "{key} is not a desktop string"
        );
    }
}

#[test]
fn every_fixture_frame_reads_checks_and_writes_back_unchanged() {
    let fixtures = fixtures();
    let mut names = BTreeSet::new();
    let mut kinds = BTreeSet::new();
    for case in &fixtures.frames {
        assert!(names.insert(case.name.as_str()), "{} twice", case.name);
        assert!(case.why.is_none(), "{}", case.name);
        assert!(
            matches!(case.from.as_deref(), Some("guest" | "client")),
            "{}",
            case.name
        );
        assert!(matches!(case.alpn.as_str(), "seat/2" | "seat/3"));
        // A capability is only ever in force on `seat/3`.
        assert!(
            case.caps.is_empty() || case.alpn == "seat/3",
            "{}",
            case.name
        );
        for name in &case.caps {
            assert!(SeatCapability::parse(name).is_some(), "{}", case.name);
        }
        kinds.insert(case.kind.as_str());
        match read(case) {
            Ok(written) => assert_eq!(written, case.frame, "{}", case.name),
            Err(error) => panic!("{}: {error}", case.name),
        }
        // What `seat/2` allows, `seat/3` allows.
        if case.alpn == "seat/2" {
            let later = FrameCase {
                name: case.name.clone(),
                kind: case.kind.clone(),
                from: None,
                alpn: "seat/3".into(),
                caps: SeatCapability::ALL.map(|c| c.as_str().to_owned()).to_vec(),
                frame: case.frame.clone(),
                why: None,
            };
            assert_eq!(read(&later).as_ref(), Ok(&case.frame), "{}", case.name);
        }
    }
    assert_eq!(
        kinds,
        BTreeSet::from([
            "hello",
            "startup_failure",
            "queued",
            "delta",
            "activity",
            "approval_prompt",
            "approval_decision",
            "interrupt",
            "reply",
            "turn_error",
            "query_turn",
            "ack_turn",
            "turn_status",
        ])
    );
}

#[test]
fn every_rejected_fixture_frame_is_refused() {
    let fixtures = fixtures();
    let mut names = BTreeSet::new();
    for case in &fixtures.rejected {
        assert!(names.insert(case.name.as_str()), "{} twice", case.name);
        assert!(case.why.as_deref().is_some_and(|why| !why.is_empty()));
        assert!(read(case).is_err(), "{} was read", case.name);
    }
    assert!(names.len() >= 20);
}

#[test]
fn a_capability_is_in_force_only_when_the_hello_lists_it() {
    let fixtures = fixtures();
    let hello = |name: &str| -> SeatHello {
        let case = fixtures
            .frames
            .iter()
            .find(|case| case.name == name)
            .unwrap();
        serde_json::from_value(case.frame.clone()).unwrap()
    };
    let every = hello("hello_seat_3_every_capability");
    assert!(SeatCapability::ALL.into_iter().all(|c| every.has(c)));

    // A name this build does not know is kept and ignored.
    let some = hello("hello_seat_3_some_and_one_unknown");
    assert!(some.has(SeatCapability::QueryTurnV1));
    assert!(!some.has(SeatCapability::ActivityV1));
    assert!(!some.has(SeatCapability::ErrorsV2));
    assert!(!some.has(SeatCapability::ReceiptExportV1));
    assert_eq!(some.caps.as_ref().unwrap()[1], "future-thing-v9");
    assert_eq!(some.validate(true), Ok(()));

    for name in [
        "hello_seat_3_no_capability",
        "hello_seat_3_without_the_list",
        "hello_seat_2",
        "hello_seat_2_provider_and_threads",
    ] {
        let none = hello(name);
        assert!(
            !SeatCapability::ALL.into_iter().any(|c| none.has(c)),
            "{name}"
        );
    }
    assert!(hello("hello_seat_2_provider_and_threads").chat_threads);
    assert!(!hello("hello_seat_2").chat_threads);
}

#[test]
fn an_activity_this_build_does_not_know_is_dropped_and_never_an_error() {
    let fixtures = fixtures();
    let frame = |name: &str| -> SeatActivityFrame {
        let case = fixtures
            .frames
            .iter()
            .find(|case| case.name == name)
            .unwrap();
        serde_json::from_value(case.frame.clone()).unwrap()
    };
    assert_eq!(frame("activity").known(), Some(SeatActivity::SearchingWeb));
    assert_eq!(frame("activity_label_not_known").known(), None);
}

#[test]
fn the_placement_digest_keeps_its_seat_2_label() {
    let fixtures = fixtures();
    assert_eq!(fixtures.placement.len(), 2);
    for case in &fixtures.placement {
        let preimage = seat_placement_preimage(case.mode, &case.selector);
        assert_eq!(preimage, case.preimage);
        assert!(preimage.starts_with("koru/compute/seat/2 "));
        assert_eq!(sha256(preimage.as_bytes()), case.sha256);
    }
}

#[test]
fn a_seat_id_is_canonical_and_never_nil() {
    let id: SeatId = "00000000-0000-5000-8000-0000000000e1".parse().unwrap();
    assert_eq!(id.to_string(), "00000000-0000-5000-8000-0000000000e1");
    assert_eq!(
        serde_json::to_value(id).unwrap(),
        "00000000-0000-5000-8000-0000000000e1"
    );
    assert!(!format!("{id:?}").contains("e1"));
    for bad in [
        "00000000-0000-0000-0000-000000000000",
        "00000000-0000-5000-8000-0000000000E1",
        "000000000000500080000000000000e1",
        "{00000000-0000-5000-8000-0000000000e1}",
        "",
    ] {
        assert!(bad.parse::<SeatId>().is_err(), "{bad}");
        assert!(serde_json::from_value::<SeatId>(Value::String(bad.into())).is_err());
    }
    assert_eq!(SeatId::new(uuid::Uuid::nil()), None);
}

#[test]
fn every_export_holds_its_digest_and_replays_request_by_request() {
    let fixtures = fixtures();
    let exports = &fixtures.receipt_export.exports;
    assert_eq!(
        exports.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["no_rows", "every_state_in_two_batches"]
    );
    for export in exports {
        let name = &export.name;
        let manifest: SeatReceiptManifest =
            serde_json::from_value(export.manifest.clone()).unwrap();
        assert_eq!(manifest.validate(), Ok(()), "{name}");
        assert_eq!(
            serde_json::to_value(&manifest).unwrap(),
            export.manifest,
            "{name}"
        );

        // Batch by batch, as a client reads them.
        let mut rows: Vec<SeatReceiptRow> = Vec::new();
        let mut running = Sha256::new();
        running.update(receipt_digest_header(
            manifest.transfer_id,
            manifest.total_count,
        ));
        for written in &export.batches {
            assert!(serde_json::to_vec(written).unwrap().len() <= SEAT_RECEIPT_BATCH_BYTES);
            let batch: SeatReceiptBatch = serde_json::from_value(written.clone()).unwrap();
            assert_eq!(
                batch.validate(&manifest, rows.len() as u32),
                Ok(()),
                "{name}"
            );
            assert!(receipt_rows_ascend(rows.last(), &batch.rows), "{name}");
            assert_eq!(&serde_json::to_value(&batch).unwrap(), written, "{name}");
            for row in &batch.rows {
                let mut bytes = Vec::new();
                row.write_digest_bytes(&mut bytes).unwrap();
                assert_eq!(hex(&bytes), export.row_hex[rows.len()], "{name}");
                running.update(&bytes);
                rows.push(row.clone());
            }
        }
        assert_eq!(rows.len() as u32, manifest.total_count, "{name}");
        assert_eq!(hex(&running.finalize()), manifest.total_sha256, "{name}");

        // And whole.
        assert_eq!(
            hex(&receipt_digest_header(
                manifest.transfer_id,
                manifest.total_count
            )),
            export.header_hex
        );
        assert_eq!(
            export.header_hex.len(),
            2 * (SEAT_RECEIPT_DIGEST_LABEL.len() + 16 + 4)
        );
        let preimage = receipt_digest_preimage(manifest.transfer_id, &rows).unwrap();
        assert_eq!(hex(&preimage), export.preimage_hex, "{name}");
        assert_eq!(
            export.preimage_hex,
            format!("{}{}", export.header_hex, export.row_hex.concat())
        );
        assert_eq!(sha256(&preimage), manifest.total_sha256, "{name}");

        // The requests, in the order a client sends them.
        let mut acknowledged = 0;
        let mut served = 0;
        let mut batches = export.batches.iter();
        let last = export.exchange.len() - 1;
        for (index, step) in export.exchange.iter().enumerate() {
            let verb = SeatReceiptVerb::parse(&step.request)
                .unwrap_or_else(|| panic!("{name}: {}", step.request));
            assert_eq!(verb.line(), step.request);
            match verb {
                SeatReceiptVerb::Manifest => {
                    assert_eq!(index, 0);
                    assert_eq!(step.answer, export.manifest);
                }
                SeatReceiptVerb::Read {
                    transfer_id,
                    offset,
                } => {
                    assert_eq!(transfer_id, manifest.transfer_id);
                    assert_eq!(offset, acknowledged);
                    let batch = batches.next().unwrap();
                    assert_eq!(&step.answer, batch);
                    served = offset + batch["rows"].as_array().unwrap().len() as u32;
                }
                SeatReceiptVerb::Ack {
                    transfer_id,
                    next_offset,
                } => {
                    assert_eq!(transfer_id, manifest.transfer_id);
                    assert_eq!(next_offset, served);
                    assert_eq!(step.answer, receipt_ack_reply(next_offset));
                    acknowledged = next_offset;
                }
                SeatReceiptVerb::Done {
                    transfer_id,
                    total_sha256,
                } => {
                    assert_eq!(index, last);
                    assert_eq!(transfer_id, manifest.transfer_id);
                    assert_eq!(total_sha256, manifest.total_sha256);
                    assert_eq!(acknowledged, manifest.total_count);
                    assert_eq!(step.answer, SEAT_RECEIPT_RELEASED);
                }
            }
        }
        assert!(batches.next().is_none(), "{name}");
        assert!(matches!(
            SeatReceiptVerb::parse(&export.exchange[last].request),
            Some(SeatReceiptVerb::Done { .. })
        ));
    }

    // The second export has a row in every state, text that is longer in
    // bytes than in characters, and a reply file.
    let states: Vec<SeatReceiptState> = exports[1]
        .batches
        .iter()
        .flat_map(|batch| batch["rows"].as_array().unwrap())
        .map(|row| serde_json::from_value(row["state"].clone()).unwrap())
        .collect();
    assert_eq!(
        states,
        [
            SeatReceiptState::Accepted,
            SeatReceiptState::Completed,
            SeatReceiptState::Failed,
            SeatReceiptState::Completed,
            SeatReceiptState::Cancelled
        ]
    );
    assert_eq!(exports[1].batches.len(), 2);
    assert!(exports[0].batches.is_empty());
}

/// The digest of a request as an end computes it: read the request's JSON,
/// take the covered keys' values, hash the bytes.
fn request_digest(request: &serde_json::Map<String, Value>) -> (String, String) {
    let id = |key: &str| -> Option<SeatId> {
        request
            .get(key)
            .map(|value| serde_json::from_value(value.clone()).unwrap())
    };
    let history: Vec<(SeatHistoryRole, String)> =
        serde_json::from_value(request["history"].clone()).unwrap();
    let history: Vec<(SeatHistoryRole, &str)> = history
        .iter()
        .map(|(role, body)| (*role, body.as_str()))
        .collect();
    let fields = SeatTurnRequestFields {
        turn: id("turn").unwrap(),
        peer: request.get("peer") == Some(&Value::Bool(true)),
        text: request["text"].as_str().unwrap(),
        history: &history,
        supersedes: id("supersedes"),
        chat_model: request
            .get("chat_model")
            .map(|model| model.as_str().unwrap()),
        chat_thread: id("chat_thread"),
    };
    let preimage = turn_request_digest_preimage(&fields).unwrap();
    (hex(&preimage), sha256(&preimage))
}

#[test]
fn a_turn_request_has_the_digest_the_fixtures_publish() {
    let fixtures = fixtures();
    let digest = &fixtures.turn_request_digest;
    assert_eq!(digest.label.as_bytes(), SEAT_TURN_REQUEST_DIGEST_LABEL);
    assert_eq!(digest.role_bytes.len(), SeatHistoryRole::ALL.len());
    for role in SeatHistoryRole::ALL {
        assert_eq!(serde_json::to_value(role).unwrap(), role.as_str());
        assert_eq!(SeatHistoryRole::parse(role.as_str()), Some(role));
        assert_eq!(digest.role_bytes[role.as_str()], role.digest_byte());
    }
    assert_eq!(SeatHistoryRole::parse("system"), None);
    assert_eq!(
        digest.covered,
        [
            "turn",
            "peer",
            "text",
            "history",
            "supersedes",
            "chat_model",
            "chat_thread"
        ]
    );
    assert_eq!(digest.not_covered, ["n", "treg"]);

    let mut seen: Vec<(&str, &str)> = Vec::new();
    let mut keys = BTreeSet::new();
    for case in &digest.cases {
        let name = case.name.as_str();
        // A request holds no key the digest does not account for.
        for key in case.request.keys() {
            assert!(
                digest.covered.contains(key) || digest.not_covered.contains(key),
                "{name}: {key}"
            );
            keys.insert(key.as_str());
        }
        let (preimage, sum) = request_digest(&case.request);
        assert_eq!(preimage, case.preimage_hex, "{name}");
        assert_eq!(sum, case.sha256, "{name}");
        assert!(preimage.starts_with(&hex(SEAT_TURN_REQUEST_DIGEST_LABEL)));
        match &case.same_as {
            // The same turn on another connection: another `n`, and `treg`
            // there or not.
            Some(other) => {
                let twin = digest
                    .cases
                    .iter()
                    .find(|earlier| &earlier.name == other)
                    .unwrap_or_else(|| panic!("{name}: no case {other}"));
                assert_eq!(twin.sha256, case.sha256, "{name}");
                assert_ne!(twin.request, case.request, "{name}");
                assert_ne!(twin.request.get("n"), case.request.get("n"), "{name}");
                let covered = |request: &serde_json::Map<String, Value>| -> Vec<Option<Value>> {
                    digest
                        .covered
                        .iter()
                        .map(|key| request.get(key).cloned())
                        .collect()
                };
                assert_eq!(covered(&twin.request), covered(&case.request), "{name}");
            }
            // A change to any covered key is another digest.
            None => {
                for (earlier, other) in &seen {
                    assert_ne!(*other, case.sha256, "{name} and {earlier}");
                }
                seen.push((name, case.sha256.as_str()));
            }
        }
    }
    // Between them the cases use every key a request has.
    assert_eq!(keys.len(), digest.covered.len() + digest.not_covered.len());
    assert_eq!(
        digest
            .cases
            .iter()
            .filter(|case| case.same_as.is_some())
            .count(),
        2
    );
}

#[test]
fn a_turn_request_digest_reads_values_and_never_the_line() {
    let turn: SeatId = "00000000-0000-4000-8000-0000000000e1".parse().unwrap();
    let base = SeatTurnRequestFields {
        turn,
        peer: false,
        text: "a",
        history: &[],
        supersedes: None,
        chat_model: None,
        chat_thread: None,
    };
    let bytes = |fields: &SeatTurnRequestFields<'_>| turn_request_digest_preimage(fields).unwrap();

    // The same request spelled with other escapes, spacing and key order is
    // the same values, and so the same bytes.
    let spelled: [&str; 2] = [
        r#"{"turn":"00000000-0000-4000-8000-0000000000e1","text":"Grüße\n","history":[]}"#,
        r#"{ "history": [], "n": 3, "text": "Gr\u00fc\u00dfe\u000a", "turn": "00000000-0000-4000-8000-0000000000e1" }"#,
    ];
    let digests: Vec<String> = spelled
        .iter()
        .map(|line| request_digest(&serde_json::from_str(line).unwrap()).1)
        .collect();
    assert_eq!(digests[0], digests[1]);

    // Lengths are written out, so text cannot slide into the history or a
    // model name into the text.
    let moved = SeatTurnRequestFields {
        text: "",
        history: &[(SeatHistoryRole::User, "a")],
        ..base
    };
    assert_ne!(bytes(&base), bytes(&moved));
    let model = SeatTurnRequestFields {
        chat_model: Some(""),
        ..base
    };
    assert_ne!(bytes(&base), bytes(&model));
    assert_eq!(bytes(&model).len(), bytes(&base).len() + 4);

    // A field too long to travel in a request has no digest.
    let long = "x".repeat(SEAT_MAX_LINE_BYTES + 1);
    for (field, fields) in [
        (
            "text",
            SeatTurnRequestFields {
                text: &long,
                ..base
            },
        ),
        (
            "history",
            SeatTurnRequestFields {
                history: &[(SeatHistoryRole::Assistant, &long)],
                ..base
            },
        ),
        (
            "chat_model",
            SeatTurnRequestFields {
                chat_model: Some(&long),
                ..base
            },
        ),
    ] {
        assert_eq!(turn_request_digest_preimage(&fields), Err(field));
    }
}

#[test]
fn rows_and_requests_outside_the_contract_are_refused() {
    let fixtures = fixtures();
    let export = &fixtures.receipt_export;
    let transfer: SeatId = "00000000-0000-4000-8000-0000000000d7".parse().unwrap();

    let mut names = BTreeSet::new();
    for case in &export.rejected_rows {
        assert!(names.insert(case.name.as_str()));
        assert!(!case.why.is_empty());
        // Every one is well-formed JSON for a row; it is what it says that
        // is refused, in the check and in the digest alike.
        let row: SeatReceiptRow = serde_json::from_value(case.row.clone()).unwrap();
        assert!(row.validate().is_err(), "{}", case.name);
        assert!(
            receipt_digest_preimage(transfer, std::slice::from_ref(&row)).is_err(),
            "{}",
            case.name
        );
    }
    assert_eq!(names.len(), 10);

    assert!(!export.rejected_order.why.is_empty());
    assert_eq!(export.rejected_order.cases.len(), 3);
    for case in &export.rejected_order.cases {
        assert!(case.rows.iter().all(|row| row.validate().is_ok()));
        assert!(!receipt_rows_ascend(None, &case.rows), "{}", case.name);
        assert_eq!(
            receipt_digest_preimage(transfer, &case.rows),
            Err("row order"),
            "{}",
            case.name
        );
    }

    for case in &export.rejected_requests {
        assert!(!case.why.is_empty());
        assert_eq!(SeatReceiptVerb::parse(&case.line), None, "{:?}", case.line);
    }
    assert_eq!(export.rejected_requests.len(), 12);
}

#[test]
fn a_batch_is_checked_against_its_manifest_and_the_read_that_asked_for_it() {
    let fixtures = fixtures();
    let export = &fixtures.receipt_export.exports[1];
    let manifest: SeatReceiptManifest = serde_json::from_value(export.manifest.clone()).unwrap();
    let first: SeatReceiptBatch = serde_json::from_value(export.batches[0].clone()).unwrap();
    let second: SeatReceiptBatch = serde_json::from_value(export.batches[1].clone()).unwrap();
    assert_eq!(first.validate(&manifest, 0), Ok(()));
    assert_eq!(second.validate(&manifest, 3), Ok(()));

    // Not the batch that was asked for.
    assert_eq!(second.validate(&manifest, 0), Err("offset"));
    let other = SeatReceiptManifest {
        transfer_id: "00000000-0000-4000-8000-0000000000d9".parse().unwrap(),
        ..manifest.clone()
    };
    assert_eq!(first.validate(&other, 0), Err("transfer_id"));
    // More rows than the export has left, and none at all.
    let short = SeatReceiptManifest {
        total_count: 2,
        ..manifest.clone()
    };
    assert_eq!(first.validate(&short, 0), Err("rows"));
    let empty = SeatReceiptBatch {
        rows: Vec::new(),
        ..first.clone()
    };
    assert_eq!(empty.validate(&manifest, 0), Err("rows"));
    // More rows than a batch holds.
    let row = |n: u128| SeatReceiptRow {
        turn_id: SeatId::new(uuid::Uuid::from_u128(n)).unwrap(),
        ..first.rows[0].clone()
    };
    let full = |count: u128| SeatReceiptBatch {
        rows: (1..=count).map(row).collect(),
        ..first.clone()
    };
    let roomy = SeatReceiptManifest {
        total_count: 1_000,
        ..manifest.clone()
    };
    assert_eq!(full(64).validate(&roomy, 0), Ok(()));
    assert_eq!(full(65).validate(&roomy, 0), Err("rows"));
    // Out of order inside the batch, and across two.
    let mut swapped = first.clone();
    swapped.rows.swap(0, 1);
    assert_eq!(swapped.validate(&manifest, 0), Err("row order"));
    assert!(!receipt_rows_ascend(second.rows.last(), &first.rows));
    assert!(receipt_rows_ascend(first.rows.last(), &second.rows));

    for bad in [
        SeatReceiptManifest {
            version: 2,
            ..manifest.clone()
        },
        SeatReceiptManifest {
            total_sha256: manifest.total_sha256.to_uppercase(),
            ..manifest.clone()
        },
    ] {
        assert!(bad.validate().is_err());
    }
}
