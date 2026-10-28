//! Authentication (`docs/architecture.md` section 7).
//!
//! A request becomes a [`Tenant`]: the workspace it acts in, as a
//! [`WorkspaceScope`], and who is acting ([`Principal`]). Handlers take a
//! `Tenant` argument, which axum extracts before the handler runs, and
//! pass its scope to the trace and metadata stores; a handler without one
//! has no scope to pass, so it cannot read or write tenant data. Minting a
//! scope directly is a lint error in this crate (`clippy.toml`), allowed
//! only where authentication itself produces it.
//!
//! - **API keys** (`orr_...`): looked up by prefix (cached for
//!   [`AuthConfig::key_cache_ttl`]) and checked in constant time; revoked
//!   and expired keys are refused. A workspace header that names another
//!   workspace than the key's is refused with 403.
//! - **Local mode** (`ORRERY_AUTH=local`, loopback listeners only): a
//!   request without a key acts in the default workspace, or in the
//!   workspace of the default organization that its workspace header
//!   names. Keys are still checked when present.
//!
//! The rules per surface (which headers carry credentials, how rejections
//! look) are in [`surface`].

mod cache;
pub mod surface;

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use orrery_core::api_key::ApiKey;
use orrery_core::error::{ErrorCode, HasErrorCode};
use orrery_core::ids::{ApiKeyId, OrganizationId, WorkspaceId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_meta::{KeyRejection, MetaError, MetaStore};

use crate::auth::cache::KeyCache;
pub use crate::auth::surface::{AuthSurface, LangSmithApi, LangSmithOtlpApi, OrreryApi, OtlpApi};

/// How requests without a key are treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMode {
    /// Every request needs an API key.
    ApiKey,
    /// Requests without a key act in the default workspace (loopback
    /// listeners only; the server refuses other listeners).
    Local {
        /// The default organization.
        organization_id: OrganizationId,
        /// Its default workspace.
        workspace_id: WorkspaceId,
    },
}

/// Tuning of authentication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthConfig {
    /// How long a key's stored record is reused before it is read again;
    /// also how long a key revoked by another process keeps working here.
    pub key_cache_ttl: Duration,
    /// How often a key's `last_used_at` is written, at most.
    pub touch_interval: Duration,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            key_cache_ttl: Duration::from_secs(10),
            touch_interval: Duration::from_secs(60),
        }
    }
}

/// Why a request was not authenticated. Messages never contain the
/// presented credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// No credential, and local mode is off.
    #[error("an API key is required (x-api-key)")]
    MissingCredential,
    /// A credential header that cannot be read (repeated, not ASCII, two
    /// different keys).
    #[error("malformed credentials")]
    MalformedCredential,
    /// An authorization scheme this surface does not support.
    #[error("unsupported authentication; send an orrery API key in x-api-key")]
    UnsupportedScheme,
    /// Not a key, an unknown key or a wrong secret.
    #[error("invalid API key")]
    InvalidKey,
    /// The key was revoked.
    #[error("the API key was revoked")]
    RevokedKey,
    /// The key expired.
    #[error("the API key expired")]
    ExpiredKey,
    /// The workspace header is not a workspace id.
    #[error("the workspace header is not a workspace id")]
    InvalidWorkspaceHeader,
    /// The workspace header names a workspace the caller cannot act in.
    #[error("the credentials do not allow this workspace")]
    ForbiddenWorkspace,
    /// The metadata store could not be reached; retry later.
    #[error("authentication is unavailable; retry later")]
    Unavailable,
    /// An unexpected failure.
    #[error("authentication failed")]
    Internal,
}

impl HasErrorCode for AuthError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::MissingCredential
            | Self::MalformedCredential
            | Self::UnsupportedScheme
            | Self::InvalidKey
            | Self::RevokedKey
            | Self::ExpiredKey => ErrorCode::Unauthorized,
            Self::InvalidWorkspaceHeader => ErrorCode::InvalidRequest,
            Self::ForbiddenWorkspace => ErrorCode::Forbidden,
            Self::Unavailable => ErrorCode::Unavailable,
            Self::Internal => ErrorCode::Internal,
        }
    }
}

impl From<MetaError> for AuthError {
    fn from(err: MetaError) -> Self {
        if err.error_code() == ErrorCode::Unavailable {
            Self::Unavailable
        } else {
            tracing::error!(error = %err, "authentication lookup failed");
            Self::Internal
        }
    }
}

impl From<KeyRejection> for AuthError {
    fn from(rejection: KeyRejection) -> Self {
        match rejection {
            KeyRejection::Invalid => Self::InvalidKey,
            KeyRejection::Revoked => Self::RevokedKey,
            KeyRejection::Expired => Self::ExpiredKey,
        }
    }
}

/// Who is acting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Principal {
    /// An API key of the workspace.
    ApiKey {
        /// The key's id.
        key_id: ApiKeyId,
    },
    /// The local user (local mode, no key): may act in every workspace of
    /// the default organization.
    Local {
        /// The default organization.
        organization_id: OrganizationId,
    },
}

/// An authenticated request: the workspace it acts in and who acts.
///
/// Extract it in a handler (`tenant: Tenant` for orrery's API,
/// `tenant: Tenant<LangSmithApi>` for the LangSmith-compatible API); a
/// request that cannot be authenticated is answered by the surface's
/// rejection before the handler runs.
pub struct Tenant<S: AuthSurface = OrreryApi> {
    scope: WorkspaceScope,
    principal: Principal,
    surface: PhantomData<fn() -> S>,
}

impl<S: AuthSurface> Tenant<S> {
    /// The workspace scope every read and write of the request must use.
    pub const fn scope(&self) -> &WorkspaceScope {
        &self.scope
    }

    /// The workspace.
    pub const fn workspace_id(&self) -> WorkspaceId {
        self.scope.workspace_id()
    }

    /// Who is acting.
    pub const fn principal(&self) -> Principal {
        self.principal
    }
}

impl<S: AuthSurface> Clone for Tenant<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: AuthSurface> Copy for Tenant<S> {}

impl<S: AuthSurface> std::fmt::Debug for Tenant<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tenant")
            .field("workspace_id", &self.scope.workspace_id())
            .field("principal", &self.principal)
            .finish()
    }
}

/// The rejection of a request that could not be authenticated, rendered
/// in the surface's error shape.
pub struct AuthRejection<S: AuthSurface> {
    /// Why.
    pub error: AuthError,
    surface: PhantomData<fn() -> S>,
}

impl<S: AuthSurface> std::fmt::Debug for AuthRejection<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthRejection")
            .field("error", &self.error)
            .finish()
    }
}

impl<S: AuthSurface> IntoResponse for AuthRejection<S> {
    fn into_response(self) -> Response {
        S::reject(&self.error)
    }
}

/// Authenticates requests against the metadata store.
pub struct Authenticator {
    meta: MetaStore,
    mode: AuthMode,
    keys: KeyCache,
}

impl std::fmt::Debug for Authenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authenticator")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl Authenticator {
    /// An authenticator in `mode` over `meta`.
    pub fn new(meta: MetaStore, mode: AuthMode, config: AuthConfig) -> Self {
        Self {
            meta,
            mode,
            keys: KeyCache::new(config.key_cache_ttl, config.touch_interval),
        }
    }

    /// The mode.
    pub const fn mode(&self) -> AuthMode {
        self.mode
    }

    /// Authenticates a request with `credential` (if it presented one)
    /// and the value of the surface's workspace header (if any).
    pub async fn authenticate<S: AuthSurface>(
        &self,
        credential: Option<&str>,
        workspace_header: Option<&str>,
    ) -> Result<Tenant<S>, AuthError> {
        let requested = workspace_header
            .map(|text| {
                text.trim()
                    .parse::<WorkspaceId>()
                    .map_err(|_| AuthError::InvalidWorkspaceHeader)
            })
            .transpose()?;
        let (workspace_id, principal) = match credential {
            Some(key) => self.authenticate_key(key, requested).await?,
            None => self.authenticate_local(requested).await?,
        };
        Ok(Tenant {
            scope: scope_of(workspace_id),
            principal,
            surface: PhantomData,
        })
    }

    async fn authenticate_key(
        &self,
        text: &str,
        requested: Option<WorkspaceId>,
    ) -> Result<(WorkspaceId, Principal), AuthError> {
        let key = ApiKey::parse_str(text).map_err(|_| AuthError::InvalidKey)?;
        let now = Instant::now();
        let record = if let Some(record) = self.keys.get(key.prefix(), now) {
            record
        } else {
            let record = self
                .meta
                .api_keys()
                .lookup(key.prefix())
                .await?
                .ok_or(AuthError::InvalidKey)?;
            self.keys.insert(key.prefix(), record.clone(), now);
            record
        };
        record.check(&key, Timestamp::now()).map_err(|rejection| {
            tracing::debug!(prefix = key.prefix(), ?rejection, "API key refused");
            AuthError::from(rejection)
        })?;
        if requested.is_some_and(|workspace| workspace != record.workspace_id) {
            return Err(AuthError::ForbiddenWorkspace);
        }
        if self.keys.should_touch(key.prefix(), now) {
            self.touch(record.id);
        }
        Ok((record.workspace_id, Principal::ApiKey { key_id: record.id }))
    }

    async fn authenticate_local(
        &self,
        requested: Option<WorkspaceId>,
    ) -> Result<(WorkspaceId, Principal), AuthError> {
        let AuthMode::Local {
            organization_id,
            workspace_id,
        } = self.mode
        else {
            return Err(AuthError::MissingCredential);
        };
        let principal = Principal::Local { organization_id };
        match requested {
            None => Ok((workspace_id, principal)),
            Some(requested) if requested == workspace_id => Ok((workspace_id, principal)),
            Some(requested) => {
                let workspace = self
                    .meta
                    .workspaces()
                    .get_in_organization(organization_id, requested)
                    .await?
                    .ok_or(AuthError::ForbiddenWorkspace)?;
                Ok((workspace.id, principal))
            }
        }
    }

    /// The tenant's principal acting in `workspace_id` instead, or `None`
    /// when it may not act there: an API key acts only in its own
    /// workspace, the local user in every workspace of the default
    /// organization. For endpoints that name a workspace in their path.
    pub async fn switch_workspace<S: AuthSurface>(
        &self,
        tenant: &Tenant<S>,
        workspace_id: WorkspaceId,
    ) -> Result<Option<Tenant<S>>, AuthError> {
        if tenant.workspace_id() == workspace_id {
            return Ok(Some(*tenant));
        }
        let Principal::Local { organization_id } = tenant.principal else {
            return Ok(None);
        };
        let workspace = self
            .meta
            .workspaces()
            .get_in_organization(organization_id, workspace_id)
            .await?;
        Ok(workspace.map(|workspace| Tenant {
            scope: scope_of(workspace.id),
            principal: tenant.principal,
            surface: PhantomData,
        }))
    }

    /// Writes the key's last use in the background, so a slow write never
    /// delays the request.
    fn touch(&self, key_id: ApiKeyId) {
        let meta = self.meta.clone();
        tokio::spawn(async move {
            if let Err(err) = meta.api_keys().touch(key_id, Timestamp::now()).await {
                tracing::debug!(error = %err, "recording an API key's last use failed");
            }
        });
    }

    /// Forgets the cached record of the key with `prefix`, so a key
    /// revoked in this process is refused at once.
    pub fn forget_key(&self, prefix: &str) {
        self.keys.forget(prefix);
    }
}

/// The scope of an authenticated workspace: the one place in this crate
/// that mints scopes.
#[allow(clippy::disallowed_methods)]
const fn scope_of(workspace_id: WorkspaceId) -> WorkspaceScope {
    WorkspaceScope::new(workspace_id)
}

impl<S, A> FromRequestParts<S> for Tenant<A>
where
    S: Send + Sync,
    A: AuthSurface,
    Arc<Authenticator>: FromRef<S>,
{
    type Rejection = AuthRejection<A>;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let reject = |error| AuthRejection {
            error,
            surface: PhantomData,
        };
        let authenticator = Arc::<Authenticator>::from_ref(state);
        let credential = A::credential(&parts.headers).map_err(reject)?;
        let workspace = match parts.headers.get(A::WORKSPACE_HEADER) {
            None => None,
            Some(value) => Some(
                value
                    .to_str()
                    .map_err(|_| reject(AuthError::InvalidWorkspaceHeader))?,
            ),
        };
        authenticator
            .authenticate(
                credential.as_ref().map(surface::PresentedKey::expose),
                workspace,
            )
            .await
            .map_err(reject)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_the_contract_statuses() {
        for (error, status) in [
            (AuthError::MissingCredential, 401),
            (AuthError::InvalidKey, 401),
            (AuthError::RevokedKey, 401),
            (AuthError::ExpiredKey, 401),
            (AuthError::UnsupportedScheme, 401),
            (AuthError::MalformedCredential, 401),
            (AuthError::InvalidWorkspaceHeader, 400),
            (AuthError::ForbiddenWorkspace, 403),
            (AuthError::Unavailable, 503),
            (AuthError::Internal, 500),
        ] {
            assert_eq!(error.error_code().http_status(), status, "{error:?}");
        }
        assert_eq!(
            AuthError::from(MetaError::InvalidCursor),
            AuthError::Internal
        );
        assert_eq!(
            AuthError::from(KeyRejection::Expired),
            AuthError::ExpiredKey
        );
    }

    #[test]
    fn langsmith_answers_a_bad_tenant_header_with_403() {
        let response = LangSmithApi::reject(&AuthError::InvalidWorkspaceHeader);
        assert_eq!(response.status(), 403);
        let response = OrreryApi::reject(&AuthError::InvalidWorkspaceHeader);
        assert_eq!(response.status(), 400);
        assert_eq!(Duration::from_secs(10), AuthConfig::default().key_cache_ttl);
    }
}
