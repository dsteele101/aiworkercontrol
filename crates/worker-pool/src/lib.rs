//! A resizable pool of workers that take items off the [`work_queue`] and have
//! an agent carry each one out in its project's repository.
//!
//! For each item a worker:
//!
//! 1. claims it (`open` → `inprogress`);
//! 2. checks out a fresh git worktree on branch `ai/<item>`, beside the
//!    project's repo in `<repo>-worktrees/`, so the user's own checkout and
//!    the other workers are never touched;
//! 3. runs the configured provider's CLI there with a prompt built from the
//!    item and the project's spec files;
//! 4. closes the item with a result file if the agent succeeded and left at
//!    least one commit, and otherwise returns it to `open` to be tried again.
//!
//! Every agent run on an item is a turn, counted in the item's metadata
//! ([`ItemMeta`]). An item that uses up [`PoolConfig::max_turns`] goes to
//! `hold` for manual review, and leaves only through [`Supervisor::resume`].
//!
//! Each provider's plan usage, as its CLI reports it, is checked against
//! [`UsageLimits`] before every run: at the stop level a worker fails over
//! to the next of [`PoolConfig::fallbacks`], or waits, until the window
//! resets or the user calls [`Supervisor::override_stop`].
//!
//! Every run is also recorded in the work history (`history.jsonl`): who
//! ran it, with which model and effort, how long it took, what it used and
//! how it ended. [`Supervisor::history`] summarizes it per item. Each tool
//! call an agent makes goes to a separate command log (`commands.jsonl`),
//! timed from start to end, which [`Supervisor::commands`] reads back.
//!
//! Runs that fail for a reason within the agent's control are evaluated by
//! an agent, which may suggest a lesson for the project's notes file
//! ([`NOTES_FILE`]); [`Supervisor::suggestions`]
//! lists them for the user to accept, reject or comment on.
//!
//! Workers can also be put in research mode ([`Research`]): instead of
//! taking items they study a project, run it and try it out, and report
//! findings, which [`Supervisor::findings`] lists for the user to turn into
//! work items or reject. Each research run is recorded in the work history
//! too, under the project's [`RESEARCH_ITEM`].
//!
//! A project can have duplication protection
//! ([`Project::duplicate_protection`]): the agent first checks whether the
//! repository already has what a new item asks for, and one that would add,
//! fix and improve nothing goes on hold with the reason.
//! [`Supervisor::resume`] overrides that.
//!
//! A project can be mapped ([`Supervisor::map_project`]): an agent splits its
//! codebase into components, with how they depend on each other and a guide
//! to each. Runs on its items are pointed at the guides, and the history
//! notes which ones each run opened.
//!
//! Once a closed item's branch is merged, [`Supervisor::clean_up_merged`]
//! removes its worktree and branch to free the space.

mod agent;
mod balance;
mod commands;
mod error;
mod git;
mod github;
mod history;
mod issues;
mod limits;
mod map;
mod meta;
mod pool;
mod project;
mod prompt;
mod research;
mod status;
mod suggestions;
mod usage;

pub use balance::{Balancing, Scheme};
pub use commands::{CommandRecord, RESULT_LIMIT, SETUP_TOOL, TurnRef, command_key};
pub use error::PoolError;
pub use history::{
    Entry, EventKind, ItemEvent, ItemSummary, MAP_ITEM, QuotaSpend, RESEARCH_ITEM, Stage,
    StageChange, TurnOutcome, TurnReason, TurnRecord, summarize,
};
pub use issues::{IssueOrder, IssueSource};
pub use limits::{ProviderLimits, Span, StopHit, UsageLimits};
pub use map::{
    Component, Dependency, GuideUse, MapHistory, MapRevision, MapView, MappedPull, ProjectMap,
    PullState,
};
pub use meta::ItemMeta;
pub use pool::{
    AUTO_MAP_INTERVAL, BranchOutcome, Cleanup, DEFAULT_MAX_UNREVIEWED_REWORKS, DEFAULT_STALL_AFTER,
    DEFAULT_SUGGESTION_RETENTION, PoolConfig, ReviewChange, Supervisor,
};
pub use project::{DEFAULT_BUILD_JOBS, Project, PullRequests};
pub use research::{
    DEFAULT_FINDINGS_PER_RUN, DEFAULT_MAX_PENDING_FINDINGS, DEFAULT_RESEARCH_FAILURE_PAUSE_MINUTES,
    DEFAULT_RESEARCH_IDLE_PAUSE_MINUTES, DEFAULT_RESEARCH_TIME_LIMIT_MINUTES, FiledIssue, Finding,
    FindingKind, FindingStatus, ProjectFindings, Research, ResearchSpend, Severity,
};
pub use status::{ActiveJob, Activity, PoolSnapshot, WorkerStatus};
pub use suggestions::{
    Author, NOTES_FILE, NotesVersion, ProjectSuggestions, Remark, Suggestion, SuggestionStatus,
};
pub use usage::ProviderUsage;
pub use work_queue::ClaimOrder;
