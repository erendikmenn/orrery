//! Self-authorizing attachment URLs (`docs/contracts/langsmith-compat.md`
//! section 7.3).
//!
//! The LangSmith SDKs download attachment URLs with a bare HTTP GET,
//! without the API key, so the URL itself must authorize the download.
//! A token binds the workspace, the blob key, the content type and an
//! expiry, signed with HMAC-SHA256 under `ORRERY_URL_SIGNING_KEY`:
//!
//! ```text
//! token   = base64url(payload) "." base64url(HMAC-SHA256(key, payload))
//! payload = {"w": <workspace_id>, "k": <blob key>, "t": <content type>, "e": <expiry, Unix seconds>}
//! ```
//!
//! Verification checks the signature in constant time before it parses
//! anything, then the expiry, then that the key is an attachment of the
//! token's workspace. Tokens are bearer credentials: never log them.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit as _, Mac as _};
use orrery_core::error::{ErrorCode, HasErrorCode};
use orrery_core::ids::{WorkspaceId, WorkspaceScope};
use orrery_core::secret::SecretBytes;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::keys;

/// How long a signed URL stays valid.
pub const SIGNED_URL_TTL_SECONDS: i64 = 3_600;
/// The longest token accepted; longer input is rejected before decoding.
pub const MAX_TOKEN_LEN: usize = 4_096;
/// The length of the signing key in bytes.
pub const SIGNING_KEY_LEN: usize = 32;

type HmacSha256 = Hmac<Sha256>;

/// Why a token was refused. Every reason is answered with 403 and the
/// same message; the reason is for logs and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid or expired attachment URL")]
pub struct InvalidToken {
    /// What was wrong.
    pub reason: TokenRejection,
}

/// What was wrong with a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenRejection {
    /// Not `<base64url>.<base64url>`, too long, or a payload that does not
    /// parse.
    Malformed,
    /// The signature does not match.
    BadSignature,
    /// The token expired.
    Expired,
    /// The key is not an attachment of the token's workspace.
    ForeignKey,
}

impl HasErrorCode for InvalidToken {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Forbidden
    }
}

/// What a valid token authorizes: reading one attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedAttachment {
    /// The workspace the attachment belongs to.
    pub workspace_id: WorkspaceId,
    /// Its blob key.
    pub key: String,
    /// The content type to serve it with.
    pub content_type: String,
    /// When the token expires (Unix seconds).
    pub expires_at: i64,
}

impl SignedAttachment {
    /// The scope to read the attachment in.
    pub const fn scope(&self) -> WorkspaceScope {
        WorkspaceScope::new(self.workspace_id)
    }
}

#[derive(Serialize, Deserialize)]
struct Claims {
    w: WorkspaceId,
    k: String,
    t: String,
    e: i64,
}

/// Signs and verifies attachment URL tokens with one HMAC key.
#[derive(Clone)]
pub struct UrlSigner {
    /// The keyed HMAC state, cloned for every token.
    mac: HmacSha256,
}

impl std::fmt::Debug for UrlSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UrlSigner").finish_non_exhaustive()
    }
}

/// A signing key that is not 32 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the URL signing key must be {SIGNING_KEY_LEN} bytes")]
pub struct InvalidSigningKey;

impl UrlSigner {
    /// A signer with the 32-byte `key` (`ORRERY_URL_SIGNING_KEY`).
    pub fn new(key: &SecretBytes) -> Result<Self, InvalidSigningKey> {
        if key.expose().len() != SIGNING_KEY_LEN {
            return Err(InvalidSigningKey);
        }
        let mac = HmacSha256::new_from_slice(key.expose()).map_err(|_| InvalidSigningKey)?;
        Ok(Self { mac })
    }

    fn mac(&self) -> HmacSha256 {
        self.mac.clone()
    }

    /// A token for reading the attachment `key` of the workspace of
    /// `scope`, served as `content_type`, valid until `expires_at` (Unix
    /// seconds; usually now plus [`SIGNED_URL_TTL_SECONDS`]).
    pub fn sign(
        &self,
        scope: &WorkspaceScope,
        key: &str,
        content_type: &str,
        expires_at: i64,
    ) -> String {
        let claims = Claims {
            w: scope.workspace_id(),
            k: key.to_owned(),
            t: content_type.to_owned(),
            e: expires_at,
        };
        // Serializing a struct of strings and numbers cannot fail.
        let payload = serde_json::to_vec(&claims).unwrap_or_default();
        let mut mac = self.mac();
        mac.update(&payload);
        let tag = mac.finalize().into_bytes();
        let mut token = URL_SAFE_NO_PAD.encode(&payload);
        token.push('.');
        URL_SAFE_NO_PAD.encode_string(tag, &mut token);
        token
    }

    /// Checks `token` at time `now` (Unix seconds) and returns what it
    /// authorizes.
    pub fn verify(&self, token: &str, now: i64) -> Result<SignedAttachment, InvalidToken> {
        let reject = |reason| InvalidToken { reason };
        if token.len() > MAX_TOKEN_LEN {
            return Err(reject(TokenRejection::Malformed));
        }
        let (payload, tag) = token
            .split_once('.')
            .ok_or(reject(TokenRejection::Malformed))?;
        let payload = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| reject(TokenRejection::Malformed))?;
        let tag = URL_SAFE_NO_PAD
            .decode(tag)
            .map_err(|_| reject(TokenRejection::Malformed))?;
        let mut mac = self.mac();
        mac.update(&payload);
        mac.verify_slice(&tag)
            .map_err(|_| reject(TokenRejection::BadSignature))?;
        let claims: Claims =
            serde_json::from_slice(&payload).map_err(|_| reject(TokenRejection::Malformed))?;
        if claims.e <= now {
            return Err(reject(TokenRejection::Expired));
        }
        let scope = WorkspaceScope::new(claims.w);
        if !keys::is_attachment(&claims.k) || !keys::belongs_to(&claims.k, &scope) {
            return Err(reject(TokenRejection::ForeignKey));
        }
        Ok(SignedAttachment {
            workspace_id: claims.w,
            key: claims.k,
            content_type: claims.t,
            expires_at: claims.e,
        })
    }
}

#[cfg(test)]
mod tests {
    use orrery_core::ids::{EventId, ProjectId, RunId, TraceId};
    use orrery_core::run::RunIdentity;
    use orrery_core::time::Timestamp;

    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn signer(byte: u8) -> UrlSigner {
        UrlSigner::new(&SecretBytes::new(vec![byte; 32])).unwrap()
    }

    fn attachment_key(workspace: WorkspaceId) -> String {
        let identity = RunIdentity {
            workspace_id: workspace,
            project_id: ProjectId::new_v7(),
            trace_id: TraceId::new_v7(),
            run_id: RunId::new_v7(),
            start_time: Timestamp::now(),
        };
        keys::attachment_key(&identity, EventId::new_v7(), 0)
    }

    #[test]
    fn signed_tokens_verify_until_they_expire() {
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let key = attachment_key(scope.workspace_id());
        let signer = signer(1);
        let token = signer.sign(&scope, &key, "image/png", NOW + SIGNED_URL_TTL_SECONDS);
        assert!(token.len() < MAX_TOKEN_LEN);
        assert!(
            token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
            "URL-safe: {token}"
        );
        let authorized = signer.verify(&token, NOW).unwrap();
        assert_eq!(authorized.workspace_id, scope.workspace_id());
        assert_eq!(authorized.scope(), scope);
        assert_eq!(authorized.key, key);
        assert_eq!(authorized.content_type, "image/png");
        assert_eq!(authorized.expires_at, NOW + SIGNED_URL_TTL_SECONDS);

        let expired = signer
            .verify(&token, NOW + SIGNED_URL_TTL_SECONDS)
            .unwrap_err();
        assert_eq!(expired.reason, TokenRejection::Expired);
        assert_eq!(expired.error_code(), ErrorCode::Forbidden);
    }

    #[test]
    fn tampered_tokens_and_other_keys_are_refused() {
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let key = attachment_key(scope.workspace_id());
        let token = signer(1).sign(&scope, &key, "text/plain", NOW + 60);

        // Another signing key.
        assert_eq!(
            signer(2).verify(&token, NOW).unwrap_err().reason,
            TokenRejection::BadSignature
        );
        // A payload changed to point at another blob, signature kept.
        let (_, tag) = token.split_once('.').unwrap();
        let other = WorkspaceScope::new(WorkspaceId::new_v7());
        let forged = signer(9).sign(&other, &attachment_key(other.workspace_id()), "x", NOW + 60);
        let (forged_payload, _) = forged.split_once('.').unwrap();
        assert_eq!(
            signer(1)
                .verify(&format!("{forged_payload}.{tag}"), NOW)
                .unwrap_err()
                .reason,
            TokenRejection::BadSignature
        );
        // Flipping any character of the token breaks it.
        for i in 0..token.len() {
            let mut bytes = token.clone().into_bytes();
            bytes[i] = if bytes[i] == b'A' { b'B' } else { b'A' };
            let tampered = String::from_utf8(bytes).unwrap();
            if tampered != token {
                assert!(signer(1).verify(&tampered, NOW).is_err(), "{i}");
            }
        }
        for malformed in [
            String::new(),
            "abc".to_owned(),
            "a.b.c".to_owned(),
            "!!!.???".to_owned(),
            "a".repeat(MAX_TOKEN_LEN + 1),
        ] {
            assert!(signer(1).verify(&malformed, NOW).is_err(), "{malformed}");
        }
    }

    #[test]
    fn a_token_over_the_limit_is_malformed_before_its_expiry_is_read() {
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let key = attachment_key(scope.workspace_id());
        let signer = signer(1);
        let long = "x".repeat(MAX_TOKEN_LEN);
        let expires_at = NOW + SIGNED_URL_TTL_SECONDS;
        let token = signer.sign(&scope, &key, &long, expires_at);
        assert!(token.len() > MAX_TOKEN_LEN);
        // Validly signed, and refused for its length alone: at a time it has
        // not expired, and at one it has.
        for now in [NOW, expires_at] {
            assert_eq!(
                signer.verify(&token, now).unwrap_err().reason,
                TokenRejection::Malformed
            );
        }
    }

    #[test]
    fn a_token_may_fill_the_length_limit_but_not_pass_it() {
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let key = attachment_key(scope.workspace_id());
        let signer = signer(1);
        // The content type is the one part of the length a test chooses.
        let token = (0..MAX_TOKEN_LEN)
            .map(|n| signer.sign(&scope, &key, &"x".repeat(n), NOW + 60))
            .find(|token| token.len() == MAX_TOKEN_LEN)
            .unwrap();
        assert_eq!(signer.verify(&token, NOW).unwrap().key, key);
        // One more character is too long before anything is decoded: the
        // signature would otherwise be what refuses it.
        let longer = format!("{token}A");
        assert_eq!(
            signer.verify(&longer, NOW).unwrap_err().reason,
            TokenRejection::Malformed
        );
    }

    #[test]
    fn only_attachments_of_the_signed_workspace_are_authorized() {
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let signer = signer(1);
        // A correctly signed token for a key of another workspace, or for a
        // key that is not an attachment, is still refused.
        let other_key = attachment_key(WorkspaceId::new_v7());
        let token = signer.sign(&scope, &other_key, "x", NOW + 60);
        assert_eq!(
            signer.verify(&token, NOW).unwrap_err().reason,
            TokenRejection::ForeignKey
        );
        let payload_key = format!(
            "payloads/{}/2026/10/27/r/e/inputs.json.zst",
            scope.workspace_id()
        );
        let token = signer.sign(&scope, &payload_key, "x", NOW + 60);
        assert_eq!(
            signer.verify(&token, NOW).unwrap_err().reason,
            TokenRejection::ForeignKey
        );
        // A signed payload that is not the claims shape.
        let mut mac = signer.mac();
        mac.update(b"{}");
        let tag = mac.finalize().into_bytes();
        let token = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(b"{}"),
            URL_SAFE_NO_PAD.encode(tag)
        );
        assert_eq!(
            signer.verify(&token, NOW).unwrap_err().reason,
            TokenRejection::Malformed
        );
    }

    #[test]
    fn keys_must_be_32_bytes_and_never_print() {
        assert!(UrlSigner::new(&SecretBytes::new(vec![1; 31])).is_err());
        assert_eq!(format!("{:?}", signer(7)), "UrlSigner { .. }");
    }
}
