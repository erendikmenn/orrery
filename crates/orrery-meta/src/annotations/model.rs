//! Annotation queues, rubric settings and review items (ADR 0018).

use std::collections::{BTreeMap, HashSet};

use orrery_core::error::ValidationError;
use orrery_core::ids::{AnnotationItemId, AnnotationQueueId, DatasetId, ProjectId, RunId, TraceId};
use orrery_core::time::Timestamp;
use serde::{Deserialize, Serialize};

/// The maximum encoded settings, including the rubric.
pub const MAX_SETTINGS_BYTES: usize = 65_536;
/// Maximum rubric keys (and feedback entries per submission).
pub const MAX_RUBRIC_ITEMS: usize = 100;
/// Maximum targets added by one request.
pub const MAX_ITEMS: usize = 1_000;

/// A key in a queue's ordered rubric.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RubricItem {
    /// An existing workspace feedback config's key.
    pub feedback_key: String,
    /// Per-queue instructions for this key.
    #[serde(default)]
    pub description: Option<String>,
    /// Explanations of categorical values.
    #[serde(default)]
    pub value_descriptions: Option<BTreeMap<String, String>>,
    /// Explanations of scores.
    #[serde(default)]
    pub score_descriptions: Option<BTreeMap<String, String>>,
    /// Whether completion requires this key.
    #[serde(default)]
    pub is_required: bool,
}

/// Replaceable settings of an annotation queue.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueueSettings {
    /// Unique live name in the workspace.
    pub name: String,
    /// Optional description.
    #[serde(default)]
    pub description: Option<String>,
    /// Instructions shared by all rubric keys.
    #[serde(default)]
    pub rubric_instructions: Option<String>,
    /// Ordered rubric bound to workspace feedback configs.
    #[serde(default)]
    pub rubric_items: Vec<RubricItem>,
    /// Optional dataset for reviewed examples.
    #[serde(default)]
    pub default_dataset_id: Option<DatasetId>,
    /// Reservation lifetime, in seconds.
    #[serde(default = "default_reservation_seconds")]
    pub reservation_seconds: u32,
}

/// Fifteen minutes to review an item.
pub const fn default_reservation_seconds() -> u32 {
    900
}

impl QueueSettings {
    /// Validates size and rubric uniqueness before any write.
    pub fn validate(&self) -> Result<(), ValidationError> {
        check_text("name", &self.name, 256, false)?;
        if !(1..=86_400).contains(&self.reservation_seconds) {
            return Err(ValidationError::new(
                "reservation_seconds",
                "must be 1 to 86400",
            ));
        }
        if self.rubric_items.len() > MAX_RUBRIC_ITEMS {
            return Err(ValidationError::new(
                "rubric_items",
                "must contain at most 100 keys",
            ));
        }
        let mut keys = HashSet::new();
        for item in &self.rubric_items {
            check_text("feedback_key", &item.feedback_key, 256, false)?;
            if !keys.insert(&item.feedback_key) {
                return Err(ValidationError::new(
                    "rubric_items",
                    "feedback keys must be unique",
                ));
            }
        }
        let encoded = serde_json::to_vec(self)
            .map_err(|_| ValidationError::new("body", "settings cannot be encoded"))?;
        if encoded.len() > MAX_SETTINGS_BYTES {
            return Err(ValidationError::new(
                "body",
                "settings must be at most 65536 encoded bytes",
            ));
        }
        // Postgres text and JSONB both reject NUL. Check all optional
        // instructions and map keys/values through their encoded form.
        let value = serde_json::to_value(self)
            .map_err(|_| ValidationError::new("body", "settings cannot be encoded"))?;
        reject_nul(&value)
    }
}

fn reject_nul(value: &serde_json::Value) -> Result<(), ValidationError> {
    match value {
        serde_json::Value::String(text) if text.contains('\0') => {
            Err(ValidationError::new("body", "text must not contain NUL"))
        }
        serde_json::Value::Array(values) => values.iter().try_for_each(reject_nul),
        serde_json::Value::Object(values) => values.iter().try_for_each(|(key, value)| {
            check_text("body", key, MAX_SETTINGS_BYTES, true)?;
            reject_nul(value)
        }),
        _ => Ok(()),
    }
}

/// A bounded string suitable for a Postgres text column.
pub fn check_text(field: &str, text: &str, max: usize, empty: bool) -> Result<(), ValidationError> {
    if (!empty && text.is_empty()) || text.len() > max || text.contains('\0') {
        Err(ValidationError::new(
            field,
            format!("must be {} to {max} bytes without NUL", usize::from(!empty)),
        ))
    } else {
        Ok(())
    }
}

/// Queue progress, including reservations that are still live.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemCounts {
    /// Pending reviews, reserved or available.
    pub pending: u64,
    /// Completed reviews.
    pub completed: u64,
    /// Skipped reviews.
    pub skipped: u64,
    /// Pending items with an unexpired reservation.
    pub reserved: u64,
}

/// A queue with its settings, ordered rubric and progress.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnnotationQueue {
    /// Queue id.
    pub id: AnnotationQueueId,
    /// Settings.
    #[serde(flatten)]
    pub settings: QueueSettings,
    /// Current progress.
    pub item_counts: ItemCounts,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last settings change.
    pub updated_at: Timestamp,
}

/// A run or thread's immutable lookup identity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ItemTarget {
    /// `run` or `thread`.
    pub target_kind: String,
    /// Project in the authenticated workspace.
    pub project_id: ProjectId,
    /// Run id, for a run item.
    #[serde(default)]
    pub run_id: Option<RunId>,
    /// Trace of the run.
    #[serde(default)]
    pub trace_id: Option<TraceId>,
    /// Start time of the run.
    #[serde(default)]
    pub run_start_time: Option<Timestamp>,
    /// Thread name, for a thread item.
    #[serde(default)]
    pub thread_id: Option<String>,
}

/// One review item and its reservation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnnotationItem {
    /// Item id (distinct from the run id).
    pub id: AnnotationItemId,
    /// Owning queue.
    pub queue_id: AnnotationQueueId,
    /// Immutable target.
    #[serde(flatten)]
    pub target: ItemTarget,
    /// `pending`, `completed` or `skipped`.
    pub status: String,
    /// Queue insertion time.
    pub added_at: Timestamp,
    /// Last submitted review.
    pub reviewed_at: Option<Timestamp>,
    /// Reviewer name on that submission.
    pub reviewed_by: Option<String>,
    /// Reviewer holding the reservation.
    pub reserved_by: Option<String>,
    /// Reservation deadline.
    pub reserved_until: Option<Timestamp>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_are_bounded_and_rubric_keys_are_unique() {
        let mut settings: QueueSettings =
            serde_json::from_value(serde_json::json!({"name":"q"})).unwrap();
        settings.validate().unwrap();
        assert_eq!(settings.reservation_seconds, 900);
        settings.reservation_seconds = 0;
        assert_eq!(
            settings.validate().unwrap_err().field,
            "reservation_seconds"
        );
        settings.reservation_seconds = 900;
        settings.rubric_items = vec![
            RubricItem {
                feedback_key: "quality".to_owned(),
                ..RubricItem::default()
            };
            2
        ];
        assert_eq!(settings.validate().unwrap_err().field, "rubric_items");
        settings.rubric_items.clear();
        settings.description = Some("x".repeat(MAX_SETTINGS_BYTES));
        assert_eq!(settings.validate().unwrap_err().field, "body");
        settings.description = Some("bad\0text".to_owned());
        assert_eq!(settings.validate().unwrap_err().field, "body");
        assert!(check_text("reviewer", "", 256, false).is_err());
        assert!(check_text("reviewer", &"é".repeat(129), 256, false).is_err());
    }
}
