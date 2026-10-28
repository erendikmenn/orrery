//! Feedback checks shared by every way feedback arrives
//! (`docs/contracts/data-model.md` section 10).
//!
//! - **Feedback configs.** An entry must fit its key's feedback config
//!   (LangSmith's rule): carry exactly the key's config if it carries
//!   one, and have a score and value the config accepts. The first entry
//!   of a key without a config that carries one stores it as the key's.
//! - **Filing hints.** The project and run start time an entry names
//!   decide where it is filed when its run is not stored yet. A project
//!   that does not exist in the workspace, or a start time outside the
//!   window ingest accepts runs in, would file it where no read of its run
//!   looks, so such hints are dropped (the entry stays unfiled and is
//!   found through its run).

use std::collections::HashMap;
use std::time::Duration;

use orrery_core::error::ValidationError;
use orrery_core::feedback::NewFeedback;
use orrery_core::feedback_config::FeedbackConfig;
use orrery_core::ids::{ProjectId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_meta::MetaStore;

use crate::error::IngestError;

/// The start times ingest accepts for runs received at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartWindow {
    /// How long before its receive time a run may have started.
    pub max_age: Duration,
    /// How long after its receive time a run may start.
    pub max_ahead: Duration,
}

impl StartWindow {
    /// Whether a run that started at `start` is accepted at `received_at`.
    pub fn contains(&self, received_at: Timestamp, start: Timestamp) -> bool {
        start >= received_at.saturating_sub(self.max_age)
            && start <= received_at.saturating_add(self.max_ahead)
    }
}

/// Checks `entries` against their keys' feedback configs, in order: an
/// entry that carries a config of a key without one stores it, so later
/// entries are checked against it. Returns, for each entry, why it does
/// not fit (`None` when it does).
pub async fn check_configs(
    meta: &MetaStore,
    scope: &WorkspaceScope,
    entries: &[&NewFeedback],
) -> Result<Vec<Option<ValidationError>>, IngestError> {
    // A key with NUL cannot have a config (Postgres text refuses NUL).
    let mut keys: Vec<String> = entries
        .iter()
        .map(|e| e.key.clone())
        .filter(|key| !key.contains('\0'))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    let mut configs: HashMap<String, FeedbackConfig> = meta
        .feedback_configs()
        .get_many(scope, &keys)
        .await?
        .into_iter()
        .map(|stored| (stored.feedback_key, stored.config))
        .collect();
    let mut verdicts = Vec::with_capacity(entries.len());
    for entry in entries {
        verdicts.push(check_entry(meta, scope, &mut configs, entry).await?);
    }
    Ok(verdicts)
}

/// Why `entry` does not fit its key's config (storing the config it
/// carries when the key has none).
async fn check_entry(
    meta: &MetaStore,
    scope: &WorkspaceScope,
    configs: &mut HashMap<String, FeedbackConfig>,
    entry: &NewFeedback,
) -> Result<Option<ValidationError>, IngestError> {
    let differs = || {
        ValidationError::new(
            "feedback_config",
            "differs from the feedback config of its key",
        )
    };
    if let Some(value) = &entry.feedback_config {
        let carried = match FeedbackConfig::from_json(value) {
            Ok(config) => config,
            Err(err) => return Ok(Some(err.within("feedback_config"))),
        };
        match configs.get(&entry.key) {
            Some(stored) if *stored != carried => return Ok(Some(differs())),
            Some(_) => {}
            None if entry.key.contains('\0') => {
                return Ok(Some(ValidationError::new(
                    "key",
                    "must not contain NUL characters to have a feedback config",
                )));
            }
            None => {
                let stored = meta
                    .feedback_configs()
                    .ensure(scope, &entry.key, &carried)
                    .await?;
                let same = stored.config == carried;
                configs.insert(entry.key.clone(), stored.config);
                if !same {
                    return Ok(Some(differs()));
                }
            }
        }
    }
    Ok(configs
        .get(&entry.key)
        .and_then(|config| config.check(entry.score, entry.value.as_ref()).err()))
}

/// Drops the filing hints of `entries` that would file them where their
/// run is not: a start time outside `window` of `received_at`, a project
/// for which `exists` answers `false`. Returns the positions of the
/// entries that are about a project or thread that does not exist (they
/// cannot be stored).
pub async fn check_hints<F, Fut>(
    entries: &mut [NewFeedback],
    received_at: Timestamp,
    window: StartWindow,
    mut exists: F,
) -> Result<Vec<usize>, IngestError>
where
    F: FnMut(ProjectId) -> Fut,
    Fut: Future<Output = Result<bool, IngestError>>,
{
    let mut known: HashMap<ProjectId, bool> = HashMap::new();
    let mut unknown_targets = Vec::new();
    for (index, entry) in entries.iter_mut().enumerate() {
        if entry
            .run_start_time
            .is_some_and(|start| !window.contains(received_at, start))
        {
            entry.run_start_time = None;
        }
        let Some(project) = entry.project_id else {
            continue;
        };
        let found = if let Some(found) = known.get(&project) {
            *found
        } else {
            let found = exists(project).await?;
            known.insert(project, found);
            found
        };
        if !found {
            entry.project_id = None;
            if entry.run_id.is_none() {
                unknown_targets.push(index);
            }
        }
    }
    Ok(unknown_targets)
}

#[cfg(test)]
mod tests {
    use orrery_core::feedback::Score;
    use orrery_core::ids::{FeedbackId, RunId};

    use super::*;

    #[tokio::test]
    async fn hints_outside_the_window_or_workspace_are_dropped() {
        let now = Timestamp::parse("2026-10-27T10:00:00Z").unwrap();
        let window = StartWindow {
            max_age: Duration::from_secs(3_600),
            max_ahead: Duration::from_secs(60),
        };
        assert!(window.contains(now, now.saturating_sub(Duration::from_secs(3_600))));
        assert!(!window.contains(now, now.saturating_add(Duration::from_secs(61))));
        let (known, unknown) = (ProjectId::new_v7(), ProjectId::new_v7());
        let entry = |run: bool, project: ProjectId, start: Timestamp| {
            let mut entry = NewFeedback::new(FeedbackId::new_v7(), "k");
            entry.run_id = run.then(RunId::new_v7);
            entry.project_id = Some(project);
            entry.run_start_time = Some(start);
            entry.score = Some(Score::Number(1.0));
            entry
        };
        let mut entries = vec![
            entry(true, known, now),
            entry(
                true,
                unknown,
                now.saturating_sub(Duration::from_secs(7_200)),
            ),
            entry(false, unknown, now),
            entry(false, known, now),
        ];
        let mut asked = Vec::new();
        let unknown_targets = check_hints(&mut entries, now, window, |project| {
            asked.push(project);
            async move { Ok(project == known) }
        })
        .await
        .unwrap();
        assert_eq!(unknown_targets, [2]);
        assert_eq!(asked.len(), 2, "each project is looked up once");
        assert_eq!(entries[0].project_id, Some(known));
        assert_eq!(entries[0].run_start_time, Some(now));
        assert_eq!(entries[1].project_id, None);
        assert_eq!(entries[1].run_start_time, None);
    }
}
