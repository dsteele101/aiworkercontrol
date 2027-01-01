//! Mapping projects in the pool: one mapping run, when to make one, and
//! handing the map to the runs on items.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use agent_backend::{AgentEvent, Job};
use work_queue::WorkItem;

use super::research::{ScratchRun, concluded};
use super::trace::Trace;
use super::worker::provider_at_fault;
use super::{PoolConfig, Shared, Supervisor, unix_now};
use crate::agent::Halt;
use crate::commands::{self, Tracker, TurnRef};
use crate::history::{MAP_ITEM, TurnReason};
use crate::map::{self, GuideReads, MapHistory, MapView, ProjectMap, Report};
use crate::{PoolError, Project, agent, git, github};

/// How long a mapping run may take.
const TIME_LIMIT: Duration = Duration::from_secs(45 * 60);

/// The shortest time between two mapping runs the pool starts by itself on
/// a project, so a run covers the changes of a busy hour together.
pub const AUTO_MAP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The latest mapping run on a project since the pool was created.
#[derive(Debug)]
pub(super) struct MapRun {
    running: bool,
    started: Instant,
    error: Option<String>,
}

impl Supervisor {
    /// Has an agent map `project`, and returns at once. A project that has a
    /// map gets it brought up to date with what changed since, unless
    /// `afresh` asks for a new one. Must be called inside a Tokio runtime.
    pub fn map_project(&self, project: &str, afresh: bool) -> Result<(), PoolError> {
        let project = self.named_project(project)?;
        self.shared.start_mapping(project, afresh)
    }

    /// Keeps the maps current: while the pool runs, starts mapping each
    /// active project with [`Project::auto_map`] whose base has moved on
    /// since it was mapped (or that has no map), at most once every
    /// [`AUTO_MAP_INTERVAL`]; and reads the latest pull requests of every
    /// mapped project. Returns what went wrong.
    pub async fn map_changes(&self) -> Vec<PoolError> {
        let mut errors = Vec::new();
        let running = *self.shared.running.borrow() && !*self.shared.draining.borrow();
        for project in self.config().projects.into_iter().filter(|p| p.active) {
            if running && project.auto_map && self.shared.map_due(&project.name) {
                match self.shared.outdated(&project).await {
                    // A provider past its limits is no error; it is tried
                    // again next time.
                    Ok(true) => match self.shared.start_mapping(project.clone(), false) {
                        Ok(()) | Err(PoolError::MapBlocked(_) | PoolError::MapRunning) => {}
                        Err(e) => errors.push(e),
                    },
                    Ok(false) => {}
                    Err(e) => errors.push(e),
                }
            }
            if let Err(e) = self.shared.refresh_pulls(&project).await {
                errors.push(e);
            }
        }
        errors
    }

    /// `project`'s map, the pull requests on it, and how mapping it stands.
    pub fn map(&self, project: &str) -> Result<MapView, PoolError> {
        let project = self.named_project(project)?;
        let dir = self.shared.map_dir(&project.name);
        let map = ProjectMap::load(&dir)?;
        let pulls = match &map {
            Some(map) => map::load_pulls(&dir)?
                .into_iter()
                .map(|pull| map.place(pull))
                .collect(),
            None => Vec::new(),
        };
        let state = self.shared.lock();
        let run = state.maps.get(&project.name);
        Ok(MapView {
            mapping: run.is_some_and(|r| r.running),
            error: run.and_then(|r| r.error.clone()),
            auto: project.auto_map,
            project: project.name,
            map,
            pulls,
        })
    }

    /// The versions `project`'s map has gone through.
    pub fn map_history(&self, project: &str) -> Result<MapHistory, PoolError> {
        let project = self.named_project(project)?;
        MapHistory::load(&project.name, &self.shared.map_dir(&project.name))
    }
}

impl Shared {
    fn map_dir(&self, project: &str) -> PathBuf {
        map::dir(self.queue.root(), project)
    }

    /// The component guides for a run on one of `project`'s items: what to
    /// add to its prompt, and the record of which it opens. `None` without a
    /// map; one that cannot be read is no reason to hold work up either.
    pub(super) fn guides(&self, project: &Project) -> Option<(String, GuideReads)> {
        let dir = std::path::absolute(self.map_dir(&project.name)).ok()?;
        let map = ProjectMap::load(&dir).ok()??;
        let guides = map::guide_dir(&dir);
        Some((
            map::section(&map, &guides),
            GuideReads::new(&map, guides.clone()),
        ))
    }

    /// Whether the pool may start mapping `project` by itself now.
    fn map_due(&self, project: &str) -> bool {
        self.lock()
            .maps
            .get(project)
            .is_none_or(|r| !r.running && r.started.elapsed() >= AUTO_MAP_INTERVAL)
    }

    /// Whether `project` has no map, or its base has moved on since.
    async fn outdated(&self, project: &Project) -> Result<bool, PoolError> {
        let head = git::base_head(&project.repo, &project.base_ref).await?;
        let map = ProjectMap::load(&self.map_dir(&project.name))?;
        Ok(map.is_none_or(|m| m.commit != head))
    }

    /// Starts a mapping run on `project` with the provider the limits and
    /// balancing pick.
    fn start_mapping(self: &Arc<Self>, project: Project, afresh: bool) -> Result<(), PoolError> {
        let config = self.config.borrow().clone();
        let Some(pick) = self.pick(&config, None) else {
            let why = self.lock().limited.clone().unwrap_or_default();
            return Err(PoolError::MapBlocked(why));
        };
        {
            let mut state = self.lock();
            if state.maps.get(&project.name).is_some_and(|r| r.running) {
                return Err(PoolError::MapRunning);
            }
            state.picker.commit(&pick, &config.balancing);
            state.maps.insert(
                project.name.clone(),
                MapRun {
                    running: true,
                    started: Instant::now(),
                    error: None,
                },
            );
        }
        self.changed();
        let fallback = pick.fallback;
        let config = PoolConfig {
            provider: pick.config,
            ..config
        };
        self.spawn_background(Arc::clone(self).mapping(project, config, fallback, afresh));
        Ok(())
    }

    /// Carries out a mapping run, records it in the work history if an agent
    /// ran, throws its worktree away, and says how it went. As for research,
    /// a fallback that fails the run is set aside.
    async fn mapping(
        self: Arc<Self>,
        project: Project,
        config: PoolConfig,
        fallback: bool,
        afresh: bool,
    ) {
        let item = WorkItem::new(&project.name, MAP_ITEM);
        let provider = config.provider.provider;
        let started_at = unix_now();
        let clock = Instant::now();
        let quota_before = self.lock().usage.get(&provider).cloned();
        let trace = Mutex::new(Trace::default());
        let result = self
            .mapped(&item, &project, &config, afresh, &trace, started_at)
            .await;
        let mut refunded = false;
        if let Err(e) = &result {
            let halted = matches!(e, PoolError::ProviderLimit(_));
            let set_aside = fallback && !halted && provider_at_fault(e);
            if set_aside {
                self.suspend(provider, &e.to_string());
            }
            refunded = halted || set_aside;
        }
        if !matches!(result, Ok(false)) {
            self.record_scratch_run(
                ScratchRun {
                    project: &project,
                    item: MAP_ITEM,
                    reason: TurnReason::Mapping,
                    config: &config,
                    fallback,
                    refunded,
                    findings: None,
                    error: result.as_ref().err(),
                    started_at,
                    elapsed: clock.elapsed(),
                    quota_before,
                },
                trace.into_inner().unwrap_or_else(PoisonError::into_inner),
            );
        }
        // The worktree is scratch; one left behind is replaced next time.
        let _ = git::remove_worktree(&project.repo, &project.worktree_path(&item)).await;
        // The map stands without its pull requests.
        let pulls = self.refresh_pulls(&project).await;
        {
            let mut state = self.lock();
            let error = result.err().or(pulls.err()).map(|e| e.to_string());
            if let Some(e) = &error {
                state.last_error = Some(format!("mapping {}: {e}", project.name));
            }
            if let Some(run) = state.maps.get_mut(&project.name) {
                run.running = false;
                run.error = error;
            }
        }
        self.changed();
    }

    /// One mapping run on `project` as `item`, started at `started_at`.
    /// Returns whether it took an agent: none is needed when nothing changed
    /// since the project was last mapped.
    async fn mapped(
        &self,
        item: &WorkItem,
        project: &Project,
        config: &PoolConfig,
        afresh: bool,
        trace: &Mutex<Trace>,
        started_at: u64,
    ) -> Result<bool, PoolError> {
        let worktree = project.worktree_path(item);
        git::prepare_scratch_worktree(&project.repo, &project.base_ref, &worktree).await?;
        let commit = git::head(&worktree).await?;
        let dir = self.map_dir(&project.name);
        // A map that cannot be read, or whose commit is gone, is drawn anew.
        let previous = match ProjectMap::load(&dir).ok().flatten().filter(|_| !afresh) {
            Some(map) => git::changed_files(&worktree, &map.commit)
                .await
                .ok()
                .map(|changed| (map, changed)),
            None => None,
        };
        let prompt = match &previous {
            Some((map, changed)) if changed.is_empty() => {
                if map.commit != commit {
                    let map = ProjectMap {
                        commit,
                        ..map.clone()
                    };
                    map.save(&dir)?;
                }
                return Ok(false);
            }
            Some((map, changed)) => map::update_prompt(project, map, changed),
            None => map::full_prompt(project),
        };
        let message = self
            .ask_mapper(item, project, config, &prompt, trace, started_at)
            .await?;
        let bad = |why: &str| PoolError::BadAnswer(format!("{why}: {}", excerpt(&message)));
        let report = Report::parse(&message).ok_or_else(|| bad("no map"))?;
        let files = git::files(&worktree).await?;
        let map = ProjectMap::build(
            previous.map(|(map, _)| map),
            report,
            &files,
            commit,
            config.provider.provider.label(),
            unix_now(),
        )
        .ok_or_else(|| bad("no component with files in the repository"))?;
        map.save(&dir)?;
        Ok(true)
    }

    /// Runs the mapping agent in `item`'s worktree and returns its final
    /// message.
    async fn ask_mapper(
        &self,
        item: &WorkItem,
        project: &Project,
        config: &PoolConfig,
        prompt: &str,
        trace: &Mutex<Trace>,
        started_at: u64,
    ) -> Result<String, PoolError> {
        let provider = config.provider.provider;
        let log = project.log_path(item);
        tokio::fs::write(&log, "")
            .await
            .map_err(PoolError::io("create", &log))?;
        let invocation = config.provider.invocation(&Job {
            prompt,
            workdir: &project.worktree_path(item),
            extra_dirs: &[],
            writable_dirs: &[],
        })?;
        let mut tracker = Tracker::new(TurnRef {
            project: project.name.clone(),
            item: MAP_ITEM.to_string(),
            issue: None,
            turn: 1,
            turn_started_at: started_at,
            provider,
            model: config.provider.model.clone().filter(|m| !m.is_empty()),
        });
        let halt = async {
            tokio::select! {
                () = self.over_limit(provider) => Halt::Limit,
                () = tokio::time::sleep(TIME_LIMIT) => Halt::TimeLimit(TIME_LIMIT),
            }
        };
        let clock = Instant::now();
        let outcome = agent::run(
            &invocation,
            provider.cli(),
            config.cli_dir.as_deref(),
            &log,
            config.stall_after,
            halt,
            |event| {
                trace
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .observe(&event);
                self.record_commands(&tracker.observe(&event, commands::unix_ms()));
                if let AgentEvent::Usage(usage) = event {
                    self.record_usage(&mut self.lock(), provider, usage);
                    self.changed();
                }
            },
        )
        .await;
        self.record_commands(&tracker.finish());
        let mut trace = trace.lock().unwrap_or_else(PoisonError::into_inner);
        trace.agent_ms = u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX);
        let outcome = outcome?;
        trace.stalled = outcome.stalled;
        concluded(&outcome, provider)
    }

    /// Reads the latest pull requests of `project` from GitHub, the
    /// workers' and everyone else's, if it has a map to place them on and
    /// names the repository they are in.
    async fn refresh_pulls(&self, project: &Project) -> Result<(), PoolError> {
        let dir = self.map_dir(&project.name);
        let Some(pr) = &project.pr else {
            return Ok(());
        };
        if ProjectMap::load(&dir)?.is_none() {
            return Ok(());
        }
        let gh = github::program(self.config.borrow().cli_dir.as_deref());
        let pulls = github::latest_pulls(&gh, &pr.repo).await?;
        let _held = self
            .maps_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        map::save_pulls(&dir, &pulls)
    }
}

/// The start of an agent's message, for an error.
fn excerpt(message: &str) -> String {
    super::run::cut(message.trim(), 200)
}
