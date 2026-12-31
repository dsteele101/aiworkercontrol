//! One agent run on an item: a first attempt in a fresh worktree, or a
//! rework of a pull request in the worktree it came from.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use agent_backend::{Job, Provider};
use work_queue::{State as ItemState, WorkItem};

use super::trace::Trace;
use super::worker::PR_LINE;
use super::{PoolConfig, Shared, unix_now};
use crate::agent::Halt;
use crate::commands::{self, Tracker, TurnRef};
use crate::history::{REASSESSMENT_LIMIT, feedback_kinds};
use crate::{ItemMeta, PoolError, Project, PullRequests, agent, git, github, prompt};

/// Which kind of run an item gets.
#[derive(Debug, Clone)]
pub(super) enum Kind {
    /// A first attempt, or a retry, in a fresh worktree from the base.
    New,
    /// Addressing feedback on the open pull request, in the item's worktree.
    Rework {
        /// The pull request.
        pr_url: String,
        /// The commit last pushed to it; the rework must add to it.
        pushed_head: String,
        /// What reviewers or CI asked for.
        feedback: String,
        /// Whether the item has used enough turns that the agent should step
        /// back and reassess all the feedback so far before acting.
        reassess: bool,
        /// The pull request's branch on the push remote, if it is not the
        /// item's own: then the rework starts from it and adds to it.
        remote_branch: Option<String>,
    },
}

/// How a successful run leaves the item.
#[derive(Debug)]
pub(super) enum Finish {
    /// Done: the project does not publish pull requests.
    Close { report: String },
    /// Pushed to an open pull request: waits for review.
    Review {
        report: String,
        pr_url: String,
        /// The pull request's title when this run opened it; `None` for a
        /// rework, which leaves the recorded one as is.
        pr_title: Option<String>,
        head: String,
    },
    /// Committed but not published: needs a person.
    Hold { report: String, reason: String },
    /// Not carried out: the agent found the work done already. Needs a person
    /// to override that or close the item.
    Reject { report: String, reason: String },
}

/// `text` cut to at most `limit` characters, marked when anything was left out.
pub(super) fn cut(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// Brings a rework's worktree up to its pull request's branch, just fetched,
/// and checks that it then holds `pushed_head`, the head the feedback is
/// about. Commits the worktree has that never reached the pull request (a
/// push that failed) are merged with it. Returns why the rework cannot go
/// ahead, if it cannot: the merge conflicts or cannot be made, or the head is
/// not on the branch.
async fn catch_up(worktree: &Path, pushed_head: &str) -> Result<Option<String>, PoolError> {
    match git::merge_fetched(worktree).await {
        Ok(true) => {}
        Ok(false) => {
            return Ok(Some(
                "its worktree has commits that were never pushed, and they conflict with the \
                 pull request's branch"
                    .to_string(),
            ));
        }
        Err(e) => {
            return Ok(Some(format!(
                "its branch cannot be brought up to the pull request's: {e}"
            )));
        }
    }
    if !git::contains(worktree, pushed_head).await? {
        return Ok(Some(format!(
            "its branch does not contain the pull request's head {pushed_head}"
        )));
    }
    Ok(None)
}

/// Pushes a rework to `pr_branch`, the pull request's branch, without
/// replacing anything on it. When others pushed to it during the run, their
/// commits are merged into the rework's and it is pushed again; when they
/// conflict, nothing is pushed. Returns whether there was such a merge.
async fn push_rework(
    repo: &Path,
    pr: &PullRequests,
    worktree: &Path,
    branch: &str,
    pr_branch: &str,
) -> Result<bool, PoolError> {
    let Err(rejected) = git::push_ahead(worktree, &pr.push_remote, branch, pr_branch).await else {
        return Ok(false);
    };
    let source = git::push_url(repo, &pr.push_remote).await?;
    git::fetch(worktree, &source, pr_branch).await?;
    // The branch did not move: the push failed for some other reason.
    if git::contains(worktree, "FETCH_HEAD").await? {
        return Err(rejected);
    }
    if !git::merge_fetched(worktree).await? {
        return Err(PoolError::PushConflict(pr_branch.to_string()));
    }
    git::push_ahead(worktree, &pr.push_remote, branch, pr_branch).await?;
    Ok(true)
}

/// How much of an agent's closing message goes in the error or hold reason
/// when it commits nothing.
const NO_COMMITS_SAID: usize = 400;

/// The agent's closing message as the end of a reason: its start, on one
/// line. Empty if it said nothing.
fn agent_said(outcome: &agent::Outcome) -> String {
    let words: Vec<_> = outcome
        .summary()
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    if words.is_empty() {
        return String::new();
    }
    format!(
        ": the agent said: {}",
        cut(&words.join(" "), NO_COMMITS_SAID)
    )
}

/// Whether the run may end without adding a commit. A rework may: the
/// feedback can be wrong, already addressed, or beyond the branch (a CI
/// outage), and the agent then rightly changes nothing. It must say so in a
/// summary, though; silence is indistinguishable from work left uncommitted.
/// Nor may it leave edits uncommitted, whatever the summary says of them.
fn may_leave_unchanged(kind: &Kind, outcome: &agent::Outcome) -> bool {
    matches!(kind, Kind::Rework { .. }) && outcome.summary().is_some_and(|s| !s.trim().is_empty())
}

impl Shared {
    #[allow(clippy::too_many_arguments)] // One call site; a struct would only rename them.
    pub(super) async fn run(
        &self,
        id: usize,
        item: &WorkItem,
        project: &Project,
        config: &PoolConfig,
        kind: &Kind,
        trace: &Mutex<Trace>,
        turn: TurnRef,
    ) -> Result<Finish, PoolError> {
        let body = self.queue.read(ItemState::InProgress, item)?;
        let worktree = project.worktree_path(item);
        let branch = Project::branch(item);
        let mut base_note = None;
        let mut duplicate_check = false;
        let (mut prompt, fresh, since) = match kind {
            Kind::New => {
                git::prepare_worktree(&project.repo, &project.base_ref, &worktree, &branch)
                    .await
                    .map_err(|e| match e {
                        PoolError::Git { .. } => PoolError::ProjectSetup(e.to_string()),
                        other => other,
                    })?;
                let mut prompt = prompt::build(project, item, &body)?;
                if ItemMeta::load(&self.queue, ItemState::InProgress, item)?.allow_duplicate {
                    prompt.push_str(prompt::DUPLICATE_ALLOWED);
                } else if project.duplicate_protection {
                    duplicate_check = true;
                    prompt.push_str(prompt::DUPLICATE_CHECK);
                }
                (prompt, true, project.base_ref.clone())
            }
            Kind::Rework {
                pr_url,
                pushed_head,
                feedback,
                reassess,
                remote_branch,
            } => {
                let fresh = git::ensure_worktree(&project.repo, &worktree, &branch).await?;
                // The rework adds to what is on the pull request now, which
                // may include commits others pushed to it since the last run,
                // such as a maintainer's fixup or an update from the base.
                if let Some(pr) = &project.pr {
                    let source = git::push_url(&project.repo, &pr.push_remote).await?;
                    let pr_branch = remote_branch.as_deref().unwrap_or(&branch);
                    git::fetch(&worktree, &source, pr_branch).await?;
                    if let Some(reason) = catch_up(&worktree, pushed_head).await? {
                        let report = format!("# {item}\n\n- Not reworked: {reason}\n");
                        return Ok(Finish::Hold { report, reason });
                    }
                }
                let mut prompt =
                    prompt::build_rework(project, item, &body, pr_url, feedback, *reassess)?;
                // Rework on what the base is now, not on what it was when the
                // item was cut. A merge that cannot be made does not stop the
                // rework: it is no worse off than before.
                let mut since = pushed_head.clone();
                // Merges left by an earlier rework that changed nothing, or
                // just made to catch up, are not this run's work.
                if git::only_own_merges(&worktree, &since, &project.base_ref).await? {
                    since = git::head(&worktree).await?;
                }
                match git::merge_base(&worktree, &project.base_ref).await {
                    Ok(git::BaseMerge::Merged) => since = git::head(&worktree).await?,
                    Ok(git::BaseMerge::UpToDate) => {}
                    Ok(git::BaseMerge::Conflict) => {
                        base_note = Some(format!(
                            "`{}` conflicts with this branch and was not merged",
                            project.base_ref
                        ));
                        prompt.push_str(&format!(
                            "Note: `{base}` has moved on and conflicts with this branch. \
                             If the feedback or CI points at that, merge `{base}` into the \
                             branch and resolve the conflicts as part of your work.\n",
                            base = project.base_ref
                        ));
                    }
                    Err(e) => {
                        base_note = Some(format!("`{}` was not merged: {e}", project.base_ref))
                    }
                }
                (prompt, fresh, since)
            }
        };

        if let Some((section, guides)) = self.guides(project) {
            prompt.push_str(&section);
            lock(trace).guide = Some(guides);
        }
        let log = project.log_path(item);
        let outcome = self
            .run_agent(
                id, item, project, config, &prompt, &worktree, fresh, &log, trace, turn, None,
            )
            .await?;
        if outcome.halted.is_some() {
            return Err(PoolError::ProviderLimit(config.provider.provider.label()));
        }
        lock(trace).stalled = outcome.stalled;
        let stall_minutes = config.stall_after.as_secs() / 60;
        if !outcome.succeeded() {
            let reason = if outcome.stalled {
                format!("stalled: no output and next to no CPU use for {stall_minutes} minutes")
            } else {
                outcome
                    .finished
                    .as_ref()
                    .and_then(|(_, s)| s.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| outcome.stderr_tail.clone())
            };
            return Err(PoolError::AgentFailed(reason));
        }
        // A reassessing rework's summary opens with its account of the
        // feedback; keep it in the history, whatever the turn does next.
        if matches!(kind, Kind::Rework { reassess: true, .. })
            && let Some(summary) = outcome.summary().map(str::trim).filter(|s| !s.is_empty())
        {
            lock(trace).reassessment = Some(cut(summary, REASSESSMENT_LIMIT));
        }
        // A run must add commits: to the base on a first attempt, to the
        // pushed head on a rework. The exception is a rework whose agent
        // explains why it has nothing to change. Commits already upstream
        // are not the run's: an agent may catch its branch up with a remote.
        let own_remote = project.pr.as_ref().map(|pr| pr.push_remote.as_str());
        let added = git::own_commits(&worktree, &since, own_remote).await?;
        let unchanged = added.is_empty();
        // Only a run that committed nothing can be a rejection: the summary of
        // finished work may well quote such an object.
        if unchanged
            && duplicate_check
            && let Some(why) = outcome.summary().and_then(prompt::rejection)
        {
            let reason = format!("rejected as a duplicate: {why}");
            let report = format!(
                "# {item}\n\n\
                 - Project: {project_name}\n\
                 - Provider: {provider}\n\
                 - Log: `{log}`\n\n\
                 ## Rejected as a duplicate\n\n{why}\n",
                project_name = project.name,
                provider = config.provider.provider.label(),
                log = log.display(),
            );
            return Ok(Finish::Reject { report, reason });
        }
        if unchanged && (!may_leave_unchanged(kind, &outcome) || git::has_edits(&worktree).await?) {
            // Say what happened, in the error that lands in the hold reason
            // and the history: the agent often declines on purpose, and its
            // own closing words are the only record of why.
            let mut why = branch;
            match git::uncommitted(&worktree).await {
                Ok(0) => why.push_str(" (no changes left in the worktree)"),
                Ok(n) => {
                    let _ = write!(why, " ({n} uncommitted paths left in the worktree)");
                }
                Err(_) => {}
            }
            why.push_str(&agent_said(&outcome));
            return Err(PoolError::NoCommits(why));
        }
        if !unchanged {
            // The size of the change is a nicety; a failure to count it
            // must not fail the turn.
            let diff = git::diff_stat(&worktree, &since).await.ok();
            let mut trace = lock(trace);
            trace.commits = u32::try_from(added.len()).unwrap_or(u32::MAX);
            trace.diff = diff;
        }
        // A new item was cut before the agent ran, which may have taken long
        // enough for the base to move. Review and CI should see it merged.
        if matches!(kind, Kind::New) {
            match git::merge_base(&worktree, &project.base_ref).await {
                Ok(git::BaseMerge::Conflict) => {
                    base_note = Some(format!(
                        "`{}` has moved on and conflicts with this branch; it was not merged",
                        project.base_ref
                    ));
                }
                Ok(_) => {}
                Err(e) => base_note = Some(format!("`{}` was not merged: {e}", project.base_ref)),
            }
        }
        let commits = git::commits_since(&worktree, &project.base_ref).await?;

        let mut report = format!(
            "# {item}\n\n\
             - Project: {project_name}\n\
             - Provider: {provider}\n\
             - Branch: `{branch}` (from `{base}`)\n\
             - Worktree: `{worktree}`\n\
             - Log: `{log}`\n",
            project_name = project.name,
            provider = config.provider.provider.label(),
            base = project.base_ref,
            worktree = worktree.display(),
            log = log.display(),
        );
        if let Some(note) = &base_note {
            let _ = writeln!(report, "- Base: {note}");
        }
        if outcome.stalled {
            let _ = writeln!(
                report,
                "- Note: the agent finished its last turn, then sat idle for {stall_minutes} \
                 minutes waiting on something that never ended, and was stopped"
            );
        }
        let tail = |commits: &[String]| {
            let mut tail = String::from("\n## Commits\n\n");
            for commit in commits {
                let _ = writeln!(tail, "- {commit}");
            }
            if let Some(summary) = outcome.summary() {
                let heading = match kind {
                    Kind::New => "Agent summary",
                    Kind::Rework { .. } => "Agent summary (rework)",
                };
                let _ = write!(tail, "\n## {heading}\n\n{}\n", summary.trim());
            }
            tail
        };

        let Some(pr) = &project.pr else {
            report.push_str(&tail(&commits));
            return Ok(Finish::Close { report });
        };
        // A reviewer waits for changes the agent did not make. Back in review
        // the item would look finished, and running it again would likely end
        // the same way: a person has to look.
        if let Kind::Rework {
            pr_url, feedback, ..
        } = kind
            && unchanged
            && feedback_kinds(feedback).iter().any(|k| k == "review")
        {
            let _ = writeln!(report, "{PR_LINE}{pr_url}");
            report.push_str(&tail(&commits));
            let reason = format!(
                "a rework changed nothing, but the requested changes still stand{}",
                agent_said(&outcome)
            );
            return Ok(Finish::Hold { report, reason });
        }
        let mut commits = commits;
        let published = match kind {
            Kind::New => {
                self.publish(
                    project, pr, item, &worktree, &branch, &commits, &outcome, config,
                )
                .await
            }
            Kind::Rework { pr_url, .. } if unchanged => Ok((pr_url.clone(), None)),
            Kind::Rework {
                pr_url,
                remote_branch,
                ..
            } => {
                // Never replace the branch under review: others may have
                // pushed to it since the rework caught up with it.
                let pr_branch = remote_branch.as_deref().unwrap_or(&branch);
                match push_rework(&project.repo, pr, &worktree, &branch, pr_branch).await {
                    Ok(merged) => {
                        if merged {
                            commits = git::commits_since(&worktree, &project.base_ref).await?;
                        }
                        Ok((pr_url.clone(), None))
                    }
                    Err(e) => Err(e),
                }
            }
        };
        Ok(match published {
            Ok((pr_url, pr_title)) => {
                let _ = writeln!(report, "{PR_LINE}{pr_url}");
                report.push_str(&tail(&commits));
                // Nothing was pushed for an unchanged rework, though its
                // worktree may be ahead by a merge of the base.
                let head = match kind {
                    Kind::Rework { pushed_head, .. } if unchanged => pushed_head.clone(),
                    _ => git::head(&worktree).await?,
                };
                Finish::Review {
                    report,
                    pr_url,
                    pr_title,
                    head,
                }
            }
            Err(e) => {
                let reason = format!("its work is committed, but was not published: {e}");
                let _ = writeln!(report, "- Not published: {e}");
                report.push_str(&tail(&commits));
                Finish::Hold { report, reason }
            }
        })
    }

    /// Whether `provider` is past a stop level, and not allowed to run on
    /// regardless.
    pub(super) fn stopped(&self, provider: Provider) -> bool {
        let stop = self.config.borrow().limits.for_provider(provider);
        let state = self.lock();
        let hit = state
            .usage
            .get(&provider)
            .and_then(|u| stop.stop_hit(u, unix_now()));
        hit.is_some() && !state.picker.overrides.contains(&provider)
    }

    /// Completes once `provider` goes past a stop level.
    pub(super) async fn over_limit(&self, provider: Provider) {
        // Subscribed before the check, so no change in between is missed.
        let mut changed = self.version.subscribe();
        loop {
            if self.stopped(provider) {
                return;
            }
            if changed.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Prepares the run's log, build cache and (in a fresh worktree) setup,
    /// then runs the agent with `prompt` in `worktree`, stopping it when its
    /// provider goes past a stop level or after `time_limit`, if given. The
    /// setup and each of the agent's tool calls go to the command log as
    /// they end.
    #[allow(clippy::too_many_arguments)] // One call site; a struct would only rename them.
    pub(super) async fn run_agent(
        &self,
        id: usize,
        item: &WorkItem,
        project: &Project,
        config: &PoolConfig,
        prompt: &str,
        worktree: &Path,
        fresh: bool,
        log: &Path,
        trace: &Mutex<Trace>,
        turn: TurnRef,
        time_limit: Option<Duration>,
    ) -> Result<agent::Outcome, PoolError> {
        let mut tracker = Tracker::new(turn);
        tokio::fs::write(log, "")
            .await
            .map_err(PoolError::io("create", log))?;
        // A draft left by an earlier attempt must not be mistaken for this one.
        let pr_draft = project.pr_draft_path(item);
        match tokio::fs::remove_file(&pr_draft).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(PoolError::io("remove", &pr_draft)(e));
            }
            _ => {}
        }
        let build_cache = project.build_cache(id);
        tokio::fs::create_dir_all(&build_cache)
            .await
            .map_err(PoolError::io("create", &build_cache))?;
        let build_jobs = project.build_jobs.max(1).to_string();
        let env: Vec<(&str, &std::ffi::OsStr)> = project
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_ref()))
            .chain([
                ("AIWC_REPO", project.repo.as_os_str()),
                ("AIWC_WORKTREE", worktree.as_os_str()),
                ("CARGO_TARGET_DIR", build_cache.as_os_str()),
                ("CARGO_BUILD_JOBS", build_jobs.as_ref()),
            ])
            .collect();
        if fresh && let Some(setup) = project.setup.as_deref().filter(|s| !s.trim().is_empty()) {
            let started = commands::unix_ms();
            let done = agent::setup(setup, worktree, &env, log).await;
            let error = done.as_ref().err().map(ToString::to_string);
            self.record_commands(&[tracker.setup(setup, started, commands::unix_ms(), error)]);
            done?;
        }

        let spec_dir = std::path::absolute(&project.spec_dir)
            .map_err(PoolError::io("resolve", &project.spec_dir))?;
        let mut extra_dirs = vec![spec_dir];
        extra_dirs.extend(lock(trace).guide.as_ref().map(|g| g.dir.clone()));
        if project.pr.is_some() {
            let dir = project.pr_draft_dir();
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(PoolError::io("create", &dir))?;
            extra_dirs.push(dir);
        }
        let writable_dirs = [build_cache.clone()];
        let job = Job {
            prompt,
            workdir: worktree,
            extra_dirs: &extra_dirs,
            writable_dirs: &writable_dirs,
        };
        let mut invocation = config.provider.invocation(&job)?;
        invocation
            .env
            .extend(project.env.iter().map(|(k, v)| (k.clone(), v.clone())));
        invocation
            .env
            .push(("CARGO_TARGET_DIR".into(), build_cache.display().to_string()));
        invocation.env.push(("CARGO_BUILD_JOBS".into(), build_jobs));
        let started = Instant::now();
        let over_limit = self.over_limit(config.provider.provider);
        let halt = async {
            match time_limit {
                Some(limit) => tokio::select! {
                    () = over_limit => Halt::Limit,
                    () = tokio::time::sleep(limit) => Halt::TimeLimit(limit),
                },
                None => {
                    over_limit.await;
                    Halt::Limit
                }
            }
        };
        let outcome = agent::run(
            &invocation,
            config.provider.provider.cli(),
            config.cli_dir.as_deref(),
            log,
            config.stall_after,
            halt,
            |event| {
                lock(trace).observe(&event);
                self.record_commands(&tracker.observe(&event, commands::unix_ms()));
                self.push_event(id, event);
            },
        )
        .await;
        self.record_commands(&tracker.finish());
        lock(trace).agent_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        outcome
    }

    /// Pushes the item's branch and opens (or finds) its pull request,
    /// titled and described by the agent's draft when it wrote one.
    #[allow(clippy::too_many_arguments)] // One call site; a struct would only rename them.
    async fn publish(
        &self,
        project: &Project,
        pr: &PullRequests,
        item: &WorkItem,
        worktree: &Path,
        branch: &str,
        commits: &[String],
        outcome: &agent::Outcome,
        config: &PoolConfig,
    ) -> Result<(String, Option<String>), PoolError> {
        let url = git::remote_url(&project.repo, &pr.push_remote).await?;
        let owner = github::owner_from_url(&url).ok_or_else(|| PoolError::NotGitHub {
            remote: pr.push_remote.clone(),
            url: url.clone(),
        })?;
        git::push(worktree, &pr.push_remote, branch).await?;

        let written = tokio::fs::read_to_string(project.pr_draft_path(item))
            .await
            .ok()
            .and_then(|text| github::Draft::parse(&text));
        let draft = written.unwrap_or_else(|| github::Draft {
            // Newest commit's subject, without its hash.
            title: commits
                .first()
                .and_then(|c| c.split_once(' '))
                .map_or_else(|| item.to_string(), |(_, subject)| subject.to_string()),
            body: outcome.summary().unwrap_or_default().trim().to_string(),
        });
        let gh = github::program(config.cli_dir.as_deref());
        let (url, title) =
            github::open_pr(&gh, &pr.repo, &pr.base, &owner, branch, &draft, pr.draft).await?;
        Ok((url, Some(title)))
    }
}

fn lock(trace: &Mutex<Trace>) -> std::sync::MutexGuard<'_, Trace> {
    // A trace is only ever added to, so a panic elsewhere leaves it usable.
    trace.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::cut;

    #[test]
    fn cut_marks_what_it_leaves_out_and_keeps_whole_characters() {
        assert_eq!(cut("short", 10), "short");
        assert_eq!(cut("exactly5", 8), "exactly5");
        assert_eq!(cut("abcdef", 3), "abc…");
        assert_eq!(cut("日本語です", 2), "日本…");
    }
}
