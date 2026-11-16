// SPDX-License-Identifier: MPL-2.0

use super::*;
use futures_util::Sink;
use std::pin::Pin;

pub(crate) async fn write_frame<S: Sink<Message> + Unpin>(
    sink: &mut S,
    state: &Arc<AppState>,
    mut frame: QueuedFrame,
) -> Result<(), ()> {
    let Some(subscription) = frame.subscription.clone() else {
        return sink
            .send(Message::Binary(frame.bytes.into()))
            .await
            .map_err(|_| ());
    };
    if !subscription.is_current() {
        return Ok(());
    }
    let mut published = false;
    // One bounded refresh attempt of the original basis. No batch prefetch,
    // no fresh admission for old bytes, and no spin under catalog contention.
    for attempt in 0..2 {
        futures_util::future::poll_fn(|cx| Pin::new(&mut *sink).poll_ready(cx))
            .await
            .map_err(|_| ())?;
        let mut slot_attempted = false;
        let result = {
            let mut publish = || {
                slot_attempted = true;
                Pin::new(&mut *sink)
                    .start_send(Message::Binary(std::mem::take(&mut frame.bytes).into()))
                    .map_err(|_| koru_store_core::Error::bare(koru_store_core::Code::Internal))
            };
            match &subscription.current_permit() {
                Some(permit) => match state.store.lock() {
                    Ok(mut store) => subscription
                        .with_current(|| store.publish_local_read_frame(permit, &mut publish)),
                    Err(_) => Err(koru_store_core::Error::bare(
                        koru_store_core::Code::Internal,
                    )),
                },
                None => subscription.with_current(publish),
            }
        };
        // Once the callback consumes the bytes, neither a transport failure
        // nor a later reservation-release error can become authority retry.
        // Retrying here would submit an empty body or duplicate a filled slot.
        if slot_attempted {
            result.map_err(|_| ())?;
            published = true;
            break;
        }
        if result.is_ok() {
            return Err(()); // A reservation must not report an unperformed effect.
        }
        if !subscription.is_current() {
            return Ok(());
        }
        if attempt == 0 {
            let Some(permit) = subscription.current_permit() else {
                break;
            };
            let state = state.clone();
            // A presence room takes its read again in place: the governance
            // moved (a name, a role elsewhere), and while the same member
            // still reads the document the window keeps its room. A member
            // who no longer reads is refused here, and the room ends below.
            if subscription.crdt == CrdtType::LoroEphemeralStore {
                let Room::Document(document) = subscription.room.clone() else {
                    break;
                };
                let renewed = tokio::task::spawn_blocking(move || {
                    let fresh = state
                        .store
                        .lock()
                        .map_err(|_| koru_store_core::Error::bare(koru_store_core::Code::Internal))?
                        .local_client()
                        .prepare_local_read_publication(permit.workspace(), document)?;
                    if !fresh.same_reader(&permit) {
                        return Err(koru_store_core::Error::bare(
                            koru_store_core::Code::Forbidden,
                        ));
                    }
                    Ok(fresh)
                })
                .await;
                match renewed {
                    Ok(Ok(fresh)) => subscription.renew(fresh),
                    _ => break,
                }
                continue;
            }
            let refreshed = tokio::task::spawn_blocking(move || {
                state
                    .store
                    .lock()
                    .map_err(|_| koru_store_core::Error::bare(koru_store_core::Code::Internal))?
                    .refresh_local_read_publication(&permit)
            })
            .await;
            if !matches!(refreshed, Ok(Ok(()))) {
                break;
            }
        }
    }
    if published {
        // The guarded effect filled exactly one SplitSink slot. Its flush
        // may finish in flight, after every Store/authority guard has dropped.
        sink.flush().await.map_err(|_| ())?;
    } else if subscription.retire() {
        let hint = ProtocolMessage::RoomError {
            crdt: subscription.crdt,
            room_id: subscription.room.to_id(),
            code: RoomErrorCode::RejoinSuggested,
            message: "room read authority changed; join again".into(),
        };
        for frame in encode_frames(&hint)? {
            sink.send(Message::Binary(frame.into()))
                .await
                .map_err(|_| ())?;
        }
    }
    Ok(())
}
