//! Test support (feature `testing`): building LangSmith request bodies the
//! way the SDKs do, for the integration tests and benchmarks of this crate
//! and the crates above it.

use std::io::Write as _;

use orrery_core::dotted_order::segment_text;
use orrery_core::ids::RunId;
use orrery_core::time::Timestamp;
use serde_json::Value;

/// A `multipart/form-data` body, part by part.
#[derive(Clone, Debug)]
pub struct Multipart {
    boundary: String,
    body: Vec<u8>,
}

impl Default for Multipart {
    fn default() -> Self {
        Self::new()
    }
}

impl Multipart {
    /// An empty body with a random boundary.
    pub fn new() -> Self {
        Self {
            boundary: format!("orrery-{}", uuid::Uuid::new_v4().simple()),
            body: Vec::new(),
        }
    }

    /// The `Content-Type` header of the body.
    pub fn content_type(&self) -> String {
        format!("multipart/form-data; boundary={}", self.boundary)
    }

    /// Adds a part.
    #[must_use]
    pub fn part(mut self, name: &str, content_type: &str, data: &[u8]) -> Self {
        let _ = write!(
            self.body,
            "--{}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\
             Content-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
            self.boundary,
            data.len()
        );
        self.body.extend_from_slice(data);
        self.body.extend_from_slice(b"\r\n");
        self
    }

    /// Adds a JSON part.
    #[must_use]
    pub fn json(self, name: &str, value: &Value) -> Self {
        let data = serde_json::to_vec(value).unwrap_or_default();
        self.part(name, "application/json", &data)
    }

    /// The finished body (with the closing boundary).
    pub fn finish(mut self) -> Vec<u8> {
        let _ = write!(self.body, "--{}--\r\n", self.boundary);
        self.body
    }
}

/// The `dotted_order` of a run under `parent` (a root when `None`).
pub fn dotted_order(parent: Option<&str>, start_time: Timestamp, run_id: RunId) -> String {
    let own = segment_text(start_time, run_id);
    match parent {
        Some(parent) => format!("{parent}.{own}"),
        None => own,
    }
}

/// `data` compressed with zstd (level 3), as the Python SDK sends it.
pub fn zstd(data: &[u8]) -> Vec<u8> {
    zstd::bulk::compress(data, 3).unwrap_or_default()
}

/// `data` compressed with gzip, as the JS SDK sends it.
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let _ = encoder.write_all(data);
    encoder.finish().unwrap_or_default()
}
