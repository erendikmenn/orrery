//! LangSmith's dataset and example endpoints over HTTP against real
//! ClickHouse and Postgres (`docs/contracts/langsmith-compat.md` section
//! 7).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// The scenarios read best as one block each, with short names.
#![allow(clippy::too_many_lines, clippy::many_single_char_names)]

mod support;

use std::io::Write as _;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use orrery_core::ids::{ExampleId, RunId};
use serde_json::{Value, json};
use support::{Answer, Fixture, ago, request, send};

const HOST: &str = "orrery.test:8484";

/// A multipart body with JS-style parts (`filename="blob"`, the length in
/// the content type) when `blob` is set, Python-style ones otherwise.
struct Body64 {
    boundary: String,
    body: Vec<u8>,
}

impl Body64 {
    fn new() -> Self {
        Self {
            boundary: format!("b-{}", uuid::Uuid::new_v4().simple()),
            body: Vec::new(),
        }
    }

    fn part(mut self, name: &str, content_type: &str, data: &[u8], blob: bool) -> Self {
        let filename = if blob { "; filename=\"blob\"" } else { "" };
        write!(
            self.body,
            "--{}\r\nContent-Disposition: form-data; name=\"{name}\"{filename}\r\n\
             Content-Type: {content_type}\r\n\r\n",
            self.boundary
        )
        .unwrap();
        self.body.extend_from_slice(data);
        self.body.extend_from_slice(b"\r\n");
        self
    }

    fn json(self, name: &str, value: &Value) -> Self {
        self.part(
            name,
            "application/json",
            &serde_json::to_vec(value).unwrap(),
            false,
        )
    }

    fn text(self, name: &str, text: &str) -> Self {
        self.part(name, "application/json", text.as_bytes(), true)
    }

    fn finish(mut self) -> (String, Vec<u8>) {
        write!(self.body, "--{}--\r\n", self.boundary).unwrap();
        (
            format!("multipart/form-data; boundary={}", self.boundary),
            self.body,
        )
    }
}

struct Client<'a> {
    router: &'a Router,
    key: &'a str,
}

impl Client<'_> {
    async fn call(&self, method: Method, uri: &str, body: Option<&Value>) -> Answer {
        let mut request = request(method, &format!("/langsmith{uri}"), Some(self.key), body);
        request
            .headers_mut()
            .insert(header::HOST, HOST.parse().unwrap());
        send(self.router, request).await
    }

    async fn ok(&self, method: Method, uri: &str, body: Option<&Value>) -> Value {
        let answer = self.call(method.clone(), uri, body).await;
        assert!(
            answer.status.is_success(),
            "{method} {uri}: {} {}",
            answer.status,
            answer.body
        );
        answer.body
    }

    async fn examples(&self, method: Method, dataset: &str, body: Body64) -> Answer {
        self.examples_encoded(method, dataset, body, None).await
    }

    async fn examples_encoded(
        &self,
        method: Method,
        dataset: &str,
        body: Body64,
        gzip: Option<()>,
    ) -> Answer {
        let (content_type, mut bytes) = body.finish();
        let mut builder = Request::builder()
            .method(method)
            .uri(format!(
                "/langsmith/v1/platform/datasets/{dataset}/examples"
            ))
            .header("x-api-key", self.key)
            .header(header::CONTENT_TYPE, content_type);
        if gzip.is_some() {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(&bytes).unwrap();
            bytes = encoder.finish().unwrap();
            builder = builder.header(header::CONTENT_ENCODING, "gzip");
        }
        send(self.router, builder.body(Body::from(bytes)).unwrap()).await
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn datasets_are_created_listed_versioned_and_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let c = Client {
        router: &router,
        key: &f.key,
    };

    // Python's create_dataset body.
    let created = c
        .ok(
            Method::POST,
            "/datasets",
            Some(&json!({
                "name": "qa", "data_type": "kv", "description": "pairs", "transformations": null,
                "extra": {"metadata": {"runtime": {"sdk": "py"}, "team": "a"}, "source": "sdk"},
                "inputs_schema_definition": {"type": "object"},
            })),
        )
        .await;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["name"], "qa");
    assert_eq!(created["metadata"]["team"], "a");
    assert_eq!(created["example_count"], 0);
    assert_eq!(created["session_count"], 0);
    assert_eq!(created["tenant_id"], f.scope.workspace_id().to_string());
    assert_eq!(
        created["inputs_schema_definition"],
        json!({"type": "object"})
    );
    assert_eq!(created["modified_at"], created["created_at"]);

    // A taken name is 409; bad bodies 422.
    let taken = c
        .call(Method::POST, "/datasets", Some(&json!({"name": "qa"})))
        .await;
    assert_eq!(taken.status, StatusCode::CONFLICT);
    for body in [
        json!({"name": ""}),
        json!({"name": "x", "data_type": "table"}),
        json!({"name": "x", "inputs_schema_definition": [1]}),
        json!({"description": "no name"}),
    ] {
        let answer = c.call(Method::POST, "/datasets", Some(&body)).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    // JS's create (data_type and no extra.metadata).
    let chat = c
        .ok(
            Method::POST,
            "/datasets",
            Some(&json!({"name": "chats", "data_type": "chat", "extra": {"source": "sdk"}})),
        )
        .await;
    assert_eq!(chat["metadata"], json!({}));

    // Reads by id and by name, lists with filters.
    assert_eq!(
        c.ok(Method::GET, &format!("/datasets/{id}?limit=1"), None)
            .await["name"],
        "qa"
    );
    let by_name = c.ok(Method::GET, "/datasets?name=qa&limit=1", None).await;
    assert_eq!(by_name.as_array().unwrap().len(), 1);
    assert_eq!(
        c.ok(Method::GET, "/datasets?name=nope&limit=1", None).await,
        json!([])
    );
    let missing = uuid::Uuid::now_v7();
    assert_eq!(
        c.call(Method::GET, &format!("/datasets/{missing}"), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.call(Method::GET, "/datasets/not-a-uuid", None)
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let metadata = urlencode(r#"{"team":"a"}"#);
    for (query, expected) in [
        ("data_type=chat".to_owned(), vec!["chats"]),
        ("name_contains=Q".to_owned(), vec!["qa"]),
        (format!("metadata={metadata}"), vec!["qa"]),
        (format!("id={id}&id={missing}"), vec!["qa"]),
        ("limit=1&offset=1".to_owned(), vec!["qa"]),
    ] {
        let listed = c.ok(Method::GET, &format!("/datasets?{query}"), None).await;
        let names: Vec<&str> = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, expected, "{query}");
    }
    assert_eq!(
        c.call(Method::GET, "/datasets?limit=101", None)
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // PATCH ignores nulls (JS updateDataset).
    let patched = c
        .ok(
            Method::PATCH,
            &format!("/datasets/{id}"),
            Some(&json!({"name": null, "description": "renamed pairs"})),
        )
        .await;
    assert_eq!(
        (patched["name"].as_str(), patched["description"].as_str()),
        (Some("qa"), Some("renamed pairs"))
    );

    // Versions: two writes, then reads by time and tag.
    let example = ExampleId::new_v7();
    let first = c
        .examples(
            Method::POST,
            &id,
            Body64::new()
                .json(
                    &example.to_string(),
                    &json!({"created_at": ago(0).to_rfc3339()}),
                )
                .json(&format!("{example}.inputs"), &json!({"q": 1})),
        )
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let v1 = first.body["as_of"].as_str().unwrap().to_owned();
    let second = c
        .examples(
            Method::PATCH,
            &id,
            Body64::new()
                .json(&example.to_string(), &json!({}))
                .json(&format!("{example}.inputs"), &json!({"q": 2})),
        )
        .await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.body);
    let v2 = second.body["as_of"].as_str().unwrap().to_owned();
    assert!(v2 > v1);
    let versions = c
        .ok(Method::GET, &format!("/datasets/{id}/versions"), None)
        .await;
    assert_eq!(
        versions,
        json!([{"tags": [], "as_of": v2}, {"tags": [], "as_of": v1}])
    );
    let read = c.ok(Method::GET, &format!("/datasets/{id}"), None).await;
    assert_eq!(read["example_count"], 1);
    assert_eq!(read["modified_at"], v2);

    // A tag at v1's time (the pytest plugin tags example modified_at),
    // then reads of the version by tag and by time, Python-style too.
    let tagged = c
        .ok(
            Method::PUT,
            &format!("/datasets/{id}/tags"),
            Some(&json!({"as_of": v1, "tag": "prod"})),
        )
        .await;
    assert_eq!(tagged, json!({"tags": ["prod"], "as_of": v1}));
    assert_eq!(
        c.ok(
            Method::GET,
            &format!("/datasets/{id}/version?tag=prod"),
            None
        )
        .await,
        json!({"tags": ["prod"], "as_of": v1})
    );
    let python_time = urlencode(&v1.replace('T', " ").replace('Z', "+00:00"));
    assert_eq!(
        c.ok(
            Method::GET,
            &format!("/datasets/{id}/version?as_of={python_time}"),
            None
        )
        .await["as_of"],
        v1
    );
    assert_eq!(
        c.ok(
            Method::GET,
            &format!("/datasets/{id}/version?tag=latest"),
            None
        )
        .await["as_of"],
        v2
    );
    let filtered = c
        .ok(
            Method::GET,
            &format!("/datasets/{id}/versions?search=PRO"),
            None,
        )
        .await;
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    for (uri, status) in [
        (
            format!("/datasets/{id}/version?tag=nope"),
            StatusCode::NOT_FOUND,
        ),
        (
            format!("/datasets/{id}/version?as_of=2000-01-01T00:00:00Z"),
            StatusCode::NOT_FOUND,
        ),
        (
            format!("/datasets/{id}/version"),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            format!("/datasets/{id}/version?tag=a&as_of={}", urlencode(&v1)),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        assert_eq!(
            c.call(Method::GET, &uri, None).await.status,
            status,
            "{uri}"
        );
    }
    for (body, status) in [
        (
            json!({"as_of": "2000-01-01T00:00:00Z", "tag": "old"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"as_of": v1, "tag": "latest"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({"as_of": "soon", "tag": "x"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let answer = c
            .call(Method::PUT, &format!("/datasets/{id}/tags"), Some(&body))
            .await;
        assert_eq!(answer.status, status, "{body}");
    }

    // Another workspace sees nothing.
    let other =
        f.pg.meta
            .workspaces()
            .create(f.organization, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other_scope = other.scope();
    let other_key =
        f.pg.meta
            .api_keys()
            .create(&other_scope, "k", None)
            .await
            .unwrap()
            .key
            .expose()
            .clone();
    let stranger = Client {
        router: &router,
        key: &other_key,
    };
    for uri in [
        format!("/datasets/{id}"),
        format!("/datasets/{id}/versions"),
        format!("/datasets/{id}/version?tag=prod"),
        format!("/examples/{example}"),
        format!("/examples?dataset={id}"),
    ] {
        assert_eq!(
            stranger.call(Method::GET, &uri, None).await.status,
            StatusCode::NOT_FOUND,
            "{uri}"
        );
    }
    assert_eq!(stranger.ok(Method::GET, "/datasets", None).await, json!([]));
    assert_eq!(
        stranger
            .ok(Method::GET, &format!("/examples?id={example}"), None)
            .await,
        json!([])
    );
    assert_eq!(
        stranger
            .call(Method::DELETE, &format!("/datasets/{id}"), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // A soft delete frees the name and hides the examples.
    let deleted = c
        .call(Method::DELETE, &format!("/datasets/{id}"), None)
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert_eq!(
        c.call(Method::GET, &format!("/examples/{example}"), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    c.ok(Method::POST, "/datasets", Some(&json!({"name": "qa"})))
        .await;
    f.drop().await;
}

fn urlencode(text: &str) -> String {
    form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn examples_are_written_by_multipart_and_read_as_of_versions() {
    let f = Fixture::new().await;
    let router = f.router();
    let c = Client {
        router: &router,
        key: &f.key,
    };
    let dataset = c
        .ok(Method::POST, "/datasets", Some(&json!({"name": "mp"})))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (a, b, d) = (
        ExampleId::new_v7(),
        ExampleId::new_v7(),
        ExampleId::new_v7(),
    );
    let big = "z".repeat(70_000);
    let attachment: Vec<u8> = (0..70_000_u32)
        .map(|i| u8::try_from((i * 31 + 7) % 256).unwrap())
        .collect();

    // Python-style example a (NUL in inputs, split as a string), JS-style
    // example b (filename="blob", a lone surrogate in metadata, an
    // attachment with a length parameter, a list of splits in metadata).
    let created = c
        .examples(
            Method::POST,
            &dataset,
            Body64::new()
                .json(
                    &a.to_string(),
                    &json!({"created_at": "2026-10-01T00:00:00.000001+00:00", "split": "train",
                           "metadata": {"k": "x\u{0}y"}}),
                )
                .json(&format!("{a}.inputs"), &json!({"q": "x\u{0}y", "big": big}))
                .json(&format!("{a}.outputs"), &json!({"answer": 1}))
                .text(
                    &b.to_string(),
                    r#"{"metadata":{"t":"\ud83d","dataset_split":["test","base"]}}"#,
                )
                .text(&format!("{b}.inputs"), r#"{"q":"\ud83d"}"#)
                .part(
                    &format!("{b}.attachment.scan.v1.png"),
                    "image/png; length=70000",
                    &attachment,
                    true,
                )
                .json(&d.to_string(), &json!({}))
                .json(&format!("{d}.inputs"), &json!({"q": 3})),
        )
        .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    assert_eq!(created.body["count"], 3);
    assert_eq!(
        created.body["example_ids"],
        json!([a.to_string(), b.to_string(), d.to_string()])
    );
    let v1 = created.body["as_of"].as_str().unwrap().to_owned();

    // Read back whole, with absolute self-authorizing attachment URLs.
    let read_a = c.ok(Method::GET, &format!("/examples/{a}"), None).await;
    assert_eq!(read_a["inputs"]["q"], "x\u{0}y");
    assert_eq!(read_a["inputs"]["big"].as_str().unwrap().len(), 70_000);
    assert_eq!(read_a["outputs"], json!({"answer": 1}));
    assert_eq!(
        read_a["metadata"],
        json!({"k": "x\u{FFFD}y", "dataset_split": ["train"]})
    );
    assert_eq!(read_a["created_at"], "2026-10-01T00:00:00.000001Z");
    assert_eq!(read_a["modified_at"], v1);
    assert_eq!(read_a["dataset_id"], dataset);
    assert_eq!(read_a["source_run_id"], Value::Null);
    assert_eq!(read_a["attachment_urls"], json!({}));
    let read_b = c.ok(Method::GET, &format!("/examples/{b}"), None).await;
    assert_eq!(read_b["inputs"], json!({"q": "\u{FFFD}"}));
    assert_eq!(
        read_b["metadata"],
        json!({"t": "\u{FFFD}", "dataset_split": ["test", "base"]})
    );
    assert_eq!(read_b["outputs"], Value::Null);
    let entry = &read_b["attachment_urls"]["attachment.scan.v1.png"];
    assert_eq!(entry["mime_type"], "image/png");
    let url = entry["presigned_url"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("http://{HOST}/langsmith/attachments/")),
        "{url}"
    );
    let path = url.strip_prefix(&format!("http://{HOST}")).unwrap();
    let download = send(&router, request(Method::GET, path, None, None)).await;
    assert_eq!(download.status, StatusCode::OK);
    assert_eq!(download.bytes, attachment);
    let tampered = format!("{path}x");
    assert_eq!(
        send(&router, request(Method::GET, &tampered, None, None))
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // The id rules: a live id is 409 and nothing of the request is
    // written; another dataset's id is 409 too.
    let e = ExampleId::new_v7();
    let conflict = c
        .examples(
            Method::POST,
            &dataset,
            Body64::new()
                .json(&e.to_string(), &json!({}))
                .json(&format!("{e}.inputs"), &json!({}))
                .json(&a.to_string(), &json!({}))
                .json(&format!("{a}.inputs"), &json!({})),
        )
        .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT, "{}", conflict.body);
    assert!(
        conflict.body["detail"]
            .as_str()
            .unwrap()
            .contains(&a.to_string())
    );
    assert_eq!(
        c.call(Method::GET, &format!("/examples/{e}"), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let second = c
        .ok(Method::POST, "/datasets", Some(&json!({"name": "mp-2"})))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let elsewhere = c
        .examples(
            Method::POST,
            &second,
            Body64::new()
                .json(&a.to_string(), &json!({}))
                .json(&format!("{a}.inputs"), &json!({})),
        )
        .await;
    assert_eq!(elsewhere.status, StatusCode::CONFLICT);

    // Updates: fields, splits, attachments_operations; v2.
    let updated = c
        .examples(
            Method::PATCH,
            &dataset,
            Body64::new()
                .json(
                    &a.to_string(),
                    &json!({"metadata": {"k": "new"}, "split": ["dev"]}),
                )
                .part(&format!("{a}.outputs"), "application/json", b"null", false)
                .json(&b.to_string(), &json!({}))
                .json(
                    &format!("{b}.attachments_operations"),
                    &json!({"rename": {"scan.v1.png": "scan.png"}, "retain": []}),
                )
                .part(&format!("{b}.attachment.notes"), "text/plain", b"hi", true),
        )
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);
    let v2 = updated.body["as_of"].as_str().unwrap().to_owned();
    let now_a = c.ok(Method::GET, &format!("/examples/{a}"), None).await;
    assert_eq!(
        now_a["metadata"],
        json!({"k": "new", "dataset_split": ["dev"]})
    );
    assert_eq!(now_a["outputs"], Value::Null);
    assert_eq!(now_a["inputs"]["q"], "x\u{0}y");
    assert_eq!(now_a["modified_at"], v2);
    let now_b = c.ok(Method::GET, &format!("/examples/{b}"), None).await;
    let mut names: Vec<&String> = now_b["attachment_urls"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    names.sort();
    assert_eq!(names, ["attachment.notes", "attachment.scan.png"]);
    // As of v1, every example as it was.
    let old_a = c
        .ok(
            Method::GET,
            &format!("/examples/{a}?as_of={}", urlencode(&v1)),
            None,
        )
        .await;
    assert_eq!(old_a["metadata"]["k"], "x\u{FFFD}y");
    // Unknown examples and attachments are refused.
    let unknown = ExampleId::new_v7();
    for body in [
        Body64::new().json(&unknown.to_string(), &json!({})),
        Body64::new().json(&b.to_string(), &json!({})).json(
            &format!("{b}.attachments_operations"),
            &json!({"retain": ["gone"]}),
        ),
    ] {
        let answer = c.examples(Method::PATCH, &dataset, body).await;
        assert!(
            matches!(
                answer.status,
                StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY
            ),
            "{} {}",
            answer.status,
            answer.body
        );
    }

    // Lists: defaults leave attachment URLs out; select brings them.
    let listed = c
        .ok(Method::GET, &format!("/examples?dataset={dataset}"), None)
        .await;
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), 3);
    assert!(listed.iter().all(|e| e.get("attachment_urls").is_none()));
    assert!(
        listed
            .iter()
            .all(|e| e["metadata"]["dataset_split"].is_array())
    );
    let with_urls = c
        .ok(
            Method::GET,
            &format!("/examples?dataset={dataset}&select=attachment_urls&select=outputs&select=metadata&inline_s3_urls=true"),
            None,
        )
        .await;
    let attached: Vec<&Value> = with_urls
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| !e["attachment_urls"].as_object().unwrap().is_empty())
        .collect();
    assert_eq!(attached.len(), 1);
    assert!(attached[0].get("inputs").is_some());
    let only = c
        .ok(
            Method::GET,
            &format!("/examples?dataset={dataset}&select=outputs&exclude_default_fields=true"),
            None,
        )
        .await;
    for example in only.as_array().unwrap() {
        let mut keys: Vec<&String> = example.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["id", "outputs"]);
    }
    for (query, expected) in [
        (format!("dataset={dataset}&splits=test"), 1),
        (
            format!("dataset={dataset}&splits=train&as_of={}", urlencode(&v1)),
            1,
        ),
        (format!("dataset={dataset}&splits=dev&splits=test"), 2),
        (format!("dataset={dataset}&splits=base"), 2),
        (
            format!("dataset={dataset}&metadata={}", urlencode(r#"{"k":"new"}"#)),
            1,
        ),
        (
            format!(
                "dataset={dataset}&metadata={}",
                urlencode(&now_a["metadata"].to_string())
            ),
            1,
        ),
        (
            format!(
                "dataset={dataset}&metadata={}",
                urlencode(r#"{"dataset_split":["dev","test"]}"#)
            ),
            0,
        ),
        (format!("dataset={dataset}&limit=2&offset=2"), 1),
        (format!("dataset={dataset}&as_of=2000-01-01T00:00:00Z"), 0),
        (format!("id={a}&id={b}&id={unknown}"), 2),
        (format!("id={a}&as_of={}", urlencode(&v1)), 1),
    ] {
        let found = c.ok(Method::GET, &format!("/examples?{query}"), None).await;
        assert_eq!(found.as_array().unwrap().len(), expected, "{query}");
    }
    c.ok(
        Method::PUT,
        &format!("/datasets/{dataset}/tags"),
        Some(&json!({"as_of": v1, "tag": "v1"})),
    )
    .await;
    let tagged = c
        .ok(
            Method::GET,
            &format!("/examples?dataset={dataset}&as_of=v1"),
            None,
        )
        .await;
    let at_v1 = tagged
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == a.to_string())
        .unwrap();
    assert_eq!(at_v1["metadata"]["dataset_split"], json!(["train"]));
    for (query, status) in [
        (
            format!("dataset={dataset}&as_of=nope"),
            StatusCode::NOT_FOUND,
        ),
        (format!("dataset={unknown}"), StatusCode::NOT_FOUND),
        ("limit=5".to_owned(), StatusCode::UNPROCESSABLE_ENTITY),
        (format!("id={a}&as_of=v1"), StatusCode::UNPROCESSABLE_ENTITY),
        (
            format!("dataset={dataset}&filter=eq(x,1)"),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            format!("dataset={dataset}&select=secret"),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            format!("dataset={dataset}&limit=0"),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        assert_eq!(
            c.call(Method::GET, &format!("/examples?{query}"), None)
                .await
                .status,
            status,
            "{query}"
        );
    }

    // Deletes, single and bulk; a deleted example reopens on create.
    assert_eq!(
        c.ok(Method::DELETE, &format!("/examples/{d}"), None).await,
        json!({})
    );
    assert_eq!(
        c.call(Method::DELETE, &format!("/examples/{d}"), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.call(
            Method::DELETE,
            &format!("/examples?example_ids={a}&example_ids={d}"),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    c.ok(
        Method::DELETE,
        &format!("/examples?example_ids={a}&example_ids={b}"),
        None,
    )
    .await;
    assert_eq!(
        c.ok(Method::GET, &format!("/examples?dataset={dataset}"), None)
            .await,
        json!([])
    );
    let reopened = c
        .examples(
            Method::POST,
            &dataset,
            Body64::new()
                .json(&a.to_string(), &json!({}))
                .json(&format!("{a}.inputs"), &json!({"again": true})),
        )
        .await;
    assert_eq!(reopened.status, StatusCode::OK, "{}", reopened.body);
    let read = c.ok(Method::GET, &format!("/examples/{a}"), None).await;
    assert_eq!(read["inputs"], json!({"again": true}));
    assert_eq!(read["created_at"], "2026-10-01T00:00:00.000001Z");
    let dataset_now = c
        .ok(Method::GET, &format!("/datasets/{dataset}"), None)
        .await;
    assert_eq!(dataset_now["example_count"], 1);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn base_is_the_default_split_and_an_ordinary_name() {
    let f = Fixture::new().await;
    let router = f.router();
    let c = Client {
        router: &router,
        key: &f.key,
    };
    let dataset = c
        .ok(Method::POST, "/datasets", Some(&json!({"name": "base"})))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (implicit, explicit, both) = (
        ExampleId::new_v7(),
        ExampleId::new_v7(),
        ExampleId::new_v7(),
    );
    let created = c
        .examples(
            Method::POST,
            &dataset,
            Body64::new()
                .json(&implicit.to_string(), &json!({}))
                .json(&format!("{implicit}.inputs"), &json!({}))
                .json(&explicit.to_string(), &json!({"split": "base"}))
                .json(&format!("{explicit}.inputs"), &json!({}))
                .json(&both.to_string(), &json!({"split": ["train", "base"]}))
                .json(&format!("{both}.inputs"), &json!({})),
        )
        .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let as_of = created.body["as_of"].as_str().unwrap().to_owned();
    let splits_of = async |id: ExampleId| {
        c.ok(Method::GET, &format!("/examples/{id}"), None).await["metadata"]["dataset_split"]
            .clone()
    };
    assert_eq!(splits_of(implicit).await, json!(["base"]));
    assert_eq!(splits_of(explicit).await, json!(["base"]));
    assert_eq!(splits_of(both).await, json!(["train", "base"]));
    let in_base = c
        .ok(
            Method::GET,
            &format!("/examples?dataset={dataset}&splits=base"),
            None,
        )
        .await;
    assert_eq!(in_base.as_array().unwrap().len(), 3);

    let update = async |id: ExampleId, main: Value| {
        let answer = c
            .examples(
                Method::PATCH,
                &dataset,
                Body64::new().json(&id.to_string(), &main),
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    };
    // An update that names no split keeps the example's splits.
    let unnamed = c
        .examples(
            Method::PATCH,
            &dataset,
            Body64::new()
                .json(&both.to_string(), &json!({}))
                .json(&format!("{both}.inputs"), &json!({"q": 1})),
        )
        .await;
    assert_eq!(unnamed.status, StatusCode::OK, "{}", unnamed.body);
    assert_eq!(splits_of(both).await, json!(["train", "base"]));

    // An empty `split` leaves the example in `base`, over the metadata too.
    update(
        both,
        json!({"split": [], "metadata": {"dataset_split": ["train"], "k": 1}}),
    )
    .await;
    let read = c.ok(Method::GET, &format!("/examples/{both}"), None).await;
    assert_eq!(read["metadata"], json!({"k": 1, "dataset_split": ["base"]}));

    // Writing a current read back keeps the splits; a stale one restores
    // the list it holds.
    update(both, json!({"metadata": read["metadata"]})).await;
    assert_eq!(splits_of(both).await, json!(["base"]));
    let old = c
        .ok(
            Method::GET,
            &format!("/examples/{both}?as_of={}", urlencode(&as_of)),
            None,
        )
        .await;
    assert_eq!(old["metadata"]["dataset_split"], json!(["train", "base"]));
    update(both, json!({"metadata": old["metadata"]})).await;
    assert_eq!(splits_of(both).await, json!(["train", "base"]));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn malformed_bodies_and_runs_as_sources() {
    let f = Fixture::new().await;
    let router = f.router();
    let c = Client {
        router: &router,
        key: &f.key,
    };
    let dataset = c
        .ok(Method::POST, "/datasets", Some(&json!({"name": "src"})))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let a = ExampleId::new_v7();

    // A gzip body is decoded.
    let gzipped = c
        .examples_encoded(
            Method::POST,
            &dataset,
            Body64::new()
                .json(&a.to_string(), &json!({}))
                .json(&format!("{a}.inputs"), &json!({"q": "gz"})),
            Some(()),
        )
        .await;
    assert_eq!(gzipped.status, StatusCode::OK, "{}", gzipped.body);

    // Malformed requests are 422 for the whole request; an unknown
    // dataset 404.
    let b = ExampleId::new_v7();
    for body in [
        Body64::new().json(&format!("{b}.inputs"), &json!({})),
        Body64::new().json(&b.to_string(), &json!({})),
        Body64::new()
            .json(&b.to_string(), &json!({}))
            .json(&format!("{b}.inputs"), &json!([1])),
        Body64::new()
            .json(&b.to_string(), &json!({}))
            .json(&format!("{b}.inputs"), &json!({}))
            .json(&format!("{b}.attachments_operations"), &json!({})),
        Body64::new().json("other", &json!({})),
        Body64::new().text(&b.to_string(), "{not json"),
        Body64::new(),
    ] {
        let answer = c.examples(Method::POST, &dataset, body).await;
        assert_eq!(
            answer.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            answer.body
        );
    }
    let missing = c
        .examples(
            Method::POST,
            &uuid::Uuid::now_v7().to_string(),
            Body64::new().json(&b.to_string(), &json!({})),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let no_boundary = send(
        &router,
        Request::post(format!(
            "/langsmith/v1/platform/datasets/{dataset}/examples"
        ))
        .header("x-api-key", &f.key)
        .header(header::CONTENT_TYPE, "multipart/form-data")
        .body(Body::from("x"))
        .unwrap(),
    )
    .await;
    assert_eq!(no_boundary.status, StatusCode::UNPROCESSABLE_ENTITY);
    // An example has at most 100 attachments.
    let mut many = Body64::new().json(&b.to_string(), &json!({}));
    for i in 0..=orrery_core::dataset::MAX_ATTACHMENTS_PER_EXAMPLE {
        many = many.part(&format!("{b}.attachment.a{i}"), "text/plain", b"x", false);
    }
    let many = c.examples(Method::POST, &dataset, many).await;
    assert_eq!(
        many.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        many.body
    );
    assert!(
        many.body["detail"]
            .as_str()
            .unwrap()
            .contains("at most 100"),
        "{}",
        many.body
    );
    // A write uploads at most 1,000 attachments: the 1,001st fails the whole
    // request, even though no example holds more than its own 100.
    let per_write = orrery_core::dataset::MAX_ATTACHMENTS_PER_WRITE;
    let per_example = orrery_core::dataset::MAX_ATTACHMENTS_PER_EXAMPLE;
    let mut many = Body64::new();
    let mut written = 0;
    while written <= per_write {
        let example = uuid::Uuid::now_v7().to_string();
        many = many.json(&example, &json!({}));
        for i in 0..per_example.min(per_write + 1 - written) {
            many = many.part(
                &format!("{example}.attachment.a{i}"),
                "text/plain",
                b"x",
                false,
            );
            written += 1;
        }
    }
    let many = c.examples(Method::POST, &dataset, many).await;
    assert_eq!(many.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", many.body);
    assert!(
        many.body["detail"]
            .as_str()
            .unwrap()
            .contains("uploads at most 1000 attachments"),
        "{}",
        many.body
    );
    // An attachment's content type travels in its signed URLs: at most
    // 255 bytes.
    let long_type = c
        .examples(
            Method::POST,
            &dataset,
            Body64::new().json(&b.to_string(), &json!({})).part(
                &format!("{b}.attachment.doc"),
                &format!("text/plain; p={}", "x".repeat(300)),
                b"text",
                false,
            ),
        )
        .await;
    assert_eq!(long_type.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        long_type.body["detail"]
            .as_str()
            .unwrap()
            .contains("content type"),
        "{}",
        long_type.body
    );
    // Part headers that never end are refused once they exceed 64 KiB,
    // not held until the decoded body ends (a 250 KB gzip body decodes
    // to 256 MiB).
    let mut endless = b"--XbX\r\nContent-Disposition: form-data; name=\"".to_vec();
    endless.extend(vec![b'n'; 32 << 20]);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&endless).unwrap();
    let endless = send(
        &router,
        Request::post(format!(
            "/langsmith/v1/platform/datasets/{dataset}/examples"
        ))
        .header("x-api-key", &f.key)
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=XbX")
        .header(header::CONTENT_ENCODING, "gzip")
        .body(Body::from(encoder.finish().unwrap()))
        .unwrap(),
    )
    .await;
    assert_eq!(endless.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        endless.body["detail"]
            .as_str()
            .unwrap()
            .contains("part headers"),
        "{}",
        endless.body
    );

    // An example made from a run copies its merged IO and attachments.
    let run = RunId::new_v7();
    let mut create = support::root_run(run, ago(10), "sources", "agent", "chain");
    create["outputs"] = json!({"answer": "42"});
    let multipart = orrery_ingest::testing::Multipart::new()
        .json(&format!("post.{run}"), &create)
        .part(&format!("attachment.{run}.photo"), "image/jpeg", b"JPEG");
    let ingested = send(
        &router,
        Request::post("/langsmith/runs/multipart")
            .header("x-api-key", &f.key)
            .header(header::CONTENT_TYPE, multipart.content_type())
            .body(Body::from(multipart.finish()))
            .unwrap(),
    )
    .await;
    assert_eq!(ingested.status, StatusCode::ACCEPTED);
    let from_run = ExampleId::new_v7();
    let picked = ExampleId::new_v7();
    let copied = c
        .examples(
            Method::POST,
            &dataset,
            Body64::new()
                .json(
                    &from_run.to_string(),
                    &json!({"source_run_id": run.to_string(), "use_source_run_io": true}),
                )
                .json(
                    &picked.to_string(),
                    &json!({"source_run_id": run.to_string(),
                           "use_source_run_attachments": ["photo"]}),
                )
                .json(&format!("{picked}.inputs"), &json!({"own": 1})),
        )
        .await;
    assert_eq!(copied.status, StatusCode::OK, "{}", copied.body);
    let read = c
        .ok(Method::GET, &format!("/examples/{from_run}"), None)
        .await;
    assert_eq!(read["inputs"], json!({"question": "what about agent?"}));
    assert_eq!(read["outputs"], json!({"answer": "42"}));
    assert_eq!(read["source_run_id"], run.to_string());
    let url = read["attachment_urls"]["attachment.photo"]["presigned_url"]
        .as_str()
        .unwrap();
    let path = url.strip_prefix(&format!("http://{HOST}")).unwrap();
    assert_eq!(
        send(&router, request(Method::GET, path, None, None))
            .await
            .bytes,
        b"JPEG"
    );
    let read = c
        .ok(Method::GET, &format!("/examples/{picked}"), None)
        .await;
    assert_eq!(read["inputs"], json!({"own": 1}));
    assert_eq!(read["outputs"], Value::Null);
    assert!(read["attachment_urls"]["attachment.photo"].is_object());
    for main in [
        json!({"source_run_id": RunId::new_v7().to_string(), "use_source_run_io": true}),
        json!({"use_source_run_io": true}),
        json!({"source_run_id": run.to_string(), "use_source_run_attachments": ["nope"]}),
    ] {
        let id = ExampleId::new_v7();
        let answer = c
            .examples(
                Method::POST,
                &dataset,
                Body64::new()
                    .json(&id.to_string(), &main)
                    .json(&format!("{id}.inputs"), &json!({})),
            )
            .await;
        assert!(
            matches!(
                answer.status,
                StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY
            ),
            "{main}: {} {}",
            answer.status,
            answer.body
        );
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn legacy_json_writes_follow_the_multipart_rules() {
    let f = Fixture::new().await;
    let router = f.router();
    let c = Client {
        router: &router,
        key: &f.key,
    };
    let dataset = c
        .ok(Method::POST, "/datasets", Some(&json!({"name": "legacy"})))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let other = c
        .ok(
            Method::POST,
            "/datasets",
            Some(&json!({"name": "legacy-2"})),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (a, b, d) = (
        ExampleId::new_v7(),
        ExampleId::new_v7(),
        ExampleId::new_v7(),
    );

    // Python's create_example body without multipart.
    let created = c
        .ok(
            Method::POST,
            "/examples",
            Some(&json!({
                "id": a.to_string(), "created_at": "2026-10-02T00:00:00+00:00",
                "inputs": {"q": "x\u{0}y"}, "outputs": {"a": 1}, "metadata": {"m": 1},
                "split": "train", "use_source_run_io": false, "dataset_id": dataset,
            })),
        )
        .await;
    assert_eq!(created["id"], a.to_string());
    assert_eq!(created["inputs"], json!({"q": "x\u{0}y"}));
    assert_eq!(
        created["metadata"],
        json!({"m": 1, "dataset_split": ["train"]})
    );
    assert_eq!(created["created_at"], "2026-10-02T00:00:00.000000Z");
    // The same id again: 409, the pytest plugin's race.
    let again = c
        .call(
            Method::POST,
            "/examples",
            Some(&json!({"id": a.to_string(), "inputs": {}, "dataset_id": dataset})),
        )
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT);

    // create_examples' bulk body: one dataset per request.
    let bulk = c
        .ok(
            Method::POST,
            "/examples/bulk",
            Some(&json!([
                {"id": b.to_string(), "inputs": {"q": 2}, "dataset_id": dataset},
                {"id": d.to_string(), "inputs": {"q": 3}, "outputs": {"a": 3},
                 "dataset_id": dataset},
            ])),
        )
        .await;
    let ids: Vec<&str> = bulk
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [b.to_string(), d.to_string()]);
    for body in [
        json!([{"inputs": {}, "dataset_id": dataset}, {"inputs": {}, "dataset_id": other}]),
        json!({"inputs": {}}),
        json!([{"inputs": {}}]),
    ] {
        let answer = c.call(Method::POST, "/examples/bulk", Some(&body)).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }

    // update_example's body: nulls are ignored; examples do not move.
    let updated = c
        .ok(
            Method::PATCH,
            &format!("/examples/{a}"),
            Some(
                &json!({"id": a.to_string(), "inputs": {"q": "new"}, "outputs": null,
                         "metadata": null, "split": ["test"], "dataset_id": dataset}),
            ),
        )
        .await;
    assert_eq!(updated["inputs"], json!({"q": "new"}));
    assert_eq!(updated["outputs"], json!({"a": 1}));
    assert_eq!(
        updated["metadata"],
        json!({"m": 1, "dataset_split": ["test"]})
    );
    let moved = c
        .call(
            Method::PATCH,
            &format!("/examples/{a}"),
            Some(&json!({"inputs": {}, "dataset_id": other})),
        )
        .await;
    assert_eq!(moved.status, StatusCode::CONFLICT);
    let unknown = ExampleId::new_v7();
    assert_eq!(
        c.call(
            Method::PATCH,
            &format!("/examples/{unknown}"),
            Some(&json!({"inputs": {}}))
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    // update_examples' bulk body.
    let bulk = c
        .ok(
            Method::PATCH,
            "/examples/bulk",
            Some(&json!([
                {"id": b.to_string(), "metadata": {"bulk": true}},
                {"id": d.to_string(), "outputs": {"a": 33}},
            ])),
        )
        .await;
    assert_eq!(bulk["count"], 2);
    assert_eq!(bulk["message"], "2 examples updated");
    assert!(bulk["as_of"].is_string());
    let read = c.ok(Method::GET, &format!("/examples/{d}"), None).await;
    assert_eq!(read["outputs"], json!({"a": 33}));
    assert_eq!(read["modified_at"], bulk["as_of"]);
    assert_eq!(
        c.ok(Method::GET, &format!("/datasets/{dataset}/versions"), None)
            .await
            .as_array()
            .unwrap()
            .len(),
        4
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn nul_in_text_fields_and_query_values_is_never_a_server_error() {
    // Postgres text rejects NUL: descriptions keep U+FFFD instead,
    // query values read it as U+FFFD, a pattern refuses it.
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let call = |method: Method, uri: String, body: Option<Value>| {
        let router = router.clone();
        async move { send(&router, request(method, &uri, key, body.as_ref())).await }
    };
    let created = call(
        Method::POST,
        "/langsmith/datasets".to_owned(),
        Some(json!({"name": "nul", "description": "a\u{0}b"})),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    assert_eq!(created.body["description"], "a\u{FFFD}b");
    let dataset = created.body["id"].as_str().unwrap().to_owned();
    let v1 = call(
        Method::POST,
        "/api/v1/datasets".to_owned(),
        Some(json!({"name": "nul-v1", "description": "\u{0}"})),
    )
    .await;
    assert_eq!(v1.status, StatusCode::CREATED, "{}", v1.body);
    let session = call(
        Method::POST,
        "/langsmith/sessions".to_owned(),
        Some(json!({"name": "nul-session", "description": "\u{0}"})),
    )
    .await;
    assert_eq!(session.status, StatusCode::OK, "{}", session.body);
    let session = session.body["id"].as_str().unwrap().to_owned();
    for (method, uri, body) in [
        (
            Method::PATCH,
            format!("/langsmith/datasets/{dataset}"),
            Some(json!({"description": "\u{0}"})),
        ),
        (
            Method::PATCH,
            format!("/api/v1/datasets/{dataset}"),
            Some(json!({"description": "\u{0}"})),
        ),
        (
            Method::PATCH,
            format!("/langsmith/sessions/{session}"),
            Some(json!({"description": "\u{0}"})),
        ),
    ] {
        let answer = call(method, uri.clone(), body).await;
        assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.body);
    }
    let price = call(
        Method::POST,
        "/api/v1/model-prices".to_owned(),
        Some(json!({"model_pattern": "\u{0}", "input_usd_per_million": 1,
                    "output_usd_per_million": 1})),
    )
    .await;
    assert_eq!(price.status, StatusCode::BAD_REQUEST, "{}", price.body);
    for uri in [
        format!("/langsmith/examples?dataset={dataset}&as_of=%00"),
        format!("/langsmith/examples?dataset={dataset}&splits=%00"),
        "/langsmith/datasets?name=%00".to_owned(),
        "/langsmith/datasets?name_contains=%00".to_owned(),
        format!("/langsmith/datasets/{dataset}/versions?search=%00"),
        format!("/langsmith/datasets/{dataset}/version?tag=%00"),
        format!("/api/v1/datasets/{dataset}/examples?tag=%00"),
        format!("/api/v1/datasets/{dataset}/examples?split=%00"),
        "/api/v1/datasets?name_contains=%00".to_owned(),
    ] {
        let answer = call(Method::GET, uri.clone(), None).await;
        assert!(answer.status.as_u16() < 500, "{uri}: {}", answer.status);
    }
    let tag = call(
        Method::DELETE,
        format!("/api/v1/datasets/{dataset}/tags/%00"),
        None,
    )
    .await;
    assert_eq!(tag.status, StatusCode::NOT_FOUND);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn names_pages_lookups_and_tags_hold_their_limits() {
    let f = Fixture::new().await;
    let router = f.router();
    let c = Client {
        router: &router,
        key: &f.key,
    };

    // A name may reach 1024 bytes; one more is 422.
    let longest = "n".repeat(1024);
    let created = c
        .ok(
            Method::POST,
            "/datasets",
            Some(&json!({
                "name": longest,
                "transformations": [{"path": ["a"], "transformation_type": "remove_system_messages"}],
            })),
        )
        .await;
    assert_eq!(created["name"], longest);
    assert_eq!(
        created["transformations"],
        json!([{"path": ["a"], "transformation_type": "remove_system_messages"}])
    );
    let too_long = c
        .call(
            Method::POST,
            "/datasets",
            Some(&json!({"name": "n".repeat(1025)})),
        )
        .await;
    assert_eq!(too_long.status, StatusCode::UNPROCESSABLE_ENTITY);

    // An offset may reach one million.
    let last = c
        .ok(Method::GET, "/datasets?limit=1&offset=1000000", None)
        .await;
    assert_eq!(last, json!([]));
    let beyond = c
        .call(Method::GET, "/datasets?limit=1&offset=1000001", None)
        .await;
    assert_eq!(beyond.status, StatusCode::UNPROCESSABLE_ENTITY);

    // An unknown tag says so.
    let id = created["id"].as_str().unwrap();
    let tag = c
        .call(
            Method::GET,
            &format!("/examples?dataset={id}&as_of=never-tagged"),
            None,
        )
        .await;
    assert_eq!(tag.status, StatusCode::NOT_FOUND);
    assert_eq!(tag.body["detail"], "Dataset tag not found");

    // A delete names 1 to 1000 examples: unknown ids reach the store and are
    // 404, a request outside the range never does.
    let query = |count: usize| {
        (0..count)
            .map(|_| format!("example_ids={}", ExampleId::new_v7()))
            .collect::<Vec<_>>()
            .join("&")
    };
    let none = c.call(Method::DELETE, "/examples", None).await;
    assert_eq!(none.status, StatusCode::UNPROCESSABLE_ENTITY);
    let most = c
        .call(Method::DELETE, &format!("/examples?{}", query(1000)), None)
        .await;
    assert_eq!(most.status, StatusCode::NOT_FOUND, "{}", most.body);
    let beyond = c
        .call(Method::DELETE, &format!("/examples?{}", query(1001)), None)
        .await;
    assert_eq!(beyond.status, StatusCode::UNPROCESSABLE_ENTITY);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn bulk_writes_config_lists_and_run_queries_hold_their_limits() {
    let f = Fixture::new().await;
    let router = f.router();
    let c = Client {
        router: &router,
        key: &f.key,
    };

    // Up to 100 feedback keys, and one more is 422.
    let keys = |count: usize| {
        (0..count)
            .map(|index| format!("key=k{index}"))
            .collect::<Vec<_>>()
            .join("&")
    };
    let most = c
        .call(
            Method::GET,
            &format!("/feedback-configs?{}", keys(100)),
            None,
        )
        .await;
    assert_eq!(most.status, StatusCode::OK, "{}", most.body);
    let beyond = c
        .call(
            Method::GET,
            &format!("/feedback-configs?{}", keys(101)),
            None,
        )
        .await;
    assert_eq!(beyond.status, StatusCode::UNPROCESSABLE_ENTITY);

    // A bulk write takes 20,000 items, whose invalid contents are then 422;
    // one more is 413 before any item is read.
    let items = |count: usize| Value::Array(vec![json!({}); count]);
    for method in [Method::POST, Method::PATCH] {
        let most = c
            .call(method.clone(), "/examples/bulk", Some(&items(20_000)))
            .await;
        assert_eq!(
            most.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{method}: {}",
            most.body
        );
        let beyond = c
            .call(method.clone(), "/examples/bulk", Some(&items(20_001)))
            .await;
        assert_eq!(beyond.status, StatusCode::PAYLOAD_TOO_LARGE, "{method}");
    }

    // A query names at most 50 sessions.
    let sessions = |count: usize| {
        Value::Array(
            (0..count)
                .map(|_| Value::String(uuid::Uuid::new_v4().to_string()))
                .collect(),
        )
    };
    let most = c
        .call(
            Method::POST,
            "/runs/query",
            Some(&json!({"session": sessions(50)})),
        )
        .await;
    assert_eq!(most.status, StatusCode::OK, "{}", most.body);
    let beyond = c
        .call(
            Method::POST,
            "/runs/query",
            Some(&json!({"session": sessions(51)})),
        )
        .await;
    assert_eq!(beyond.status, StatusCode::BAD_REQUEST);
    assert_eq!(beyond.body["detail"], "session: at most 50 projects");
    f.drop().await;
}
