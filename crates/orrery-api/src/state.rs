//! The state shared by every handler.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::FromRef;
use orrery_blob::{ArchiveWriter, BlobStore, UrlSigner};
use orrery_core::crypto::KeyWrapper;
use orrery_ingest::Ingest;
use orrery_ingest::budget::{MemoryBudget, Reservation};
use orrery_ingest::feedback::{FeedbackWriter, StartWindow};
use orrery_llm::{EgressPolicy, LlmClient};
use orrery_meta::MetaStore;
use orrery_queue::{JobQueue, QueueConfig};
use orrery_storage::Storage;
use url::Url;

use crate::auth::Authenticator;

/// Settings of the query and management API (`all` and `api` roles).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApiConfig {
    /// Memory the reads in flight may hold together for run payloads
    /// (`ORRERY_API_READ_BUFFER_BYTES`): offloaded payloads fetched from
    /// the blob store, and the JSON they become.
    pub read_buffer_bytes: usize,
    /// How long a read waits for room in that budget before it is
    /// answered 429.
    pub read_buffer_wait: Duration,
    /// How long before it was received a run may have started
    /// (`ORRERY_INGEST_MAX_START_AGE_DAYS`): with the project's creation
    /// time it bounds the start times of the project's runs, the time
    /// range of LangSmith run queries that name none.
    pub max_start_age: Duration,
    /// How long after it was received a run may start
    /// (`ORRERY_INGEST_MAX_START_AHEAD_HOURS`).
    pub max_start_ahead: Duration,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            read_buffer_bytes: 1024 * 1024 * 1024,
            read_buffer_wait: Duration::from_secs(5),
            max_start_age: Duration::from_secs(400 * 24 * 3600),
            max_start_ahead: Duration::from_secs(24 * 3600),
        }
    }
}

/// What the process is connected to: the trace store, the metadata store,
/// the blob store and the archive writer, authentication, the API and
/// LangSmith ingest (in the roles that run them), and the settings
/// handlers need. Cheap to clone.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    read_budget: MemoryBudget,
    storage: Arc<dyn Storage>,
    meta: MetaStore,
    blob: BlobStore,
    archive: Arc<ArchiveWriter>,
    auth: Arc<Authenticator>,
    api: Option<ApiConfig>,
    ingest: Option<Ingest>,
    url_signer: Option<UrlSigner>,
    public_url: Option<Url>,
    feedback: FeedbackWriter,
    queue: JobQueue,
    byok: Byok,
    /// The cached blob-root write probe of `/readyz`, in the roles that
    /// acknowledge writes (ingest set: `all`, `ingest`); K2.
    write_probe: Option<crate::health::WriteProbe>,
}

/// What BYOK credentials and the LLM proxy need (`all` and `api` roles):
/// the wrapper of workspace data keys (none without `ORRERY_MASTER_KEY`),
/// the egress policy, and the outbound client (none when TLS could not be
/// set up).
#[derive(Clone, Debug, Default)]
pub struct Byok {
    /// Wraps and unwraps workspace data keys.
    pub keys: Option<Arc<dyn KeyWrapper>>,
    /// The egress policy of base URLs and addresses.
    pub policy: EgressPolicy,
    /// The client of provider calls.
    pub client: Option<LlmClient>,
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
    /// The orrery API (`/api/v1`) and LangSmith's management and read
    /// endpoints (`all` and `api` roles); their routes are served only
    /// when it is set.
    pub api: Option<ApiConfig>,
    /// LangSmith ingest (`all` and `ingest` roles); its routes are served
    /// only when it is set.
    pub ingest: Option<Ingest>,
    /// Signs attachment URLs (`api` and `all` roles).
    pub url_signer: Option<UrlSigner>,
    /// The external base URL for links (`ORRERY_PUBLIC_URL`).
    pub public_url: Option<Url>,
}

impl AppState {
    /// The state made of `parts`.
    pub fn new(parts: AppParts) -> Self {
        // The ingest role serves LangSmith run reads too, with the
        // default read budget.
        let reads = parts.api.unwrap_or_default();
        let feedback = FeedbackWriter::new(
            Arc::clone(&parts.storage),
            parts.meta.clone(),
            Arc::clone(&parts.archive),
            StartWindow {
                max_age: reads.max_start_age,
                max_ahead: reads.max_start_ahead,
            },
        );
        let write_probe = parts
            .ingest
            .is_some()
            .then(|| crate::health::WriteProbe::new(crate::health::WRITE_PROBE_INTERVAL));
        Self {
            inner: Arc::new(Inner {
                write_probe,
                feedback,
                queue: JobQueue::new(parts.meta.pool().clone(), QueueConfig::default()),
                byok: Byok::default(),
                read_budget: MemoryBudget::new(reads.read_buffer_bytes, reads.read_buffer_wait)
                    .named("read"),
                storage: parts.storage,
                meta: parts.meta,
                blob: parts.blob,
                archive: parts.archive,
                auth: parts.auth,
                api: parts.api,
                ingest: parts.ingest,
                url_signer: parts.url_signer,
                public_url: parts.public_url,
            }),
        }
    }

    /// The same state with `byok` (call it right after
    /// [`AppState::new`], before the state is shared).
    #[must_use]
    pub fn with_byok(mut self, byok: Byok) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.byok = byok;
        } else {
            tracing::error!("BYOK settings were given to a state that is already shared");
        }
        self
    }

    /// The same state with `/readyz`'s blob-root write probe refreshed at
    /// most every `interval` (tests; call it right after
    /// [`AppState::new`]). Only a state with a probe has one to tune.
    #[must_use]
    pub fn with_write_probe_interval(mut self, interval: std::time::Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            if inner.write_probe.is_some() {
                inner.write_probe = Some(crate::health::WriteProbe::new(interval));
            }
        } else {
            tracing::error!("a probe interval was given to a state that is already shared");
        }
        self
    }

    /// `/readyz`'s blob-root write probe: set in the roles that
    /// acknowledge writes.
    pub(crate) fn write_probe(&self) -> Option<&crate::health::WriteProbe> {
        self.inner.write_probe.as_ref()
    }

    /// BYOK credentials and the LLM proxy's parts.
    pub fn byok(&self) -> &Byok {
        &self.inner.byok
    }

    /// The memory budget of the run payloads reads hold
    /// ([`ApiConfig::read_buffer_bytes`]): a read reserves what it will
    /// fetch and build before it does, waits up to a few seconds for room
    /// and is answered 429 otherwise, so concurrent reads of large
    /// payloads cannot exhaust the process (and the ingest it may share).
    pub fn read_budget(&self) -> &MemoryBudget {
        &self.inner.read_budget
    }

    /// Reserves `bytes` more of the read budget in `reservation` (at most
    /// the whole budget), waiting for room; `None` when there is none in
    /// time (answer 429).
    pub async fn reserve_read(&self, reservation: &mut Reservation, bytes: u64) -> Option<()> {
        let budget = self.inner.read_budget.bytes();
        let more = usize::try_from(bytes).unwrap_or(usize::MAX);
        let total = reservation.reserved().saturating_add(more).min(budget);
        reservation.ensure(total).await.ok()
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

    /// The writer of single feedback changes, which archives them.
    pub fn feedback(&self) -> &FeedbackWriter {
        &self.inner.feedback
    }

    /// The job queue (on the metadata store's pool). The process wakes its
    /// waiting leases ([`JobQueue::follow`]) and closes it at shutdown.
    pub fn queue(&self) -> &JobQueue {
        &self.inner.queue
    }

    /// The raw event archive writer.
    pub fn archive(&self) -> &Arc<ArchiveWriter> {
        &self.inner.archive
    }

    /// Authentication.
    pub fn auth(&self) -> &Arc<Authenticator> {
        &self.inner.auth
    }

    /// The API's settings, in the roles that serve it.
    pub fn api(&self) -> Option<&ApiConfig> {
        self.inner.api.as_ref()
    }

    /// LangSmith ingest, in the roles that run it.
    pub fn ingest(&self) -> Option<&Ingest> {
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
