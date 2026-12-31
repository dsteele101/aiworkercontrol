//! Research mode in the pool: which workers research and what, one research
//! run, and acting on the user's decisions about its findings.

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_backend::{PlanUsage, Provider};
use work_queue::{State as ItemState, WorkItem};

use super::import::{issue_body, issue_file};
use super::run::cut;
use super::trace::Trace;
use super::worker::{failure_kind, provider_at_fault};
use super::{PoolConfig, Shared, Supervisor, unix_now};
use crate::agent::Halt;
use crate::commands::TurnRef;
use crate::history::{
    Entry, EventKind, RESEARCH_ITEM, TurnOutcome, TurnReason, TurnRecord, window_points,
};
use crate::research::{self, Findings, Known, Report};
use crate::{
    ActiveJob, Activity, FiledIssue, FindingStatus, ItemMeta, PoolError, Project, ProjectFindings,
    ResearchSpend, agent, git, github, issues,
};

/// How much of an unreadable report goes in the error.
const BAD_REPORT_CHARS: usize = 200;

/// How much of a work item's text stands for its title when it has none.
const ITEM_TITLE_CHARS: usize = 160;

/// What a worker does next, as far as research goes.
pub(super) enum Slot {
    /// It is not a research worker: it takes work items.
    Work,
    /// It is a research worker with nothing to research now.
    Wait,
    /// It is a research worker, and this is its run.
    Research(Box<Job>),
}

/// A research run a worker has claimed.
pub(super) struct Job {
    project: Project,
    /// The settings, with the provider chosen for this run.
    config: PoolConfig,
    /// Whether that provider is a fallback rather than the active one.
    fallback: bool,
}

/// What a research run came to.
struct Ran {
    /// New findings it added.
    added: usize,
}

/// A finished run made in a scratch worktree, for the work history: research
/// or mapping, which commit nothing and work no item.
pub(super) struct ScratchRun<'a> {
    pub project: &'a Project,
    /// The item it is recorded under.
    pub item: &'static str,
    pub reason: TurnReason,
    pub config: &'a PoolConfig,
    pub fallback: bool,
    pub refunded: bool,
    pub findings: Option<u32>,
    /// Why it failed, if it did.
    pub error: Option<&'a PoolError>,
    pub started_at: u64,
    pub elapsed: Duration,
    pub quota_before: Option<PlanUsage>,
}

/// The final message of a run made in a scratch worktree by `provider`'s
/// agent, or why the run failed.
pub(super) fn concluded(outcome: &agent::Outcome, provider: Provider) -> Result<String, PoolError> {
    match outcome.halted {
        Some(Halt::Limit) => return Err(PoolError::ProviderLimit(provider.label())),
        Some(Halt::TimeLimit(limit)) => return Err(PoolError::TimeLimit(limit.as_secs() / 60)),
        None => {}
    }
    if outcome.succeeded() {
        return Ok(outcome.summary().unwrap_or_default().to_string());
    }
    Err(PoolError::AgentFailed(if outcome.stalled {
        "stalled: no output and next to no CPU use".to_string()
    } else {
        outcome
            .summary()
            .filter(|s| !s.is_empty())
            .unwrap_or(&outcome.stderr_tail)
            .to_string()
    }))
}

impl Supervisor {
    /// Every project's research findings waiting for a decision, those
    /// opened as issues, and the rejected ones still kept, for projects that
    /// have any. Rejections past the retention time are forgotten first.
    pub fn findings(&self) -> Result<Vec<ProjectFindings>, PoolError> {
        let mut all = Vec::new();
        for project in self.config().projects {
            let listed = self.shared.view_findings(&project.name, |findings| {
                let of = |status| {
                    findings
                        .findings
                        .iter()
                        .filter(move |f| f.status == status)
                        .cloned()
                };
                let mut open: Vec<_> = of(FindingStatus::Pending).collect();
                open.sort_by_key(|f| (f.severity, f.created_at));
                let newest_first = |status| {
                    let mut list: Vec<_> = of(status).collect();
                    list.sort_by_key(|f| std::cmp::Reverse(f.decided_at));
                    list
                };
                ProjectFindings {
                    project: project.name.clone(),
                    open,
                    rejected: newest_first(FindingStatus::Rejected),
                    filed: newest_first(FindingStatus::Filed),
                    left: newest_first(FindingStatus::LeftAsIssue),
                    accepted: of(FindingStatus::Accepted).count(),
                }
            })?;
            let any = !listed.open.is_empty()
                || !listed.rejected.is_empty()
                || !listed.filed.is_empty()
                || !listed.left.is_empty()
                || listed.accepted > 0;
            if any {
                all.push(listed);
            }
        }
        Ok(all)
    }

    /// Turns finding `id` of `project` into an open work item, with the
    /// user's `comment`, if any, as direction for the worker, and returns
    /// the item.
    pub fn accept_finding(
        &self,
        project: &str,
        id: u32,
        comment: &str,
    ) -> Result<WorkItem, PoolError> {
        let project = self.named_project(project)?;
        let queue = &self.shared.queue;
        let item = self.shared.with_findings(&project.name, |findings| {
            let finding = findings.find_mut(id)?;
            // One opened as an issue becomes that issue's item instead.
            if !matches!(
                finding.status,
                FindingStatus::Pending | FindingStatus::Rejected
            ) {
                return Err(PoolError::FindingState(id));
            }
            let (file, body) = research::work_item(&project.name, finding, comment);
            let item = WorkItem::new(&project.name, &file);
            queue.add(ItemState::Open, &item, &body)?;
            finding.status = FindingStatus::Accepted;
            finding.decided_at = Some(unix_now());
            finding.item = Some(file);
            Ok(item)
        })?;
        self.shared.touched();
        Ok(item)
    }

    /// Opens finding `id` of `project` as an issue in the project's GitHub
    /// repository (see [`Project::issue_repo`]), with the user's `comment`,
    /// if any, as a note, and returns the issue. The finding then waits for
    /// [`Supervisor::queue_filed_finding`] or
    /// [`Supervisor::leave_filed_finding`].
    pub async fn file_finding(
        &self,
        project: &str,
        id: u32,
        comment: &str,
    ) -> Result<FiledIssue, PoolError> {
        let project = self.named_project(project)?;
        let repo = project
            .issue_repo()
            .ok_or_else(|| PoolError::NoIssueRepo(project.name.clone()))?;
        let key = (project.name.clone(), id);
        if !self.shared.lock().filing.insert(key.clone()) {
            return Err(PoolError::FindingState(id));
        }
        let filed = self.filed(&project, &repo, id, comment).await;
        self.shared.lock().filing.remove(&key);
        if filed.is_ok() {
            self.shared.changed();
        }
        filed
    }

    async fn filed(
        &self,
        project: &Project,
        repo: &str,
        id: u32,
        comment: &str,
    ) -> Result<FiledIssue, PoolError> {
        let open = |status| matches!(status, FindingStatus::Pending | FindingStatus::Rejected);
        let (title, body) = self.shared.with_findings(&project.name, |findings| {
            let finding = findings.find_mut(id)?;
            if !open(finding.status) {
                return Err(PoolError::FindingState(id));
            }
            Ok(research::issue(finding, comment))
        })?;
        let gh = github::program(self.config().cli_dir.as_deref());
        let issue = github::create_issue(&gh, repo, &title, &body).await?;
        self.shared.with_findings(&project.name, |findings| {
            let finding = findings.find_mut(id)?;
            finding.status = FindingStatus::Filed;
            finding.decided_at = Some(unix_now());
            finding.issue = Some(issue.clone());
            Ok(())
        })?;
        Ok(issue)
    }

    /// Adds the issue finding `id` of `project` was opened as to the
    /// project's open work items, as the issue source would, and returns the
    /// item. If that issue is in the queue already, the finding is tied to
    /// that item instead.
    pub fn queue_filed_finding(&self, project: &str, id: u32) -> Result<WorkItem, PoolError> {
        let project = self.named_project(project)?;
        let queue = &self.shared.queue;
        let (item, added, url) = self.shared.with_findings(&project.name, |findings| {
            let finding = findings.find_mut(id)?;
            let issue = match (&finding.status, &finding.issue) {
                (FindingStatus::Filed | FindingStatus::LeftAsIssue, Some(issue)) => issue.clone(),
                _ => return Err(PoolError::FindingState(id)),
            };
            let file = issue_file(issue.number);
            let item = WorkItem::new(&project.name, &file);
            let mut known = false;
            for state in ItemState::ALL {
                known |= queue.list(state)?.contains(&item);
            }
            if !known {
                let body = issue_body(issue.number, &finding.title, &issue.url, &finding.detail);
                queue.add(ItemState::Open, &item, &body)?;
                let saved = ItemMeta {
                    title: Some(finding.title.clone()),
                    issue_url: Some(issue.url.clone()),
                    ..ItemMeta::default()
                }
                .save(queue, ItemState::Open, &item);
                if let Err(e) = saved {
                    // Leave nothing behind that would block a retry.
                    let _ = std::fs::remove_file(queue.path(ItemState::Open, &item));
                    return Err(e);
                }
            }
            finding.status = FindingStatus::Accepted;
            finding.decided_at = Some(unix_now());
            finding.item = Some(file);
            Ok((item, !known, issue.url))
        })?;
        if added {
            self.shared.record(&item, EventKind::Imported, Some(url));
        }
        self.shared.touched();
        Ok(item)
    }

    /// Leaves the issue finding `id` of `project` was opened as for others:
    /// no work item is made of it, and the issue source does not bring it
    /// in. [`Supervisor::queue_filed_finding`] still can.
    pub fn leave_filed_finding(&self, project: &str, id: u32) -> Result<(), PoolError> {
        self.decide_finding(
            project,
            id,
            FindingStatus::Filed,
            FindingStatus::LeftAsIssue,
        )
    }

    /// Turns finding `id` of `project` down. It is kept for the suggestion
    /// retention time, and [`Supervisor::restore_finding`] brings it back.
    pub fn reject_finding(&self, project: &str, id: u32) -> Result<(), PoolError> {
        self.decide_finding(project, id, FindingStatus::Pending, FindingStatus::Rejected)
    }

    /// Makes a rejected finding pending again.
    pub fn restore_finding(&self, project: &str, id: u32) -> Result<(), PoolError> {
        self.decide_finding(project, id, FindingStatus::Rejected, FindingStatus::Pending)
    }

    fn decide_finding(
        &self,
        project: &str,
        id: u32,
        from: FindingStatus,
        to: FindingStatus,
    ) -> Result<(), PoolError> {
        self.named_project(project)?;
        self.shared.with_findings(project, |findings| {
            let finding = findings.find_mut(id)?;
            if finding.status != from {
                return Err(PoolError::FindingState(id));
            }
            finding.status = to;
            finding.decided_at = (to != FindingStatus::Pending).then(unix_now);
            Ok(())
        })?;
        self.shared.changed();
        Ok(())
    }
}

impl Supervisor {
    /// What research runs started at `since` (Unix seconds) or later spent
    /// of each provider's plan, for the providers that ran any.
    pub fn research_spend(&self, since: u64) -> Result<Vec<ResearchSpend>, PoolError> {
        Ok(research_spend(&self.shared.ledger.load()?, since))
    }
}

/// [`Supervisor::research_spend`] over the ledger's `entries`.
fn research_spend(entries: &[Entry], since: u64) -> Vec<ResearchSpend> {
    let mut spend: Vec<ResearchSpend> = Vec::new();
    for entry in entries {
        let Entry::Turn(run) = entry else { continue };
        if run.started_at < since {
            continue;
        }
        let index = match spend.iter().position(|s| s.provider == run.provider) {
            Some(index) => index,
            None => {
                spend.push(ResearchSpend::new(run.provider));
                spend.len() - 1
            }
        };
        let s = &mut spend[index];
        let weekly = window_points(
            run.quota_before.as_ref().and_then(|u| u.weekly),
            run.quota_after.as_ref().and_then(|u| u.weekly),
        );
        s.all_weekly_points += weekly;
        if run.reason != TurnReason::Research {
            continue;
        }
        s.runs += 1;
        s.failed += u32::from(run.outcome == TurnOutcome::Failed);
        s.findings += run.findings.unwrap_or(0);
        s.agent_s += run.duration_ms / 1000;
        s.cost_micro_usd += run.metrics.cost_micro_usd.unwrap_or(0);
        s.weekly_points += weekly;
        s.session_points += window_points(
            run.quota_before.as_ref().and_then(|u| u.session),
            run.quota_after.as_ref().and_then(|u| u.session),
        );
    }
    spend.retain(|s| s.runs > 0);
    spend.sort_by_key(|s| s.provider.label());
    spend
}

/// The stand-in work item for worker `id`'s research runs on `project`: it
/// names their worktree and log, one per worker so two workers can research
/// one project at once. Hidden, so it can never be a real item's name. The
/// runs are recorded in the history and the command log under
/// [`RESEARCH_ITEM`].
fn research_item(project: &Project, id: usize) -> WorkItem {
    WorkItem::new(&project.name, format!("{RESEARCH_ITEM}-{}", id + 1))
}

/// Where an item in `state` is, as the research prompt says it.
fn state_words(state: ItemState) -> &'static str {
    match state {
        ItemState::Open => "queued",
        ItemState::InProgress => "under way",
        ItemState::InReview => "in review",
        ItemState::Hold => "on hold",
        ItemState::Closed => "done",
    }
}

impl Shared {
    fn research_dir(&self) -> PathBuf {
        self.queue.root().join("research")
    }

    /// Reads `project`'s saved findings with `f`. Rejections past the
    /// retention time are forgotten first.
    fn view_findings<T>(
        &self,
        project: &str,
        f: impl FnOnce(&Findings) -> T,
    ) -> Result<T, PoolError> {
        let _held = self
            .research_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = self.research_dir();
        let mut findings = Findings::load(&dir, project)?;
        let retention = self.config.borrow().suggestion_retention.as_secs();
        if findings.purge_rejected(retention, unix_now()) {
            findings.save(&dir, project)?;
        }
        Ok(f(&findings))
    }

    /// The numbers of the issues `project`'s findings were opened as that
    /// are not for the issue source to bring in: those waiting for the
    /// user's word, and those left for others.
    pub(super) fn issues_held_by_findings(
        &self,
        project: &str,
    ) -> Result<BTreeSet<u64>, PoolError> {
        self.view_findings(project, Findings::held_issues)
    }

    /// Runs `f` on `project`'s saved findings, then saves them if there are
    /// any. Nothing is saved if `f` fails. Rejections past the retention
    /// time are forgotten first.
    pub(super) fn with_findings<T>(
        &self,
        project: &str,
        f: impl FnOnce(&mut Findings) -> Result<T, PoolError>,
    ) -> Result<T, PoolError> {
        let _held = self
            .research_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = self.research_dir();
        let mut findings = Findings::load(&dir, project)?;
        let retention = self.config.borrow().suggestion_retention.as_secs();
        let purged = findings.purge_rejected(retention, unix_now());
        let result = f(&mut findings)?;
        // Without a file there is nothing worth creating.
        if purged || !findings.findings.is_empty() {
            findings.save(&dir, project)?;
        }
        Ok(result)
    }

    /// Whether worker `id` researches, and if so what it should do now: run
    /// on the next active project in turn that has room for more findings, with the
    /// provider the limits and balancing pick, or wait.
    pub(super) fn research_slot(&self, id: usize) -> Slot {
        let config = self.config.borrow().clone();
        if !config.research.is_research_worker(id, config.workers) {
            return Slot::Work;
        }
        let backing_off = self
            .lock()
            .research_backoff
            .get(&id)
            .is_some_and(|until| Instant::now() < *until);
        if backing_off {
            return Slot::Wait;
        }
        let candidates: Vec<&Project> = config
            .projects
            .iter()
            .filter(|p| {
                p.active
                    && config
                        .research
                        .project
                        .as_ref()
                        .is_none_or(|n| *n == p.name)
            })
            .collect();
        let max_pending = config.research.max_pending.max(1);
        let start = self.lock().research_next;
        for offset in 0..candidates.len() {
            let project = candidates[(start + offset) % candidates.len()];
            let room = self
                .view_findings(&project.name, |f| f.pending() < max_pending)
                .unwrap_or(false);
            if !room {
                continue;
            }
            let Some(pick) = self.pick(&config, None) else {
                return Slot::Wait;
            };
            let mut state = self.lock();
            state.research_next = start + offset + 1;
            state.picker.commit(&pick, &config.balancing);
            drop(state);
            return Slot::Research(Box::new(Job {
                project: project.clone(),
                fallback: pick.fallback,
                config: PoolConfig {
                    provider: pick.config,
                    ..config.clone()
                },
            }));
        }
        Slot::Wait
    }

    /// Carries out a research run for worker `id`, saves what it found,
    /// records the run in the work history, and throws its worktree away. A
    /// failure is shown on the dashboard; it, or a run that found nothing
    /// new, keeps the worker from researching for a while. As for an item,
    /// a fallback that fails the run is set aside, and neither that nor a
    /// run stopped at its provider's stop level keeps the worker waiting:
    /// it was the provider's doing, not the research's.
    pub(super) async fn research(self: &Arc<Self>, id: usize, job: Job) {
        let Job {
            project,
            config,
            fallback,
        } = job;
        let item = research_item(&project, id);
        let provider = config.provider.provider;
        self.set_activity(
            id,
            Activity::Working(Box::new(ActiveJob {
                item: item.clone(),
                research: true,
                provider,
                model: config.provider.model.clone().unwrap_or_default(),
                effort: config.provider.effort.clone().unwrap_or_default(),
                started: SystemTime::now(),
                events: VecDeque::new(),
                last_event: SystemTime::now(),
                status: None,
                background: Vec::new(),
                background_since: None,
            })),
        );
        let started_at = unix_now();
        let clock = Instant::now();
        let quota_before = self.lock().usage.get(&provider).cloned();
        let trace = Mutex::new(Trace::default());
        let result = self
            .researched(id, &item, &project, &config, &trace, started_at)
            .await;
        let trace = trace.into_inner().unwrap_or_else(PoisonError::into_inner);
        let research = &config.research;
        let mut refunded = false;
        let pause = match &result {
            Ok(Ran { added: 0 }) => Some(research.idle_pause()),
            Ok(_) => None,
            Err(e) => {
                self.lock().last_error = Some(format!("research on {}: {e}", project.name));
                let halted = matches!(e, PoolError::ProviderLimit(_));
                let set_aside = fallback && !halted && provider_at_fault(e);
                if set_aside {
                    self.suspend(provider, &e.to_string());
                }
                refunded = halted || set_aside;
                (!refunded).then(|| research.failure_pause())
            }
        };
        if let Some(pause) = pause.filter(|p| !p.is_zero()) {
            self.lock()
                .research_backoff
                .insert(id, Instant::now() + pause);
        }
        self.record_scratch_run(
            ScratchRun {
                project: &project,
                item: RESEARCH_ITEM,
                reason: TurnReason::Research,
                config: &config,
                fallback,
                refunded,
                findings: result
                    .as_ref()
                    .ok()
                    .map(|ran| u32::try_from(ran.added).unwrap_or(u32::MAX)),
                error: result.as_ref().err(),
                started_at,
                elapsed: clock.elapsed(),
                quota_before,
            },
            trace,
        );
        // The worktree is scratch; one left behind is replaced next time.
        let _ = git::remove_worktree(&project.repo, &project.worktree_path(&item)).await;
        self.set_activity(id, Activity::Idle);
    }

    /// Records a run made in a scratch worktree in the work history.
    pub(super) fn record_scratch_run(&self, run: ScratchRun<'_>, trace: Trace) {
        let provider = &run.config.provider;
        let quota_after = self.lock().usage.get(&provider.provider).cloned();
        let non_empty =
            |s: &Option<String>| s.as_deref().filter(|s| !s.is_empty()).map(str::to_string);
        let mut metrics = trace.metrics;
        metrics.models.clear();
        self.record_entry(&Entry::Turn(Box::new(TurnRecord {
            project: run.project.name.clone(),
            item: run.item.to_string(),
            turn: 1,
            reason: run.reason,
            feedback: Vec::new(),
            feedback_text: None,
            reassessed: false,
            reassessment: None,
            provider: provider.provider,
            fallback: run.fallback,
            model_requested: non_empty(&provider.model),
            model_reason: None,
            models: trace.models.into_iter().collect(),
            effort: non_empty(&provider.effort),
            queued_at: None,
            started_at: run.started_at,
            ended_at: run.started_at + run.elapsed.as_secs(),
            duration_ms: u64::try_from(run.elapsed.as_millis()).unwrap_or(u64::MAX),
            agent_ms: trace.agent_ms,
            outcome: if run.error.is_some() {
                TurnOutcome::Failed
            } else {
                TurnOutcome::Reported
            },
            failure: run
                .error
                .map(|e| failure_kind(e, trace.stalled).to_string()),
            error: run.error.map(ToString::to_string),
            stalled: trace.stalled,
            refunded: run.refunded,
            metrics,
            tool_calls: trace.tool_calls,
            commits: 0,
            findings: run.findings,
            guide: None,
            lines_added: None,
            lines_removed: None,
            files_changed: None,
            quota_before: run.quota_before,
            quota_after,
            backfilled: false,
        })));
    }

    /// One research run on `project` as `item`, started at `started_at`.
    async fn researched(
        &self,
        id: usize,
        item: &WorkItem,
        project: &Project,
        config: &PoolConfig,
        trace: &Mutex<Trace>,
        started_at: u64,
    ) -> Result<Ran, PoolError> {
        let worktree = project.worktree_path(item);
        git::prepare_scratch_worktree(&project.repo, &project.base_ref, &worktree).await?;
        let known = self.known(project).await?;
        let research = &config.research;
        let prompt = research::prompt(project, research, &known)?;
        let turn = TurnRef {
            project: project.name.clone(),
            item: RESEARCH_ITEM.to_string(),
            issue: None,
            turn: 1,
            turn_started_at: started_at,
            provider: config.provider.provider,
            model: config.provider.model.clone().filter(|m| !m.is_empty()),
        };
        let log = project.log_path(item);
        let outcome = self
            .run_agent(
                id,
                item,
                project,
                config,
                &prompt,
                &worktree,
                true,
                &log,
                trace,
                turn,
                research.time_limit(),
            )
            .await?;
        trace.lock().unwrap_or_else(PoisonError::into_inner).stalled = outcome.stalled;
        let message = concluded(&outcome, config.provider.provider)?;
        let report = Report::parse(&message).ok_or_else(|| {
            PoolError::BadAnswer(format!(
                "no findings report: {}",
                cut(message.trim(), BAD_REPORT_CHARS)
            ))
        })?;
        // What the agent should have left out is left out here too, as far
        // as the titles tell.
        let found = report
            .findings
            .into_iter()
            .filter(|f| known.covering(&f.title).is_none())
            .take(research.findings_per_run.max(1))
            .collect();
        let found_by = config.provider.provider.label();
        let added =
            self.with_findings(&project.name, |f| Ok(f.add(found, found_by, unix_now())))?;
        self.changed();
        Ok(Ran { added })
    }

    /// What is already known about `project`: its findings, its work items
    /// in every state (those not yet done first, then the newest done), and
    /// the open issues in its tracker. An issue tracker that cannot be read
    /// is left out rather than holding the research up.
    async fn known(&self, project: &Project) -> Result<Known, PoolError> {
        let findings = self.view_findings(&project.name, |f| f.findings.clone())?;
        let mut items = Vec::new();
        for state in [
            ItemState::Open,
            ItemState::InProgress,
            ItemState::InReview,
            ItemState::Hold,
            ItemState::Closed,
        ] {
            let mut listed: Vec<(u64, String)> = self
                .queue
                .list(state)?
                .into_iter()
                .filter(|i| i.project == project.name)
                .map(|i| {
                    let path = self.queue.path(state, &i);
                    let age = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs());
                    (age, self.item_title(state, &i))
                })
                .collect();
            listed.sort_by_key(|(age, _)| std::cmp::Reverse(*age));
            items.extend(
                listed
                    .into_iter()
                    .map(|(_, title)| (state_words(state), title)),
            );
        }
        let mut issues = match &project.issues {
            Some(source) => issues::fetch_open(source)
                .await
                .map(|open| {
                    open.into_iter()
                        .map(|i| (i.number, i.title))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };
        issues.sort_by_key(|(number, _)| std::cmp::Reverse(*number));
        Ok(Known {
            findings,
            items,
            issues,
        })
    }

    /// An item's title: the title of what it was imported from, else the
    /// first line of its text, else its file name.
    fn item_title(&self, state: ItemState, item: &WorkItem) -> String {
        ItemMeta::load(&self.queue, state, item)
            .ok()
            .and_then(|m| m.title)
            .or_else(|| {
                let text = self.queue.read(state, item).ok()?;
                let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
                Some(cut(line, ITEM_TITLE_CHARS))
            })
            .unwrap_or_else(|| item.file.clone())
    }
}
