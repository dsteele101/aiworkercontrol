//! Per-item bookkeeping, kept in the item's `.meta.json` sidecar so it
//! survives restarts and moves with the item between states.

use agent_backend::Provider;
use serde::{Deserialize, Serialize};
use work_queue::{META_SUFFIX, Queue, State, WorkItem};

use crate::PoolError;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// What the pool remembers about one item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemMeta {
    /// The title of the pull request or issue the item was imported from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Agent runs on the item since it was created or last returned from
    /// hold. Every run counts: the first, each rework, each failure.
    #[serde(default)]
    pub turns: u32,
    /// Why the latest run failed, if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Why the item was put on hold, while it is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<String>,
    /// The pull request proposing the item's work, once opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// The pull request's title, as of when it was opened or imported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_title: Option<String>,
    /// The commit last pushed to the pull request. Feedback counts only when
    /// it is on this commit, i.e. given since the last push.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_head: Option<String>,
    /// Feedback waiting to be addressed by a rework run. While set, the item
    /// waits in review for a free worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_rework: Option<String>,
    /// The pushed commit whose feedback was last handed to a rework, so the
    /// same feedback is not acted on twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_head: Option<String>,
    /// When the newest review requesting changes on `answered_head` was
    /// submitted. A later one on the same commit is new feedback, such as a
    /// reviewer asking again after a rework that pushed nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_review_at: Option<String>,
    /// The feedback last handed to a rework on `answered_head`. Different
    /// feedback on the same commit, such as a new comment or a merge
    /// conflict, is not answered yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_feedback: Option<String>,
    /// Reworks queued in a row without a reviewer asking for changes: only
    /// conflicts, bot comments or failing checks. Reset by a review.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unreviewed_reworks: u32,
    /// Whether checks were still running on the pull request's latest commit
    /// when it was last read, so its feedback is waiting for them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ci_running: bool,
    /// The kinds of feedback still standing on an item in review although a
    /// rework already answered them on this commit, so no check will queue
    /// another: a person has to step in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stuck: Option<String>,
    /// The branch on the push remote that holds the pull request's head, when
    /// it is not the item's own `ai/` branch: set for an imported pull
    /// request, which is pushed to without replacing what is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_branch: Option<String>,
    /// The issue the item was imported from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_url: Option<String>,
    /// Whether to tell the issue that an agent picked the item up even though
    /// its project's issue source does not keep issues informed: asked for
    /// when the issue was imported by hand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pickup_note: bool,
    /// Whether the issue was told that an agent picked the item up.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issue_noted: bool,
    /// The provider whose run last pushed to the pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    /// Whether the item is on hold because an agent rejected it as a
    /// duplicate, see [`Project::duplicate_protection`](crate::Project).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub duplicate: bool,
    /// Whether a person overrode such a rejection: the item is then carried
    /// out without the check.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_duplicate: bool,
}

impl ItemMeta {
    /// Reads `item`'s metadata in `state`; an item without any has the
    /// default (no turns yet).
    pub(crate) fn load(queue: &Queue, state: State, item: &WorkItem) -> Result<Self, PoolError> {
        let path = queue.sidecar_path(state, item, META_SUFFIX);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|source| PoolError::BadMeta { path, source })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(PoolError::io("read", path)(e)),
        }
    }

    /// Writes `item`'s metadata in `state`.
    pub(crate) fn save(
        &self,
        queue: &Queue,
        state: State,
        item: &WorkItem,
    ) -> Result<(), PoolError> {
        let path = queue.sidecar_path(state, item, META_SUFFIX);
        // Serializing this plain struct cannot fail.
        let text = serde_json::to_string_pretty(self).unwrap_or_default();
        std::fs::write(&path, text).map_err(PoolError::io("write", path))
    }
}
