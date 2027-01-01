//! The supervisor: owns the shared pool state and spawns the workers.

mod backfill;
mod cleanup;
mod import;
mod issue_report;
mod mapping;
mod model;
mod research;
mod review;
mod run;
mod suggest;
mod trace;
mod worker;

pub use cleanup::{BranchOutcome, Cleanup};
pub use mapping::AUTO_MAP_INTERVAL;
pub use review::ReviewChange;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_backend::{Provider, ProviderConfig};
use tokio::sync::{Notify, watch};
use work_queue::{ClaimOrder, Queue, State as ItemState, WorkItem};

use crate::agent;
use crate::balance::Picker;
use crate::commands::{CommandLog, CommandRecord};
use crate::history::{self, Entry as LedgerEntry, ItemSummary, Ledger, Stage, StageChange};
use crate::usage::{self, UsageMap};
use crate::{
    Activity, Balancing, ItemMeta, PoolError, PoolSnapshot, Project, Research, UsageLimits,
    WorkerStatus,
};

/// The default for [`PoolConfig::stall_after`].
pub const DEFAULT_STALL_AFTER: Duration = Duration::from_secs(20 * 60);

/// The default for [`PoolConfig::suggestion_retention`]: two weeks.
pub const DEFAULT_SUGGESTION_RETENTION: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// The default for [`PoolConfig::max_unreviewed_reworks`].
pub const DEFAULT_MAX_UNREVIEWED_REWORKS: u32 = 5;

/// How often idle workers look for new items when nothing wakes them.
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Settings the pool runs with. Changes apply to the next item each worker
/// picks up.
#[derive(Debug, Clone)]
pub struct PoolConfig {
    /// How many workers to run.
    pub workers: usize,
    /// The AI system that carries out items.
    pub provider: ProviderConfig,
    /// The known projects. Items of an inactive project, or of any other
    /// project, are left where they are.
    pub projects: Vec<Project>,
    /// Where to find the agent CLIs; `PATH` when `None`.
    pub cli_dir: Option<PathBuf>,
    /// Agent runs an item may use before it goes to `hold`; at least 1.
    pub max_turns: u32,
    /// Items on hold at which workers stop taking new items from `open`;
    /// at least 1. Reworks of items in review carry on.
    pub max_held: usize,
    /// Once an item has used this many turns, each further rework first
    /// reassesses all the feedback so far rather than only the latest;
    /// 0 turns it off.
    pub reassess_after_turns: u32,
    /// When plan usage warns and stops runs.
    pub limits: UsageLimits,
    /// Further providers, in order: fallbacks under [`crate::Scheme::Priority`]
    /// (when [`UsageLimits::failover`] is on), else peers of `provider` that
    /// share the work.
    pub fallbacks: Vec<ProviderConfig>,
    /// How work is spread across `provider` and `fallbacks`.
    pub balancing: Balancing,
    /// How long an agent may go without output while its processes use
    /// next to no CPU before it is stopped as stalled.
    pub stall_after: Duration,
    /// How long a rejected suggestion for the agent instructions is kept,
    /// in case the user changes their mind.
    pub suggestion_retention: Duration,
    /// Whether the periodic review check also acts on inline comments from
    /// reviews that do not request changes, as a non-maintainer's cannot.
    pub follow_all_comments: bool,
    /// Whether feedback about failing CI includes the tail of the failed
    /// runs' logs, not just the names of the checks.
    pub follow_ci_logs: bool,
    /// Reworks in a row, none prompted by a reviewer, before an item is held
    /// for a person to look at. Zero never holds.
    pub max_unreviewed_reworks: u32,
    /// The order in which workers take new items from `open`.
    pub claim_order: ClaimOrder,
    /// How many workers research projects instead of taking items, and
    /// what they look at.
    pub research: Research,
}

/// Owns the workers. Cheap to clone; every clone controls the same pool.
#[derive(Debug, Clone)]
pub struct Supervisor {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    queue: Queue,
    config: watch::Sender<PoolConfig>,
    running: watch::Sender<bool>,
    /// Whether workers take new items from `open`; when off they only
    /// rework items already in review.
    intake: watch::Sender<bool>,
    /// Whether the pool is winding down; see [`Supervisor::set_draining`].
    draining: watch::Sender<bool>,
    /// Agent tasks in flight outside the workers, such as a mapping run.
    background: AtomicUsize,
    version: watch::Sender<u64>,
    state: Mutex<State>,
    wake: Notify,
    usage_file: PathBuf,
    ledger: Ledger,
    command_log: CommandLog,
    /// The stage each item was last recorded entering, so only changes reach
    /// the ledger. Held for a whole scan, so scans do not interleave.
    stages: Mutex<BTreeMap<(String, String), Stage>>,
    /// Held while a project's suggestions are read, changed and saved, so
    /// evaluations finishing together do not overwrite one another.
    notes_lock: Mutex<()>,
    /// Held while a project's research findings are read, changed and saved.
    research_lock: Mutex<()>,
    /// Held while a project's pull requests are saved beside its map.
    maps_lock: Mutex<()>,
}

#[derive(Debug, Default)]
struct State {
    workers: BTreeMap<usize, Activity>,
    last_error: Option<String>,
    usage: UsageMap,
    picker: Picker,
    limited: Option<String>,
    /// Projects whose notes an agent is compacting now.
    compacting: BTreeSet<String>,
    /// Where research workers start looking for the next project to
    /// research, so the projects take turns.
    research_next: usize,
    /// Research workers waiting after a failed run, until when.
    research_backoff: BTreeMap<usize, Instant>,
    /// Research findings being opened as issues now, by project and number,
    /// so a second click does not open the same issue twice.
    filing: BTreeSet<(String, u32)>,
    /// The latest mapping run on each project.
    maps: BTreeMap<String, mapping::MapRun>,
}

impl Supervisor {
    /// Creates a stopped pool over `queue`. Items left `inprogress` by an
    /// earlier run, which no worker can own any more, go back to `open`.
    pub fn new(queue: Queue, config: PoolConfig) -> Result<Self, PoolError> {
        review::recover_orphans(&queue)?;
        let usage_file = usage::path(&queue);
        let ledger = Ledger::new(&queue);
        let command_log = CommandLog::new(&queue);
        // Items keep the stage the ledger last saw them in across restarts.
        let mut stages = BTreeMap::new();
        for entry in ledger.load()? {
            if let LedgerEntry::Stage(c) = entry {
                stages.insert((c.project, c.item), c.stage);
            }
        }
        let state = State {
            usage: usage::load(&usage_file),
            ..State::default()
        };
        Ok(Self {
            shared: Arc::new(Shared {
                queue,
                config: watch::Sender::new(config),
                running: watch::Sender::new(false),
                intake: watch::Sender::new(true),
                draining: watch::Sender::new(false),
                background: AtomicUsize::new(0),
                version: watch::Sender::new(0),
                state: Mutex::new(state),
                wake: Notify::new(),
                usage_file,
                ledger,
                command_log,
                stages: Mutex::new(stages),
                notes_lock: Mutex::new(()),
                research_lock: Mutex::new(()),
                maps_lock: Mutex::new(()),
            }),
        })
    }

    /// Starts taking items. Must be called inside a Tokio runtime.
    pub fn start(&self) {
        self.shared.running.send_replace(true);
        self.shared.spawn_missing();
        self.shared.changed();
    }

    /// Stops taking new items. Workers finish the item they are on.
    pub fn stop(&self) {
        self.shared.running.send_replace(false);
        self.shared.changed();
    }

    /// Turns taking new items from `open` on or off. While off, workers
    /// still rework items in review, so existing work can catch up.
    pub fn set_intake(&self, on: bool) {
        self.shared.intake.send_replace(on);
        self.shared.changed();
    }

    /// While on, workers finish the item or research run they are on and
    /// then exit, and no maps are started automatically, so the app can
    /// restart without interrupting an agent. [`PoolSnapshot::running`]
    /// still says whether the user has the pool started, and
    /// [`Supervisor::start`] only takes effect once this is off again.
    /// Turning it off must happen inside a Tokio runtime.
    pub fn set_draining(&self, on: bool) {
        self.shared.draining.send_replace(on);
        if !on && *self.shared.running.borrow() {
            self.shared.spawn_missing();
        }
        self.shared.changed();
    }

    /// Whether no worker is left and no agent task is running in the
    /// background: while draining, when it is safe to exit.
    pub fn is_idle(&self) -> bool {
        self.shared.lock().workers.is_empty() && self.shared.background.load(Ordering::SeqCst) == 0
    }

    /// Replaces the settings. Raising the worker count starts workers at
    /// once; lowering it retires the surplus as they finish their items.
    pub fn set_config(&self, config: PoolConfig) {
        self.shared.config.send_replace(config);
        if *self.shared.running.borrow() {
            self.shared.spawn_missing();
        }
        self.shared.changed();
    }

    /// Lets runs start on `provider` again although its plan usage has
    /// reached the stop level, until the usage drops below it.
    pub fn override_stop(&self, provider: Provider) {
        self.shared.lock().picker.overrides.insert(provider);
        self.shared.changed();
    }

    /// Asks each configured provider that can report its plan usage
    /// between runs (Antigravity) for it, and records the answers. Other
    /// providers report usage only while they run. Returns the reports that
    /// could not be read.
    pub async fn refresh_usage(&self) -> Vec<PoolError> {
        let config = self.config();
        let mut errors = Vec::new();
        for provider in std::iter::once(&config.provider).chain(&config.fallbacks) {
            let Some(run) = provider.usage_invocation() else {
                continue;
            };
            let label = provider.provider.label();
            let failed = |reason: &str| PoolError::UsageReport {
                provider: label,
                reason: reason.to_string(),
            };
            match agent::report(&run, config.cli_dir.as_deref()).await {
                Ok(Some(out)) => match provider.parse_usage_report(&out) {
                    Some(usage) => {
                        let mut state = self.shared.lock();
                        self.shared
                            .record_usage(&mut state, provider.provider, usage);
                    }
                    None => errors.push(failed("unexpected output")),
                },
                Ok(None) => errors.push(failed("the report failed or timed out")),
                Err(e) => errors.push(e),
            }
        }
        self.shared.changed();
        errors
    }

    /// The current settings.
    pub fn config(&self) -> PoolConfig {
        self.shared.config.borrow().clone()
    }

    /// What the pool has recorded about `item` while it is in `state`.
    pub fn meta(&self, state: ItemState, item: &WorkItem) -> Result<ItemMeta, PoolError> {
        ItemMeta::load(&self.shared.queue, state, item)
    }

    /// Every item the pool has run, summarized from the work history, most
    /// recently started first: its runs, providers, models, time, tokens and
    /// plan usage. Items still in the queue also say where they are.
    pub fn history(&self) -> Result<Vec<ItemSummary>, PoolError> {
        let entries = self.shared.ledger.load()?;
        let mut items = history::summarize(&entries, unix_now());
        for summary in &mut items {
            for state in ItemState::ALL {
                let item = WorkItem::new(&summary.project, &summary.item);
                if self.queue().path(state, &item).exists() {
                    summary.state = Some(state.dir_name().to_string());
                    summary.pr_url = ItemMeta::load(self.queue(), state, &item)
                        .ok()
                        .and_then(|m| m.pr_url);
                    break;
                }
            }
        }
        Ok(items)
    }

    /// Every tool call agents have made, oldest first, from the command log.
    pub fn commands(&self) -> Result<Vec<CommandRecord>, PoolError> {
        self.shared.command_log.load()
    }

    /// The work queue the pool takes items from.
    pub fn queue(&self) -> &Queue {
        &self.shared.queue
    }

    /// A view of the pool as it is now.
    pub fn snapshot(&self) -> PoolSnapshot {
        let running = *self.shared.running.borrow();
        let intake = *self.shared.intake.borrow();
        let target_workers = self.shared.config.borrow().workers;
        let state = self.shared.lock();
        PoolSnapshot {
            running,
            intake,
            target_workers,
            workers: state
                .workers
                .iter()
                .map(|(id, activity)| WorkerStatus {
                    id: *id,
                    activity: activity.clone(),
                })
                .collect(),
            last_error: state.last_error.clone(),
            usage: usage::listed(&state.usage),
            limited: state.limited.clone(),
            overridden: Provider::ALL
                .into_iter()
                .filter(|p| state.picker.overrides.contains(p))
                .collect(),
            suspended: Provider::ALL
                .into_iter()
                .filter_map(|p| {
                    let suspension = state.picker.suspended.get(&p)?;
                    Some((p, suspension.error.clone()))
                })
                .collect(),
        }
    }

    /// A receiver that is marked changed whenever the snapshot changes.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.shared.version.subscribe()
    }
}

/// Seconds since the Unix epoch, as plan usage reports reset times.
pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays consistent at every await-free step, so a panic
        // elsewhere leaves nothing half-written to guard against.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.version.send_modify(|v| *v = v.wrapping_add(1));
        self.wake.notify_waiters();
    }

    /// Notes, in the work history, every item that has entered a new stage
    /// since the last look: its state or its pull request's status changed.
    /// Closed items are only followed from a stage already seen, so an old
    /// backlog is not written out all at once.
    fn track_stages(&self) {
        let mut seen = self.stages.lock().unwrap_or_else(PoisonError::into_inner);
        let at = unix_now();
        for state in ItemState::ALL {
            let Ok(items) = self.queue.list(state) else {
                continue;
            };
            for item in items {
                let meta = if state == ItemState::Closed {
                    ItemMeta::default()
                } else {
                    ItemMeta::load(&self.queue, state, &item).unwrap_or_default()
                };
                let stage = Stage::of(state, &meta);
                let key = (item.project.clone(), item.file.clone());
                match seen.get(&key) {
                    Some(last) if *last == stage => continue,
                    None if state == ItemState::Closed => continue,
                    _ => {}
                }
                seen.insert(key, stage);
                self.record_entry(&LedgerEntry::Stage(StageChange {
                    project: item.project,
                    item: item.file,
                    at,
                    stage,
                }));
            }
        }
    }

    /// [`changed`](Self::changed), after noting any stage change in the
    /// history: for the places that move items or update their pull request
    /// status.
    fn touched(&self) {
        self.track_stages();
        self.changed();
    }

    /// Spawns `task`, which [`Supervisor::is_idle`] waits for.
    fn spawn_background(self: &Arc<Self>, task: impl Future<Output = ()> + Send + 'static) {
        // Counted before spawning, so a worker that starts one and then
        // exits never leaves the pool looking idle in between.
        self.background.fetch_add(1, Ordering::SeqCst);
        let done = BackgroundTask(Arc::clone(self));
        tokio::spawn(async move {
            let _done = done;
            task.await;
        });
    }

    fn spawn_missing(self: &Arc<Self>) {
        if *self.draining.borrow() {
            return;
        }
        let target = self.config.borrow().workers;
        let mut state = self.lock();
        for id in 0..target {
            if let Entry::Vacant(slot) = state.workers.entry(id) {
                slot.insert(Activity::Idle);
                tokio::spawn(Arc::clone(self).worker(id));
            }
        }
    }
}

/// Takes a finished background task off the count, however it ended.
#[derive(Debug)]
struct BackgroundTask(Arc<Shared>);

impl Drop for BackgroundTask {
    fn drop(&mut self) {
        self.0.background.fetch_sub(1, Ordering::SeqCst);
    }
}
