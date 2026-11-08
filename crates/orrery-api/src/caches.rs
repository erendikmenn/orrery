//! Keeping this process's caches in step with the others
//! (`docs/architecture.md` section 4).
//!
//! The project lookups of ingest and the key and token records of
//! authentication are cached per process. When another process renames or
//! deletes a project, or revokes a key or token, migration 0013's triggers
//! notify every process, and [`follow_cache_notices`] makes this one
//! forget what it cached about it. A notice that may have been missed
//! ([`Notice::Lost`], or a lagging subscriber) makes it forget everything.

use orrery_meta::Notice;
use tokio::sync::broadcast;

use crate::AppState;

/// Forgets cached records as other processes' notices say, until
/// `notices` closes. Spawn it with the process's
/// [`orrery_meta::Notifications`].
pub async fn follow_cache_notices(state: AppState, mut notices: broadcast::Receiver<Notice>) {
    loop {
        match notices.recv().await {
            Ok(Notice::Project {
                workspace_id,
                project_id,
            }) => {
                if let Some(ingest) = state.ingest() {
                    ingest.forget_notified_project(workspace_id, project_id);
                }
            }
            Ok(Notice::RedactionPolicy { workspace_id }) => {
                if let Some(ingest) = state.ingest() {
                    ingest.forget_redaction_policy(workspace_id);
                }
            }
            Ok(Notice::ApiKey { prefix }) => state.auth().forget_key(&prefix),
            Ok(Notice::WorkerToken { prefix }) => state.auth().forget_worker_token(&prefix),
            Ok(Notice::Lost) | Err(broadcast::error::RecvError::Lagged(_)) => {
                if let Some(ingest) = state.ingest() {
                    ingest.forget_all_projects();
                    ingest.forget_all_redaction_policies();
                }
                state.auth().forget_all();
            }
            Ok(_) => {}
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}
