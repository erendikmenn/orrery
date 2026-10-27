//! Step 3: placing decoded operations (`docs/contracts/langsmith-compat.md`
//! sections 4.3, 4.6 and 4.7, `docs/contracts/data-model.md` section 3.1).
//!
//! Projects are resolved first. Then the stored identities the request
//! needs and does not have are fetched in one lookup: the parents of
//! creates that name only their parent, updates without `dotted_order`,
//! and updates without project whose create is neither in the request
//! nor in the identity cache. Each operation then becomes a run event:
//! its identity, `event_id` and `seq` from the request, its kind and
//! event time. A create of a run that this request or this process
//! already stored is a duplicate; an update whose project is still
//! unknown is deferred.

use std::collections::{HashMap, HashSet};

use orrery_core::ids::{EventId, ProjectId, RunId, WorkspaceScope};
use orrery_core::run::{EventKind, EventSource, RunAttachment, RunEvent, RunIdentity, event_time};
use orrery_core::seq::SeqBlock;
use orrery_core::time::Timestamp;
use orrery_storage::StoredIdentity;

use super::decode::{Candidate, Dropped};
use super::{InFlight, Inner};
use crate::deferred::DeferredEvent;
use crate::error::{IngestError, RejectReason};
use crate::langsmith::fields::OpHead;
use crate::langsmith::identity::{self, Draft, Placement};
use crate::langsmith::op::OpKind;
use crate::resolve::identities::CachedIdentity;

/// Run ids per stored-identity lookup.
const LOOKUP_CHUNK: usize = 10_000;

/// What placing an operation produced.
pub(super) enum Placed {
    /// An event (and its attachments) to write.
    Event(RunEvent, Vec<RunAttachment>),
    /// An update to write once its run's project is known.
    Deferred(DeferredEvent),
    /// A create of a run already created.
    Duplicate(RunId),
    /// An operation that cannot be stored.
    Dropped(Dropped),
}

/// The project an operation names.
enum ProjectRef {
    Id(ProjectId),
    Name(String),
    Default,
    Unnamed,
}

impl ProjectRef {
    /// `session_id` wins over `session_name`; a create without either
    /// belongs to `default`, an update without either names no project.
    fn of(head: &OpHead) -> Self {
        if let Some(id) = head.session_id {
            Self::Id(id)
        } else if let Some(name) = &head.session_name {
            Self::Name(name.clone())
        } else if head.kind == OpKind::Post {
            Self::Default
        } else {
            Self::Unnamed
        }
    }
}

/// The project id that stands for "not known yet".
pub(super) fn unknown_project() -> ProjectId {
    ProjectId::from_uuid(uuid::Uuid::nil())
}

/// A project resolution: `None` for an update that names none.
type ResolvedProject = Option<Result<ProjectId, RejectReason>>;

/// What a request knows about the runs it places.
struct Known<'a> {
    /// The projects the request's creates name, by run.
    created_in: HashMap<RunId, ProjectId>,
    /// Stored identities fetched for the request.
    stored: HashMap<RunId, StoredIdentity>,
    /// The cached identities of the request's runs.
    cached: HashMap<RunId, CachedIdentity>,
    /// The accepted range of start times.
    window: (Timestamp, Timestamp),
    request: &'a InFlight,
    seq: SeqBlock,
}

impl Inner {
    /// Resolves the projects the candidates name, each distinct name or
    /// id once.
    async fn resolve_projects(
        &self,
        scope: &WorkspaceScope,
        candidates: &[Candidate],
    ) -> Result<Vec<ResolvedProject>, IngestError> {
        let mut by_id: HashMap<ProjectId, bool> = HashMap::new();
        let mut by_name: HashMap<String, ProjectId> = HashMap::new();
        let mut default = None;
        let mut resolved = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let project = match ProjectRef::of(&candidate.head) {
                ProjectRef::Id(id) => {
                    let exists = if let Some(exists) = by_id.get(&id) {
                        *exists
                    } else {
                        let exists = self.projects.exists(scope, id).await?;
                        by_id.insert(id, exists);
                        exists
                    };
                    Some(if exists {
                        Ok(id)
                    } else {
                        Err(RejectReason::UnknownProject)
                    })
                }
                ProjectRef::Name(name) => {
                    let id = if let Some(id) = by_name.get(&name) {
                        *id
                    } else {
                        let id = self.projects.by_name(scope, &name).await?;
                        by_name.insert(name, id);
                        id
                    };
                    Some(Ok(id))
                }
                ProjectRef::Default => {
                    let id = if let Some(id) = default {
                        id
                    } else {
                        let id = self.projects.default_project(scope).await?;
                        default = Some(id);
                        id
                    };
                    Some(Ok(id))
                }
                ProjectRef::Unnamed => None,
            };
            resolved.push(project);
        }
        Ok(resolved)
    }

    /// The stored identities of `run_ids`, one per run: a stored create
    /// wins over a run stored only through updates.
    pub(super) async fn stored_identities(
        &self,
        scope: &WorkspaceScope,
        mut run_ids: Vec<RunId>,
    ) -> Result<HashMap<RunId, StoredIdentity>, IngestError> {
        run_ids.sort_unstable();
        run_ids.dedup();
        let mut found: HashMap<RunId, StoredIdentity> = HashMap::new();
        for chunk in run_ids.chunks(LOOKUP_CHUNK) {
            for stored in self.stores.storage.run_identities(scope, chunk).await? {
                let run_id = stored.identity.run_id;
                let better = found
                    .get(&run_id)
                    .is_none_or(|known| stored.has_start && !known.has_start);
                if better {
                    found.insert(run_id, stored);
                }
            }
        }
        Ok(found)
    }

    /// Turns candidates into events (or deferred events, duplicates and
    /// drops), in operation order.
    pub(super) async fn place(
        &self,
        request: &InFlight,
        seq: SeqBlock,
        candidates: Vec<Candidate>,
    ) -> Result<Vec<Placed>, IngestError> {
        let scope = request.scope;
        let workspace = scope.workspace_id();
        let projects = self.resolve_projects(&scope, &candidates).await?;

        let mut created_in = HashMap::new();
        let mut cached = HashMap::new();
        for (candidate, project) in candidates.iter().zip(&projects) {
            let run_id = candidate.head.id;
            if let (OpKind::Post, Some(Ok(project))) = (candidate.head.kind, project) {
                created_in.entry(run_id).or_insert(*project);
            }
            if let Some(identity) = self.identities.get(workspace, run_id) {
                cached.insert(run_id, identity);
            }
        }
        let wanted = candidates
            .iter()
            .zip(&projects)
            .filter_map(|(candidate, project)| {
                let run_id = candidate.head.id;
                let known = cached.contains_key(&run_id);
                match &candidate.draft {
                    Draft::UnderParent { parent, .. } => Some(*parent),
                    Draft::Stored { .. } => (!known).then_some(run_id),
                    Draft::Placed(_) => {
                        (project.is_none() && !known && !created_in.contains_key(&run_id))
                            .then_some(run_id)
                    }
                }
            })
            .collect();
        let known = Known {
            stored: self.stored_identities(&scope, wanted).await?,
            created_in,
            cached,
            window: (
                request
                    .received_at
                    .saturating_sub(self.config.max_start_age),
                request
                    .received_at
                    .saturating_add(self.config.max_start_ahead),
            ),
            request,
            seq,
        };
        let mut created = HashSet::new();
        Ok(candidates
            .into_iter()
            .zip(projects)
            .map(|(candidate, project)| known.place(candidate, project, &mut created))
            .collect())
    }
}

impl Known<'_> {
    /// Places one candidate. `created` collects the runs this request
    /// creates, to drop a second create of one.
    fn place(
        &self,
        candidate: Candidate,
        project: ResolvedProject,
        created: &mut HashSet<RunId>,
    ) -> Placed {
        let run_id = candidate.head.id;
        let mut project = match project {
            Some(Ok(project)) => Some(project),
            Some(Err(reason)) => return Placed::Dropped(Dropped::new(reason, Some(run_id))),
            None => None,
        };
        let cached = self.cached.get(&run_id).copied();
        let placement = match &candidate.draft {
            Draft::Placed(placement) => placement.clone(),
            Draft::UnderParent {
                parent,
                trace_hint,
                start_time,
            } => identity::under_parent(
                run_id,
                *parent,
                *trace_hint,
                *start_time,
                self.stored.get(parent),
            ),
            &Draft::Stored { parent_run_id } => {
                if let Some(cached) = cached {
                    project = project.or(Some(cached.project_id));
                    Placement {
                        trace_id: cached.trace_id,
                        start_time: cached.start_time,
                        dotted_order: None,
                        parent_run_id,
                    }
                } else if let Some(stored) = self.stored.get(&run_id) {
                    project = project.or(Some(stored.identity.project_id));
                    identity::from_stored(stored, parent_run_id)
                } else {
                    return Placed::Dropped(Dropped::new(RejectReason::UnknownRun, Some(run_id)));
                }
            }
        };
        let (earliest, latest) = self.window;
        if placement.start_time < earliest || placement.start_time > latest {
            return Placed::Dropped(Dropped::new(RejectReason::OutOfWindow, Some(run_id)));
        }
        if project.is_none() {
            project = self.project_of_run(run_id, cached, &placement);
        }
        let kind = match candidate.head.kind {
            OpKind::Post => {
                if !created.insert(run_id) || cached.is_some_and(|c| c.has_start) {
                    return Placed::Duplicate(run_id);
                }
                EventKind::Start
            }
            OpKind::Patch if candidate.fields.end_time.is_some() => EventKind::End,
            OpKind::Patch => EventKind::Update,
        };
        self.event(candidate, kind, placement, project)
    }

    /// The event of a placed candidate, or its deferred event when its
    /// project is still unknown.
    fn event(
        &self,
        candidate: Candidate,
        kind: EventKind,
        placement: Placement,
        project: Option<ProjectId>,
    ) -> Placed {
        let request = self.request;
        let mut fields = candidate.fields;
        fields.parent_run_id = placement.parent_run_id;
        fields.dotted_order = placement.dotted_order;
        let identity = RunIdentity {
            workspace_id: request.scope.workspace_id(),
            project_id: project.unwrap_or_else(unknown_project),
            trace_id: placement.trace_id,
            run_id: candidate.head.id,
            start_time: placement.start_time,
        };
        let seq = self.seq.base + u64::from(candidate.index);
        let event = RunEvent {
            identity,
            event_id: EventId::derive(request.request_id, candidate.index),
            seq,
            kind,
            event_time: event_time(
                kind,
                placement.start_time,
                fields.end_time,
                None,
                request.received_at,
            ),
            received_at: request.received_at,
            source: EventSource::Langsmith,
            request_id: request.request_id,
            fields,
        };
        let attachments = candidate
            .attachments
            .into_iter()
            .map(|attachment| RunAttachment {
                identity,
                attachment,
                seq,
                received_at: request.received_at,
            })
            .collect();
        if project.is_some() {
            Placed::Event(event, attachments)
        } else {
            Placed::Deferred(DeferredEvent {
                scope: request.scope,
                event,
                attachments,
            })
        }
    }

    /// The project of an update that names none: its run's create in the
    /// same request, else its cached, else its stored identity (only one
    /// with the same trace and start time; another is a producer error).
    fn project_of_run(
        &self,
        run_id: RunId,
        cached: Option<CachedIdentity>,
        placement: &Placement,
    ) -> Option<ProjectId> {
        let same = |trace_id, start_time| {
            trace_id == placement.trace_id && start_time == placement.start_time
        };
        self.created_in
            .get(&run_id)
            .copied()
            .or_else(|| {
                cached
                    .filter(|c| same(c.trace_id, c.start_time))
                    .map(|c| c.project_id)
            })
            .or_else(|| {
                self.stored
                    .get(&run_id)
                    .filter(|s| same(s.identity.trace_id, s.identity.start_time))
                    .map(|s| s.identity.project_id)
            })
    }
}
