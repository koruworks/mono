// SPDX-License-Identifier: MPL-2.0

use super::*;

/// Observe the real transport's readiness without changing its behavior.
struct ObserveWrite<S> {
    inner: S,
    pending: Option<oneshot::Sender<()>>,
}
impl<S: AsyncRead + Unpin> AsyncRead for ObserveWrite<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}
impl<S: AsyncWrite + Unpin> AsyncWrite for ObserveWrite<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let result = std::pin::Pin::new(&mut self.inner).poll_write(cx, buf);
        if result.is_pending() {
            if let Some(pending) = self.pending.take() {
                let _ = pending.send(());
            }
        }
        result
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn within<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), work)
        .await
        .expect("transport fixture deadline")
}

#[tokio::test]
async fn actual_async_framing_matches_existing_binary_codec_and_registration() {
    within(async {
        let (mut a, mut b) = tokio::io::duplex(32);
        let frame = WireFrame {
            kind: Kind::Data,
            session_id: 7,
            body: vec![3; 128],
        };
        let mut expected = Vec::new();
        write_wire(
            &mut expected,
            WireFrame {
                kind: frame.kind,
                session_id: frame.session_id,
                body: frame.body.clone(),
            },
        )
        .unwrap();
        let writer = tokio::spawn(async move {
            write(&mut a, frame).await.unwrap();
        });
        let mut actual = vec![0; expected.len()];
        b.read_exact(&mut actual).await.unwrap();
        writer.await.unwrap();
        assert_eq!(actual, expected);
        let (mut a, mut b) = tokio::io::duplex(32);
        let writer = tokio::spawn(async move {
            write_registration(&mut a, WIRE_VERSION, &RegistrationReply::Accepted)
                .await
                .unwrap();
        });
        let (version, reply): (_, RegistrationReply) = read_registration(&mut b).await.unwrap();
        assert_eq!(version, WIRE_VERSION);
        assert_eq!(reply, RegistrationReply::Accepted);
        writer.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn async_reader_rejects_unknown_version_kind_and_oversize_before_body_allocation() {
    within(async {
        for mutation in 0..3 {
            let mut header = [0; HEADER_LEN];
            header[..4].copy_from_slice(&MAGIC);
            header[4] = WIRE_VERSION;
            header[5] = Kind::CreationRequest as u8;
            header[6..14].copy_from_slice(&1u64.to_le_bytes());
            match mutation {
                0 => header[4] -= 1,
                1 => header[5] = 255,
                _ => header[14..].copy_from_slice(&((MAX_CONTROL + 1) as u32).to_le_bytes()),
            }
            let (mut output, mut input) = tokio::io::duplex(HEADER_LEN);
            output.write_all(&header).await.unwrap();
            // Keep output open and provide no body: refusal must inspect the
            // header, rather than wait for or allocate an oversized payload.
            assert_eq!(
                read(&mut input).await.err().unwrap().kind(),
                std::io::ErrorKind::InvalidData
            );
        }
    })
    .await;
}

#[tokio::test]
async fn closed_and_last_owner_drop_release_both_halves_even_with_blocked_writer() {
    for explicit in [false, true] {
        let (a, mut peer) = tokio::io::duplex(1);
        let link = Link::attach(a, Side::Gateway, None).unwrap();
        let weak = Arc::downgrade(&link.core);
        let permit = link.creation_attempt();
        link.core
            .control
            .try_send(WireFrame {
                kind: Kind::Disconnected,
                session_id: 1,
                body: vec![],
            })
            .unwrap();
        tokio::task::yield_now().await;
        if explicit {
            link.close();
        }
        drop(link);
        assert!(permit.with_current(|| Ok(())).is_err());
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let mut data = Vec::new();
            peer.read_to_end(&mut data).await.unwrap();
            while weak.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_close_serializes_after_the_held_publication_and_before_the_next() {
    let (a, _peer) = tokio::io::duplex(1);
    let link = Link::attach(a, Side::Gateway, None).unwrap();
    let attempt = link.creation_attempt();
    let (entered, waiting) = oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let (published, publication_done) = oneshot::channel();
    let order = Arc::new(Mutex::new(Vec::new()));
    let committed = order.clone();
    let publisher = std::thread::spawn(move || {
        let result = attempt.with_current(|| {
            entered.send(()).unwrap();
            let _ = blocked.recv();
            committed.lock().unwrap().push("commit");
            Ok(())
        });
        let _ = published.send(result);
    });
    within(waiting).await.unwrap();
    let closer_link = link.clone();
    let closed = order.clone();
    let (retired, retirement_done) = oneshot::channel();
    let closer = std::thread::spawn(move || {
        closer_link.close();
        closed.lock().unwrap().push("close");
        let _ = retired.send(());
    });
    release.send(()).unwrap();
    within(publication_done).await.unwrap().unwrap();
    within(retirement_done).await.unwrap();
    publisher.join().unwrap();
    closer.join().unwrap();
    assert_eq!(*order.lock().unwrap(), vec!["commit", "close"]);
    assert!(link.with_creation_current(|| Ok(())).is_err());
}

#[tokio::test]
#[ignore = "native IPC acceptance; owns disposable filesystem endpoint"]
async fn native_async_ipc_idle_close_is_observed_by_the_other_side() {
    within(async {
        let root = tempfile::tempdir().unwrap();
        let endpoint = koru_ipc::Endpoint::for_service_root(
            koru_ipc::AGENT_GATEWAY_BRIDGE,
            "internal-debug",
            root.path(),
        )
        .unwrap();
        let listener = koru_ipc::AsyncListener::bind(endpoint.clone()).unwrap();
        let connecting =
            tokio::spawn(async move { koru_ipc::connect_async(&endpoint).await.unwrap() });
        let server = listener.accept().await.unwrap();
        let client = connecting.await.unwrap();
        assert!(koru_ipc::same_user(&server));
        assert!(koru_ipc::same_user(&client));
        let agent = Link::attach(server, Side::Agent, None).unwrap();
        let gateway = Link::attach(client, Side::Gateway, None).unwrap();
        agent
            .core
            .control
            .try_send(WireFrame {
                kind: Kind::Disconnected,
                session_id: 42,
                body: vec![],
            })
            .unwrap();
        assert!(matches!(
            gateway.connection_event().await,
            Some(ConnectionEvent::Disconnected { connection_id: 42 })
        ));
        agent.close();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gateway.is_closed() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "native IPC backpressure acceptance; owns disposable filesystem endpoint"]
async fn native_pending_writer_and_reader_are_cancelled_on_close_or_last_owner_drop() {
    within(async {
        for explicit in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let endpoint = koru_ipc::Endpoint::for_service_root(
                koru_ipc::AGENT_GATEWAY_BRIDGE,
                "internal-debug",
                root.path(),
            )
            .unwrap();
            let listener = koru_ipc::AsyncListener::bind(endpoint.clone()).unwrap();
            let connecting =
                tokio::spawn(async move { koru_ipc::connect_async(&endpoint).await.unwrap() });
            let server = listener.accept().await.unwrap();
            let mut client = connecting.await.unwrap();
            assert!(koru_ipc::same_user(&server));
            assert!(koru_ipc::same_user(&client));
            let (pending, observed) = oneshot::channel();
            let link = Link::attach(
                ObserveWrite {
                    inner: server,
                    pending: Some(pending),
                },
                Side::Gateway,
                None,
            )
            .unwrap();
            let weak = Arc::downgrade(&link.core);
            let permit = link.creation_attempt();
            let writer = link.core.writer.clone();
            // The peer stays unread. At most 8 MiB is submitted and the actual
            // socket's poll_write must report Pending, not merely a task yield.
            let producer = tokio::spawn(async move {
                for _ in 0..128 {
                    if writer
                        .send(WireFrame {
                            kind: Kind::Data,
                            session_id: 7,
                            body: vec![3; DATA_CHUNK],
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
            observed.await.unwrap();
            if explicit {
                link.close();
            }
            drop(link);
            producer.abort();
            let _ = producer.await;
            assert!(permit.with_current(|| Ok(())).is_err());
            let mut drained = Vec::new();
            client.read_to_end(&mut drained).await.unwrap();
            assert!(drained.len() <= 128 * (HEADER_LEN + DATA_CHUNK));
            while weak.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        }
    })
    .await;
}
