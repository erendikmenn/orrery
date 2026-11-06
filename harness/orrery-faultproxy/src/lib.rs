//! Bounded TCP fault injection for local campaign infrastructure.
use std::{io, net::SocketAddr, time::Duration};

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use serde::{Deserialize, Serialize};
use socket2::SockRef;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, tcp::ReadHalf, tcp::WriteHalf},
    sync::watch,
    task::JoinSet,
};

/// Connection policy, applied to both existing and new connections.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Pass,
    /// Close sockets normally (FIN where the operating system permits).
    Drop,
    /// Close sockets with `SO_LINGER=0` (TCP RST).
    Reset,
    /// Stop forwarding without closing sockets; resuming preserves buffered bytes.
    Cut,
}

/// Full replacement configuration for `PUT /fault`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fault {
    pub mode: Mode,
    /// Additional delay before each read chunk in each direction, at most 1024 bytes.
    pub latency_ms: u64,
    /// Per-connection, per-direction rate. None means unlimited; zero is invalid.
    pub bytes_per_second: Option<u32>,
}

impl Fault {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.latency_ms > 3_600_000 {
            return Err("latency_ms must be at most 3600000");
        }
        if self.bytes_per_second == Some(0) {
            return Err("bytes_per_second must be positive or null");
        }
        Ok(())
    }

    fn delay(&self, bytes: usize) -> Duration {
        let bandwidth = self.bytes_per_second.map_or(Duration::ZERO, |rate| {
            // Buffers are bounded at 1024 bytes; conversion cannot saturate.
            let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
            Duration::from_nanos(bytes.saturating_mul(1_000_000_000) / u64::from(rate))
        });
        Duration::from_millis(self.latency_ms).saturating_add(bandwidth)
    }
}

pub fn control_router(faults: watch::Sender<Fault>) -> Router {
    Router::new()
        .route("/fault", get(read_fault).put(replace_fault))
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .with_state(faults)
}

async fn read_fault(State(faults): State<watch::Sender<Fault>>) -> Json<Fault> {
    Json(faults.borrow().clone())
}

async fn replace_fault(
    State(faults): State<watch::Sender<Fault>>,
    Json(fault): Json<Fault>,
) -> Result<Json<Fault>, (StatusCode, &'static str)> {
    fault
        .validate()
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    faults.send_replace(fault.clone());
    Ok(Json(fault))
}

/// Serve connections with a fixed resource cap. Excess connections are closed.
/// Returning or shutting down aborts and joins every connection task.
pub async fn serve(
    listener: TcpListener,
    upstream: SocketAddr,
    faults: watch::Receiver<Fault>,
    mut shutdown: watch::Receiver<bool>,
    max_connections: usize,
) -> io::Result<()> {
    if max_connections == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "connection cap must be positive",
        ));
    }
    let mut connections = JoinSet::new();
    let result = loop {
        if *shutdown.borrow() {
            break Ok(());
        }
        tokio::select! {
            _ = shutdown.changed() => break Ok(()),
            accepted = listener.accept() => {
                let (client, _) = match accepted {
                    Ok(accepted) => accepted,
                    Err(error) => break Err(error),
                };
                if connections.len() < max_connections {
                    connections.spawn(connection(client, upstream, faults.clone()));
                }
            }
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    };
    connections.abort_all();
    while connections.join_next().await.is_some() {}
    result
}

fn reset(socket: &TcpStream) -> io::Result<()> {
    SockRef::from(socket).set_linger(Some(Duration::ZERO))
}

async fn connection(
    mut client: TcpStream,
    upstream: SocketAddr,
    mut faults: watch::Receiver<Fault>,
) -> io::Result<()> {
    // With Nagle's algorithm a relayed second write waits for the peer's delayed ACK:
    // about 80 ms for each store round trip, which added up to most of a replay.
    client.set_nodelay(true)?;
    // A cut before connect must not create a fresh upstream connection.
    loop {
        let mode = faults.borrow_and_update().mode;
        match mode {
            Mode::Drop => return Ok(()),
            Mode::Reset => return reset(&client),
            Mode::Pass => break,
            Mode::Cut => {
                if faults.changed().await.is_err() {
                    return Ok(());
                }
            }
        }
    }
    let mut upstream_socket = loop {
        let connect = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(upstream));
        tokio::select! {
            connected = connect => break connected??,
            changed = faults.changed() => {
                if changed.is_err() { return Ok(()); }
                let mode = faults.borrow_and_update().mode;
                match mode {
                    Mode::Drop => return Ok(()),
                    Mode::Reset => return reset(&client),
                    Mode::Pass => {},
                    Mode::Cut => {
                        while faults.borrow_and_update().mode == Mode::Cut {
                            if faults.changed().await.is_err() { return Ok(()); }
                        }
                        match faults.borrow().mode {
                            Mode::Drop => return Ok(()),
                            Mode::Reset => return reset(&client),
                            Mode::Pass | Mode::Cut => {},
                        }
                    }
                }
            }
        }
    };
    upstream_socket.set_nodelay(true)?;
    let reset_required = {
        let (client_read, client_write) = client.split();
        let (upstream_read, upstream_write) = upstream_socket.split();
        let forward = pump(client_read, upstream_write, faults.clone());
        let reverse = pump(upstream_read, client_write, faults.clone());
        let relay = async { tokio::try_join!(forward, reverse).map(|_| ()) };
        tokio::pin!(relay);
        loop {
            let mode = faults.borrow_and_update().mode;
            match mode {
                Mode::Drop => break false,
                Mode::Reset => break true,
                Mode::Pass | Mode::Cut => {}
            }
            tokio::select! {
                result = &mut relay => { result?; break false; },
                changed = faults.changed() => if changed.is_err() { break false; },
            }
        }
    };
    if reset_required {
        reset(&client)?;
        reset(&upstream_socket)?;
    }
    Ok(())
}

async fn wait_for_pass(faults: &mut watch::Receiver<Fault>) -> io::Result<Fault> {
    loop {
        let fault = faults.borrow_and_update().clone();
        if fault.mode == Mode::Pass {
            return Ok(fault);
        }
        faults.changed().await.map_err(io::Error::other)?;
    }
}

async fn pump(
    mut source: ReadHalf<'_>,
    mut destination: WriteHalf<'_>,
    mut faults: watch::Receiver<Fault>,
) -> io::Result<()> {
    let mut buffer = [0_u8; 1024];
    loop {
        wait_for_pass(&mut faults).await?;
        let size = tokio::select! {
            read = source.read(&mut buffer) => read?,
            _ = faults.changed() => continue,
        };
        if size == 0 {
            destination.shutdown().await?;
            return Ok(());
        }
        // Configuration changes restart a pending chunk's delay. This deliberately
        // favors conservative rate limiting over transient overshoot during faults.
        loop {
            let fault = wait_for_pass(&mut faults).await?;
            let delay = fault.delay(size);
            if delay.is_zero() {
                break;
            }
            tokio::select! {
                () = tokio::time::sleep(delay) => break,
                _ = faults.changed() => {},
            }
        }
        let mut remaining = buffer
            .get(..size)
            .ok_or_else(|| io::Error::other("read exceeded buffer"))?;
        while !remaining.is_empty() {
            wait_for_pass(&mut faults).await?;
            // write (unlike write_all) is cancellation safe: cut/resume cannot
            // duplicate a prefix already delivered to the peer.
            let written = tokio::select! {
                write = destination.write(remaining) => write?,
                _ = faults.changed() => continue,
            };
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            remaining = remaining
                .get(written..)
                .ok_or_else(|| io::Error::other("write exceeded buffer"))?;
        }
    }
}

#[cfg(test)]
mod tests;
