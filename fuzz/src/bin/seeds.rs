//! Writes the seed corpora of the fuzz targets (robustness plan 9.3).
//!
//! `seeds write <corpus>` writes the deterministic seeds committed under
//! `fuzz/corpus/`. `seeds archive <store-url> <corpus>` splits the archive
//! of a blob store, such as the one an e2e run leaves in `target/e2e`, by
//! protocol into per-target seeds: real traffic as the SDKs sent it. The
//! archive never holds credentials (they are not archived).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use arbitrary::Unstructured;
use orrery_blob::fuzzing::encode_segment;
use orrery_blob::{ArchiveEnvelope, ArchiveProtocol, BlobStore};
use orrery_core::ids::{RequestId, WorkspaceId};
use orrery_core::time::Timestamp;
use orrery_fuzz::otlp;
use prost::Message as _;
use serde_json::json;

const BOUNDARY: &str = "orrery-fuzz";
const RUN: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";
const CHILD: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2df";
const DOTTED: &str = "20261027T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de";

/// Writes `data` as a seed named by its hash.
fn seed(corpus: &Path, target: &str, data: &[u8]) {
    let dir = corpus.join(target);
    std::fs::create_dir_all(&dir).unwrap();
    let hash = blake3::hash(data).to_hex();
    std::fs::write(dir.join(&hash.as_str()[..16]), data).unwrap();
}

/// A deterministic byte string for the structure-aware targets.
fn noise(mut state: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as u8
        })
        .collect()
}

fn part(body: &mut Vec<u8>, name: &str, content_type: &str, data: &[u8]) {
    write!(
        body,
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\
         Content-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
        data.len()
    )
    .unwrap();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n");
}

fn finish(body: &mut Vec<u8>) {
    write!(body, "--{BOUNDARY}--\r\n").unwrap();
}

fn run_multipart() -> Vec<Vec<u8>> {
    let post = json!({
        "id": RUN, "trace_id": RUN, "dotted_order": DOTTED, "name": "agent",
        "run_type": "chain", "start_time": "2026-10-27T17:44:24.932410Z",
        "session_name": "default",
    });
    let patch = json!({"id": RUN, "trace_id": RUN, "dotted_order": DOTTED,
        "end_time": "2026-10-27T17:44:25Z"});
    let feedback = json!({"id": CHILD, "run_id": RUN, "key": "quality", "score": 0.5});
    let mut full = Vec::new();
    part(
        &mut full,
        &format!("post.{RUN}"),
        "application/json",
        post.to_string().as_bytes(),
    );
    part(
        &mut full,
        &format!("post.{RUN}.inputs"),
        "application/json",
        br#"{"q":"hi"}"#,
    );
    part(
        &mut full,
        &format!("attachment.{RUN}.image"),
        "image/png; length=4",
        b"\x89PNG",
    );
    part(
        &mut full,
        &format!("patch.{RUN}"),
        "application/json",
        patch.to_string().as_bytes(),
    );
    part(
        &mut full,
        &format!("patch.{RUN}.outputs"),
        "application/json",
        br#"{"a":1}"#,
    );
    part(
        &mut full,
        &format!("feedback.{CHILD}"),
        "application/json",
        feedback.to_string().as_bytes(),
    );
    finish(&mut full);
    let mut orphan = Vec::new();
    part(
        &mut orphan,
        &format!("post.{RUN}.outputs"),
        "application/json",
        b"{}",
    );
    part(&mut orphan, "unknown.part", "text/plain", b"x");
    finish(&mut orphan);
    vec![full, orphan]
}

fn example_multipart() -> Vec<Vec<u8>> {
    let mut full = Vec::new();
    part(
        &mut full,
        RUN,
        "application/json",
        br#"{"metadata":{"k":"v"},"split":"train"}"#,
    );
    part(
        &mut full,
        &format!("{RUN}.inputs"),
        "application/json",
        br#"{"q":"hi"}"#,
    );
    part(
        &mut full,
        &format!("{RUN}.outputs"),
        "application/json",
        br#"{"a":1}"#,
    );
    part(
        &mut full,
        &format!("{RUN}.attachment.file"),
        "text/plain",
        b"hello",
    );
    part(
        &mut full,
        &format!("{RUN}.attachments_operations"),
        "application/json",
        br#"{"retain":["a"],"rename":{"b":"c"}}"#,
    );
    finish(&mut full);
    vec![full]
}

fn batches() -> Vec<Vec<u8>> {
    let post = json!({"id": RUN, "trace_id": RUN, "dotted_order": DOTTED, "name": "n",
        "run_type": "llm", "start_time": "2026-10-27T17:44:24.932410Z",
        "inputs": {"messages": [{"role": "user", "content": "hi"}]},
        "extra": {"metadata": {"ls_model_name": "m"}}, "tags": ["t"],
        "parent_run_id": null, "session_name": "s"});
    let patch = json!({"id": RUN, "outputs": {"generations": [], "usage_metadata":
        {"input_tokens": 1, "output_tokens": 2, "total_tokens": 3}},
        "end_time": 1_793_000_000_000_i64, "error": "boom"});
    vec![
        json!({"post": [post, 5, {"t": "x"}], "patch": [patch]})
            .to_string()
            .into_bytes(),
        post.to_string().into_bytes(),
        br#"{"post": null, "patch": [{"id": "x"}]}"#.to_vec(),
        br#"{"post": [{"id": "a\ud83d"}]}"#.to_vec(),
        b"{\"po\\u0073t\": [{}]}".to_vec(),
    ]
}

fn otlp_requests() -> Vec<orrery_ingest::otlp::proto::ExportTraceServiceRequest> {
    (1..=4)
        .filter_map(|state| otlp::request(&mut Unstructured::new(&noise(state, 2_048))).ok())
        .collect()
}

fn write_all(corpus: &Path) {
    let multipart = run_multipart();
    for body in &multipart {
        let mut input = vec![16];
        input.extend_from_slice(body);
        seed(corpus, "langsmith_multipart", &input);
    }
    for body in example_multipart() {
        for mode in [0_u8, 1] {
            let mut input = vec![mode];
            input.extend_from_slice(&body);
            seed(corpus, "datasets_multipart", &input);
        }
    }
    // Structured bodies: attachments that read back, and one that streams.
    seed(
        corpus,
        "datasets_multipart",
        b"\x02\x02attachment bytes, in two",
    );
    seed(corpus, "datasets_multipart", b"\xb0streams");
    let batches = batches();
    for body in &batches {
        seed(corpus, "langsmith_batch", body);
        for mode in [0_u8, 3] {
            let mut input = vec![mode];
            input.extend_from_slice(body);
            seed(corpus, "prescan_bounds", &input);
        }
    }
    for unit in [&b"text"[..], "é".as_bytes(), b"\xff\xfe"] {
        for mode in 4_u8..12 {
            let mut input = vec![mode];
            input.extend_from_slice(unit);
            seed(corpus, "prescan_bounds", &input);
        }
    }
    for text in [
        &br#"{"a":[1,2.5e3,true,null,"\u00e9"],"b":{"c":"\ud83d\ude00"}}"#[..],
        br#"["\ud83d", "\ude00", "\\ud83d"]"#,
        b"\xef\xbb\xbf{\"bom\":1}",
        b"{\"a\":\"\xff\xfe\"}",
        b"1e400",
        b"-0.0",
        b"{\"a\":1,\"a\":2}",
        b"\"\\u0000\"",
    ] {
        seed(corpus, "lenient_json", text);
    }
    seed(
        corpus,
        "lenient_json",
        format!("{}1{}", "[".repeat(200), "]".repeat(200)).as_bytes(),
    );
    seed(
        corpus,
        "lenient_json",
        format!("{}1{}", "[".repeat(1_001), "]".repeat(1_001)).as_bytes(),
    );

    let text = br#"{"post":[{"id":"x"}]}"#;
    for (mode, body) in [
        (0_u8, text.to_vec()),
        (1, orrery_ingest::testing::gzip(text)),
        (2, orrery_ingest::testing::zstd(text)),
        (3, text.to_vec()),
        (4, text.to_vec()),
        (5, text.to_vec()),
        (6, vec![7]),
        (7, text.to_vec()),
    ] {
        let mut input = vec![mode];
        input.extend_from_slice(&body);
        seed(corpus, "body_decode", &input);
    }

    for (index, request) in otlp_requests().iter().enumerate() {
        let wire = request.encode_to_vec();
        let json = serde_json::to_vec(&otlp::to_json(request)).unwrap();
        seed(corpus, "otlp_proto", &wire);
        // An unknown group in front: prost skips it, so the prescan must.
        seed(
            corpus,
            "otlp_proto",
            &[b"\x7b\x78\x01\x7c".as_slice(), &wire].concat(),
        );
        seed(corpus, "otlp_json", &json);
        let mut input = vec![1];
        input.extend_from_slice(&json);
        seed(corpus, "prescan_bounds", &input);
        let mut input = vec![2];
        input.extend_from_slice(&wire);
        seed(corpus, "prescan_bounds", &input);
        let bytes = noise(index as u64 + 1, 2_048);
        for target in ["otlp_proto", "otlp_json", "otlp_normalize"] {
            seed(corpus, target, &bytes);
        }
    }

    for text in [
        DOTTED.to_owned(),
        format!("{DOTTED}.20261027T174425000000Z{CHILD}"),
        format!("{DOTTED}.20261027T174425000000Z{}", CHILD.to_uppercase()),
        "20000229T235959999999Z00000000-0000-7000-8000-000000000001".to_owned(),
        "not-an-order".to_owned(),
    ] {
        seed(corpus, "dotted_order", text.as_bytes());
    }
    seed(corpus, "dotted_order", &noise(9, 128));

    for text in [
        "2026-10-27T17:44:24.932410Z",
        "2026-10-27T17:44:24+03:00",
        "2026-10-27T17:44:24.123456789",
        "1900-01-01T00:00:00Z",
        "2299-12-31T23:59:59.999999Z",
        " 2026-02-29T00:00:00Z ",
        "1793000000000",
        "1793000000000.5",
    ] {
        seed(corpus, "timestamps", text.as_bytes());
    }
    seed(corpus, "timestamps", &noise(11, 32));

    for text in [
        r#"eq(name, "x")"#,
        r#"and(eq(status, "error"), gt(latency, 1.5), neq(error, null))"#,
        r#"or(has(tags, "a"), not(in(run_type, ["llm", "chain", null])))"#,
        r#"and(eq(metadata_key, "k"), eq(metadata_value, "v"))"#,
        r#"and(eq(feedback_key, "q"), gte(feedback_score, 0.5), neq(feedback_value, "x"))"#,
        r#"and(search("needle"), lt(start_time, "2026-10-27T00:00:00Z"), eq(is_root, true))"#,
        r#"or(eq(error, "boom"), eq(total_tokens, 3), in(latency, [1, 2]))"#,
    ] {
        seed(corpus, "langsmith_filter", text.as_bytes());
        seed(corpus, "filter_sql", text.as_bytes());
    }
    for state in 20..24 {
        seed(corpus, "filter_sql", &noise(state, 512));
    }

    let workspace = uuid::Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001);
    let envelope = ArchiveEnvelope {
        request_id: RequestId::from_uuid(uuid::Uuid::from_u128(2)),
        received_at: Timestamp::from_micros(1_700_000_000_000_000),
        workspace_id: WorkspaceId::from_uuid(workspace),
        protocol: ArchiveProtocol::LangsmithBatch,
        path: "/runs/batch".to_owned(),
        content_type: Some("application/json".to_owned()),
        content_encoding: None,
        project_hint: None,
        seq_base: 1,
        seq_count: 1,
        mapping_rules: orrery_ingest::otlp::MAPPING_RULES,
        rejected_feedback: vec![0, 3],
        feedback_materialized: false,
        redacted_keys: Vec::new(),
        scrubbed_ops: Vec::new(),
        scrubbed: false,
    };
    let envelope = envelope.to_json().unwrap();
    let body = bytes::Bytes::from_static(br#"{"post":[]}"#);
    seed(
        corpus,
        "archive_segment",
        &encode_segment(&[(envelope.clone(), body.clone())], 1).unwrap(),
    );
    let mut framing = (u32::try_from(envelope.len()).unwrap())
        .to_be_bytes()
        .to_vec();
    framing.extend_from_slice(&envelope);
    framing.extend_from_slice(&u64::try_from(body.len()).unwrap().to_be_bytes());
    framing.extend_from_slice(&body);
    seed(corpus, "archive_segment", &framing);
    seed(corpus, "archive_segment", &noise(30, 1_024));

    let hash = "a".repeat(64);
    let pointer = format!("orrery-blob:v1:70000:{hash}:payloads/w/2026/10/27/r/e/inputs.json.zst");
    seed(corpus, "blob_pointer_and_payload", pointer.as_bytes());
    seed(
        corpus,
        "blob_pointer_and_payload",
        format!("orrery-blob:v2:1:{hash}:k").as_bytes(),
    );
    seed(corpus, "blob_pointer_and_payload", &noise(31, 64));
    // A blob under the pointer's key that is a zstd frame, so decode runs.
    let frame = zstd::bulk::compress(b"{\"a\":\"not this blob\"}", 3).unwrap();
    seed(corpus, "blob_pointer_and_payload", &frame);

    seed(corpus, "signed_url", &noise(32, 256));
    seed(corpus, "signed_url", b"e30.AAAA");

    seed(corpus, "prefixed_secrets", &noise(33, 96));
    let secret = "A".repeat(43);
    for text in [
        format!("orr_abcdefghijkl_{secret}"),
        format!("orrw_abcdefghijkl_{secret}"),
        format!("orrj_{}_1_{secret}", "a".repeat(32)),
    ] {
        seed(corpus, "prefixed_secrets", text.as_bytes());
    }

    for text in [
        "Q: {{inputs.question}}\nA: {{ outputs }}!",
        "{{reference_outputs.a.b.c}} and {{metadata}}",
        "{{unknown}}",
        "{{inputs",
        "}} {{inputs.}} {{ inputs . a }}",
    ] {
        seed(corpus, "evaluator_template", text.as_bytes());
    }

    let schema = json!({
        "type": "object", "title": "t", "description": "d", "additionalProperties": false,
        "properties": {
            "score": {"type": "number", "minimum": 0, "maximum": 1, "description": "x"},
            "label": {"type": "string", "enum": ["a", "b"]},
            "ok": {"type": "boolean"},
            "n": {"type": "integer"},
        },
        "required": ["score", "label", "ok", "n"],
    });
    seed(corpus, "evaluator_schema", schema.to_string().as_bytes());
    seed(
        corpus,
        "evaluator_schema",
        br#"{"type":"object","properties":{}}"#,
    );

    // The score comes first: none, a bool's byte, or a float's eight bytes.
    for (score, config) in [
        (
            &[0_u8][..],
            json!({"type": "continuous", "min": 0, "max": 1}),
        ),
        (&[1, 1], json!({"type": "continuous", "max": 1.5})),
        (
            &[2, 0, 0, 0, 0, 0, 0, 0xe0, 0x3f],
            json!({"type": "continuous", "min": 0, "max": 1}),
        ),
        (
            &[0],
            json!({"config": {"type": "categorical", "categories": [
            {"value": 0, "label": "bad"}, {"value": 1, "label": "good"}]}, "value": "good"}),
        ),
        (&[0], json!({"type": "freeform"})),
    ] {
        let mut input = score.to_vec();
        input.extend_from_slice(config.to_string().as_bytes());
        seed(corpus, "feedback_config", &input);
    }

    for text in [
        br#"{"field":"start_time","direction":"desc","value":null,"start_time":1,"run_id":"00000000-0000-7000-8000-000000000001"}"#.as_slice(),
        br#"{"created_at":1,"id":"00000000-0000-7000-8000-000000000001"}"#,
        br#"{"last_start_time":1,"thread_id":"t"}"#,
        br#"{"start_time":1,"run_id":"00000000-0000-7000-8000-000000000001"}"#,
        br#""00000000-0000-7000-8000-000000000001""#,
        b"m1:1700000000000000:0190000000007000800000000000000a",
    ] {
        let mut input = vec![0, 0];
        input.extend_from_slice(text);
        seed(corpus, "cursors", &input);
    }
    // A position of each sort of the runs list, read under that sort: the
    // first two bytes pick it, so mutations reach the sort's own value.
    for (sort, field, value) in [
        (1_u8, "latency_ms", json!(1.5)),
        (2, "total_tokens", json!(3)),
        (3, "total_cost", json!(500)),
        (4, "name", json!("n")),
    ] {
        // Each value right, then hostile: a number where text belongs, a
        // string, a sign or a fraction the column's type cannot take.
        for value in [value, json!("x"), json!(-1), json!(1.5), json!(true)] {
            for (flag, direction) in [(1_u8, "asc"), (0, "desc")] {
                let position = json!({"field": field, "direction": direction, "value": value,
                    "start_time": 1, "run_id": "00000000-0000-7000-8000-000000000001"});
                let mut input = vec![sort, flag];
                input.extend_from_slice(position.to_string().as_bytes());
                seed(corpus, "cursors", &input);
            }
        }
    }

    for text in [
        br#"{"usage_metadata":{"input_tokens":1,"output_tokens":2,"total_tokens":3,"input_token_details":{"cache_read":1},"total_cost":0.5}}"#.as_slice(),
        br#"{"llm_output":{"token_usage":{"prompt_tokens":1,"completion_tokens":2}}}"#,
        br#"{"gen_ai.usage.input_tokens":1,"llm.cost.total":"0.5","langfuse.observation.usage_details":"{\"input\":1}"}"#,
        b"0.000000125",
        b"2.5",
        b"^gpt-4o(-mini)?$",
    ] {
        seed(corpus, "usage_and_pricing", text);
    }
    seed(corpus, "usage_and_pricing", &noise(40, 256));

    for state in 41..45 {
        seed(corpus, "merge_permutations", &noise(state, 512));
    }
}

/// Which targets read an archived body of `protocol` as it stands.
fn targets_of(protocol: ArchiveProtocol) -> &'static [(&'static str, Option<u8>)] {
    use ArchiveProtocol as P;
    match protocol {
        P::LangsmithMultipart => &[],
        P::LangsmithBatch => &[("langsmith_batch", None), ("prescan_bounds", Some(0))],
        P::LangsmithRun | P::LangsmithPatch => {
            &[("langsmith_batch", None), ("prescan_bounds", Some(3))]
        }
        P::OtlpHttpProtobuf | P::OtlpGrpc => &[("otlp_proto", None), ("prescan_bounds", Some(2))],
        P::OtlpHttpJson => &[("otlp_json", None), ("prescan_bounds", Some(1))],
        _ => &[],
    }
}

async fn split_archive(store: &str, corpus: &Path) {
    let url = url_of(store);
    let blob = BlobStore::open(&url).await.expect("the blob store");
    let mut records = 0;
    for workspace in blob.list_archive_workspaces().await.unwrap() {
        for key in blob.list_archive_segments(workspace).await.unwrap() {
            for record in blob.read_archive_segment(&key).await.unwrap() {
                // Compressed bodies are seeds of the decoder, not the parsers.
                if record.envelope.content_encoding.is_some() {
                    seed(corpus, "body_decode", &record.body);
                    continue;
                }
                for (target, prefix) in targets_of(record.envelope.protocol) {
                    let mut input = prefix.map(|byte| vec![byte]).unwrap_or_default();
                    input.extend_from_slice(&record.body);
                    seed(corpus, target, &input);
                    records += 1;
                }
            }
        }
    }
    println!("{records} seeds from the archive of {store}");
}

fn url_of(store: &str) -> url::Url {
    url::Url::parse(store).expect("a blob store URL, such as file:///path")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["write", corpus] => write_all(&PathBuf::from(corpus)),
        ["archive", store, corpus] => {
            orrery_fuzz::block_on(split_archive(store, &PathBuf::from(corpus)));
        }
        _ => {
            eprintln!("usage: seeds write <corpus-dir> | seeds archive <store-url> <corpus-dir>");
            std::process::exit(2);
        }
    }
}
