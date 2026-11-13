//! The Rust reference merge as a third opinion for the chaos audit.
//!
//! Reads one JSON event per line on stdin, merges them with
//! [`MergedRun::merge`] and writes one JSON object per merged run on stdout.
//! The robustness audit (`python/tools/soak/audit.py`) compares the result
//! with the clean-room oracle merge and with the live read; a split between
//! the three is a finding (campaign rule O1). Only test tooling runs this.
//!
//! Input line: `workspace_id`, `trace_id`, `run_id`, `request_id` (UUIDs),
//! `index` (the operation's index in its request), `seq`, `kind`
//! (`start`, `update`, `end`), `start_time_us`, `received_at_us` and
//! `fields` with any of `name`, `run_type`, `dotted_order`, `tags`,
//! `inputs`, `outputs`, `error` (JSON values) and `end_time_us`.

use std::error::Error;
use std::io::{BufRead, Write};

use orrery_core::ids::{EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceId};
use orrery_core::run::{
    EventKind, EventSource, MergedRun, Payload, RunEvent, RunFields, RunIdentity, RunType,
    event_time,
};
use orrery_core::time::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Input {
    workspace_id: WorkspaceId,
    trace_id: TraceId,
    run_id: RunId,
    request_id: RequestId,
    index: u32,
    seq: u64,
    kind: EventKind,
    start_time_us: i64,
    received_at_us: i64,
    fields: InputFields,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct InputFields {
    name: Option<String>,
    run_type: Option<String>,
    dotted_order: Option<String>,
    tags: Option<Vec<String>>,
    inputs: Option<Value>,
    outputs: Option<Value>,
    error: Option<Value>,
    end_time_us: Option<i64>,
}

fn payload(value: Option<Value>) -> Result<Option<Payload>, serde_json::Error> {
    value
        .map(|value| serde_json::to_string(&value).map(Payload::inline))
        .transpose()
}

fn event(input: Input) -> Result<RunEvent, Box<dyn Error>> {
    let start_time = Timestamp::from_micros(input.start_time_us);
    let received_at = Timestamp::from_micros(input.received_at_us);
    let end_time = input.fields.end_time_us.map(Timestamp::from_micros);
    let fields = RunFields {
        name: input.fields.name,
        run_type: input.fields.run_type.as_deref().map(RunType::from),
        dotted_order: input.fields.dotted_order,
        end_time,
        tags: input.fields.tags,
        inputs: payload(input.fields.inputs)?,
        outputs: payload(input.fields.outputs)?,
        error: payload(input.fields.error)?,
        ..RunFields::default()
    };
    Ok(RunEvent {
        identity: RunIdentity {
            workspace_id: input.workspace_id,
            // The audit compares runs of one project; the id is not read.
            project_id: ProjectId::from_bytes([0; 16]),
            trace_id: input.trace_id,
            run_id: input.run_id,
            start_time,
        },
        event_id: EventId::derive(input.request_id, input.index),
        seq: input.seq,
        kind: input.kind,
        event_time: event_time(input.kind, start_time, end_time, None, received_at),
        received_at,
        source: EventSource::Langsmith,
        request_id: input.request_id,
        fields,
    })
}

fn text(payload: Option<&Payload>) -> Result<Value, serde_json::Error> {
    payload.map_or(Ok(Value::Null), |payload| {
        serde_json::from_str(&payload.text)
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut events = Vec::new();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if !line.trim().is_empty() {
            events.push(event(serde_json::from_str(&line)?)?);
        }
    }
    let mut output = std::io::stdout().lock();
    for run in MergedRun::merge(&events) {
        let fields = &run.fields;
        let row = json!({
            "run_id": run.identity.run_id.to_string(),
            "trace_id": run.identity.trace_id.to_string(),
            "start_time": run.identity.start_time.as_micros(),
            "end_time": fields.end_time.map(Timestamp::as_micros),
            "name": fields.name,
            "run_type": fields.run_type.as_ref().map(RunType::as_str),
            "dotted_order": fields.dotted_order,
            "tags": fields.tags,
            "inputs": text(fields.inputs.as_ref())?,
            "outputs": text(fields.outputs.as_ref())?,
            "error": text(fields.error.as_ref())?,
            "status": format!("{:?}", run.status()).to_lowercase(),
            "has_start": run.stats.has_start,
            "event_count": run.stats.event_count,
        });
        writeln!(output, "{row}")?;
    }
    Ok(())
}
