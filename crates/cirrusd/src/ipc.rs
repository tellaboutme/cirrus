//! Unix socket server ($XDG_RUNTIME_DIR/cirrus.sock) and a small client for `cirrusd ctl`.

use crate::daemon::Msg;
use cirrus_proto::{Event, PROTO_VERSION, Request, decode_frames, encode, socket_path};
use std::os::unix::fs::PermissionsExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};

/// Binds the socket. Returns None if another daemon already answers on it.
pub async fn bind() -> std::io::Result<Option<UnixListener>> {
    let path = socket_path();
    if UnixStream::connect(&path).await.is_ok() {
        return Ok(None);
    }
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(Some(l))
}

pub async fn serve(listener: UnixListener, tx: mpsc::UnboundedSender<Msg>, events: broadcast::Sender<Event>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let rx = events.subscribe();
        let tx = tx.clone();
        tokio::task::spawn_local(async move {
            if let Err(e) = client(stream, tx, rx).await {
                tracing::debug!("ipc client: {e}");
            }
        });
    }
}

async fn client(stream: UnixStream, tx: mpsc::UnboundedSender<Msg>, mut events: broadcast::Receiver<Event>) -> std::io::Result<()> {
    let (mut rd, mut wr) = stream.into_split();
    wr.write_all(&encode(&Event::Hello { version: PROTO_VERSION })?).await?;
    let _ = tx.send(Msg::Req(Request::Snapshot));
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = vec![0u8; 16 * 1024];
    let mut is_ui = false;
    let r = client_loop(&mut rd, &mut wr, &tx, &mut events, &mut buf, &mut chunk, &mut is_ui).await;
    if is_ui {
        let _ = tx.send(Msg::UiGone);
    }
    r
}

#[allow(clippy::too_many_arguments)]
async fn client_loop(
    rd: &mut tokio::net::unix::OwnedReadHalf,
    wr: &mut tokio::net::unix::OwnedWriteHalf,
    tx: &mpsc::UnboundedSender<Msg>,
    events: &mut broadcast::Receiver<Event>,
    buf: &mut Vec<u8>,
    chunk: &mut [u8],
    is_ui: &mut bool,
) -> std::io::Result<()> {
    loop {
        tokio::select! {
            n = rd.read(chunk) => {
                let n = n?;
                if n == 0 { return Ok(()) }
                buf.extend_from_slice(&chunk[..n]);
                for r in decode_frames::<Request>(buf)? {
                    if matches!(r, Request::RegisterUi) { *is_ui = true; }
                    let _ = tx.send(Msg::Req(r));
                }
            }
            ev = events.recv() => match ev {
                Ok(e) => wr.write_all(&encode(&e)?).await?,
                Err(broadcast::error::RecvError::Lagged(_)) => { let _ = tx.send(Msg::Req(Request::Snapshot)); }
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            }
        }
    }
}

/// Sends requests and returns the events received until `until` says stop (or the socket closes).
pub async fn call(reqs: &[Request], mut until: impl FnMut(&Event) -> bool) -> std::io::Result<()> {
    let mut s = UnixStream::connect(socket_path()).await?;
    for r in reqs {
        s.write_all(&encode(r)?).await?;
    }
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = s.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        for e in decode_frames::<Event>(&mut buf)? {
            if until(&e) {
                return Ok(());
            }
        }
    }
}
