//! Notifications between orrery processes (Postgres `LISTEN`/`NOTIFY`).
//!
//! Every process runs one [`Notifications`] listener: a task that holds
//! one connection of the pool, listens on orrery's channels and fans what
//! arrives out to subscribers over a bounded broadcast channel. What other
//! processes (and triggers) send arrives here within milliseconds:
//!
//! - [`JOBS_CHANNEL`]: a job of a kind became eligible (migration 0010's
//!   trigger), which wakes the leases waiting for that kind.
//! - [`CACHE_CHANNEL`]: a project was renamed or deleted, or an API key or
//!   worker token revoked (migration 0013's triggers), which the caches
//!   of every process forget.
//!
//! Notifications are not durable: while the connection is down they are
//! lost, and a slow subscriber may miss some. Both are reported as
//! [`Notice::Lost`], after which a subscriber must assume it missed
//! anything (a waiting lease looks for work, a cache forgets everything),
//! so a missed notification costs a refresh, never a wrong answer.

use std::sync::Arc;
use std::time::Duration;

use orrery_core::ids::{ProjectId, WorkspaceId};
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

/// The channel of eligible jobs; the payload is the job's kind.
pub const JOBS_CHANNEL: &str = "orrery_jobs";

/// The channel of cached records that changed: `project:<workspace
/// id>:<project id>`, `api_key:<prefix>`, `worker_token:<prefix>` or
/// `redaction_policy:<workspace id>`.
pub const CACHE_CHANNEL: &str = "orrery_cache";

/// How many notices a subscriber may fall behind before it gets
/// [`Notice::Lost`].
const BUFFER: usize = 1_024;

/// The longest wait between attempts to listen again after a failure.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// What another process (or a trigger) said. More notices are added over
/// time; subscribers ignore the ones they do not need.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Notice {
    /// A job of this kind became eligible.
    Job {
        /// The job's kind.
        kind: String,
    },
    /// A project was renamed or deleted: forget what was cached about it.
    Project {
        /// Its workspace.
        workspace_id: WorkspaceId,
        /// The project.
        project_id: ProjectId,
    },
    /// An API key was revoked, its expiry changed, or it was deleted.
    ApiKey {
        /// The key's prefix (not secret).
        prefix: String,
    },
    /// A worker token was revoked or deleted.
    WorkerToken {
        /// The token's prefix (not secret).
        prefix: String,
    },
    /// A workspace's redaction policy changed: forget what was cached.
    RedactionPolicy {
        /// The workspace.
        workspace_id: WorkspaceId,
    },
    /// Notifications may have been missed (the listener reconnected, or
    /// this subscriber fell behind): refresh whatever they would have
    /// told.
    Lost,
}

impl Notice {
    /// The notice of a notification on `channel` with `payload`, if it is
    /// one of orrery's.
    fn parse(channel: &str, payload: &str) -> Option<Self> {
        match channel {
            JOBS_CHANNEL => Some(Self::Job {
                kind: payload.to_owned(),
            }),
            CACHE_CHANNEL => Some(Self::parse_cache(payload)),
            _ => None,
        }
    }

    /// A cache notice; one this version does not understand is reported
    /// as [`Notice::Lost`], so the caches forget too much, never too
    /// little.
    fn parse_cache(payload: &str) -> Self {
        let notice = match payload.split_once(':') {
            Some(("project", ids)) => ids.split_once(':').and_then(|(workspace, project)| {
                Some(Self::Project {
                    workspace_id: workspace.parse().ok()?,
                    project_id: project.parse().ok()?,
                })
            }),
            Some(("api_key", prefix)) if !prefix.is_empty() => Some(Self::ApiKey {
                prefix: prefix.to_owned(),
            }),
            Some(("worker_token", prefix)) if !prefix.is_empty() => Some(Self::WorkerToken {
                prefix: prefix.to_owned(),
            }),
            Some(("redaction_policy", workspace)) => workspace
                .parse()
                .ok()
                .map(|workspace_id| Self::RedactionPolicy { workspace_id }),
            _ => None,
        };
        notice.unwrap_or(Self::Lost)
    }
}

/// The process's listener. Cheap to clone.
#[derive(Clone)]
pub struct Notifications {
    sender: broadcast::Sender<Notice>,
    stop: Arc<Notify>,
    task: Arc<std::sync::Mutex<Option<JoinHandle<()>>>>,
}

impl std::fmt::Debug for Notifications {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notifications").finish_non_exhaustive()
    }
}

impl Notifications {
    /// Starts listening on orrery's channels with a connection of `pool`
    /// (held until [`Notifications::shutdown`]), on the current Tokio
    /// runtime.
    pub fn start(pool: PgPool) -> Self {
        let (sender, _) = broadcast::channel(BUFFER);
        let stop = Arc::new(Notify::new());
        let task = tokio::spawn(listen(pool, sender.clone(), Arc::clone(&stop)));
        Self {
            sender,
            stop,
            task: Arc::new(std::sync::Mutex::new(Some(task))),
        }
    }

    /// A receiver of every notice from now on. Treat
    /// `RecvError::Lagged` like [`Notice::Lost`].
    pub fn subscribe(&self) -> broadcast::Receiver<Notice> {
        self.sender.subscribe()
    }

    /// Stops listening and gives the connection back to the pool.
    pub async fn shutdown(&self) {
        self.stop.notify_one();
        let task = self.task.lock().ok().and_then(|mut task| task.take());
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}

/// The listener task: listens, forwards, and listens again after a
/// failure, with backoff, until stopped or the pool closes.
async fn listen(pool: PgPool, sender: broadcast::Sender<Notice>, stop: Arc<Notify>) {
    let mut backoff = Duration::from_millis(100);
    loop {
        let session = async {
            let mut listener = PgListener::connect_with(&pool).await?;
            listener.listen_all([JOBS_CHANNEL, CACHE_CHANNEL]).await?;
            Ok::<_, sqlx::Error>(listener)
        };
        let mut listener = tokio::select! {
            () = stop.notified() => return,
            listener = session => match listener {
                Ok(listener) => listener,
                Err(err) if pool.is_closed() => {
                    tracing::debug!(error = %err, "notifications stopped: the pool is closed");
                    return;
                }
                Err(err) => {
                    tracing::warn!(error = %err, retry_in_ms = backoff.as_millis(), "listening for notifications failed");
                    tokio::select! {
                        () = stop.notified() => return,
                        () = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue;
                }
            },
        };
        // Whatever was sent before this session started was missed.
        let _ = sender.send(Notice::Lost);
        backoff = Duration::from_millis(100);
        loop {
            tokio::select! {
                () = stop.notified() => return,
                received = listener.try_recv() => match received {
                    Ok(Some(notification)) => {
                        if let Some(notice) =
                            Notice::parse(notification.channel(), notification.payload())
                        {
                            let _ = sender.send(notice);
                        }
                    }
                    // The connection was lost and re-established (with
                    // its LISTENs): notifications in between are gone.
                    Ok(None) => {
                        tracing::debug!("the notification connection was re-established");
                        let _ = sender.send(Notice::Lost);
                    }
                    Err(err) if pool.is_closed() => {
                        tracing::debug!(error = %err, "notifications stopped: the pool is closed");
                        return;
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "receiving notifications failed; listening again");
                        let _ = sender.send(Notice::Lost);
                        break;
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_orrerys_channels_are_notices() {
        assert_eq!(
            Notice::parse(JOBS_CHANNEL, "evaluate_run"),
            Some(Notice::Job {
                kind: "evaluate_run".to_owned()
            })
        );
        assert_eq!(Notice::parse("other", "x"), None);
    }

    #[test]
    fn cache_notices_name_what_changed() {
        let workspace = WorkspaceId::new_v7();
        let project = ProjectId::new_v7();
        assert_eq!(
            Notice::parse(CACHE_CHANNEL, &format!("project:{workspace}:{project}")),
            Some(Notice::Project {
                workspace_id: workspace,
                project_id: project
            })
        );
        assert_eq!(
            Notice::parse(CACHE_CHANNEL, &format!("redaction_policy:{workspace}")),
            Some(Notice::RedactionPolicy {
                workspace_id: workspace
            })
        );
        assert_eq!(
            Notice::parse(CACHE_CHANNEL, "redaction_policy:nope"),
            Some(Notice::Lost)
        );
        assert_eq!(
            Notice::parse(CACHE_CHANNEL, "api_key:orr_abcdefghijkl"),
            Some(Notice::ApiKey {
                prefix: "orr_abcdefghijkl".to_owned()
            })
        );
        assert_eq!(
            Notice::parse(CACHE_CHANNEL, "worker_token:orrw_abcdefghijkl"),
            Some(Notice::WorkerToken {
                prefix: "orrw_abcdefghijkl".to_owned()
            })
        );
        // What this version cannot read makes every cache forget.
        for unknown in ["project:x:y", "api_key:", "dataset:1", "garbage"] {
            assert_eq!(Notice::parse(CACHE_CHANNEL, unknown), Some(Notice::Lost));
        }
    }
}
