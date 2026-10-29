use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use clap::Parser;
use hdrhistogram::Histogram;
use http::{HeaderValue, Request, Uri};
use http_body_util::{BodyExt, Full};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse;
use prost::Message;
use serde::Serialize;
use tokio::{fs::OpenOptions, io::AsyncWriteExt, task::JoinSet, time::Instant};

use crate::wire::{Generator, Kind, Operation, WireRequest};

enum HttpClient {
    Plain(Client<HttpConnector, Full<Bytes>>),
    Tls(Client<HttpsConnector<HttpConnector>, Full<Bytes>>),
}
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Parser)]
#[command(about = "Independent synthetic ingestion traffic with a JSONL attempt ledger")]
pub struct Options {
    #[arg(long, default_value = "http://127.0.0.1:38484")]
    pub endpoint: String,
    #[arg(long, value_enum, default_value = "mixed")]
    pub kind: Kind,
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Fixed epoch microseconds for reproducible bodies; defaults to current UTC.
    #[arg(long)]
    pub base_time_us: Option<i64>,
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(1..))]
    pub requests: u64,
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u32).range(1..=10000))]
    pub concurrency: u32,
    /// Target requests/sec; omit for closed-loop concurrency mode.
    #[arg(long)]
    pub rate: Option<f64>,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=100000))]
    pub batch_size: u32,
    #[arg(long, default_value_t = 128)]
    pub payload_bytes: usize,
    #[arg(long, default_value = "campaign-load")]
    pub project: String,
    #[arg(long, default_value = "ledger.jsonl")]
    pub ledger: PathBuf,
    #[arg(long, default_value_t = 30000, value_parser = clap::value_parser!(u64).range(1..=3600000))]
    pub timeout_ms: u64,
}

#[derive(Serialize)]
struct Answer {
    status: Option<u16>,
    retry_after_s: Option<u64>,
    response_bytes: usize,
    response_blake3: Option<String>,
    rejected_spans: Option<i64>,
    http_success: bool,
    error: Option<&'static str>,
}

impl Answer {
    fn error(error: &'static str) -> Self {
        Self {
            status: None,
            retry_after_s: None,
            response_bytes: 0,
            response_blake3: None,
            rejected_spans: None,
            http_success: false,
            error: Some(error),
        }
    }
}

#[derive(Serialize)]
struct Record {
    schema_version: u8,
    req: String,
    attempt: u8,
    protocol: Kind,
    generator: Generator,
    sequence: u64,
    intended_at_us: u64,
    sent_at_us: u64,
    completed_at_us: u64,
    latency_us: u64,
    service_latency_us: u64,
    request_bytes: usize,
    request_blake3: String,
    ops: Vec<Operation>,
    #[serde(flatten)]
    answer: Answer,
}

#[derive(Serialize)]
pub struct Summary {
    pub requests: u64,
    pub http_successes: u64,
    pub transport_errors: u64,
    pub interrupted: bool,
    pub elapsed_seconds: f64,
    pub requests_per_second: f64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub base_time_us: i64,
    pub seed: u64,
}

fn now_us() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros(),
    )?)
}

fn elapsed_us(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

fn schedule_offset(sequence: u64, rate: f64) -> Result<Duration> {
    #[allow(clippy::cast_precision_loss)]
    let seconds = sequence as f64 / rate;
    Duration::try_from_secs_f64(seconds).context("arrival schedule exceeds duration range")
}

fn client(endpoint: &Uri) -> Result<HttpClient> {
    // Local HTTP campaigns must not depend on an available platform trust store.
    // HTTPS still loads native roots and fails closed if loading fails.
    if endpoint.scheme_str() == Some("http") {
        return Ok(HttpClient::Plain(
            Client::builder(TokioExecutor::new()).build_http(),
        ));
    }
    let connector = HttpsConnectorBuilder::new()
        .with_native_roots()?
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .build();
    Ok(HttpClient::Tls(
        Client::builder(TokioExecutor::new()).build(connector),
    ))
}

async fn answer(client: &HttpClient, request: Request<Full<Bytes>>, kind: Kind) -> Answer {
    let response = match client {
        HttpClient::Plain(client) => client.request(request).await,
        HttpClient::Tls(client) => client.request(request).await,
    };
    let Ok(response) = response else {
        return Answer::error("transport");
    };
    let status = response.status();
    let retry_after_s = response
        .headers()
        .get("retry-after")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse().ok());
    let mut result = Answer {
        status: Some(status.as_u16()),
        retry_after_s,
        response_bytes: 0,
        response_blake3: None,
        rejected_spans: None,
        http_success: status.is_success(),
        error: None,
    };
    let mut body = response.into_body();
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            result.error = Some("response_body");
            return result;
        };
        if let Some(chunk) = frame.data_ref() {
            result.response_bytes = result.response_bytes.saturating_add(chunk.len());
            if result.response_bytes > MAX_RESPONSE_BYTES {
                result.error = Some("response_too_large");
                return result;
            }
            bytes.extend_from_slice(chunk);
        }
    }
    result.response_blake3 = Some(blake3::hash(&bytes).to_string());
    if status.is_success() {
        match kind {
            Kind::OtlpProtobuf => match ExportTraceServiceResponse::decode(bytes.as_slice()) {
                Ok(response) => {
                    result.rejected_spans =
                        Some(response.partial_success.map_or(0, |s| s.rejected_spans));
                }
                Err(_) => result.error = Some("invalid_otlp_response"),
            },
            Kind::OtlpJson => match serde_json::from_slice::<serde_json::Value>(&bytes) {
                Ok(value) if value.is_object() => {
                    let rejected = value
                        .get("partialSuccess")
                        .and_then(|v| v.get("rejectedSpans"));
                    result.rejected_spans = rejected.map_or(Some(0), |v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    });
                    if result.rejected_spans.is_none() {
                        result.error = Some("invalid_otlp_response");
                    }
                }
                _ => result.error = Some("invalid_otlp_response"),
            },
            _ => {}
        }
    }
    result
}

struct Attempt {
    sequence: u64,
    intended: Instant,
    intended_at_us: u64,
    wire: WireRequest,
}

struct Sender {
    client: HttpClient,
    endpoint: String,
    key: Option<HeaderValue>,
    timeout: Duration,
    generator: Generator,
}

impl Sender {
    async fn send(&self, attempt: Attempt) -> Result<Record> {
        let Attempt {
            sequence,
            intended,
            intended_at_us,
            wire,
        } = attempt;
        let req = format!("lg-{:016x}-{sequence}", self.generator.seed);
        let request_bytes = wire.body.len();
        let request_blake3 = blake3::hash(&wire.body).to_string();
        let mut request = Request::post(format!("{}{}", self.endpoint, wire.path))
            .header("content-type", wire.content_type)
            .header("x-request-id", &req);
        if let Some(key) = &self.key {
            request = request.header("x-api-key", key);
        }
        let request = request.body(Full::new(Bytes::from(wire.body)))?;
        let sent_at_us = now_us()?;
        let sent = Instant::now();
        let answer = tokio::time::timeout(self.timeout, answer(&self.client, request, wire.kind))
            .await
            .unwrap_or_else(|_| Answer::error("timeout"));
        let completed = Instant::now();
        Ok(Record {
            schema_version: 1,
            req,
            attempt: 1,
            protocol: wire.kind,
            generator: self.generator.clone(),
            sequence,
            intended_at_us,
            sent_at_us,
            completed_at_us: now_us()?,
            latency_us: elapsed_us(completed.saturating_duration_since(intended)),
            service_latency_us: elapsed_us(completed.duration_since(sent)),
            request_bytes,
            request_blake3,
            ops: wire.ops,
            answer,
        })
    }
}

async fn record(
    record: Record,
    ledger: &mut tokio::fs::File,
    histogram: &mut Histogram<u64>,
    summary: &mut Summary,
) -> Result<()> {
    let mut line = serde_json::to_vec(&record)?;
    line.push(b'\n');
    ledger.write_all(&line).await?;
    histogram.record(record.latency_us)?;
    summary.requests += 1;
    summary.http_successes += u64::from(record.answer.http_success);
    summary.transport_errors += u64::from(record.answer.error.is_some());
    Ok(())
}

fn configure(options: &Options) -> Result<Sender> {
    ensure!(
        options.concurrency > 0 && options.requests > 0,
        "concurrency and requests must be positive"
    );
    if let Some(rate) = options.rate {
        ensure!(
            rate.is_finite() && rate > 0.0 && rate <= 1_000_000.0,
            "rate must be finite and in (0, 1000000]"
        );
        let offset = schedule_offset(options.requests, rate)?;
        ensure!(
            offset <= Duration::from_secs(366 * 24 * 3600),
            "schedule exceeds one year"
        );
    }
    let endpoint = options.endpoint.trim_end_matches('/').to_owned();
    let uri: Uri = endpoint
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid endpoint"))?;
    ensure!(
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.host().is_some()
            && !uri.authority().is_some_and(|a| a.as_str().contains('@'))
            && uri.path() == "/"
            && uri.query().is_none(),
        "endpoint must be an http(s) origin without credentials, path or query"
    );
    let generator = Generator {
        seed: options.seed,
        base_time_us: options.base_time_us.unwrap_or(i64::try_from(now_us()?)?),
        batch_size: options.batch_size,
        payload_bytes: options.payload_bytes,
        project: options.project.clone(),
    };
    // Validate producer sizes and timestamps before creating the ledger or sending.
    generator.build(options.kind, options.requests - 1)?;
    if options.kind == Kind::Mixed {
        generator.build(Kind::Batch, options.requests - 1)?;
    }
    // Secrets never appear in Options, errors, debug output, request bodies or ledger.
    let key = std::env::var("ORRERY_API_KEY")
        .ok()
        .map(|value| {
            HeaderValue::from_str(&value)
                .map(|mut header| {
                    header.set_sensitive(true);
                    header
                })
                .map_err(|_| anyhow::anyhow!("invalid ORRERY_API_KEY header"))
        })
        .transpose()?;
    Ok(Sender {
        client: client(&uri)?,
        endpoint,
        key,
        timeout: Duration::from_millis(options.timeout_ms),
        generator,
    })
}

pub async fn run(options: Options) -> Result<Summary> {
    let sender = Arc::new(configure(&options)?);
    let generator = &sender.generator;
    let mut ledger = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&options.ledger)
        .await
        .context("cannot create new ledger")?;
    let mut histogram = Histogram::<u64>::new(3)?;
    let mut summary = Summary {
        requests: 0,
        http_successes: 0,
        transport_errors: 0,
        interrupted: false,
        elapsed_seconds: 0.0,
        requests_per_second: 0.0,
        p50_us: 0,
        p95_us: 0,
        p99_us: 0,
        base_time_us: generator.base_time_us,
        seed: generator.seed,
    };
    let start = Instant::now();
    let epoch = now_us()?;
    let mut tasks = JoinSet::new();
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    for sequence in 0..options.requests {
        let offset = options
            .rate
            .map(|rate| schedule_offset(sequence, rate))
            .transpose()?;
        let intended = offset.map_or_else(Instant::now, |offset| start + offset);
        if offset.is_some() {
            loop {
                tokio::select! {
                    result = &mut stop => { result?; summary.interrupted = true; break; }
                    () = tokio::time::sleep_until(intended) => { break; }
                    Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                        record(result??, &mut ledger, &mut histogram, &mut summary).await?;
                    }
                }
            }
        }
        while tasks.len() >= usize::try_from(options.concurrency)? {
            tokio::select! {
                result = &mut stop => { result?; summary.interrupted = true; break; }
                Some(result) = tasks.join_next() => {
                    record(result??, &mut ledger, &mut histogram, &mut summary).await?;
                }
            }
        }
        if summary.interrupted {
            break;
        }
        let intended = if offset.is_none() {
            Instant::now()
        } else {
            intended
        };
        let intended_at_us = epoch
            .checked_add(elapsed_us(intended.duration_since(start)))
            .context("schedule timestamp overflow")?;
        let wire = generator.build(options.kind, sequence)?;
        let sender = Arc::clone(&sender);
        tasks.spawn(async move {
            sender
                .send(Attempt {
                    sequence,
                    intended,
                    intended_at_us,
                    wire,
                })
                .await
        });
    }
    while let Some(result) = tasks.join_next().await {
        record(result??, &mut ledger, &mut histogram, &mut summary).await?;
    }
    ledger.sync_all().await?;
    summary.elapsed_seconds = start.elapsed().as_secs_f64();
    #[allow(clippy::cast_precision_loss)]
    {
        summary.requests_per_second = summary.requests as f64 / summary.elapsed_seconds;
    }
    summary.p50_us = histogram.value_at_quantile(0.50);
    summary.p95_us = histogram.value_at_quantile(0.95);
    summary.p99_us = histogram.value_at_quantile(0.99);
    Ok(summary)
}

#[cfg(test)]
mod tests;
