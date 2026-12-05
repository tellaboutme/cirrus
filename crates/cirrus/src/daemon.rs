//! Connection to cirrusd: starts it if needed, forwards requests, delivers events. Reconnects.

use cirrus_proto::{Event, Request, decode_frames, encode, socket_path};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

fn spawn_daemon() {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("cirrusd"))).filter(|p| p.exists());
    let mut cmd = std::process::Command::new(exe.unwrap_or_else(|| "cirrusd".into()));
    cmd.process_group(0).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    match cmd.spawn() {
        // The daemon outlives us; reap it if it exits while we run.
        Ok(mut c) => drop(std::thread::spawn(move || c.wait())),
        Err(e) => tracing::warn!("cannot start cirrusd: {e}"),
    }
}

async fn connect() -> Option<UnixStream> {
    if let Ok(s) = UnixStream::connect(socket_path()).await {
        return Some(s);
    }
    spawn_daemon();
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Ok(s) = UnixStream::connect(socket_path()).await {
            return Some(s);
        }
    }
    None
}

pub async fn run(mut rx: mpsc::UnboundedReceiver<Request>, on_event: impl Fn(Event)) {
    let mut pending: Vec<Request> = Vec::new();
    loop {
        let Some(s) = connect().await else {
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        };
        let (mut rd, mut wr) = s.into_split();
        let mut ok = wr.write_all(&encode(&Request::RegisterUi).unwrap_or_default()).await.is_ok();
        for r in pending.drain(..) {
            ok &= wr.write_all(&encode(&r).unwrap_or_default()).await.is_ok();
        }
        let mut buf = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        while ok {
            tokio::select! {
                r = rx.recv() => match r {
                    Some(Request::RegisterUi) => {}
                    Some(r) => if wr.write_all(&encode(&r).unwrap_or_default()).await.is_err() { pending.push(r); ok = false; },
                    None => return,
                },
                n = rd.read(&mut chunk) => match n {
                    Ok(0) | Err(_) => ok = false,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        match decode_frames::<Event>(&mut buf) {
                            Ok(evs) => evs.into_iter().for_each(&on_event),
                            Err(_) => ok = false,
                        }
                    }
                },
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}
