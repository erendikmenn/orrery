//! Local HTTP admission, before any route can consume a request body.

use std::net::SocketAddr;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Uri, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse as _, Response};
use orrery_api::observe::{finish_response, request_id};
use orrery_core::error::ErrorCode;
use url::Url;

use crate::config::{AuthMode, Config};

#[derive(Clone)]
struct Admission {
    authorities: Vec<String>,
    origins: Vec<String>,
}

/// A serialized HTTP(S) origin, without credentials or path components.
pub(crate) fn origin(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.origin().ascii_serialization())
}

fn authority(value: &str) -> Option<String> {
    let parsed = value.parse::<axum::http::uri::Authority>().ok()?;
    if parsed.as_str().contains('@')
        || (parsed.port().is_some() && parsed.port_u16().is_none())
        || value.ends_with(':')
    {
        return None;
    }
    // URL parsing normalizes case and the default HTTP port. It is applied
    // equally to configured and received authorities, never to forwarded data.
    let url = Url::parse(&format!("http://{parsed}")).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.path() != "/" {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let first = values
        .next()
        .map(|v| v.to_str().map_err(|_| ()))
        .transpose()?;
    if values.next().is_some() {
        return Err(());
    }
    Ok(first)
}

impl Admission {
    fn new(listener: SocketAddr, public: Option<&Url>, extra: &[String]) -> Self {
        let bases = [
            format!("http://{listener}"),
            format!("http://localhost:{}", listener.port()),
        ];
        let mut origins: Vec<_> = bases.iter().filter_map(|base| origin(base)).collect();
        if let Some(public) = public {
            origins.push(public.origin().ascii_serialization());
        }
        let mut authorities: Vec<_> = origins
            .iter()
            .filter_map(|base| {
                let url = Url::parse(base).ok()?;
                authority(&url[url::Position::BeforeHost..url::Position::AfterPort])
            })
            .collect();
        if let Some(public) = public
            && public.scheme() == "https"
            && public.port().is_none()
            && let Some(explicit_port) = authority(&format!(
                "{}:443",
                &public[url::Position::BeforeHost..url::Position::AfterHost]
            ))
        {
            authorities.push(explicit_port);
        }
        origins.extend(extra.iter().cloned());
        Self {
            authorities,
            origins,
        }
    }

    fn allows(&self, headers: &HeaderMap, uri: &Uri) -> bool {
        let Ok(host) = single_header(headers, "host") else {
            return false;
        };
        let host = match host {
            Some(host) => match authority(host) {
                Some(host) => Some(host),
                None => return false,
            },
            None => None,
        };
        let uri_host = match uri.authority() {
            Some(target) => match authority(target.as_str()) {
                Some(target) => Some(target),
                None => return false,
            },
            None => None,
        };
        if host
            .as_ref()
            .zip(uri_host.as_ref())
            .is_some_and(|(a, b)| a != b)
        {
            return false;
        }
        let Some(host) = host.or(uri_host) else {
            return false;
        };
        if !self.authorities.contains(&host) {
            return false;
        }
        match single_header(headers, header::ORIGIN.as_str()) {
            Ok(None) => true,
            Ok(Some(value)) => origin(value).is_some_and(|value| self.origins.contains(&value)),
            Err(()) => false,
        }
    }
}

async fn admit(State(policy): State<Admission>, request: Request, next: Next) -> Response {
    let has_authority = request.version() == axum::http::Version::HTTP_2
        || request.headers().contains_key(header::HOST);
    if has_authority && policy.allows(request.headers(), request.uri()) {
        return next.run(request).await;
    }
    let mut response = if request.uri().path().starts_with("/api/v1") {
        orrery_api::ApiError::new(
            ErrorCode::Forbidden,
            "request authority or origin is not allowed",
        )
        .into_response()
    } else {
        orrery_api::LangSmithError::new(
            ErrorCode::Forbidden,
            "request authority or origin is not allowed",
        )
        .into_response()
    };
    finish_response(&mut response, request_id(request.headers()));
    response
}

pub(crate) fn protect(router: Router, config: &Config, listener: SocketAddr) -> Router {
    if config.auth != AuthMode::Local {
        return router;
    }
    router.layer(from_fn_with_state(
        Admission::new(
            listener,
            config.public_url.as_ref(),
            &config.http_allowed_origins,
        ),
        admit,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{HeaderValue, StatusCode};
    use axum::routing::any;
    use orrery_api::observe::REQUEST_ID;
    use tower::ServiceExt as _;

    fn policy() -> Admission {
        Admission::new(
            "127.0.0.1:41484".parse().unwrap(),
            None,
            &["http://localhost:4173".into()],
        )
    }

    #[test]
    fn authority_and_origin_are_both_required_to_match_configuration() {
        let policy = policy();
        let uri = "/runs/multipart".parse().unwrap();
        for host in ["127.0.0.1:41484", "localhost:41484", "LOCALHOST:41484"] {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, host.parse().unwrap());
            assert!(policy.allows(&headers, &uri));
            for allowed in ["http://localhost:41484", "http://localhost:4173"] {
                headers.insert(header::ORIGIN, allowed.parse().unwrap());
                assert!(policy.allows(&headers, &uri));
            }
            for denied in [
                "null",
                "https://evil.example",
                "http://localhost:9999",
                "http://localhost:41484/path",
            ] {
                headers.insert(header::ORIGIN, denied.parse().unwrap());
                assert!(!policy.allows(&headers, &uri));
            }
        }
        for host in [
            "evil.example",
            "localhost:41485",
            "localhost:",
            "localhost:bad",
            "user@localhost:41484",
            "localhost:41484/path",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, host.parse().unwrap());
            headers.insert("x-forwarded-host", "localhost:41484".parse().unwrap());
            assert!(!policy.allows(&headers, &uri), "{host}");
        }
    }

    #[test]
    fn duplicates_missing_hosts_and_conflicting_http2_authorities_are_rejected() {
        let policy = policy();
        let mut headers = HeaderMap::new();
        let relative = "/healthz".parse().unwrap();
        assert!(!policy.allows(&headers, &relative));
        let absolute = "http://localhost:41484/healthz".parse().unwrap();
        assert!(policy.allows(&headers, &absolute));
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:41484"));
        assert!(!policy.allows(&headers, &absolute));
        headers.append(header::HOST, HeaderValue::from_static("127.0.0.1:41484"));
        assert!(!policy.allows(&headers, &relative));
        headers.remove(header::HOST);
        headers.append(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:41484"),
        );
        headers.append(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:41484"),
        );
        assert!(!policy.allows(&headers, &absolute));
    }

    #[test]
    fn a_malformed_absolute_form_authority_is_refused_whatever_the_host() {
        let policy = policy();
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:41484"));
        for target in [
            "http://u@evil.example/healthz",
            "http://u:p@127.0.0.1:41484/healthz",
            "http://127.0.0.1:/healthz",
        ] {
            let uri: Uri = target.parse().unwrap();
            assert!(!policy.allows(&headers, &uri), "{target}");
            assert!(!policy.allows(&HeaderMap::new(), &uri), "{target}");
        }
        assert!(policy.allows(&headers, &"http://127.0.0.1:41484/healthz".parse().unwrap()));
    }

    #[test]
    fn ipv6_public_url_and_metrics_ports_are_explicit() {
        let public = Url::parse("https://ui.example/prefix").unwrap();
        let policy = Admission::new("[::1]:41486".parse().unwrap(), Some(&public), &[]);
        for base in ["http://[::1]:41486/metrics", "https://ui.example/metrics"] {
            assert!(policy.allows(&HeaderMap::new(), &base.parse().unwrap()));
        }
        for base in ["http://[::1]:41484/metrics", "https://evil.example/metrics"] {
            assert!(!policy.allows(&HeaderMap::new(), &base.parse().unwrap()));
        }
    }

    #[tokio::test]
    async fn browser_multipart_and_preflight_are_denied_before_the_handler_even_with_a_key() {
        let router = Router::new()
            .route("/runs/multipart", any(|| async { StatusCode::IM_A_TEAPOT }))
            .layer(from_fn_with_state(policy(), admit));
        for method in ["POST", "OPTIONS"] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/runs/multipart")
                        .header(header::HOST, "localhost:41484")
                        .header(header::ORIGIN, "https://evil.example")
                        .header("x-api-key", "test-key")
                        .header(REQUEST_ID, "refused-control")
                        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=x")
                        .body(Body::from("unparsed body"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(response.headers()[REQUEST_ID], "refused-control");
            assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        }
    }
}
