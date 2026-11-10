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
//! - **Job keys** (`orrj_...`,
//!   `docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`): checked
//!   against their job's row on every use (no cache), acting in the job's
//!   workspace. [`Tenant`] refuses them (403): only handlers that take an
//!   [`Actor`] accept them, and those check the job's grants before they
//!   read or write anything.
//! - **Worker tokens** (`orrw_...`): accepted only by the [`Worker`]
//!   extractor of the worker API, and refused (401) everywhere else; an
//!   API key or a job key is refused there. Local mode may add an
//!   ephemeral token for its supervised worker
//!   ([`Authenticator::with_local_worker_token`]).
//!
//! Destructive operations need an admin principal ([`Tenant::require_admin`],
//! ADR 0034): an `admin` API key or the local user. Job keys never pass.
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
use orrery_core::ids::{
    ApiKeyId, JobId, OrganizationId, WorkerTokenId, WorkspaceId, WorkspaceScope,
};
use orrery_core::job::JobKey;
use orrery_core::time::Timestamp;
use orrery_core::worker_token::WorkerToken;
use orrery_meta::{
    ApiKeyRole, KeyRejection, MetaError, MetaStore, StoredApiKey, StoredWorkerToken,
};
use orrery_queue::{JobAccess, JobQueue, QueueConfig, QueueError};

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
    /// A job key on an endpoint that jobs do not use.
    #[error("a job key cannot use this endpoint")]
    JobKeyNotAllowed,
    /// A worker token outside the worker API.
    #[error("worker tokens are accepted only by the worker API")]
    WorkerTokenNotAllowed,
    /// The worker API without a valid worker token.
    #[error("the worker API needs a worker token (Authorization: Bearer orrw_...)")]
    InvalidWorkerToken,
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
            | Self::ExpiredKey
            | Self::WorkerTokenNotAllowed
            | Self::InvalidWorkerToken => ErrorCode::Unauthorized,
            Self::InvalidWorkspaceHeader => ErrorCode::InvalidRequest,
            Self::ForbiddenWorkspace | Self::JobKeyNotAllowed => ErrorCode::Forbidden,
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

impl From<QueueError> for AuthError {
    fn from(err: QueueError) -> Self {
        if err.error_code() == ErrorCode::Unavailable {
            Self::Unavailable
        } else {
            tracing::error!(error = %err, "a job key lookup failed");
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
        /// What it may do.
        role: ApiKeyRole,
    },
    /// The local user (local mode, no key): may act in every workspace of
    /// the default organization.
    Local {
        /// The default organization.
        organization_id: OrganizationId,
    },
    /// A leased job's key: acts in the job's workspace, within its grants.
    Job {
        /// The job.
        job_id: JobId,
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

    /// Whether the principal may run destructive operations: an `admin`
    /// API key or the local user (ADR 0034).
    pub const fn is_admin(&self) -> bool {
        matches!(
            self.principal,
            Principal::ApiKey {
                role: ApiKeyRole::Admin,
                ..
            } | Principal::Local { .. }
        )
    }

    /// Refuses (403) a principal that is not an admin
    /// ([`Tenant::is_admin`]).
    pub fn require_admin(&self) -> Result<(), crate::error::ApiError> {
        if self.is_admin() {
            Ok(())
        } else {
            Err(crate::error::ApiError::new(
                ErrorCode::Forbidden,
                "this operation needs an admin API key",
            ))
        }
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
    keys: KeyCache<StoredApiKey>,
    workers: KeyCache<StoredWorkerToken>,
    /// Checks job keys against their jobs.
    queue: JobQueue,
    /// The hash of local mode's ephemeral worker token, if it has one.
    local_worker: Option<(String, [u8; 32])>,
}

/// Who calls the worker API: the worker token's id, or `local:<prefix>` for local
/// mode's ephemeral token. Leases record it, so another fleet's worker
/// never matches them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerIdentity {
    token: String,
}

impl WorkerIdentity {
    /// The token's reference (its id, or `local:<prefix>`).
    pub fn token(&self) -> &str {
        &self.token
    }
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
            queue: JobQueue::new(meta.pool().clone(), QueueConfig::default()),
            meta,
            mode,
            keys: KeyCache::new(config.key_cache_ttl, config.touch_interval),
            workers: KeyCache::new(config.key_cache_ttl, config.touch_interval),
            local_worker: None,
        }
    }

    /// The same authenticator also accepting `token`, which exists only in
    /// this process's memory, on the worker API: local mode's supervised
    /// worker's credential (`docs/adr/0015-local-mode-supervises-the-python-worker.md`).
    #[must_use]
    pub fn with_local_worker_token(mut self, token: &WorkerToken) -> Self {
        self.local_worker = Some((format!("local:{}", token.prefix()), token.secret_sha256()));
        self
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
            Some(key) if JobKey::is_tagged(key) => return Err(AuthError::JobKeyNotAllowed),
            Some(key) if WorkerToken::is_tagged(key) => {
                return Err(AuthError::WorkerTokenNotAllowed);
            }
            Some(key) => self.authenticate_key(key, requested).await?,
            None => self.authenticate_local(requested).await?,
        };
        Ok(Tenant {
            scope: scope_of(workspace_id),
            principal,
            surface: PhantomData,
        })
    }

    /// Authenticates a request that a leased job's key may also make:
    /// like [`Authenticator::authenticate`], and a job key acts in its
    /// job's workspace (a workspace header must name it) with the job's
    /// access, which the handler checks.
    pub async fn authenticate_actor<S: AuthSurface>(
        &self,
        credential: Option<&str>,
        workspace_header: Option<&str>,
    ) -> Result<Actor<S>, AuthError> {
        let Some(text) = credential.filter(|text| JobKey::is_tagged(text)) else {
            let tenant = self.authenticate(credential, workspace_header).await?;
            return Ok(Actor { tenant, job: None });
        };
        let requested = workspace_header
            .map(|text| {
                text.trim()
                    .parse::<WorkspaceId>()
                    .map_err(|_| AuthError::InvalidWorkspaceHeader)
            })
            .transpose()?;
        let key = JobKey::parse_str(text).map_err(|_| AuthError::InvalidKey)?;
        let access = self
            .queue
            .job_access(
                &key,
                self.local_worker
                    .as_ref()
                    .map(|(issuer, _)| issuer.as_str()),
            )
            .await?
            .ok_or(AuthError::InvalidKey)?;
        if requested.is_some_and(|workspace| workspace != access.workspace_id) {
            return Err(AuthError::ForbiddenWorkspace);
        }
        Ok(Actor {
            tenant: Tenant {
                scope: scope_of(access.workspace_id),
                principal: Principal::Job {
                    job_id: access.job_id,
                },
                surface: PhantomData,
            },
            job: Some(Arc::new(access)),
        })
    }

    /// Authenticates a worker API request: its credential must be a
    /// worker token (stored, or local mode's ephemeral one).
    pub async fn authenticate_worker(
        &self,
        credential: Option<&str>,
    ) -> Result<WorkerIdentity, AuthError> {
        let text = credential.ok_or(AuthError::InvalidWorkerToken)?;
        let token = WorkerToken::parse_str(text).map_err(|_| AuthError::InvalidWorkerToken)?;
        if let Some((issuer, hash)) = &self.local_worker
            && token.verify(hash)
        {
            return Ok(WorkerIdentity {
                token: issuer.clone(),
            });
        }
        let now = Instant::now();
        let record = if let Some(record) = self.workers.get(token.prefix(), now) {
            record
        } else {
            let record = self
                .meta
                .worker_tokens()
                .lookup(token.prefix())
                .await?
                .ok_or(AuthError::InvalidWorkerToken)?;
            self.workers.insert(token.prefix(), record.clone(), now);
            record
        };
        if !record.check(&token, Timestamp::now()) {
            tracing::debug!(prefix = token.prefix(), "worker token refused");
            return Err(AuthError::InvalidWorkerToken);
        }
        if self.workers.should_touch(token.prefix(), now) {
            self.touch_worker(record.id);
        }
        Ok(WorkerIdentity {
            token: record.id.to_string(),
        })
    }

    /// Writes a worker token's last use in the background.
    fn touch_worker(&self, id: WorkerTokenId) {
        let meta = self.meta.clone();
        tokio::spawn(async move {
            if let Err(err) = meta.worker_tokens().touch(id, Timestamp::now()).await {
                tracing::debug!(error = %err, "recording a worker token's last use failed");
            }
        });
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
        Ok((
            record.workspace_id,
            Principal::ApiKey {
                key_id: record.id,
                role: record.role,
            },
        ))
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

    /// Forgets the cached record of the worker token with `prefix`.
    pub fn forget_worker_token(&self, prefix: &str) {
        self.workers.forget(prefix);
    }

    /// Forgets every cached key and token record (notifications may have
    /// been missed).
    pub fn forget_all(&self) {
        self.keys.clear();
        self.workers.clear();
    }
}

/// The scope of an authenticated workspace: the one place in this crate
/// that mints scopes.
#[allow(clippy::disallowed_methods)]
const fn scope_of(workspace_id: WorkspaceId) -> WorkspaceScope {
    WorkspaceScope::new(workspace_id)
}

/// An authenticated request that a leased job's key may also make: the
/// [`Tenant`], and the job's access when a job key made it. A handler that
/// takes an `Actor` must check [`Actor::job`]'s grants before it reads or
/// writes anything (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`).
pub struct Actor<S: AuthSurface = OrreryApi> {
    tenant: Tenant<S>,
    job: Option<Arc<JobAccess>>,
}

impl<S: AuthSurface> Actor<S> {
    /// The tenant (the job's workspace for a job key).
    pub const fn tenant(&self) -> &Tenant<S> {
        &self.tenant
    }

    /// The workspace scope.
    pub const fn scope(&self) -> &WorkspaceScope {
        self.tenant.scope()
    }

    /// The job, when a job key made the request.
    pub fn job(&self) -> Option<&JobAccess> {
        self.job.as_deref()
    }
}

impl<S: AuthSurface> Actor<S> {
    /// Refuses (403, before anything is read) a job key whose grants do not
    /// pass `allowed`; any other caller passes.
    pub fn require(
        &self,
        allowed: impl FnOnce(&JobAccess) -> bool,
    ) -> Result<(), crate::error::ApiError> {
        match self.job() {
            Some(job) if !allowed(job) => Err(crate::error::ApiError::new(
                ErrorCode::Forbidden,
                "the job key does not allow this",
            )),
            _ => Ok(()),
        }
    }
}

impl<S: AuthSurface> std::fmt::Debug for Actor<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Actor")
            .field("tenant", &self.tenant)
            .field("job", &self.job.as_ref().map(|job| job.job_id))
            .finish()
    }
}

/// An authenticated worker API request.
#[derive(Clone, Debug)]
pub struct Worker(pub WorkerIdentity);

impl<S> FromRequestParts<S> for Worker
where
    S: Send + Sync,
    Arc<Authenticator>: FromRef<S>,
{
    type Rejection = AuthRejection<OrreryApi>;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let reject = |error| AuthRejection {
            error,
            surface: PhantomData,
        };
        let authenticator = Arc::<Authenticator>::from_ref(state);
        let credential = OrreryApi::credential(&parts.headers).map_err(reject)?;
        authenticator
            .authenticate_worker(credential.as_ref().map(surface::PresentedKey::expose))
            .await
            .map(Worker)
            .map_err(reject)
    }
}

impl<S, A> FromRequestParts<S> for Actor<A>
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
            .authenticate_actor(
                credential.as_ref().map(surface::PresentedKey::expose),
                workspace,
            )
            .await
            .map_err(reject)
    }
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
            (AuthError::JobKeyNotAllowed, 403),
            (AuthError::WorkerTokenNotAllowed, 401),
            (AuthError::InvalidWorkerToken, 401),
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
    fn a_queue_failure_counts_as_unavailable_only_when_the_store_is() {
        assert_eq!(
            AuthError::from(QueueError::Store(MetaError::Unavailable(
                sqlx::Error::PoolClosed
            ))),
            AuthError::Unavailable
        );
        assert_eq!(
            AuthError::from(QueueError::Corrupt("a bad row")),
            AuthError::Internal
        );
    }

    #[test]
    fn debug_forms_name_who_acts_where_and_why_not() {
        let workspace_id = WorkspaceId::new_v7();
        let organization_id = OrganizationId::new_v7();
        let tenant = Tenant::<OrreryApi> {
            scope: scope_of(workspace_id),
            principal: Principal::Local { organization_id },
            surface: PhantomData,
        };
        let expected = format!(
            "Tenant {{ workspace_id: {workspace_id:?}, \
             principal: Local {{ organization_id: {organization_id:?} }} }}"
        );
        assert_eq!(format!("{tenant:?}"), expected);
        let actor = Actor { tenant, job: None };
        assert_eq!(
            format!("{actor:?}"),
            format!("Actor {{ tenant: {expected}, job: None }}")
        );
        let rejection = AuthRejection::<OrreryApi> {
            error: AuthError::InvalidKey,
            surface: PhantomData,
        };
        assert_eq!(
            format!("{rejection:?}"),
            "AuthRejection { error: InvalidKey }"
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
