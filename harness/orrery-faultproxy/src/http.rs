//! HTTP/1.1-aware relay: per-request faults that a byte stream cannot select.
//!
//! A connection accepted while [`HttpFault`] is set is relayed message by
//! message: request heads and bodies (`Content-Length` or chunked) from the
//! client, response heads and bodies from the upstream. Each request can be
//! answered `503 SlowDown` without reaching the upstream (S3 PUTs), a `200`
//! GET response can be cut half way through its body, and every response can
//! be marked `Connection: close` and the connection closed after it (no
//! keep-alive). Choices come from a seeded generator, so a run repeats.
use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

/// Bound on a message head; larger heads end the connection.
const MAX_HEAD_BYTES: usize = 64 * 1024;

/// Per-request faults; all probabilities are percentages from 0 to 100.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpFault {
    /// Share of `PUT` requests answered `503 SlowDown` without forwarding.
    pub slowdown_put_percent: u8,
    /// Share of `200` answers to `GET` cut after half of their body.
    pub truncate_get_percent: u8,
    /// Mark every response `Connection: close` and close after it.
    pub close_after_response: bool,
    /// Seed of the choices; each connection derives its own stream.
    pub seed: u64,
}

impl HttpFault {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.slowdown_put_percent > 100 || self.truncate_get_percent > 100 {
            return Err("percentages must be at most 100");
        }
        Ok(())
    }
}

/// Counters read from `GET /stats`.
#[derive(Debug, Default)]
pub struct Stats {
    pub connections: AtomicU64,
    pub http_requests: AtomicU64,
    pub slowdowns: AtomicU64,
    pub truncations: AtomicU64,
    pub closes: AtomicU64,
}

/// A JSON view of [`Stats`].
#[derive(Debug, Deserialize, Serialize)]
pub struct StatsView {
    pub connections: u64,
    pub http_requests: u64,
    pub slowdowns: u64,
    pub truncations: u64,
    pub closes: u64,
}

impl Stats {
    pub fn view(&self) -> StatsView {
        StatsView {
            connections: self.connections.load(Ordering::Relaxed),
            http_requests: self.http_requests.load(Ordering::Relaxed),
            slowdowns: self.slowdowns.load(Ordering::Relaxed),
            truncations: self.truncations.load(Ordering::Relaxed),
            closes: self.closes.load(Ordering::Relaxed),
        }
    }
}

/// `SplitMix64`: small, seeded and good enough to pick faults.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// True with `percent` % probability.
    pub fn chance(&mut self, percent: u8) -> bool {
        self.next_u64() % 100 < u64::from(percent)
    }

    /// Uniform in `[-spread, spread]` milliseconds.
    pub fn jitter(&mut self, spread: u64) -> i64 {
        if spread == 0 {
            return 0;
        }
        let width = spread.saturating_mul(2).saturating_add(1);
        let offset = i64::try_from(self.next_u64() % width).unwrap_or(0);
        offset - i64::try_from(spread).unwrap_or(0)
    }
}

/// A stream with the bytes read past the current message.
struct Peer {
    stream: TcpStream,
    buffer: Vec<u8>,
}

impl Peer {
    fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            buffer: Vec::new(),
        }
    }

    async fn fill(&mut self) -> io::Result<usize> {
        let mut chunk = [0_u8; 8192];
        let read = self.stream.read(&mut chunk).await?;
        self.buffer
            .extend_from_slice(chunk.get(..read).unwrap_or_default());
        Ok(read)
    }

    /// The next head including its blank line; `None` on EOF between messages.
    async fn head(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(end) = find(&self.buffer, b"\r\n\r\n") {
                let rest = self.buffer.split_off(end + 4);
                return Ok(Some(std::mem::replace(&mut self.buffer, rest)));
            }
            if self.buffer.len() > MAX_HEAD_BYTES {
                return Err(io::Error::other("message head too large"));
            }
            if self.fill().await? == 0 {
                return if self.buffer.is_empty() {
                    Ok(None)
                } else {
                    Err(io::ErrorKind::UnexpectedEof.into())
                };
            }
        }
    }

    /// Takes exactly `count` bytes, reading as needed.
    async fn take(&mut self, count: usize) -> io::Result<Vec<u8>> {
        while self.buffer.len() < count {
            if self.fill().await? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        let rest = self.buffer.split_off(count);
        Ok(std::mem::replace(&mut self.buffer, rest))
    }

    /// Takes one CRLF-terminated line, terminator included.
    async fn line(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if let Some(end) = find(&self.buffer, b"\r\n") {
                let rest = self.buffer.split_off(end + 2);
                return Ok(std::mem::replace(&mut self.buffer, rest));
            }
            if self.buffer.len() > MAX_HEAD_BYTES {
                return Err(io::Error::other("chunk line too large"));
            }
            if self.fill().await? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// How a message body is delimited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Body {
    None,
    Length(u64),
    Chunked,
    UntilClose,
}

/// The parts of a head the relay reads.
#[derive(Debug)]
struct Head {
    first: String,
    headers: Vec<(String, String)>,
}

impl Head {
    fn parse(raw: &[u8]) -> io::Result<Self> {
        let text = std::str::from_utf8(raw).map_err(|_| io::Error::other("non-UTF-8 head"))?;
        let mut lines = text.split("\r\n");
        let first = lines.next().unwrap_or_default().to_owned();
        let headers = lines
            .filter(|line| !line.is_empty())
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        Ok(Self { first, headers })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn method(&self) -> &str {
        self.first.split(' ').next().unwrap_or_default()
    }

    fn status(&self) -> u16 {
        self.first
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0)
    }

    fn wants_close(&self) -> bool {
        self.header("connection")
            .is_some_and(|value| value.eq_ignore_ascii_case("close"))
    }

    fn request_body(&self) -> io::Result<Body> {
        if self
            .header("transfer-encoding")
            .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
        {
            return Ok(Body::Chunked);
        }
        match self.header("content-length") {
            Some(length) => length
                .parse()
                .map(Body::Length)
                .map_err(|_| io::Error::other("invalid content-length")),
            None => Ok(Body::None),
        }
    }

    fn response_body(&self, method: &str) -> io::Result<Body> {
        let status = self.status();
        if method == "HEAD" || (100..200).contains(&status) || status == 204 || status == 304 {
            return Ok(Body::None);
        }
        match self.request_body()? {
            Body::None => Ok(Body::UntilClose),
            other => Ok(other),
        }
    }

    /// The head again, with `Connection: close` replacing any connection header.
    fn closing(&self) -> Vec<u8> {
        let mut out = format!("{}\r\n", self.first);
        for (name, value) in &self.headers {
            if name != "connection" && name != "keep-alive" {
                out.extend([name.as_str(), ": ", value.as_str(), "\r\n"]);
            }
        }
        out.push_str("connection: close\r\n\r\n");
        out.into_bytes()
    }
}

/// Writes what `left` still allows of `bytes`; true once the budget is spent.
async fn emit(sink: Option<&mut TcpStream>, bytes: &[u8], left: &mut u64) -> io::Result<bool> {
    let allowed = usize::try_from((*left).min(bytes.len() as u64)).unwrap_or(0);
    if let Some(sink) = sink {
        sink.write_all(bytes.get(..allowed).unwrap_or_default())
            .await?;
    }
    *left -= allowed as u64;
    Ok(*left == 0)
}

/// Copies one body; `budget` stops after that many body bytes (truncation).
async fn copy_body(
    source: &mut Peer,
    mut sink: Option<&mut TcpStream>,
    body: Body,
    budget: Option<u64>,
) -> io::Result<()> {
    let mut left = budget.unwrap_or(u64::MAX);
    match body {
        Body::None => Ok(()),
        Body::Length(mut length) => {
            while length > 0 {
                if source.buffer.is_empty() && source.fill().await? == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                let size = usize::try_from(length.min(source.buffer.len() as u64)).unwrap_or(0);
                let bytes = source.take(size).await?;
                length -= size as u64;
                if emit(sink.as_deref_mut(), &bytes, &mut left).await? {
                    return Ok(());
                }
            }
            Ok(())
        }
        Body::Chunked => loop {
            let line = source.line().await?;
            let size_text = std::str::from_utf8(&line)
                .map_err(|_| io::Error::other("chunk size"))?
                .trim_end()
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
            let size = usize::from_str_radix(&size_text, 16)
                .map_err(|_| io::Error::other("chunk size"))?;
            if emit(sink.as_deref_mut(), &line, &mut left).await? {
                return Ok(());
            }
            if size == 0 {
                // Trailer lines until the blank one.
                loop {
                    let trailer = source.line().await?;
                    if emit(sink.as_deref_mut(), &trailer, &mut left).await? || trailer == b"\r\n" {
                        return Ok(());
                    }
                }
            }
            let data = source.take(size + 2).await?;
            if emit(sink.as_deref_mut(), &data, &mut left).await? {
                return Ok(());
            }
        },
        Body::UntilClose => loop {
            if !source.buffer.is_empty() {
                let bytes = std::mem::take(&mut source.buffer);
                if emit(sink.as_deref_mut(), &bytes, &mut left).await? {
                    return Ok(());
                }
            }
            if source.fill().await? == 0 {
                return Ok(());
            }
        },
    }
}

const SLOWDOWN: &[u8] = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>SlowDown</Code><Message>Please reduce your request rate.</Message></Error>";

/// Relays one client connection message by message under `fault`.
pub async fn relay(
    client: TcpStream,
    upstream: SocketAddr,
    fault: HttpFault,
    stats: Arc<Stats>,
) -> io::Result<()> {
    let index = stats.connections.fetch_add(1, Ordering::Relaxed);
    let mut rng = Rng::new(fault.seed ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut client = Peer::new(client);
    let mut server: Option<Peer> = None;
    while let Some(raw) = client.head().await? {
        let request = Head::parse(&raw)?;
        let method = request.method().to_owned();
        let body = request.request_body()?;
        stats.http_requests.fetch_add(1, Ordering::Relaxed);
        if method == "PUT" && rng.chance(fault.slowdown_put_percent) {
            copy_body(&mut client, None, body, None).await?;
            let answer = format!(
                "HTTP/1.1 503 Slow Down\r\ncontent-type: application/xml\r\ncontent-length: {}\r\n\r\n",
                SLOWDOWN.len()
            );
            client.stream.write_all(answer.as_bytes()).await?;
            client.stream.write_all(SLOWDOWN).await?;
            stats.slowdowns.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if server.is_none() {
            let connect =
                tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(upstream));
            let stream = connect.await??;
            stream.set_nodelay(true)?;
            server = Some(Peer::new(stream));
        }
        let Some(upstream_peer) = server.as_mut() else {
            return Err(io::Error::other("no upstream"));
        };
        upstream_peer.stream.write_all(&raw).await?;
        copy_body(&mut client, Some(&mut upstream_peer.stream), body, None).await?;
        let (response_raw, response) = loop {
            let Some(raw) = upstream_peer.head().await? else {
                return Err(io::ErrorKind::UnexpectedEof.into());
            };
            let head = Head::parse(&raw)?;
            if (100..200).contains(&head.status()) && head.status() != 101 {
                client.stream.write_all(&raw).await?;
                continue;
            }
            break (raw, head);
        };
        let response_body = response.response_body(&method)?;
        if method == "GET" && response.status() == 200 && rng.chance(fault.truncate_get_percent) {
            client.stream.write_all(&response_raw).await?;
            let budget = match response_body {
                Body::Length(length) => length / 2,
                _ => 512,
            };
            copy_body(
                upstream_peer,
                Some(&mut client.stream),
                response_body,
                Some(budget),
            )
            .await?;
            stats.truncations.fetch_add(1, Ordering::Relaxed);
            // Dropping both sockets ends the response early.
            return Ok(());
        }
        let close = fault.close_after_response
            || request.wants_close()
            || response.wants_close()
            || response_body == Body::UntilClose;
        if fault.close_after_response {
            client.stream.write_all(&response.closing()).await?;
        } else {
            client.stream.write_all(&response_raw).await?;
        }
        copy_body(upstream_peer, Some(&mut client.stream), response_body, None).await?;
        if close {
            stats.closes.fetch_add(1, Ordering::Relaxed);
            client.stream.shutdown().await?;
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
