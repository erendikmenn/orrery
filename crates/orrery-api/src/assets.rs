//! The built UI (`ui/dist`), served from the fallback of processes that
//! serve the API. Its rules are `docs/ui.md` section 5.
//!
//! Release builds embed the files, and debug builds read them from disk. The
//! folder may be missing, because a checkout that has not built the UI must
//! still compile; such a process answers 404 where a page would be.

use std::borrow::Cow;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use rust_embed::Embed;

/// The policy of every HTML page: nothing comes from another origin, and no
/// script or style runs inline. A key held by the page depends on this.
const CONTENT_SECURITY_POLICY: HeaderValue = HeaderValue::from_static(
    "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
     font-src 'self'; connect-src 'self'; worker-src 'self'; base-uri 'none'; \
     form-action 'none'; frame-ancestors 'none'",
);

/// Files under `/assets` have a content hash in their name.
const IMMUTABLE: HeaderValue = HeaderValue::from_static("public, max-age=31536000, immutable");
const REVALIDATE: HeaderValue = HeaderValue::from_static("no-cache");

/// The page every client route of the UI starts from.
const INDEX: &str = "index.html";

/// Path prefixes that are never a client route. An unknown path below them
/// stays a 404, in its surface's error shape where it has one.
const NOT_CLIENT_ROUTES: [&str; 7] = [
    "/api",
    "/langsmith",
    "/v1",
    "/assets",
    "/healthz",
    "/readyz",
    "/metrics",
];

/// Where the built files come from: the binary, or a test's own.
pub trait AssetSource: Send + Sync {
    /// The bytes of a file, by its path below `ui/dist`.
    fn file(&self, path: &str) -> Option<Cow<'static, [u8]>>;
}

#[derive(Embed)]
#[folder = "../../ui/dist"]
#[allow_missing = true]
struct Embedded;

impl AssetSource for Embedded {
    fn file(&self, path: &str) -> Option<Cow<'static, [u8]>> {
        <Self as Embed>::get(path).map(|file| file.data)
    }
}

/// The UI this binary was built with.
pub fn embedded() -> Arc<dyn AssetSource> {
    Arc::new(Embedded)
}

fn extension(path: &str) -> &str {
    path.rsplit_once('.').map_or("", |(_, extension)| extension)
}

fn content_type(path: &str) -> HeaderValue {
    HeaderValue::from_static(match extension(path) {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    })
}

fn is_client_route(path: &str) -> bool {
    !NOT_CLIENT_ROUTES.iter().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

fn accepts_html(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.contains("text/html"))
}

fn file_response(method: &Method, path: &str, bytes: Cow<'static, [u8]>) -> Response {
    let length = HeaderValue::from(bytes.len());
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    let cached = path.starts_with("assets/");
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type(path));
    headers.insert(header::CONTENT_LENGTH, length);
    headers.insert(
        header::CACHE_CONTROL,
        if cached { IMMUTABLE } else { REVALIDATE },
    );
    if extension(path) == "html" {
        headers.insert(
            HeaderName::from_static("content-security-policy"),
            CONTENT_SECURITY_POLICY,
        );
    }
    response
}

/// The answer to a request no route matched: a built file, else the page of
/// a client route, else 404.
pub fn serve(source: &dyn AssetSource, request: &Request) -> Response {
    let method = request.method();
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = request.uri().path();
    let name = path.trim_start_matches('/');
    let escapes = name.split('/').any(|segment| segment == "..");
    if !name.is_empty()
        && !escapes
        && let Some(bytes) = source.file(name)
    {
        return file_response(method, name, bytes);
    }
    if is_client_route(path)
        && accepts_html(request.headers())
        && let Some(bytes) = source.file(INDEX)
    {
        return file_response(method, INDEX, bytes);
    }
    StatusCode::NOT_FOUND.into_response()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use axum::http::Request as HttpRequest;
    use http_body_util::BodyExt as _;

    use super::*;

    struct Files(HashMap<&'static str, &'static str>);

    impl AssetSource for Files {
        fn file(&self, path: &str) -> Option<Cow<'static, [u8]>> {
            self.0.get(path).map(|text| Cow::Borrowed(text.as_bytes()))
        }
    }

    fn built() -> Files {
        Files(HashMap::from([
            ("index.html", "<!doctype html>the page"),
            ("theme-init.js", "// theme"),
            ("assets/index-abc123.js", "// app"),
            ("assets/index-abc123.css", "/* style */"),
        ]))
    }

    fn request(method: Method, path: &str, accept: &str) -> Request {
        HttpRequest::builder()
            .method(method)
            .uri(path)
            .header(header::ACCEPT, accept)
            .body(Body::empty())
            .unwrap()
    }

    fn get_page(path: &str) -> Response {
        serve(&built(), &request(Method::GET, path, "text/html,*/*;q=0.8"))
    }

    fn get_file(path: &str) -> Response {
        serve(&built(), &request(Method::GET, path, "*/*"))
    }

    async fn text(response: Response) -> String {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_built_file_is_served_with_its_type() {
        let response = get_file("/assets/index-abc123.js");

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/javascript; charset=utf-8"
        );
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "6");
        assert_eq!(text(response).await, "// app");
    }

    #[test]
    fn hashed_files_are_cached_for_good_and_others_revalidate() {
        assert_eq!(
            get_file("/assets/index-abc123.css").headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            get_file("/theme-init.js").headers()[header::CACHE_CONTROL],
            "no-cache"
        );
        assert_eq!(get_page("/").headers()[header::CACHE_CONTROL], "no-cache");
    }

    #[tokio::test]
    async fn the_root_and_a_deep_link_get_the_page() {
        for path in ["/", "/w/1/p/2/traces", "/sign-in"] {
            let response = get_page(path);

            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/html; charset=utf-8"
            );
            assert_eq!(text(response).await, "<!doctype html>the page");
        }
    }

    #[test]
    fn a_query_string_does_not_change_the_answer() {
        assert_eq!(get_page("/w/1?range=7d").status(), StatusCode::OK);
    }

    #[test]
    fn every_page_has_the_content_security_policy_and_other_files_do_not() {
        for response in [get_page("/"), get_page("/w/1"), get_file("/index.html")] {
            // The whole string: the safety of a key held by the page rests on all of it.
            assert_eq!(
                response.headers()["content-security-policy"],
                "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
                 font-src 'self'; connect-src 'self'; worker-src 'self'; base-uri 'none'; \
                 form-action 'none'; frame-ancestors 'none'"
            );
        }
        assert!(
            !get_file("/theme-init.js")
                .headers()
                .contains_key("content-security-policy")
        );
    }

    #[tokio::test]
    async fn head_has_the_headers_and_no_body() {
        let response = serve(&built(), &request(Method::HEAD, "/w/1", "text/html"));

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            "23",
            "the length of the page",
        );
        assert_eq!(text(response).await, "");
    }

    #[test]
    fn a_request_that_does_not_accept_html_gets_no_page() {
        assert_eq!(get_file("/w/1").status(), StatusCode::NOT_FOUND);
        assert_eq!(get_file("/").status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn other_methods_get_no_page() {
        let response = serve(&built(), &request(Method::POST, "/w/1", "text/html"));

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn surfaces_never_fall_back_to_the_page() {
        for path in [
            "/api",
            "/api/v2/runs",
            "/langsmith/nope",
            "/v1/metrics",
            "/assets/missing-old-hash.js",
            "/healthz/nope",
            "/readyz/nope",
            "/metrics",
        ] {
            assert_eq!(get_page(path).status(), StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[test]
    fn a_client_route_may_begin_like_a_surface() {
        assert_eq!(get_page("/apiary").status(), StatusCode::OK);
        assert_eq!(get_page("/v1beta").status(), StatusCode::OK);
    }

    #[test]
    fn a_path_cannot_climb_out_of_the_folder() {
        let source = Files(HashMap::from([
            ("../secret", "no"),
            ("index.html", "<!doctype html>"),
        ]));

        let response = serve(&source, &request(Method::GET, "/../secret", "*/*"));

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn without_a_built_ui_everything_is_404() {
        let source = Files(HashMap::new());

        let response = serve(&source, &request(Method::GET, "/", "text/html"));

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn the_files_vite_builds_have_their_types() {
        for (path, expected) in [
            ("assets/a.js", "text/javascript; charset=utf-8"),
            ("assets/a.css", "text/css; charset=utf-8"),
            ("assets/a.svg", "image/svg+xml"),
        ] {
            assert_eq!(content_type(path), expected, "{path}");
        }
    }

    #[test]
    fn an_unknown_extension_is_only_bytes() {
        assert_eq!(content_type("a.exe"), "application/octet-stream");
        assert_eq!(content_type("no-extension"), "application/octet-stream");
    }
}
