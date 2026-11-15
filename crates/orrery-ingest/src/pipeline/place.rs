//! Step 3: placing decoded operations (`docs/contracts/langsmith-compat.md`
//! sections 4.3, 4.6 and 4.7, `docs/contracts/data-model.md` section 3.1).
//!
//! Projects are resolved first. Then the stored identities the request
//! needs and does not have are fetched in one lookup: the parents of
//! creates that name only their parent, updates without `dotted_order`,
//! updates without project, and updates of runs older than the deletion of
//! a project they name, unless the request itself creates the run (or the
//! parent), or the identity cache knows it. Each operation
//! then becomes a run event: its identity, `event_id` and `seq` from the
//! request, its kind and event time. A create of a run that this request
//! or this process already stored is a duplicate; an update whose project
//! is still unknown is deferred.
//!
//! Creates are placed before updates, and a create that names only its
//! parent after its parent's create when the request has it, so an
//! operation that lacks its identity takes it from the same request
//! first, then from the identity cache, then from the trace store
//! (`docs/contracts/data-model.md` section 3.1).

use std::collections::{HashMap, HashSet};

use orrery_blob::ArchiveProtocol;
use orrery_core::ids::{EventId, ProjectId, RunId, WorkspaceScope};
use orrery_core::run::{EventKind, EventSource, RunAttachment, RunEvent, RunIdentity, event_time};
use orrery_core::seq::SeqBlock;
use orrery_core::time::Timestamp;
use orrery_meta::DEFAULT_PROJECT_NAME;
use orrery_storage::StoredIdentity;

use super::decode::{Candidate, Dropped};
use super::replay::ReplayState;
use super::{InFlight, Inner};
use crate::deferred::DeferredEvent;
use crate::error::{IngestError, RejectReason};
use crate::langsmith::fields::OpHead;
use crate::langsmith::identity::{self, Draft, Placement};
use crate::langsmith::op::OpKind;
use crate::resolve::identities::CachedIdentity;

/// The trace of a placed operation that writes one.
fn placed_trace(placed: &Placed) -> Option<(orrery_core::ids::RunId, orrery_core::ids::TraceId)> {
    match placed {
        Placed::Event(event, _) => Some((event.identity.run_id, event.identity.trace_id)),
        Placed::Deferred(deferred) => Some((
            deferred.event.identity.run_id,
            deferred.event.identity.trace_id,
        )),
        Placed::Duplicate(_) | Placed::Dropped(_) => None,
    }
}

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

/// A `patch` naming a project by a name that lost a project after the run
/// started. Its resolution waits for the run's identity (LC section 4.7):
/// a run in a tombstone of that name stays there, and only a run elsewhere
/// (or unknown) may create or join the name's live project.
struct NameGate {
    /// The operation's place among the candidates.
    position: usize,
    name: String,
}

/// The start time a draft already knows.
fn draft_start(draft: &Draft) -> Option<Timestamp> {
    match draft {
        Draft::Placed(placement) => Some(placement.start_time),
        Draft::UnderParent { start_time, .. } => Some(*start_time),
        Draft::Stored { .. } => None,
    }
}

/// Whether `candidate` needs its run's identity even with a project: a replay
/// holds an update of a run it does not know yet.
fn replayed_patch(request: &InFlight, candidate: &Candidate) -> bool {
    request.replay && candidate.head.kind == OpKind::Patch
}

/// What a request knows about the runs it places.
struct Known<'a> {
    /// The projects the request's creates name, by run.
    created_in: HashMap<RunId, ProjectId>,
    /// Stored identities fetched for the request.
    stored: HashMap<RunId, StoredIdentity>,
    /// The cached identities of the request's runs.
    cached: HashMap<RunId, CachedIdentity>,
    /// Where the request's creates placed their runs, as they are placed.
    placed_creates: HashMap<RunId, Placement>,
    /// The runs this request created so far, to drop a second create.
    created: HashSet<RunId>,
    /// The accepted range of start times.
    window: (Timestamp, Timestamp),
    request: &'a InFlight,
    seq: SeqBlock,
}

impl Inner {
    /// Drops the operations of traces deleted since (ADR 0034): the fence
    /// on a live request, the tombstones on a replay. Positions are kept.
    pub(super) async fn fence_placed(
        &self,
        request: &InFlight,
        placed: &mut [Placed],
    ) -> Result<(), IngestError> {
        let traces: Vec<orrery_core::ids::TraceId> = placed
            .iter()
            .filter_map(placed_trace)
            .map(|(_, t)| t)
            .collect();
        let fenced = self.fence_for(request, &traces).await?;
        if fenced.is_empty() {
            return Ok(());
        }
        for slot in placed.iter_mut() {
            if let Some((run_id, trace_id)) = placed_trace(slot)
                && fenced.contains(&trace_id)
            {
                *slot = Placed::Dropped(Dropped::new(RejectReason::TraceDeleted, Some(run_id)));
            }
        }
        Ok(())
    }

    /// Which of `traces` are deleted, as `request` sees it.
    pub(super) async fn fence_for(
        &self,
        request: &InFlight,
        traces: &[orrery_core::ids::TraceId],
    ) -> Result<HashSet<orrery_core::ids::TraceId>, IngestError> {
        if request.replay {
            Ok(traces
                .iter()
                .copied()
                .filter(|t| {
                    request
                        .replay_state
                        .as_ref()
                        .is_some_and(|state| state.is_fenced(*t))
                })
                .collect())
        } else {
            self.fence.fenced(&request.scope, traces).await
        }
    }

    /// Which of `runs` belong to deleted traces, as `request` sees it.
    pub(super) async fn fenced_runs(
        &self,
        request: &InFlight,
        runs: &[RunId],
    ) -> Result<HashSet<RunId>, IngestError> {
        if request.replay {
            Ok(runs
                .iter()
                .copied()
                .filter(|run| {
                    request
                        .replay_state
                        .as_ref()
                        .is_some_and(|state| state.is_run_fenced(*run))
                })
                .collect())
        } else {
            self.stores
                .meta
                .trace_deletions()
                .fenced_runs_among(&request.scope, runs)
                .await
                .map_err(IngestError::from)
        }
    }

    /// The project `name` means in `request`: live ingest creates it on
    /// first use. A replay only reads, as of the request's receive time, so
    /// it never adds to the live metadata, and a project that was deleted
    /// since stays deleted: its operations are refused like those naming
    /// its id. A project renamed since is found by the name it had then;
    /// a name no project had then, or from its creation on, is refused.
    pub(super) async fn named_project(
        &self,
        request: &InFlight,
        name: &str,
    ) -> Result<Result<ProjectId, RejectReason>, IngestError> {
        let scope = &request.scope;
        if !request.replay {
            return Ok(Ok(self.projects.by_name(scope, name).await?));
        }
        let found = self
            .stores
            .meta
            .projects()
            .named_at(scope, name, request.received_at)
            .await?;
        Ok(match found {
            Some((id, true)) => Ok(id),
            _ => Err(RejectReason::UnknownProject),
        })
    }

    /// Whether a `patch` of a run started at `start` (unknown without a
    /// `dotted_order`) naming `name` waits for the run's identity. Only runs
    /// older than a deletion of that name do, so ordinary patches add no
    /// lookup. A replay gates nothing: it refuses a create naming a project
    /// deleted since, and with it the run's updates.
    async fn gated(
        &self,
        request: &InFlight,
        name: &str,
        start: Option<Timestamp>,
        deletions: &mut HashMap<String, Option<Timestamp>>,
    ) -> Result<bool, IngestError> {
        if request.replay {
            return Ok(false);
        }
        let deleted_at = if let Some(deleted_at) = deletions.get(name) {
            *deleted_at
        } else {
            let state = self.projects.name_state(&request.scope, name).await?;
            deletions.insert(name.to_owned(), state.deleted_at);
            state.deleted_at
        };
        Ok(deleted_at.is_some_and(|deleted| start.is_none_or(|start| start < deleted)))
    }

    /// Settles pending identities before placement can use its cache, then
    /// resolves the projects the candidates name, each distinct name or id once. A patch that must wait for its run's identity stays
    /// unresolved, and is returned as a gate.
    async fn resolve_projects(
        &self,
        request: &InFlight,
        candidates: &[Candidate],
    ) -> Result<(Vec<ResolvedProject>, Vec<NameGate>), IngestError> {
        if let Some(state) = &request.replay_state
            && state.has_pending(candidates.iter().map(|candidate| candidate.head.id))
        {
            state.flush(&self.identities).await;
        }
        let scope = &request.scope;
        let mut by_id: HashMap<ProjectId, bool> = HashMap::new();
        let mut by_name: HashMap<String, Result<ProjectId, RejectReason>> = HashMap::new();
        let mut deletions = HashMap::new();
        let mut default = None;
        let mut gates = Vec::new();
        let mut resolved = Vec::with_capacity(candidates.len());
        for (position, candidate) in candidates.iter().enumerate() {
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
                ProjectRef::Name(name)
                    if candidate.head.kind == OpKind::Patch
                        && self
                            .gated(
                                request,
                                &name,
                                draft_start(&candidate.draft),
                                &mut deletions,
                            )
                            .await? =>
                {
                    gates.push(NameGate { position, name });
                    None
                }
                ProjectRef::Name(name) => Some(if let Some(id) = by_name.get(&name) {
                    *id
                } else {
                    let id = self.named_project(request, &name).await?;
                    by_name.insert(name, id);
                    id
                }),
                ProjectRef::Default => Some(if let Some(id) = default {
                    id
                } else {
                    let id = self.named_project(request, DEFAULT_PROJECT_NAME).await?;
                    default = Some(id);
                    id
                }),
                ProjectRef::Unnamed => None,
            };
            resolved.push(project);
        }
        Ok((resolved, gates))
    }

    /// The stored identities of `run_ids`, one per run: a stored create
    /// wins over a run stored only through updates. In a replay, once the
    /// replay's writes in flight are stored, and none of the runs it knows
    /// are not ([`ReplayState::before_lookup`]).
    pub(super) async fn stored_identities(
        &self,
        scope: &WorkspaceScope,
        mut run_ids: Vec<RunId>,
        replay: Option<&ReplayState>,
    ) -> Result<HashMap<RunId, StoredIdentity>, IngestError> {
        run_ids.sort_unstable();
        run_ids.dedup();
        if let Some(state) = replay {
            state.before_lookup(&mut run_ids, &self.identities).await;
        }
        let mut found: HashMap<RunId, StoredIdentity> = HashMap::new();
        for chunk in run_ids.chunks(LOOKUP_CHUNK) {
            for stored in self.stores.storage.ingest_identities(scope, chunk).await? {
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

    /// [`Inner::stored_identities`] of `run_ids` for `request`.
    async fn stored_for(
        &self,
        request: &InFlight,
        run_ids: Vec<RunId>,
    ) -> Result<HashMap<RunId, StoredIdentity>, IngestError> {
        self.stored_identities(&request.scope, run_ids, request.replay())
            .await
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
        let (mut projects, gates) = self.resolve_projects(request, &candidates).await?;

        let mut created_in = HashMap::new();
        let mut created_ids = HashSet::new();
        let mut cached = HashMap::new();
        for (candidate, project) in candidates.iter().zip(&projects) {
            let run_id = candidate.head.id;
            if candidate.head.kind == OpKind::Post {
                created_ids.insert(run_id);
                if let Some(Ok(project)) = project {
                    created_in.entry(run_id).or_insert(*project);
                }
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
                let known = cached.contains_key(&run_id) || created_ids.contains(&run_id);
                let needs_run = project.is_none() || replayed_patch(request, candidate);
                match &candidate.draft {
                    Draft::UnderParent { parent, .. } => {
                        (!created_ids.contains(parent)).then_some(*parent)
                    }
                    Draft::Stored { .. } => (!known).then_some(run_id),
                    Draft::Placed(_) => (needs_run && !known).then_some(run_id),
                }
            })
            .collect();
        let stored = self.stored_for(request, wanted).await?;
        for gate in gates {
            let Some(candidate) = candidates.get(gate.position) else {
                continue;
            };
            let run_id = candidate.head.id;
            let same = |trace_id, start_time| match &candidate.draft {
                Draft::Placed(placement) => {
                    trace_id == placement.trace_id && start_time == placement.start_time
                }
                Draft::UnderParent { .. } | Draft::Stored { .. } => true,
            };
            let identity = created_in
                .get(&run_id)
                .copied()
                .or_else(|| {
                    cached
                        .get(&run_id)
                        .filter(|c| same(c.trace_id, c.start_time))
                        .map(|c| c.project_id)
                })
                .or_else(|| {
                    stored
                        .get(&run_id)
                        .filter(|s| same(s.identity.trace_id, s.identity.start_time))
                        .map(|s| s.identity.project_id)
                });
            let kept = match identity {
                Some(project)
                    if self
                        .projects
                        .tombstone_of(&scope, project, &gate.name)
                        .await? =>
                {
                    Some(project)
                }
                _ => None,
            };
            let project = match kept {
                Some(project) => Ok(project),
                None => self.named_project(request, &gate.name).await?,
            };
            if let Some(slot) = projects.get_mut(gate.position) {
                *slot = Some(project);
            }
        }
        let mut known = Known {
            stored,
            created_in,
            cached,
            placed_creates: HashMap::new(),
            created: HashSet::new(),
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
        known.place_all(candidates, projects, &created_ids)
    }
}

impl Known<'_> {
    /// Places every candidate, and returns what each became in operation
    /// order. Creates are placed first, each create that names only its
    /// parent after the parent's create when this request has one (in as
    /// many rounds as the request nests them; a create whose parent's
    /// create never places is placed with what is known), then updates.
    fn place_all(
        &mut self,
        candidates: Vec<Candidate>,
        projects: Vec<ResolvedProject>,
        created_ids: &HashSet<RunId>,
    ) -> Result<Vec<Placed>, IngestError> {
        let mut placed: Vec<Option<Placed>> = Vec::with_capacity(candidates.len());
        let mut creates = Vec::new();
        let mut updates = Vec::new();
        for (position, (candidate, project)) in candidates.into_iter().zip(projects).enumerate() {
            placed.push(None);
            match candidate.head.kind {
                OpKind::Post => creates.push((position, candidate, project)),
                OpKind::Patch => updates.push((position, candidate, project)),
            }
        }
        let mut stuck = false;
        while !creates.is_empty() {
            let before = creates.len();
            let mut waiting = Vec::new();
            for (position, candidate, project) in creates {
                let ready = stuck
                    || match &candidate.draft {
                        Draft::UnderParent { parent, .. } => {
                            !created_ids.contains(parent)
                                || self.placed_creates.contains_key(parent)
                        }
                        Draft::Placed(_) | Draft::Stored { .. } => true,
                    };
                if ready {
                    if let Some(slot) = placed.get_mut(position) {
                        *slot = Some(self.place(candidate, project)?);
                    }
                } else {
                    waiting.push((position, candidate, project));
                }
            }
            // No create placed this round: the parents left are never
            // placed (dropped, or a cycle).
            stuck = waiting.len() == before;
            creates = waiting;
        }
        for (position, candidate, project) in updates {
            if let Some(slot) = placed.get_mut(position) {
                *slot = Some(self.place(candidate, project)?);
            }
        }
        Ok(placed.into_iter().flatten().collect())
    }

    /// The identity of `parent` as this request's create placed it, in
    /// the shape of a stored one.
    fn created_parent(&self, parent: RunId) -> Option<StoredIdentity> {
        self.placed_creates
            .get(&parent)
            .map(|placement| StoredIdentity {
                identity: RunIdentity {
                    workspace_id: self.request.scope.workspace_id(),
                    project_id: unknown_project(),
                    trace_id: placement.trace_id,
                    run_id: parent,
                    start_time: placement.start_time,
                },
                has_start: true,
                last_received_at: self.request.received_at,
                dotted_order: placement.dotted_order.clone(),
            })
    }

    /// Whether a replay drops `candidate`: an update of a run whose create
    /// it refused, whatever project the update names.
    fn update_of_refused_run(&self, candidate: &Candidate) -> bool {
        let Some(state) = &self.request.replay_state else {
            return false;
        };
        let refused = candidate.head.kind == OpKind::Patch && state.is_refused(candidate.head.id);
        // A single patch reports its own drop, as the record it is.
        if refused && self.request.protocol != ArchiveProtocol::LangsmithPatch {
            state.count_dropped(1);
        }
        refused
    }

    /// Whether a replay holds `candidate`: an update of a run it knows
    /// nothing of. Records of a receive hour replay in node order, so the
    /// run's create may still come, and only the create says whether the run
    /// is refused. Without it an update naming a live project would be
    /// written there before its create is refused.
    fn held_for_its_create(&self, candidate: &Candidate, cached: Option<CachedIdentity>) -> bool {
        let run_id = candidate.head.id;
        replayed_patch(self.request, candidate)
            && cached.is_none()
            && !self.stored.contains_key(&run_id)
            && !self.placed_creates.contains_key(&run_id)
    }

    /// Remembers a create a replay refused for its project, for its run's
    /// updates.
    fn remember_refused(&self, candidate: &Candidate, reason: RejectReason) {
        if let Some(state) = &self.request.replay_state
            && candidate.head.kind == OpKind::Post
            && matches!(reason, RejectReason::UnknownProject)
        {
            state.refuse(candidate.head.id);
        }
    }

    /// Places one candidate.
    fn place(
        &mut self,
        candidate: Candidate,
        project: ResolvedProject,
    ) -> Result<Placed, IngestError> {
        let run_id = candidate.head.id;
        if self.update_of_refused_run(&candidate) {
            return Ok(Placed::Dropped(Dropped::new(
                RejectReason::UnknownProject,
                Some(run_id),
            )));
        }
        let mut project = match project {
            Some(Ok(project)) => Some(project),
            Some(Err(reason)) => {
                self.remember_refused(&candidate, reason);
                return Ok(Placed::Dropped(Dropped::new(reason, Some(run_id))));
            }
            None => None,
        };
        let cached = self.cached.get(&run_id).copied();
        let placement = match &candidate.draft {
            Draft::Placed(placement) => placement.clone(),
            Draft::UnderParent {
                parent,
                trace_hint,
                start_time,
            } => {
                let created = self.created_parent(*parent);
                identity::under_parent(
                    run_id,
                    *parent,
                    *trace_hint,
                    *start_time,
                    created.as_ref().or_else(|| self.stored.get(parent)),
                )
            }
            &Draft::Stored { parent_run_id } => {
                if let Some(create) = self.placed_creates.get(&run_id) {
                    project = project.or_else(|| self.created_in.get(&run_id).copied());
                    Placement {
                        trace_id: create.trace_id,
                        start_time: create.start_time,
                        dotted_order: None,
                        parent_run_id,
                    }
                } else if let Some(cached) = cached {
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
                    return Ok(Placed::Dropped(Dropped::new(
                        RejectReason::UnknownRun,
                        Some(run_id),
                    )));
                }
            }
        };
        // Input hints are insufficient: an update without dotted_order
        // takes its identity from a create, the cache or storage. Authorize
        // that resolved identity before any event is archived or written.
        if self
            .request
            .job_trace
            .as_ref()
            .is_some_and(|grant| placement.trace_id != grant.trace_id)
        {
            return Err(IngestError::Forbidden("a resolved run of another trace"));
        }
        let (earliest, latest) = self.window;
        if placement.start_time < earliest || placement.start_time > latest {
            return Ok(Placed::Dropped(Dropped::new(
                RejectReason::OutOfWindow,
                Some(run_id),
            )));
        }
        if project.is_none() {
            project = self.project_of_run(run_id, cached, &placement);
        }
        let kind = match candidate.head.kind {
            OpKind::Post => {
                self.placed_creates
                    .entry(run_id)
                    .or_insert_with(|| placement.clone());
                if !self.created.insert(run_id) || cached.is_some_and(|c| c.has_start) {
                    return Ok(Placed::Duplicate(run_id));
                }
                EventKind::Start
            }
            OpKind::Patch if candidate.fields.end_time.is_some() => EventKind::End,
            OpKind::Patch => EventKind::Update,
        };
        let held = self.held_for_its_create(&candidate, cached);
        Ok(self.event(candidate, kind, placement, project, held))
    }

    /// The event of a placed candidate, or its deferred event when its
    /// project is still unknown or a replay holds it (`held`).
    fn event(
        &self,
        candidate: Candidate,
        kind: EventKind,
        placement: Placement,
        project: Option<ProjectId>,
        held: bool,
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
        if project.is_some() && !held {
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

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use super::*;
    use crate::langsmith::batch::BatchOp;
    use crate::shape::OPERATION_BYTES;

    /// The entries of one operation in the maps placing builds (created,
    /// cached, stored and placed identities, the lookup list).
    const MAP_ENTRIES: usize = 4 * 96;

    #[test]
    fn the_operation_charge_covers_what_an_operation_occupies() {
        // Decoding: the operation's JSON object handle and its candidate.
        let decoding = size_of::<BatchOp>() + size_of::<Candidate>();
        // Placing: the candidate (in its queue) and what it became.
        let placing = size_of::<(usize, Candidate, ResolvedProject)>()
            + size_of::<Option<Placed>>()
            + size_of::<Placement>()
            + MAP_ENTRIES;
        // Committing: what it became and its event in the write batch.
        let committing = size_of::<Placed>() + size_of::<RunEvent>() + size_of::<CachedIdentity>();
        for (phase, bytes) in [
            ("decoding", decoding),
            ("placing", placing),
            ("committing", committing),
        ] {
            assert!(
                bytes <= OPERATION_BYTES,
                "{phase}: {bytes} bytes per operation"
            );
        }
    }
}

#[cfg(test)]
#[path = "place_acceptance.rs"]
mod acceptance_tests;
