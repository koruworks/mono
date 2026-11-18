// SPDX-License-Identifier: MPL-2.0

//! Explicit disposable 500 MiB attachment measurements through real Iroh.
use super::*;
use koru_network_edge::PathKind;
use koru_network_iroh::{DirectPathPolicy, IrohNetworkConfig, RelayProviderConfig};
use koru_store_api::routes::workspaces::invitations::AttachmentStreamPiece;
use koru_store_core::shared_blobs::AttachmentFileIntent;
use koru_store_wire::AttachmentScope;

const BYTES: usize = 500 * 1024 * 1024;
const BLOCK: usize = 256 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit real direct 500 MiB attachment and Store edit probe"]
async fn shared_attachment_500_mib_real_direct() {
    measure(PathKind::Direct, BYTES).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit forced local-relay 500 MiB attachment and Store edit probe"]
async fn shared_attachment_500_mib_forced_loopback_relay() {
    measure(PathKind::Relay, BYTES).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit small attachment to exercise local-relay fixture shutdown"]
async fn shared_attachment_small_relay_fixture_shutdown() {
    measure(PathKind::Relay, 8 * 1024 * 1024).await;
}

async fn measure(expected: PathKind, size: usize) {
    let relay = if expected == PathKind::Relay {
        Some(
            koru_relay_test_support::TestRelayServer::start()
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let config = IrohNetworkConfig {
        relay_provider: relay
            .as_ref()
            .map_or(RelayProviderConfig::Disabled, |relay| {
                RelayProviderConfig::CustomUrls(vec![relay.url().to_string()])
            }),
        direct_paths: if relay.is_some() {
            DirectPathPolicy::TestRelayOnly
        } else {
            DirectPathPolicy::Prefer
        },
        ..IrohNetworkConfig::isolated()
    };
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let a = LiveNode::create_config(root_a.path(), 81, false, config.clone()).await;
    let b = LiveNode::create_config(root_b.path(), 82, false, config).await;
    if relay.is_some() {
        eventually(|| {
            [&a, &b].into_iter().all(|node| {
                matches!(
                    node.runtime.status().relay,
                    koru_network_iroh::RelayConnectionStatus::Connected { .. }
                )
            })
        })
        .await;
        for node in [&a, &b] {
            let address = node.address().await;
            assert!(address.relay_url.is_some() && address.direct_addresses.is_empty());
            // The hermetic test endpoint cannot look up the member by ID.
            // Use its advertised home relay after it has actually connected.
            Shared::set_route(node.endpoint(), address);
        }
    }
    let workspace = a.fixture.workspace;
    let edit = a
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(workspace, "Concurrent edits", "page", None, None, at())
        .unwrap()
        .0;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    let genesis = unit_of(&a, workspace).0.genesis_id;
    let owner = a.fixture.state.invitation_service().unwrap();
    let mut upload = owner
        .begin_attachment_file(
            workspace,
            genesis,
            AttachmentFileIntent {
                name: "transport-fixture.bin".into(),
                mime: "application/octet-stream".into(),
                parent: None,
                index: None,
                idempotency_key: "large transport performance".into(),
            },
            None,
        )
        .await
        .unwrap();
    let block = vec![0x57; BLOCK];
    for _ in 0..size / BLOCK {
        upload = upload.write(&block).unwrap();
    }
    let file = owner
        .finish_attachment_file(upload.finish().unwrap())
        .await
        .unwrap();
    let expected_hash = file.blob.hash.clone();
    assert_eq!(file.blob.size, size as u64);
    join(&a, &b, MemberRole::Viewer).await;
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    one_session(&a, &b).await;
    eventually(|| b.host.has_attachment_holder(workspace, a.profile())).await;
    a.ingress.paths.lock().unwrap().clear();
    let scope = AttachmentScope {
        workspace,
        genesis,
        document: file.document,
        hash: expected_hash.clone(),
    };
    let viewer = b.fixture.state.invitation_service().unwrap();
    let start = Instant::now();
    let baseline = working_set_bytes();
    let mut peak = baseline.unwrap_or_default();
    let transfer = tokio::spawn(async move {
        let mut body = viewer.stream_attachment(scope).await.unwrap();
        let mut digest = blake3::Hasher::new();
        let mut length = 0;
        loop {
            match body.pieces.recv().await.unwrap().unwrap() {
                AttachmentStreamPiece::Bytes(bytes) => {
                    assert!(bytes.len() <= BLOCK);
                    length += bytes.len() as u64;
                    digest.update(&bytes);
                }
                AttachmentStreamPiece::End => return (length, digest.finalize()),
            }
        }
    });
    let snapshot = a
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, edit)
        .unwrap();
    let mut page = koru_core::schema::WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    let mut latencies = Vec::new();
    let mut measuring = None;
    loop {
        peak = peak.max(working_set_bytes().unwrap_or_default());
        if transfer.is_finished() {
            break;
        }
        if !a.ingress.paths.lock().unwrap().is_empty() {
            measuring.get_or_insert_with(Instant::now);
            let before = page.doc().oplog_vv();
            page.insert(
                koru_core::schema::Parent::Root,
                koru_core::node::Node::paragraph("a concurrent bounded Store edit").unwrap(),
            )
            .unwrap();
            let delta = page.export_updates_since(&before).unwrap();
            let edited = Instant::now();
            local_edit(&a, workspace, edit, delta, true).unwrap();
            latencies.push(edited.elapsed().as_secs_f64() * 1000.0);
            a.fixture.state.notify_document_change(edit);
        }
        assert!(
            start.elapsed() < Duration::from_secs(240),
            "attachment transfer did not finish"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (transferred, digest) = transfer.await.unwrap();
    let wall = start.elapsed().as_secs_f64();
    let edit_window = measuring.unwrap().elapsed().as_secs_f64();
    let observed = a.ingress.paths.lock().unwrap().clone();
    assert_eq!(
        observed,
        vec![expected],
        "the next incoming session was this attachment"
    );
    assert_eq!(transferred, size as u64);
    assert_eq!(digest.to_hex().as_str(), expected_hash.digest());
    assert!(!latencies.is_empty());
    latencies.sort_by(f64::total_cmp);
    let nth =
        |rank: f64| latencies[((rank * latencies.len() as f64).ceil() as usize).saturating_sub(1)];
    eprintln!(
        "attachment path={expected:?} bytes={transferred} wall_s={wall:.3} concurrent_edit_s={edit_window:.3} edits={} Store_edit_p50_ms={:.3} p95_ms={:.3} max_ms={:.3} combined_process_baseline_bytes={baseline:?} sampled_peak_bytes={peak} sampled_increment_bytes={}",
        latencies.len(),
        nth(0.5),
        nth(0.95),
        nth(1.0),
        peak.saturating_sub(baseline.unwrap_or(peak))
    );
    // The timing window is over, but the last concurrent page edit may
    // still own a Live Store turn. Observe its durable delivery and retire
    // both disposable Live sessions before the strict fixture shutdown.
    let last_edit = page.doc().oplog_vv();
    eventually(|| {
        b.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .version(workspace, edit)
            .is_ok_and(|version| version == last_edit)
    })
    .await;
    a.host.live().cancel_all();
    b.host.live().cancel_all();
    wait_held(&a, 0).await;
    wait_held(&b, 0).await;
    drop(owner);
    b.stop_with_store_drain(true).await;
    a.stop_with_store_drain(true).await;
    if let Some(relay) = relay {
        relay.shutdown().await.unwrap();
    }
}

#[cfg(windows)]
fn working_set_bytes() -> Option<usize> {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    // The pseudo-handle belongs to this disposable test process only.
    unsafe {
        let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        counters.cb = std::mem::size_of_val(&counters) as u32;
        (GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) != 0)
            .then_some(counters.WorkingSetSize)
    }
}

#[cfg(not(windows))]
fn working_set_bytes() -> Option<usize> {
    None
}
