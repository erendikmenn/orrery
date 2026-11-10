//! F-21: the field-level merge with arbitrary event sets: any permutation
//! and duplication gives the same run, and each field is the last-writer's
//! value by merge key (extends the proptest of `run/merge.rs`).

use std::collections::BTreeMap;

use arbitrary::{Result, Unstructured};
use orrery_core::ids::{EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceId};
use orrery_core::run::{EventKind, EventSource, MergedRun, Payload, RunEvent, RunFields, RunIdentity};
use orrery_core::time::Timestamp;
use orrery_core::usage::TokenUsage;

fn identity(run: u8) -> RunIdentity {
    let id = uuid::Uuid::from_u128(1 + u128::from(run));
    RunIdentity {
        workspace_id: WorkspaceId::from_uuid(uuid::Uuid::from_u128(1)),
        project_id: ProjectId::from_uuid(uuid::Uuid::from_u128(1)),
        trace_id: TraceId::from_uuid(uuid::Uuid::from_u128(1)),
        run_id: RunId::from_uuid(id),
        start_time: Timestamp::from_micros(0),
    }
}

fn fields(u: &mut Unstructured<'_>) -> Result<RunFields> {
    let small = |u: &mut Unstructured<'_>| -> Result<Option<String>> {
        Ok(if u.arbitrary()? {
            Some(format!("v{}", u.int_in_range(0..=3_u8)?))
        } else {
            None
        })
    };
    let mut metadata = None;
    if u.arbitrary()? {
        let mut map = BTreeMap::new();
        map.insert("k".to_owned(), format!("v{}", u.int_in_range(0..=3_u8)?));
        metadata = Some(map);
    }
    Ok(RunFields {
        name: small(u)?,
        end_time: if u.arbitrary()? {
            Some(Timestamp::from_micros(u.int_in_range(0..=5)?))
        } else {
            None
        },
        model: small(u)?,
        thread_id: small(u)?,
        tags: if u.arbitrary()? { Some(vec![format!("t{}", u.int_in_range(0..=1_u8)?)]) } else { None },
        metadata,
        inputs: small(u)?.map(Payload::inline),
        outputs: small(u)?.map(Payload::inline),
        error: small(u)?.map(Payload::inline),
        tokens: TokenUsage {
            prompt_tokens: if u.arbitrary()? { Some(u.int_in_range(0..=3)?) } else { None },
            completion_tokens: None,
            total_tokens: None,
        },
        ..RunFields::default()
    })
}

fn event(u: &mut Unstructured<'_>, index: u32) -> Result<RunEvent> {
    Ok(RunEvent {
        identity: identity(u.int_in_range(0..=1_u8)?),
        event_id: EventId::from_uuid(uuid::Uuid::from_u128(u128::from(index) + 1)),
        seq: u.int_in_range(0..=3)?,
        kind: *u.choose(&EventKind::ALL)?,
        event_time: Timestamp::from_micros(u.int_in_range(0..=5)?),
        received_at: Timestamp::from_micros(u.int_in_range(0..=5)?),
        source: EventSource::Langsmith,
        request_id: RequestId::from_uuid(uuid::Uuid::from_u128(1)),
        fields: fields(u)?,
    })
}

/// A shuffle of `events` with some of them repeated, from `u`.
fn replayed(u: &mut Unstructured<'_>, events: &[RunEvent]) -> Result<Vec<RunEvent>> {
    let mut order: Vec<RunEvent> = events.to_vec();
    for _ in 0..u.int_in_range(0..=3_u8)? {
        let at = u.choose_index(events.len())?;
        order.push(events[at].clone());
    }
    for at in (1..order.len()).rev() {
        order.swap(at, u.int_in_range(0..=at)?);
    }
    Ok(order)
}

/// A run with its duplicates' count left out, which replay may change.
fn without_counts(mut runs: Vec<MergedRun>) -> Vec<MergedRun> {
    for run in &mut runs {
        run.stats.event_count = 0;
    }
    runs
}

fn check(data: &[u8]) -> Result<()> {
    let mut u = Unstructured::new(data);
    let count = u.int_in_range(1..=8_u32)?;
    let events: Vec<RunEvent> = (0..count).map(|i| event(&mut u, i)).collect::<Result<_>>()?;
    let merged = MergedRun::merge(&events);
    assert!(!merged.is_empty());
    assert_eq!(merged.iter().map(|run| run.stats.event_count).sum::<u64>(), u64::from(count));

    for _ in 0..3 {
        let order = replayed(&mut u, &events)?;
        let again = MergedRun::merge(&order);
        assert_eq!(without_counts(again), without_counts(merged.clone()));
    }

    // Each field against a direct reading of the rule: the provided value
    // of the greatest merge key; nulls never overwrite.
    for run in &merged {
        let mut own: Vec<&RunEvent> = events.iter().filter(|e| e.identity == run.identity).collect();
        own.sort_by_key(|event| event.merge_key());
        let last = |pick: fn(&RunFields) -> Option<String>| -> Option<String> {
            own.iter().rev().find_map(|event| pick(&event.fields))
        };
        assert_eq!(run.fields.name, last(|f| f.name.clone()));
        assert_eq!(run.fields.model, last(|f| f.model.clone()));
        assert_eq!(run.fields.thread_id, last(|f| f.thread_id.clone()));
        assert_eq!(
            run.fields.inputs.as_ref().map(|p| p.text.clone()),
            last(|f| f.inputs.as_ref().map(|p| p.text.clone()))
        );
        assert_eq!(
            run.fields.tokens.prompt_tokens,
            own.iter().rev().find_map(|e| e.fields.tokens.prompt_tokens)
        );
        assert_eq!(run.stats.has_start, own.iter().any(|e| e.kind == EventKind::Start));
        assert_eq!(run.stats.first_event_time, own.iter().map(|e| e.event_time).min().unwrap());
        assert_eq!(run.stats.last_event_time, own.iter().map(|e| e.event_time).max().unwrap());
        assert_eq!(run.status(), orrery_core::run::RunStatus::derive(
            run.fields.error.is_some(),
            run.fields.end_time.is_some(),
        ));
    }
    Ok(())
}

pub fn run(data: &[u8]) {
    let _ = check(data);
}
