//! OTLP trace ingest (`docs/architecture.md` sections 5.2 and 11.3).
//!
//! - [`proto`]: the OTLP trace messages, read with lenient text decoding,
//!   and the messages ingest answers with; [`json`]: the OTLP/JSON
//!   encoding of the same request.

pub mod json;
pub mod proto;

/// How an OTLP/HTTP body is encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OtlpFormat {
    /// Binary protobuf (`application/x-protobuf`).
    Protobuf,
    /// OTLP/JSON (`application/json`).
    Json,
}

impl OtlpFormat {
    /// The format of a `Content-Type` (parameters such as `charset` are
    /// ignored), or `None` for a type OTLP/HTTP does not define.
    pub fn from_content_type(content_type: Option<&str>) -> Option<Self> {
        let essence = content_type?
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match essence.as_str() {
            "application/x-protobuf" | "application/protobuf" => Some(Self::Protobuf),
            "application/json" => Some(Self::Json),
            _ => None,
        }
    }

    /// The `Content-Type` of responses in this format.
    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Protobuf => "application/x-protobuf",
            Self::Json => "application/json",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types_select_the_format() {
        for (content_type, format) in [
            (Some("application/x-protobuf"), Some(OtlpFormat::Protobuf)),
            (Some("application/protobuf"), Some(OtlpFormat::Protobuf)),
            (
                Some("Application/JSON; charset=utf-8"),
                Some(OtlpFormat::Json),
            ),
            (Some("text/plain"), None),
            (None, None),
        ] {
            assert_eq!(OtlpFormat::from_content_type(content_type), format);
        }
        assert_eq!(OtlpFormat::Json.content_type(), "application/json");
    }
}
