//! The state shared by every handler.

use std::sync::Arc;

use axum::extract::FromRef;
use orrery_blob::{ArchiveWriter, BlobStore, UrlSigner};
use orrery_ingest::LangSmithIngest;
use orrery_meta::MetaStore;
use orrery_storage::Storage;
use url::Url;

use crate::auth::Authenticator;

/// What the process is connected to: the trace store, the metadata store,
/// the blob store and the archive writer, authentication, LangSmith
/// ingest (in the roles that run it), and the settings handlers need.
/// Cheap to clone.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    storage: Arc<dyn Storage>,
    meta: MetaStore,
    blob: BlobStore,
    archive: Arc<ArchiveWriter>,
    auth: Arc<Authenticator>,
    ingest: Option<LangSmithIngest>,
    url_signer: Option<UrlSigner>,
    public_url: Option<Url>,
}

/// The parts of an [`AppState`].
pub struct AppParts {
    /// The trace store.
    pub storage: Arc<dyn Storage>,
    /// The metadata store.
    pub meta: MetaStore,
    /// The blob store.
    pub blob: BlobStore,
    /// The raw event archive writer.
    pub archive: Arc<ArchiveWriter>,
    /// Authentication.
    pub auth: Arc<Authenticator>,
    /// LangSmith ingest (`all` and `ingest` roles); its routes are served
    /// only when it is set.
    pub ingest: Option<LangSmithIngest>,
    /// Signs attachment URLs (`api` and `all` roles).
    pub url_signer: Option<UrlSigner>,
    /// The external base URL for links (`ORRERY_PUBLIC_URL`).
    pub public_url: Option<Url>,
}

impl AppState {
    /// The state made of `parts`.
    pub fn new(parts: AppParts) -> Self {
        Self {
            inner: Arc::new(Inner {
                storage: parts.storage,
                meta: parts.meta,
                blob: parts.blob,
                archive: parts.archive,
                auth: parts.auth,
                ingest: parts.ingest,
                url_signer: parts.url_signer,
                public_url: parts.public_url,
            }),
        }
    }

    /// The trace store.
    pub fn storage(&self) -> &Arc<dyn Storage> {
        &self.inner.storage
    }

    /// The metadata store.
    pub fn meta(&self) -> &MetaStore {
        &self.inner.meta
    }

    /// The blob store.
    pub fn blob(&self) -> &BlobStore {
        &self.inner.blob
    }

    /// The raw event archive writer.
    pub fn archive(&self) -> &Arc<ArchiveWriter> {
        &self.inner.archive
    }

    /// Authentication.
    pub fn auth(&self) -> &Arc<Authenticator> {
        &self.inner.auth
    }

    /// LangSmith ingest, in the roles that run it.
    pub fn ingest(&self) -> Option<&LangSmithIngest> {
        self.inner.ingest.as_ref()
    }

    /// The attachment URL signer, in roles that serve attachment URLs.
    pub fn url_signer(&self) -> Option<&UrlSigner> {
        self.inner.url_signer.as_ref()
    }

    /// The external base URL, if configured.
    pub fn public_url(&self) -> Option<&Url> {
        self.inner.public_url.as_ref()
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("blob", &self.inner.blob)
            .field("auth", &self.inner.auth)
            .finish_non_exhaustive()
    }
}

impl FromRef<AppState> for Arc<Authenticator> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.inner.auth)
    }
}
