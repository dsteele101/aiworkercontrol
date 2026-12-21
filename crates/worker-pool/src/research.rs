//! Research mode: workers that study a project instead of carrying out work
//! items.
//!
//! A research worker checks out the project's base in a scratch worktree,
//! reads the code, builds and runs the application and tries it out, then
//! reports what it found: bugs, rough edges, missing tests, ideas. Each
//! finding is kept, apart from the suggestions for the agent instructions,
//! in `research/<project>.json` in the work directory. A person accepts a
//! finding, which turns it into an open work item for the other workers, or
//! rejects it.

mod findings;
mod prompt;

use std::collections::BTreeMap;
use std::time::Duration;

use agent_backend::Provider;
use serde::{Deserialize, Serialize};

pub(crate) use findings::{Findings, issue, work_item};
pub(crate) use prompt::{Known, Report, build as prompt};

/// How many of the workers research, what they are told, and how far they
/// may go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Research {
    /// How many workers research rather than take work items. The rest of
    /// the pool works as usual; at most every worker researches.
    #[serde(default)]
    pub workers: usize,
    /// The project to research; every configured project in turn when
    /// `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// What the user wants the research on every project to look at, added
    /// to the prompt.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    /// What the user wants the research on one project to look at, by
    /// project name, added to the prompt after [`Research::instructions`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub focus: BTreeMap<String, String>,
    /// How long a research run may take, in minutes, before it is stopped;
    /// 0 for no limit.
    #[serde(default = "default_time_limit")]
    pub time_limit_minutes: u32,
    /// The most findings one research run may report.
    #[serde(default = "default_findings_per_run")]
    pub findings_per_run: usize,
    /// Findings waiting for a decision at which a project is no longer
    /// researched, so research does not run ahead of the person reading it.
    #[serde(default = "default_max_pending")]
    pub max_pending: usize,
    /// How long, in minutes, a research worker waits after a failed run
    /// before it tries again, so a run that cannot succeed does not burn
    /// through plan usage.
    #[serde(default = "default_failure_pause")]
    pub failure_pause_minutes: u32,
    /// How long, in minutes, a research worker waits after a run that found
    /// nothing new, so a project already well covered is not researched
    /// over and over.
    #[serde(default = "default_idle_pause")]
    pub idle_pause_minutes: u32,
}

/// The default for [`Research::time_limit_minutes`].
pub const DEFAULT_RESEARCH_TIME_LIMIT_MINUTES: u32 = 90;
/// The default for [`Research::findings_per_run`].
pub const DEFAULT_FINDINGS_PER_RUN: usize = 8;
/// The default for [`Research::max_pending`].
pub const DEFAULT_MAX_PENDING_FINDINGS: usize = 20;
/// The default for [`Research::failure_pause_minutes`].
pub const DEFAULT_RESEARCH_FAILURE_PAUSE_MINUTES: u32 = 10;
/// The default for [`Research::idle_pause_minutes`].
pub const DEFAULT_RESEARCH_IDLE_PAUSE_MINUTES: u32 = 30;

fn default_time_limit() -> u32 {
    DEFAULT_RESEARCH_TIME_LIMIT_MINUTES
}

fn default_findings_per_run() -> usize {
    DEFAULT_FINDINGS_PER_RUN
}

fn default_max_pending() -> usize {
    DEFAULT_MAX_PENDING_FINDINGS
}

fn default_failure_pause() -> u32 {
    DEFAULT_RESEARCH_FAILURE_PAUSE_MINUTES
}

fn default_idle_pause() -> u32 {
    DEFAULT_RESEARCH_IDLE_PAUSE_MINUTES
}

impl Default for Research {
    fn default() -> Self {
        Self {
            workers: 0,
            project: None,
            instructions: String::new(),
            focus: BTreeMap::new(),
            time_limit_minutes: DEFAULT_RESEARCH_TIME_LIMIT_MINUTES,
            findings_per_run: DEFAULT_FINDINGS_PER_RUN,
            max_pending: DEFAULT_MAX_PENDING_FINDINGS,
            failure_pause_minutes: DEFAULT_RESEARCH_FAILURE_PAUSE_MINUTES,
            idle_pause_minutes: DEFAULT_RESEARCH_IDLE_PAUSE_MINUTES,
        }
    }
}

impl Research {
    /// Whether worker `id` (from 0) of a pool of `workers` researches: the
    /// highest-numbered ones do, so lowering the count hands back the last
    /// workers first.
    ///
    /// ```
    /// use worker_pool::Research;
    ///
    /// let research = Research { workers: 2, ..Research::default() };
    /// assert!(!research.is_research_worker(0, 3));
    /// assert!(research.is_research_worker(1, 3));
    /// assert!(research.is_research_worker(2, 3));
    /// ```
    pub fn is_research_worker(&self, id: usize, workers: usize) -> bool {
        id >= workers.saturating_sub(self.workers)
    }

    /// The user's focus for `project`, if they gave one.
    pub fn focus_for(&self, project: &str) -> &str {
        self.focus.get(project).map_or("", |f| f.trim())
    }

    /// How long a run may take, if it is limited.
    pub(crate) fn time_limit(&self) -> Option<Duration> {
        (self.time_limit_minutes > 0)
            .then(|| Duration::from_secs(u64::from(self.time_limit_minutes) * 60))
    }

    pub(crate) fn failure_pause(&self) -> Duration {
        Duration::from_secs(u64::from(self.failure_pause_minutes) * 60)
    }

    pub(crate) fn idle_pause(&self) -> Duration {
        Duration::from_secs(u64::from(self.idle_pause_minutes) * 60)
    }
}

/// How much a finding matters. Read leniently: a missing, empty or unknown
/// severity is [`Severity::Medium`], so one odd value from an agent does not
/// lose its whole report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Data loss, a crash in a main path, a security hole, or a main
    /// feature that does not work at all.
    Critical,
    /// A real problem many users would run into, with no easy way around.
    High,
    /// A problem worth fixing that has a way around or affects fewer users.
    #[default]
    Medium,
    /// Polish: a small annoyance or a nice-to-have.
    Low,
}

impl Severity {
    /// Every severity, most severe first.
    pub const ALL: [Severity; 4] = [Self::Critical, Self::High, Self::Medium, Self::Low];

    /// The severity as the dashboard shows it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

impl<'de> Deserialize<'de> for Severity {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Option::<String>::deserialize(deserializer)?.unwrap_or_default();
        let text = text.trim();
        Ok(Self::ALL
            .into_iter()
            .find(|s| s.label().eq_ignore_ascii_case(text))
            .unwrap_or_default())
    }
}

/// What kind of thing a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// Something that does not work as it should.
    Bug,
    /// Something that works but is confusing or awkward to use.
    Usability,
    /// Slowness or waste.
    Performance,
    /// Crashes, flakiness or poor error handling.
    Reliability,
    /// Behavior without tests that should have them.
    Tests,
    /// Missing or wrong documentation.
    Docs,
    /// A capability worth adding.
    Feature,
    /// Anything else.
    #[serde(other)]
    Other,
}

impl FindingKind {
    /// The kind as the dashboard shows it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Usability => "usability",
            Self::Performance => "performance",
            Self::Reliability => "reliability",
            Self::Tests => "tests",
            Self::Docs => "docs",
            Self::Feature => "feature",
            Self::Other => "other",
        }
    }
}

/// Where a finding stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    /// Waiting for a decision.
    Pending,
    /// Turned into a work item.
    Accepted,
    /// Turned down. Kept for the suggestion retention time, so the user can
    /// change their mind, and so later research does not report it again.
    Rejected,
    /// Opened as an issue against the project, waiting for the user to say
    /// whether the workers take it on.
    Filed,
    /// Opened as an issue and left there for others: the workers do not
    /// take it, and the project's issue source does not bring it in.
    LeftAsIssue,
}

/// The issue a finding was opened as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiledIssue {
    /// The issue's number in its repository.
    pub number: u64,
    /// Its link.
    pub url: String,
}

/// One thing a research run found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// The finding's number, unique within its project.
    pub id: u32,
    /// A one-line summary.
    pub title: String,
    /// What kind of thing it is.
    pub kind: FindingKind,
    /// How much it matters; medium for findings saved before severities.
    #[serde(default)]
    pub severity: Severity,
    /// What is wrong or missing, why it matters, and what to do about it.
    pub detail: String,
    /// How the agent saw it: steps, commands and their output, file paths.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub evidence: String,
    /// The provider whose agent found it, as its label.
    pub found_by: String,
    /// When it was found, in Unix seconds.
    pub created_at: u64,
    /// Where it stands.
    pub status: FindingStatus,
    /// When it was accepted, rejected, opened as an issue or left there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<u64>,
    /// The work item it became, as `file`, once accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// The issue it was opened as, if it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<FiledIssue>,
}

/// A project's research findings, as the dashboard shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectFindings {
    /// The project.
    pub project: String,
    /// The findings waiting for a decision, most severe first, then oldest
    /// first.
    pub open: Vec<Finding>,
    /// The rejected ones still within the retention time, newest first.
    pub rejected: Vec<Finding>,
    /// Those opened as issues and waiting for the user to say whether the
    /// workers take them on, newest first.
    pub filed: Vec<Finding>,
    /// Those opened as issues and left there, newest first.
    pub left: Vec<Finding>,
    /// How many have been turned into work items.
    pub accepted: usize,
}

/// What research runs spent of one provider's plan over a period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResearchSpend {
    /// The provider.
    pub provider: Provider,
    /// Research runs started in the period.
    pub runs: u32,
    /// Those that failed.
    pub failed: u32,
    /// New findings they reported.
    pub findings: u32,
    /// How long they took, in seconds.
    pub agent_s: u64,
    /// Cost the CLI reported, in millionths of a US dollar.
    pub cost_micro_usd: u64,
    /// Points of the session window they used. Providers report usage for
    /// the whole plan, so with other runs going at the same time these are
    /// upper bounds.
    pub session_points: u32,
    /// Points of the weekly window they used.
    pub weekly_points: u32,
    /// Points of the weekly window every run on the provider used in the
    /// period, research included, to set the research against.
    pub all_weekly_points: u32,
}

impl ResearchSpend {
    pub(crate) fn new(provider: Provider) -> Self {
        Self {
            provider,
            runs: 0,
            failed: 0,
            findings: 0,
            agent_s: 0,
            cost_micro_usd: 0,
            session_points: 0,
            weekly_points: 0,
            all_weekly_points: 0,
        }
    }
}
