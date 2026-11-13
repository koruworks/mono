// SPDX-License-Identifier: MPL-2.0

//! Same bounded framing on owned async I/O. Closing cancels both pumps; neither
//! a parked read nor a blocked write can retain the socket through a Core cycle.
use super::*;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(super) fn attach<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    stream: S,
    side: Side,
    egress: Option<Arc<dyn NetworkEgress>>,
    issuer: Option<Arc<creation::IssuerHandle>>,
    signer: Option<Arc<signer::SignerHandle>>,
    registration: bool,
) -> Result<Link, String> {
    let runtime = tokio::runtime::Handle::try_current()
        .map_err(|_| "the bridge must attach inside a Tokio runtime".to_owned())?;
    let (mut reader, mut output) = tokio::io::split(stream);
    let (writer, mut outgoing) = mpsc::channel(WRITE_CAPACITY);
    let (control, mut controls) = mpsc::channel(CONTROL_CAPACITY);
    let (accepted_tx, accepted_rx) = mpsc::channel(SESSION_CAPACITY);
    let (connection_tx, connection_rx) = mpsc::channel(SESSION_CAPACITY);
    let (creation, requests) = creation::State::new();
    let core = Arc::new(Core {
        tasks: Mutex::new(Vec::new()),
        side,
        current: RwLock::new(()),
        creation,
        collaborator: collaborator::State::new(),
        signer: signer::State::new(signer),
        link_id: collaborator::next_owner(),
        egress: egress.clone(),
        opening: Mutex::new(HashMap::new()),
        writer,
        control,
        routes: Arc::new(Mutex::new(HashMap::new())),
        pending: Arc::new(Mutex::new(HashMap::new())),
        next_session: AtomicU64::new(side.first_session()),
        closed: AtomicBool::new(false),
        runtime: runtime.clone(),
    });
    creation::start(&core, requests, issuer);
    let writer_core = core.clone();
    let writer_task = runtime.spawn(async move {
        let _shutdown = ReaderShutdown::new(writer_core);
        if registration
            && write_registration(&mut output, WIRE_VERSION, &RegistrationReply::Accepted)
                .await
                .is_err()
        {
            return;
        }
        loop {
            let frame = tokio::select! {
                biased;
                frame = controls.recv() => frame,
                frame = outgoing.recv() => frame,
            };
            let Some(frame) = frame else {
                break;
            };
            if write(&mut output, frame).await.is_err() {
                break;
            }
        }
    });
    register_task(&core, writer_task.abort_handle());
    let reader_core = core.clone();
    let reader_task = runtime.spawn(async move {
        let _shutdown = ReaderShutdown::new(reader_core.clone());
        while let Ok(frame) = read(&mut reader).await {
            if dispatch(
                &reader_core,
                &accepted_tx,
                &connection_tx,
                egress.as_ref(),
                frame,
            )
            .await
            .is_err()
            {
                break;
            }
        }
    });
    register_task(&core, reader_task.abort_handle());
    Ok(Link {
        _lifetime: Arc::new(Lifetime(core.clone())),
        core,
        accepted: Arc::new(tokio::sync::Mutex::new(accepted_rx)),
        connections: Arc::new(tokio::sync::Mutex::new(connection_rx)),
    })
}

async fn write(output: &mut (impl AsyncWrite + Unpin), frame: WireFrame) -> std::io::Result<()> {
    let cap = if frame.kind == Kind::Data {
        DATA_CHUNK
    } else {
        MAX_CONTROL
    };
    if frame.body.len() > cap {
        return Err(invalid());
    }
    let mut header = [0u8; HEADER_LEN];
    header[..4].copy_from_slice(&MAGIC);
    header[4] = WIRE_VERSION;
    header[5] = frame.kind as u8;
    header[6..14].copy_from_slice(&frame.session_id.to_le_bytes());
    header[14..].copy_from_slice(&(frame.body.len() as u32).to_le_bytes());
    output.write_all(&header).await?;
    output.write_all(&frame.body).await?;
    output.flush().await
}

async fn read(input: &mut (impl AsyncRead + Unpin)) -> std::io::Result<WireFrame> {
    let mut header = [0u8; HEADER_LEN];
    input.read_exact(&mut header).await?;
    if header[..4] != MAGIC || header[4] != WIRE_VERSION {
        return Err(invalid());
    }
    let kind = Kind::parse(header[5])?;
    let session_id = u64::from_le_bytes(header[6..14].try_into().expect("fixed header"));
    let len = u32::from_le_bytes(header[14..].try_into().expect("fixed header")) as usize;
    let cap = if kind == Kind::Data {
        DATA_CHUNK
    } else {
        MAX_CONTROL
    };
    if len > cap {
        return Err(invalid());
    }
    let mut body = vec![0; len];
    input.read_exact(&mut body).await?;
    Ok(WireFrame {
        kind,
        session_id,
        body,
    })
}

/// Registration uses the existing IPC codec, bounded to this bridge's control
/// size. The caller wraps the entire handshake in one cancellation deadline.
pub async fn read_registration<T: for<'de> Deserialize<'de>>(
    input: &mut (impl AsyncRead + Unpin),
) -> std::io::Result<(u8, T)> {
    let mut header = [0; koru_ipc::frame::HEADER_LEN];
    input.read_exact(&mut header).await?;
    let header = koru_ipc::frame::parse_header(&header)?;
    if header.body_len > MAX_CONTROL {
        return Err(invalid());
    }
    let mut body = vec![0; header.body_len];
    input.read_exact(&mut body).await?;
    let value = serde_json::from_slice(&body).map_err(|_| invalid())?;
    Ok((header.version, value))
}

pub async fn write_registration(
    output: &mut (impl AsyncWrite + Unpin),
    version: u8,
    value: &impl Serialize,
) -> std::io::Result<()> {
    let bytes = koru_ipc::frame::encode(version, value)?;
    if bytes.len() > MAX_CONTROL + koru_ipc::frame::HEADER_LEN {
        return Err(invalid());
    }
    output.write_all(&bytes).await?;
    output.flush().await
}

fn invalid() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid bridge frame")
}

#[cfg(test)]
mod tests;
