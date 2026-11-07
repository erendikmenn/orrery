//! A credential's extra headers: non-secret headers sent with every call
//! (`api/openapi.yaml`, `ExtraHeaders`). Headers that carry credentials or
//! control the connection are refused when stored, and skipped when sent,
//! so a stored header can neither inject another key nor smuggle a
//! request.

use std::collections::BTreeMap;

use bytes::Bytes;
use hyper::header::{HeaderValue, InvalidHeaderValue};
use orrery_core::secret::SecretString;

/// The `Bytes` owner keeps the header storage zeroizing until its last clone
/// is dropped. Passing a `String` directly to `HeaderValue` would lose that owner.
struct Bearer(SecretString);

impl AsRef<[u8]> for Bearer {
    fn as_ref(&self) -> &[u8] {
        self.0.expose().as_bytes()
    }
}

pub(crate) fn authorization(secret: &SecretString) -> Result<HeaderValue, InvalidHeaderValue> {
    let owner = Bearer(SecretString::new(format!("Bearer {}", secret.expose())));
    let mut header = HeaderValue::from_maybe_shared(Bytes::from_owner(owner))?;
    header.set_sensitive(true);
    Ok(header)
}

/// The most extra headers.
pub const MAX_HEADERS: usize = 32;
/// The longest header name.
pub const MAX_NAME_LEN: usize = 128;
/// The longest header value.
pub const MAX_VALUE_LEN: usize = 4_096;

/// Headers a credential may not set.
const FORBIDDEN: [&str; 16] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "host",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
    "proxy-connection",
    "expect",
    "x-api-key",
    "api-key",
];

/// Whether `name` is a header a credential may not set (compared without
/// case; every `X-Forwarded-*` header too).
pub fn forbidden_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    FORBIDDEN.contains(&name.as_str()) || name.starts_with("x-forwarded-")
}

/// Why a set of extra headers is refused: the message names the rule,
/// never a value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidHeaders(pub &'static str);

/// Checks a credential's extra headers.
pub fn check_extra_headers(headers: &BTreeMap<String, String>) -> Result<(), InvalidHeaders> {
    if headers.len() > MAX_HEADERS {
        return Err(InvalidHeaders("at most 32 headers"));
    }
    for (name, value) in headers {
        let token = !name.is_empty()
            && name.len() <= MAX_NAME_LEN
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
        if !token {
            return Err(InvalidHeaders("header names are 1 to 128 token characters"));
        }
        if forbidden_header(name) {
            return Err(InvalidHeaders(
                "headers that carry credentials or control the connection cannot be set; the secret is the credential's api_key",
            ));
        }
        if value.len() > MAX_VALUE_LEN || !value.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return Err(InvalidHeaders(
                "header values are at most 4096 visible ASCII characters",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn only_harmless_headers_pass() {
        assert!(
            check_extra_headers(&headers(&[
                ("HTTP-Referer", "https://orrery.dev"),
                ("X-Title", "orrery evals"),
            ]))
            .is_ok()
        );
        for (name, value) in [
            ("Authorization", "Bearer x"),
            ("authorization", "x"),
            ("X-Api-Key", "x"),
            ("api-key", "x"),
            ("Cookie", "a=b"),
            ("Host", "evil"),
            ("Transfer-Encoding", "chunked"),
            ("Content-Length", "0"),
            ("X-Forwarded-For", "1.2.3.4"),
            ("Bad Name", "x"),
            ("", "x"),
            ("X-Ok", "line\r\nInjected: yes"),
            ("X-Ok", "tab\there"),
        ] {
            assert!(
                check_extra_headers(&headers(&[(name, value)])).is_err(),
                "{name}"
            );
        }
        let many: BTreeMap<String, String> = (0..33)
            .map(|i| (format!("X-{i}"), "v".to_owned()))
            .collect();
        assert!(check_extra_headers(&many).is_err());
        assert!(check_extra_headers(&headers(&[("X-Big", &"v".repeat(4_097))])).is_err());
    }

    #[test]
    fn each_limit_admits_its_exact_size_and_nothing_more() {
        let many = |count: usize| -> BTreeMap<String, String> {
            (0..count)
                .map(|i| (format!("X-{i}"), "v".to_owned()))
                .collect()
        };
        let name_rule = Err(InvalidHeaders("header names are 1 to 128 token characters"));
        let value_rule = Err(InvalidHeaders(
            "header values are at most 4096 visible ASCII characters",
        ));

        assert_eq!(check_extra_headers(&many(32)), Ok(()));
        assert_eq!(
            check_extra_headers(&many(33)),
            Err(InvalidHeaders("at most 32 headers"))
        );

        let name = |len: usize| "n".repeat(len);
        assert_eq!(check_extra_headers(&headers(&[(&name(128), "v")])), Ok(()));
        assert_eq!(
            check_extra_headers(&headers(&[(&name(129), "v")])),
            name_rule
        );

        let value = |len: usize| "v".repeat(len);
        assert_eq!(
            check_extra_headers(&headers(&[("X-Big", &value(4_096))])),
            Ok(())
        );
        assert_eq!(
            check_extra_headers(&headers(&[("X-Big", &value(4_097))])),
            value_rule
        );
    }
}
