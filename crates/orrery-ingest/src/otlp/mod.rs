//! OTLP trace ingest (`docs/architecture.md` sections 5.2 and 11.3,
//! `docs/contracts/data-model.md` sections 3.3, 4 and 9).
//!
//! - [`proto`]: the OTLP trace messages, read with lenient text decoding,
//!   and the messages ingest answers with; [`json`]: the OTLP/JSON
//!   encoding of the same request; [`response`]: the responses and error
//!   statuses endpoints send; [`shape`]: what a protobuf request decodes
//!   into, counted from its wire format.
//! - [`redact`]: removes identity attributes before mapping (ADR 0034).
//! - [`normalize`]: from a span to the fields of a run event, under the
//!   mapping rules of [`MAPPING_RULES`] (ids, times, status, events,
//!   links, raw attributes, and the attributes of the LangSmith,
//!   OpenInference, `gen_ai`, Langfuse, Traceloop and Vercel AI SDK
//!   conventions: [`messages`], [`metadata`]; the producer profiles of
//!   exporters that name their model calls their own way: [`profile`]).

#[cfg(test)]
mod fixtures;
pub mod json;
pub mod messages;
pub mod metadata;
pub mod normalize;
pub mod profile;
pub mod proto;
pub mod redact;
pub mod response;
pub mod shape;
pub mod value;

/// The version of the OTLP mapping rules, recorded in the archive
/// envelope of every OTLP request: a change to what an attribute maps to
/// is a new version (`docs/contracts/data-model.md` sections 4.1 and 8.4).
/// Version 6 also says a record's `redacted_keys` were removed before
/// mapping (ADR 0034), so a binary older than it skips the record rather
/// than restore their values on replay. Version 7 adds the producer profiles
/// ([`profile`], ADR 0037). Version 8 reads a first-chunk delay as the
/// decimal number it spells ([`normalize::delay_micros`]). Version 9 ranks an
/// AI SDK embedding's `ai.usage.tokens` after every other input count, as
/// data-model 9 lists them.
pub const MAPPING_RULES: u32 = 9;

/// The first version of the mapping rules that reads the Vercel AI SDK's
/// `ai.*` attributes.
pub(crate) const AI_SDK_RULES: u32 = 5;

/// The first version of the mapping rules that keeps a reported cost's source
/// number in `usage_details`.
pub(crate) const SOURCE_COST_RULES: u32 = 6;

/// The first version of the mapping rules that applies the producer profiles
/// of [`profile`].
pub(crate) const PRODUCER_PROFILE_RULES: u32 = 7;

/// The first version of the mapping rules that reads a first-chunk delay in
/// decimal, so a whole number of microseconds is never a microsecond short.
pub(crate) const DECIMAL_DELAY_RULES: u32 = 8;

/// The first version of the mapping rules that reads an AI SDK embedding's
/// `ai.usage.tokens` only when no other input count is given.
pub(crate) const RANKED_EMBEDDING_TOKENS_RULES: u32 = 9;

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
