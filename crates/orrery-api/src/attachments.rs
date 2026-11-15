//! Attachment downloads by signed URL (`docs/contracts/langsmith-compat.md`
//! section 7.3), and the hardened download response the orrery API's
//! authenticated attachment download shares.
//!
//! The LangSmith SDKs fetch `attachment_urls` / `s3_urls` with a bare GET
//! and no API key, so `GET /langsmith/attachments/{token}` is authorized
//! by its token alone ([`orrery_blob::signed_url`]): a valid, unexpired
//! token streams the attachment, anything else is 403. The token is the
//! credential, so it is never logged, and the attachment is served as a
//! download (`Content-Disposition: attachment`, `nosniff`, a sandboxing
//! CSP): its content type comes from the uploader and must not turn
//! orrery's origin into a page that runs their HTML.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse as _, Response};
use orrery_blob::signed_url::{AttachmentIntegrity, SIGNED_URL_TTL_SECONDS};
use orrery_blob::{BlobError, BlobStream};
use orrery_core::error::{ErrorCode, HasErrorCode as _};
use orrery_core::ids::{DatasetId, ExampleId, RunId, WorkspaceScope};
use orrery_core::run::Attachment;
use orrery_core::time::Timestamp;
use url::Url;

use crate::error::{ApiError, LangSmithError};
use crate::state::AppState;

/// The route of signed attachment downloads.
pub const ATTACHMENT_ROUTE: &str = "/langsmith/attachments/{token}";

fn unix_seconds(at: Timestamp) -> i64 {
    at.as_micros().div_euclid(1_000_000)
}

/// The absolute, self-authorizing URL of `attachment` of the
/// workspace of `scope`, valid for an hour. `request_base` is the scheme
/// and host the listing request reached (used when `ORRERY_PUBLIC_URL` is
/// not set). `None` in a process without a signing key.
pub fn signed_attachment_url(
    state: &AppState,
    request_base: &Url,
    scope: &WorkspaceScope,
    attachment: &Attachment,
) -> Option<String> {
    let signer = state.url_signer()?;
    let expires_at = unix_seconds(Timestamp::now()) + SIGNED_URL_TTL_SECONDS;
    let token = signer.sign_attachment(scope, attachment, expires_at);
    let base = state.public_url().unwrap_or(request_base);
    let base = base.as_str().trim_end_matches('/');
    Some(format!("{base}/langsmith/attachments/{token}"))
}

/// Legacy tokens lack an integrity claim. Use trusted metadata still
/// referencing their exact blob, never a hash computed from the bytes
/// being checked. Without that metadata the download fails closed.
async fn legacy_attachment(
    state: &AppState,
    scope: &WorkspaceScope,
    key: &str,
) -> Result<Option<Attachment>, ApiError> {
    let parts: Vec<_> = key.split('/').collect();
    match parts.as_slice() {
        ["attachments", _, _, _, _, run, _, _] => {
            let Ok(run) = run.parse::<RunId>() else {
                return Ok(None);
            };
            Ok(state
                .storage()
                .attachment_by_blob_key(scope, run, key)
                .await?)
        }
        ["examples", _, dataset, example, _, "attachments", _] => {
            let (Ok(dataset), Ok(example)) =
                (dataset.parse::<DatasetId>(), example.parse::<ExampleId>())
            else {
                return Ok(None);
            };
            Ok(state
                .meta()
                .examples()
                .attachment_by_blob_key(scope, dataset, example, key)
                .await?)
        }
        _ => Ok(None),
    }
}

/// `GET /langsmith/attachments/{token}`.
pub async fn download(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let forbidden = || {
        LangSmithError::new(ErrorCode::Forbidden, "invalid or expired attachment URL")
            .into_response()
    };
    let Some(signer) = state.url_signer() else {
        return forbidden();
    };
    let now = unix_seconds(Timestamp::now());
    let Ok(authorized) = signer.verify(&token, now) else {
        return forbidden();
    };
    // The token is the authorization (it names its workspace), so its
    // scope comes from the token, not from a `Tenant`.
    #[allow(clippy::disallowed_methods)]
    let scope = authorized.scope();
    let integrity = match authorized.integrity {
        Some(integrity) => integrity,
        None => match legacy_attachment(&state, &scope, &authorized.key).await {
            Ok(Some(attachment)) => AttachmentIntegrity {
                size_bytes: attachment.size_bytes,
                blake3: attachment.blake3,
            },
            Ok(None) => {
                return LangSmithError::new(ErrorCode::NotFound, "attachment not found")
                    .into_response();
            }
            Err(error) => return LangSmithError::new(error.code, error.message).into_response(),
        },
    };
    let blob = match state
        .blob()
        .open_attachment_verified(
            &scope,
            &authorized.key,
            integrity.size_bytes,
            &integrity.blake3,
        )
        .await
    {
        Ok(blob) => blob,
        Err(BlobError::NotFound) => {
            return LangSmithError::new(ErrorCode::NotFound, "attachment not found")
                .into_response();
        }
        Err(err) => {
            tracing::warn!(error = %err, "reading an attachment failed");
            return LangSmithError::new(err.error_code(), "reading the attachment failed")
                .into_response();
        }
    };
    let remaining = (authorized.expires_at - now).max(0);
    download_response(
        blob,
        &authorized.content_type,
        &format!("private, max-age={remaining}"),
    )
}

/// The response streaming an attachment: its stored content type and
/// size, as a download (`Content-Disposition: attachment`) that browsers
/// neither sniff nor run (`nosniff`, a sandboxing CSP), since the content
/// type comes from whoever uploaded it.
pub fn download_response(blob: BlobStream, content_type: &str, cache_control: &str) -> Response {
    let content_type = HeaderValue::from_str(content_type)
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    let mut response = Body::from_stream(blob.stream).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(blob.size));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_str(cache_control).unwrap_or(HeaderValue::from_static("no-store")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    response
}
