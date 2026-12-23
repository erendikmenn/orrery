//! Edited steps that an agent is run again from (`api/openapi.yaml`, tag
//! Replays; ADR 0045).
//!
//! orrery keeps the edit and runs nothing: the `orrery-replay` helper reads
//! it, runs the agent where its code lives and sends the new trace to the
//! project named here. Which tools may run there is asked where they run; no
//! field of a replay says so.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::ValidationError;
use orrery_core::ids::{AgentReplayId, RunId, TraceId};
use orrery_core::json::set_exact;
use orrery_core::page::{default_page_size, validate_limit};
use orrery_meta::{AgentReplay, EditedField, NewAgentReplay};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, ApiQuery, MAX_NAME_BYTES, path_id};

/// Ends the name of a project that holds replayed traces.
const PROJECT_SUFFIX: &str = " replays";

/// The project the traces replayed from one of `project` go to, so that the
/// original's statistics, threads and rules do not see them. A replay of a
/// replayed trace stays in the same project.
fn replays_project(project: &str) -> String {
    if project.ends_with(PROJECT_SUFFIX) {
        return project.to_owned();
    }
    let mut end = project.len().min(MAX_NAME_BYTES - PROJECT_SUFFIX.len());
    while !project.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{PROJECT_SUFFIX}", project.get(..end).unwrap_or_default())
}

/// The `ReplaySummary` schema.
fn summary_json(replay: &AgentReplay) -> Value {
    let (project_id, project_name) = replay.project.clone().unzip();
    json!({
        "id": replay.id,
        "trace_id": replay.trace_id,
        "run_id": replay.run_id,
        "edited": replay.edited.as_str(),
        "project_id": project_id,
        "project_name": project_name,
        "created_at": replay.created_at,
    })
}

/// The `Replay` schema.
fn replay_json(replay: &AgentReplay, edit: Map<String, Value>) -> Value {
    let edit = Value::Object(edit);
    let mut answer = summary_json(replay);
    for field in [EditedField::Inputs, EditedField::Outputs] {
        let value = (replay.edited == field).then_some(&edit);
        set_exact(&mut answer, field.as_str(), value);
    }
    answer
}

/// The query of `GET /replays`.
#[derive(Deserialize)]
pub struct ListQuery {
    trace_id: TraceId,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default = "default_page_size")]
    limit: u32,
}

/// `GET /replays`: the replays that start from a trace, newest first,
/// without their edits.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, ApiError> {
    let limit = validate_limit(query.limit)?;
    let page = state
        .meta()
        .agent_replays()
        .list(
            tenant.scope(),
            query.trace_id,
            limit,
            query.cursor.as_deref(),
        )
        .await?;
    let items: Vec<Value> = page.items.iter().map(summary_json).collect();
    Ok(Json(json!({"items": items, "next_cursor": page.next_cursor})).into_response())
}

/// `ReplayCreate`.
#[derive(Deserialize)]
pub struct ReplayCreate {
    trace_id: TraceId,
    run_id: RunId,
    #[serde(
        default,
        deserialize_with = "orrery_core::json::deserialize_optional_object"
    )]
    inputs: Option<Map<String, Value>>,
    #[serde(
        default,
        deserialize_with = "orrery_core::json::deserialize_optional_object"
    )]
    outputs: Option<Map<String, Value>>,
}

/// The one side of the step a request changes.
fn edit_of(
    inputs: Option<Map<String, Value>>,
    outputs: Option<Map<String, Value>>,
) -> Result<(EditedField, Map<String, Value>), ValidationError> {
    match (inputs, outputs) {
        (Some(inputs), None) if inputs.is_empty() => Err(ValidationError::new(
            "inputs",
            "must name at least one argument to change",
        )),
        (Some(inputs), None) => Ok((EditedField::Inputs, inputs)),
        (None, Some(outputs)) => Ok((EditedField::Outputs, outputs)),
        _ => Err(ValidationError::new(
            "inputs",
            "exactly one of inputs and outputs must be given",
        )),
    }
}

/// `POST /replays`: keeps an edited step of a trace.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<ReplayCreate>,
) -> Result<Response, ApiError> {
    let scope = tenant.scope();
    let (edited, edit) =
        edit_of(body.inputs, body.outputs).map_err(|err| ApiError::invalid(&err))?;
    let step = state
        .storage()
        .get_run(scope, body.run_id, Some(body.trace_id))
        .await?
        .map(|run| run.summary)
        .filter(|run| run.trace_id == body.trace_id)
        .ok_or_else(|| ApiError::not_found("run"))?;
    if edited == EditedField::Outputs && step.is_root {
        return Err(ApiError::invalid(&ValidationError::new(
            "outputs",
            "nothing runs after the trace's root: change its inputs instead",
        )));
    }
    // The rows of a trace being deleted are readable until its first pass.
    // One that is fenced after this check loses the edit in a pass.
    if state
        .meta()
        .trace_deletions()
        .is_fenced(scope, body.trace_id)
        .await?
    {
        return Err(ApiError::not_found("run"));
    }
    let projects = state.meta().projects();
    let source = projects
        .get(scope, step.project_id)
        .await?
        .ok_or_else(|| ApiError::not_found("project"))?;
    let project = projects
        .get_or_create(scope, &replays_project(&source.name))
        .await?;
    let replay = state
        .meta()
        .agent_replays()
        .create(
            scope,
            NewAgentReplay {
                trace_id: body.trace_id,
                run_id: body.run_id,
                edited,
                edit: edit.clone(),
                project_id: project.id,
            },
        )
        .await?;
    tracing::info!(replay = %replay.id, edited = edited.as_str(), "agent replay stored");
    Ok((StatusCode::CREATED, Json(replay_json(&replay, edit))).into_response())
}

/// `GET /replays/{replay_id}`: the replay with its edit.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(replay_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: AgentReplayId = path_id(&replay_id, "replay")?;
    let (replay, edit) = state
        .meta()
        .agent_replays()
        .get(tenant.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("replay"))?;
    Ok(Json(replay_json(&replay, edit)).into_response())
}

/// `DELETE /replays/{replay_id}`: the traces written from it stay.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(replay_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: AgentReplayId = path_id(&replay_id, "replay")?;
    if !state
        .meta()
        .agent_replays()
        .delete(tenant.scope(), id)
        .await?
    {
        return Err(ApiError::not_found("replay"));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Option<Map<String, Value>> {
        match value {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    #[test]
    fn replayed_traces_go_to_a_project_named_after_the_original() {
        assert_eq!(replays_project("agent"), "agent replays");
        assert_eq!(replays_project("agent replays"), "agent replays");
        let long = "ç".repeat(MAX_NAME_BYTES / 2);
        let name = replays_project(&long);
        assert!(name.len() <= MAX_NAME_BYTES, "{}", name.len());
        assert!(name.ends_with("ç replays"), "{name}");
    }

    #[test]
    fn exactly_one_side_is_changed() {
        assert_eq!(
            edit_of(object(json!({"q": 1})), None).unwrap().0,
            EditedField::Inputs
        );
        // A step may answer nothing, but changing no argument is no edit.
        assert_eq!(
            edit_of(None, object(json!({}))).unwrap().0,
            EditedField::Outputs
        );
        for (inputs, outputs) in [
            (None, None),
            (object(json!({})), None),
            (object(json!({"q": 1})), object(json!({"a": 1}))),
        ] {
            assert_eq!(edit_of(inputs, outputs).unwrap_err().field, "inputs");
        }
    }
}
