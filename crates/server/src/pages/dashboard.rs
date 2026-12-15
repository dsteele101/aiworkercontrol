//! The dashboard: the run controls, plan usage at a glance, the queue as
//! rows grouped by what each item needs, an inspector for one item, and the
//! latest runs.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::time::SystemTime;

use agent_backend::AgentEvent;
use maud::{Markup, PreEscaped, html};
use work_queue::{State as ItemState, WorkItem};
use worker_pool::{
    ActiveJob, Activity, ItemMeta, ItemSummary, PoolSnapshot, Project, TurnOutcome, TurnReason,
    TurnRecord,
};

use super::usage::usage_strip;
use super::{
    ago, clip, clip_to, duration, elapsed, icon, layout, project_hue, provider_mark, slug,
    unix_now, url_encode,
};
use crate::routes::MAX_WORKERS;
use crate::{AppState, Settings};

/// Agent events the inspector lists, newest first.
const FEED_EVENTS: usize = 30;
/// Shell commands the inspector's terminal shows.
const TERM_COMMANDS: usize = 12;
/// Rows a group shows before the rest go behind its "more" row.
const GROUP_ROWS: usize = 8;
/// Runs on the activity timeline.
const TIMELINE_RUNS: usize = 6;

/// The queue's groups, top to bottom: key, title, icon and color.
const GROUPS: [(&str, &str, &str, &str); 5] = [
    ("attention", "Needs attention", "alert", "var(--bad)"),
    ("inprogress", "In progress", "zap", "var(--accent)"),
    ("inreview", "In review", "eye", "var(--warn)"),
    ("open", "Queued", "clock", "var(--muted)"),
    ("closed", "Closed", "check", "var(--ok)"),
];

/// One item of the queue, ready to draw.
struct QueueRow<'a> {
    item: &'a WorkItem,
    state: ItemState,
    meta: ItemMeta,
    /// What the item is waiting on, in a sentence.
    status: String,
    /// The color class of `status`.
    tone: &'static str,
    /// A word or two for the status badge, its color class and its icon.
    badge: (&'static str, &'static str, &'static str),
    /// Whether the item needs the user's eye: held, failing or stuck.
    attn: bool,
    /// Lower sorts first within a group.
    rank: u8,
    pull_request: Option<String>,
    has_worktree: bool,
    /// The worker running it, and what that worker is doing.
    job: Option<(usize, &'a ActiveJob)>,
    max_turns: u32,
    /// Seconds since the item last changed state.
    age: Option<u64>,
}

impl QueueRow<'_> {
    /// The group the row is listed in.
    fn group(&self) -> &'static str {
        if self.attn {
            return "attention";
        }
        match self.state {
            ItemState::InProgress => "inprogress",
            ItemState::InReview => "inreview",
            ItemState::Open => "open",
            ItemState::Closed => "closed",
            ItemState::Hold => "attention",
        }
    }

    fn name(&self) -> &str {
        self.meta.title.as_deref().unwrap_or(&self.item.file)
    }
}

fn queue_row<'a>(
    app: &AppState,
    settings: &Settings,
    snapshot: &'a PoolSnapshot,
    projects: &[Project],
    state: ItemState,
    item: &'a WorkItem,
    now: SystemTime,
) -> QueueRow<'a> {
    let meta = app.pool().meta(state, item).unwrap_or_default();
    let max_turns = settings.max_turns.max(1);
    let used = format!("{} of {max_turns} turns used", meta.turns);
    let known = settings.projects.iter().any(|p| p.name == item.project);
    let (status, tone, rank, attn, badge) = match state {
        ItemState::Open => match &meta.last_error {
            Some(error) => (
                format!("retrying ({used}); last run: {error}"),
                "warn",
                1,
                true,
                ("Retrying", "warn", "retry"),
            ),
            None if !known => (
                format!("no project “{}” configured", item.project),
                "muted",
                1,
                true,
                ("No project", "warn", "alert"),
            ),
            None => (
                "open".to_string(),
                "muted",
                3,
                false,
                ("Queued", "idle", "clock"),
            ),
        },
        ItemState::InProgress => (
            "in progress".to_string(),
            "warn",
            3,
            false,
            ("Running", "info", "play"),
        ),
        ItemState::Hold => {
            let reason = meta
                .hold_reason
                .clone()
                .unwrap_or_else(|| "set aside for manual review".into());
            (
                format!("on hold: {reason}"),
                "bad",
                0,
                true,
                ("On hold", "bad", "hold"),
            )
        }
        ItemState::InReview if meta.needs_rework.is_some() => {
            let last = meta
                .last_error
                .as_ref()
                .map(|e| format!("; last run: {e}"))
                .unwrap_or_default();
            (
                format!("changes requested; waiting for a worker ({used}){last}"),
                "warn",
                0,
                true,
                ("Changes requested", "warn", "edit"),
            )
        }
        ItemState::InReview if meta.ci_running => (
            format!("waiting for CI to finish ({used})"),
            "warn",
            2,
            false,
            ("CI running", "info", "clock"),
        ),
        ItemState::InReview => (
            format!("in review ({used})"),
            "warn",
            3,
            false,
            ("In review", "info", "eye"),
        ),
        ItemState::Closed => (
            "closed".to_string(),
            "ok",
            4,
            false,
            ("Closed", "ok", "check"),
        ),
    };
    let pull_request = match state {
        ItemState::InReview => meta.pr_url.clone(),
        ItemState::Closed => app.pool().pull_request(state, item),
        _ => None,
    };
    let job = snapshot.workers.iter().find_map(|w| match &w.activity {
        Activity::Working(job) if job.item == *item => Some((w.id, &**job)),
        _ => None,
    });
    let age = app
        .pool()
        .queue()
        .path(state, item)
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| now.duration_since(t).ok())
        .map(|d| d.as_secs());
    QueueRow {
        item,
        state,
        has_worktree: state == ItemState::Closed
            && projects
                .iter()
                .find(|p| p.name == item.project)
                .is_some_and(|p| p.worktree_path(item).exists()),
        meta,
        status,
        tone,
        badge,
        attn,
        rank,
        pull_request,
        job,
        max_turns,
        age,
    }
}

/// The dashboard. `selected` is the item open in the inspector. A `live`
/// request is the page's own refresh, which skips reading the work history.
pub(crate) fn dashboard(
    app: &AppState,
    notice: Option<String>,
    selected: Option<&str>,
    live: bool,
) -> Markup {
    let snapshot = app.pool().snapshot();
    let settings = app.settings();
    let queue = app.pool().queue();
    let projects = app.pool().config().projects;
    let now = SystemTime::now();
    let items: Vec<_> = ItemState::ALL
        .iter()
        .map(|s| (*s, queue.list(*s).unwrap_or_default()))
        .collect();
    let hold_full = items
        .iter()
        .any(|(state, list)| *state == ItemState::Hold && list.len() >= settings.max_held.max(1));
    let rows: Vec<QueueRow> = items
        .iter()
        .flat_map(|(state, list)| list.iter().map(move |item| (*state, item)))
        .map(|(state, item)| queue_row(app, &settings, &snapshot, &projects, state, item, now))
        .collect();
    let selected = selected.and_then(|s| rows.iter().find(|r| r.item.to_string() == s));
    // The work history is a whole file to read, so only full page loads do.
    let history = if live {
        None
    } else {
        app.pool().history().ok()
    };
    let runs = selected.zip(history.as_ref()).map(|(row, history)| {
        history
            .iter()
            .find(|s| s.project == row.item.project && s.item == row.item.file)
            .map(|s| s.records.as_slice())
            .unwrap_or_default()
    });

    let body = html! {
        (status_section(&snapshot, &settings, hold_full, &rows))
        div #usage data-live { (usage_strip(&snapshot, &settings)) }
        (queue_section(&settings, &rows, selected.map(|r| r.item)))
        @if let Some(history) = &history { (timeline(history)) }
        (inspector(selected, runs))
    };
    layout("Dashboard", "dashboard", true, notice, body)
}

/// The page's heading and run controls, and what each worker is doing.
fn status_section(
    snapshot: &PoolSnapshot,
    settings: &Settings,
    hold_full: bool,
    rows: &[QueueRow],
) -> Markup {
    let count = |group: &str| rows.iter().filter(|r| r.group() == group).count();
    let (running, attention, queued) = (count("inprogress"), count("attention"), count("open"));
    let idle_reason = if !snapshot.running {
        None
    } else if snapshot.limited.is_some() {
        Some((
            "bad",
            "Waiting: plan usage reached the stop level.".to_string(),
        ))
    } else if !snapshot.intake {
        Some((
            "muted",
            "Waiting for review feedback; new work is paused.".to_string(),
        ))
    } else if hold_full {
        Some((
            "bad",
            format!(
                "Waiting: {} or more items are on hold. Return or close some to take new work.",
                settings.max_held
            ),
        ))
    } else {
        Some(("muted", "Waiting for open work.".to_string()))
    };
    html! {
        div #status data-live {
            div.pagehead {
                div {
                    h1 { "Dashboard" }
                    div.sub {
                        (running) " running · "
                        span class=[(attention > 0).then_some("bad")] { (attention) " need attention" }
                        " · " (queued) " queued"
                    }
                }
                div.status.acts {
                    @if !snapshot.intake {
                        span.pill.warn { "New work paused" }
                    } @else if hold_full {
                        span.pill.warn { "Hold is full" }
                    }
                    span.ctl-label { "Workers" }
                    span.stepper {
                        form.inline method="post" action="/workers" {
                            input type="hidden" name="count" value=(settings.workers.saturating_sub(1));
                            button disabled[settings.workers == 0] aria-label="Fewer workers" { "−" }
                        }
                        b { (settings.workers) }
                        form.inline method="post" action="/workers" {
                            input type="hidden" name="count" value=(settings.workers + 1);
                            button disabled[settings.workers >= MAX_WORKERS] aria-label="More workers" { "+" }
                        }
                    }
                    form.inline method="post" action="/intake" {
                        input type="hidden" name="on" value=(!snapshot.intake);
                        @if snapshot.intake {
                            button title="Stop taking items from open; keep reworking items in review" { (icon("pause")) "Pause new work" }
                        } @else {
                            button { (icon("play")) "Resume new work" }
                        }
                    }
                    @if snapshot.running {
                        form.inline method="post" action="/stop" { button.danger { (icon("stop")) "Stop" } }
                    } @else {
                        form.inline method="post" action="/start" { button.primary { (icon("play")) "Start" } }
                    }
                }
            }
            @if let Some(error) = &snapshot.last_error {
                div.banner { (icon("alert")) "Could not read the work queue: " (error) }
            }
            div.workers-line {
                @if snapshot.workers.is_empty() {
                    span { "No workers running. Press Start to begin." }
                }
                @for worker in &snapshot.workers {
                    @match &worker.activity {
                        Activity::Working(job) => {
                            span.wchip {
                                span.dot {}
                                a data-inspect href={ "/?item=" (url_encode(&job.item.to_string())) } {
                                    "Worker " (worker.id + 1) " · " (job.item.file)
                                }
                                span.timer { (elapsed(job.started)) }
                            }
                        }
                        Activity::Idle => {
                            span.wchip.idle {
                                span.dot {}
                                "Worker " (worker.id + 1) " · "
                                @if worker.id >= snapshot.target_workers || !snapshot.running { "stopping" } @else { "idle" }
                            }
                        }
                    }
                }
                @if snapshot.workers.iter().any(|w| matches!(w.activity, Activity::Idle)) {
                    @if let Some((tone, reason)) = &idle_reason { span class=(tone) { (reason) } }
                }
            }
        }
    }
}

/// The queue: project and attention filters, and a group of rows per kind
/// of item. Every toggle is a checkbox the rows react to in CSS, so none of
/// it is lost when the live section is swapped.
fn queue_section(settings: &Settings, rows: &[QueueRow], selected: Option<&WorkItem>) -> Markup {
    let names: BTreeSet<&str> = rows
        .iter()
        .map(|r| r.item.project.as_str())
        .chain(settings.projects.iter().map(|p| p.name.as_str()))
        .collect();
    let filter_css: String = names
        .iter()
        .map(|name| {
            let slug = slug(name);
            format!(
                ".qwrap:has(.pf:checked):not(:has(#pf-{slug}:checked)) .qrow.p-{slug} {{ display: none !important; }}\n\
                 .qwrap:has(#pf-{slug}:checked) label[for=pf-{slug}] {{ background: var(--accent-soft); color: var(--accent); }}\n"
            )
        })
        .collect();
    let held = rows.iter().any(|r| r.state == ItemState::Hold);
    html! {
        div.qwrap {
            style { (PreEscaped(filter_css)) }
            @for name in &names {
                input.t.pf type="checkbox" id={ "pf-" (slug(name)) } data-name=(name);
            }
            input.t #qa type="checkbox";
            @for (key, ..) in GROUPS {
                input.t type="checkbox" id={ "g-" (key) } checked[key == "closed"];
                input.t type="checkbox" id={ "m-" (key) };
            }
            div.qfilters {
                details.menu.left {
                    summary.fpill { (icon("filter")) "Project: " b #pf-label { "All" } (icon("chev")) }
                    div {
                        @for name in &names {
                            label.check for={ "pf-" (slug(name)) } style={ "--hue: hsl(" (project_hue(name)) " 65% 55%)" } {
                                span.fpill style="border:0; box-shadow:none; padding:0; background:none" { i.sw {} } (name)
                            }
                        }
                    }
                }
                label.fpill for="qa" { (icon("alert")) b { "Needs attention only" } }
            }
            div #queue data-live {
                div.groups {
                    @for (key, title, ico, color) in GROUPS {
                        @let mut list: Vec<&QueueRow> = rows.iter().filter(|r| r.group() == key).collect();
                        (group(key, title, ico, color, &mut list, selected, key == "attention" && held))
                    }
                }
            }
        }
    }
}

/// One group of the queue. Past `GROUP_ROWS` rows, the rest wait behind a
/// "more" row; items that need attention are never hidden.
fn group(
    key: &str,
    title: &str,
    ico: &str,
    color: &str,
    rows: &mut [&QueueRow],
    selected: Option<&WorkItem>,
    held: bool,
) -> Markup {
    if key == "closed" {
        // Most recently closed first.
        rows.sort_by_key(|r| r.age.unwrap_or(u64::MAX));
    } else {
        rows.sort_by_key(|r| (r.rank, Reverse(r.meta.turns)));
    }
    let shown = if key == "attention" || rows.len() <= GROUP_ROWS {
        rows.len()
    } else {
        GROUP_ROWS - 1
    };
    let hidden = rows.len() - shown;
    html! {
        section.group.empty[rows.is_empty()] id={ "grp-" (key) } style={ "--gc: " (color) } {
            div.ghead {
                label.gl for={ "g-" (key) } { (icon(ico)) (title) span.n { "(" (rows.len()) ")" } }
                @if held {
                    span.gacts {
                        form.inline method="post" action="/resume-all" {
                            button.sm title="Reset the turn count of every held item and give them all back to the agents" { "Return all held to agent" }
                        }
                        form.inline method="post" action="/close-all" onsubmit="return confirm('Close every held item without more work?')" {
                            button.sm title="Close every held item without more work" { "Close all held" }
                        }
                    }
                }
                label.chev for={ "g-" (key) } aria-label={ "Show or hide " (title) } { (icon("chev")) }
            }
            div.rows {
                @for (i, row) in rows.iter().enumerate() {
                    (row_markup(row, i >= shown, selected == Some(row.item)))
                }
                @if hidden > 0 {
                    label.rmore.rm for={ "m-" (key) } { "+" (hidden) " more" }
                    label.rmore.rless for={ "m-" (key) } { "Show fewer" }
                }
                @if rows.is_empty() { div.rempty { "Nothing here" } }
            }
        }
    }
}

fn row_markup(r: &QueueRow, extra: bool, selected: bool) -> Markup {
    let item = r.item;
    let class = format!(
        "qrow p-{}{}{}{}",
        slug(&item.project),
        if r.attn { " attn" } else { "" },
        if extra { " extra" } else { "" },
        if selected { " sel" } else { "" },
    );
    let text = format!("{item} {} {}", r.name(), r.badge.0).to_lowercase();
    let (label, tone, ico) = r.badge;
    html! {
        div class=(class) data-text=(text) style={ "--hue: hsl(" (project_hue(&item.project)) " 65% 55%)" } {
            div.st { span class={ "badge-st " (tone) } title=(r.status) { (icon(ico)) (label) } }
            div.ttl {
                span.rproj { i {} (item.project) }
                a.open data-inspect href={ "/?item=" (url_encode(&item.to_string())) } title=(item) { (r.name()) }
                @if r.meta.title.is_some() { span.file { (item.file) } }
            }
            div.who {
                @if let Some((id, job)) = r.job {
                    (provider_mark(job.provider)) b { "Worker " (id + 1) }
                } @else {
                    span.faint { "—" }
                }
            }
            div.prog { (progress(r)) }
            div.age { @if let Some(age) = r.age { (ago(age)) } }
            div.acts { (actions(r, false)) }
            @if r.attn { div.rerr.(r.tone) title=(r.status) { (r.status) } }
        }
    }
}

/// What a running item's agent is doing, or how many turns an item has used.
fn progress(r: &QueueRow) -> Markup {
    if let Some((_, job)) = r.job {
        return html! {
            div.txt { span { (job_activity(job)) } span.timer { (elapsed(job.started)) } }
            div.track.run { b {} }
        };
    }
    let spent = r.meta.turns.min(r.max_turns) * 100 / r.max_turns.max(1);
    let tone = if r.meta.turns >= r.max_turns {
        Some("bad")
    } else if r.meta.turns + 1 >= r.max_turns {
        Some("warn")
    } else {
        None
    };
    html! {
        div.txt { span { (r.meta.turns) " of " (r.max_turns) " turns" } }
        div.track.(tone.unwrap_or_default()) { b style={ "width: " (spent) "%" } {} }
    }
}

/// The actions an item takes. A row keeps the review actions in a menu; the
/// inspector (`full`) lays them all out.
fn actions(r: &QueueRow, full: bool) -> Markup {
    let item = r.item;
    let encoded = url_encode(&item.to_string());
    let hidden = html! { input type="hidden" name="item" value=(item); };
    let check = html! {
        form.inline method="post" action="/review/check" {
            (hidden)
            button.sm title="Read the latest reviews, comments and CI results now, and queue a rework if they ask for changes" { "Check latest" }
        }
    };
    let rework = html! {
        form.inline method="post" action="/review/rework" {
            (hidden)
            button.sm title="Act on feedback on the latest commit even if a rework already answered it, for when that rework changed nothing" { "Rework again" }
        }
    };
    let bump = html! {
        form.inline method="post" action="/review/bump" {
            (hidden)
            button.sm title="Push an empty commit to the pull request so the remote checks run again" { "Bump PR" }
        }
    };
    let pr = html! {
        @if let Some(url) = &r.pull_request {
            a.btn.sm href=(url) target="_blank" rel="noopener" title="Open the pull request" { (icon("pr")) "PR" }
        }
    };
    let result = html! { a.btn.sm href={ "/result?item=" (encoded) } { (icon("file")) "Result" } };
    html! {
        @match r.state {
            ItemState::Hold => {
                form.inline method="post" action="/resume" {
                    (hidden)
                    button.sm title="Reset its turn count and give it back to the agents" { "Return to agent" }
                }
                form.inline method="post" action="/close" {
                    (hidden)
                    button.sm title="Close it without more work, such as after its pull request was closed" { "Close" }
                }
            }
            ItemState::InReview => {
                (pr)
                @if full {
                    (result)
                    @if r.pull_request.is_some() { (check) (rework) (bump) }
                } @else if r.pull_request.is_some() {
                    details.menu {
                        summary.btn.sm { "Next action" (icon("chev")) }
                        div { (check) (rework) (bump) }
                    }
                }
            }
            ItemState::Closed => {
                @if full { (result) (pr) }
                @if r.has_worktree {
                    form.inline method="post" action="/cleanup" {
                        (hidden)
                        button.sm title="Remove the worktree; delete the branch too if it is merged" { "Clean up" }
                    }
                }
            }
            ItemState::Open | ItemState::InProgress => {
                @if full && r.meta.turns > 0 { (result) }
            }
        }
    }
}

/// The latest runs across all items, newest first.
fn timeline(history: &[ItemSummary]) -> Markup {
    let mut runs: Vec<&TurnRecord> = history.iter().flat_map(|s| &s.records).collect();
    runs.sort_by_key(|r| Reverse(r.ended_at));
    runs.truncate(TIMELINE_RUNS);
    let now = unix_now();
    html! {
        @if !runs.is_empty() {
            section.panel.tline {
                h3 { "Recent activity" }
                ol {
                    @for run in runs {
                        @let (verb, color) = outcome(run);
                        li style={ "--tc: " (color) } {
                            time { (ago(now.saturating_sub(run.ended_at))) " · " (run.provider.label()) }
                            span.what title={ (run.project) "/" (run.item) " " (verb) } {
                                a data-inspect href={ "/?item=" (url_encode(&format!("{}/{}", run.project, run.item))) } {
                                    b { (run.item) }
                                }
                                " " (verb)
                            }
                        }
                    }
                }
            }
        }
    }
}

/// How a run ended, in a few words, and its color.
fn outcome(run: &TurnRecord) -> (&'static str, &'static str) {
    match (run.outcome, run.reason) {
        (TurnOutcome::Review, TurnReason::Rework) => ("reworked", "var(--accent)"),
        (TurnOutcome::Review, _) => ("sent for review", "var(--accent)"),
        (TurnOutcome::Closed, _) => ("finished", "var(--ok)"),
        (TurnOutcome::Hold, _) => ("put on hold", "var(--bad)"),
        (TurnOutcome::Failed, _) => ("run failed", "var(--warn)"),
    }
}

fn state_label(state: ItemState) -> &'static str {
    match state {
        ItemState::Open => "Open",
        ItemState::InProgress => "In progress",
        ItemState::InReview => "In review",
        ItemState::Hold => "On hold",
        ItemState::Closed => "Closed",
    }
}

/// The drawer for the item open in the inspector: its actions, what its
/// worker is doing, its status and, on a full page load, its runs.
fn inspector(row: Option<&QueueRow>, runs: Option<&[TurnRecord]>) -> Markup {
    let now = unix_now();
    html! {
        aside #inspector.inspector.open[row.is_some()] aria-label="Item inspector" {
            @if let Some(r) = row {
                @let (label, tone, ico) = r.badge;
                div #ins-live data-live {
                    div.ins-head {
                        div.t {
                            h2 { (r.item.file) }
                            span class={ "badge-st " (tone) } { (icon(ico)) (label) }
                            a.close data-inspect="close" href="/" aria-label="Close the inspector" { (icon("x")) }
                        }
                        div.sub { (r.item.project) @if r.meta.title.is_some() { " · " (r.name()) } }
                        div.acts { (actions(r, true)) }
                    }
                    @if let Some((id, job)) = r.job {
                        section.ins-sec {
                            h3 { "Worker & provider" span.timer { (elapsed(job.started)) " elapsed" } }
                            dl.kv {
                                dt { "Worker" } dd { "Worker " (id + 1) }
                                dt { "Provider" } dd { span.inline-mark { (provider_mark(job.provider)) (job.provider.label()) } }
                                @if !job.model.is_empty() { dt { "Model" } dd { code { (job.model) } } }
                                @if !job.effort.is_empty() { dt { "Effort" } dd { (job.effort) } }
                            }
                        }
                        section.ins-sec { h3 { "Now" } (now_line(job)) }
                        section.ins-sec {
                            h3 { "Live activity" }
                            ul.feed {
                                @for (i, event) in job.events.iter().rev().take(FEED_EVENTS).enumerate() {
                                    li class=[(i == 0).then_some("cur")] {
                                        span.ic { (icon(event_icon(event))) }
                                        span { (event_line(event)) }
                                    }
                                }
                                @if job.events.is_empty() { li { span.ic { (icon("dot")) } span.muted { "Starting agent…" } } }
                            }
                        }
                        @let commands = commands(job);
                        @if !commands.is_empty() {
                            section.ins-sec {
                                h3 { "Terminal" span.muted.small { "commands the agent ran" } }
                                pre.term {
                                    @for command in commands { span.p { "$ " } (command) "\n" }
                                }
                            }
                        }
                    }
                    section.ins-sec {
                        h3 { "Status" }
                        dl.kv {
                            dt { "State" } dd { (state_label(r.state)) }
                            dt { "Status" } dd.(r.tone) { (r.status) }
                            dt { "Turns" } dd { (r.meta.turns) " of " (r.max_turns) }
                            @if let Some(url) = r.pull_request.as_ref().or(r.meta.pr_url.as_ref()) {
                                dt { "Pull request" }
                                dd { a href=(url) target="_blank" rel="noopener" { (r.meta.pr_title.as_deref().unwrap_or(url)) } }
                            }
                            @if let Some(age) = r.age { dt { "Last moved" } dd { (ago(age)) } }
                            dt { "File" } dd { code { (r.item) } }
                        }
                    }
                }
                div #ins-runs {
                    @if let Some(runs) = runs.filter(|runs| !runs.is_empty()) {
                        section.ins-sec {
                            h3 { "Runs" span.muted.small { (runs.len()) } }
                            ul.runs {
                                @for run in runs.iter().rev() {
                                    li {
                                        // A rework opens to show the feedback it was given.
                                        @if run.reason == TurnReason::Rework {
                                            details {
                                                summary.row title="Show the feedback this run was given" { (run_row(run, now)) }
                                                div.fb {
                                                    h4 { "Feedback" }
                                                    @if let Some(feedback) = &run.feedback_text {
                                                        pre.term { (feedback) }
                                                    } @else {
                                                        p.muted.small {
                                                            "Not recorded: this run predates keeping the feedback's text."
                                                            @if !run.feedback.is_empty() { " It was made of: " (run.feedback.join(", ")) "." }
                                                        }
                                                    }
                                                }
                                            }
                                        } @else {
                                            div.row { (run_row(run, now)) }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A run's line in the inspector: its number, why it ran and how it ended,
/// and when.
fn run_row(run: &TurnRecord, now: u64) -> Markup {
    let (verb, color) = outcome(run);
    html! {
        span.n { "#" (run.turn) }
        span {
            span style={ "color: " (color) } { (reason_label(run.reason)) ", " (verb) }
            div.muted.small {
                (run.provider.label())
                @if !run.models.is_empty() { " · " (run.models.join(" + ")) }
                " · " (duration(run.duration_ms / 1000))
                @if let Some(error) = &run.error { " · " (clip_to(error, 80)) }
            }
        }
        span.muted.small { (ago(now.saturating_sub(run.ended_at))) }
    }
}

fn reason_label(reason: TurnReason) -> &'static str {
    match reason {
        TurnReason::First => "First run",
        TurnReason::Retry => "Retry",
        TurnReason::Rework => "Rework",
    }
}

/// The shell commands of a job's agent, oldest first.
fn commands(job: &ActiveJob) -> Vec<&str> {
    let all: Vec<&str> = job
        .events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolUse { name, detail, .. } if is_shell(name) => Some(detail.trim()),
            _ => None,
        })
        .collect();
    all[all.len().saturating_sub(TERM_COMMANDS)..].to_vec()
}

fn is_shell(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "run_command" | "run_shell_command"
    )
}

/// An icon for the kind of step an agent event is.
fn event_icon(event: &AgentEvent) -> &'static str {
    match event {
        AgentEvent::ToolUse { name, .. } => match name.to_ascii_lowercase().as_str() {
            "read" | "view_file" | "read_file" => "file",
            "edit" | "write" | "multiedit" | "write_file" | "replace" => "edit",
            "grep" | "glob" | "search" | "grep_search" | "find_by_name" => "search",
            "bash" | "shell" | "run_command" | "run_shell_command" => "terminal",
            _ => "zap",
        },
        AgentEvent::Text(_) => "text",
        AgentEvent::Finished { ok: true, .. } => "check",
        AgentEvent::Finished { ok: false, .. } => "x",
        _ => "dot",
    }
}

fn event_line(event: &AgentEvent) -> Markup {
    html! {
        @match event {
            AgentEvent::Text(text) => (clip(text)),
            AgentEvent::ToolUse { name, detail, .. } => { code { (name) } " " (clip(detail)) },
            AgentEvent::Notice(text) => span.muted { (clip(text)) },
            AgentEvent::Usage(_) => span.muted { "Plan usage updated" },
            AgentEvent::Model(model) => span.muted { "Model: " (model) },
            AgentEvent::Metrics(_) => span.muted { "Token usage reported" },
            AgentEvent::ToolResult { ok, .. } => span.muted { "Step " (if *ok { "done" } else { "failed" }) },
            // Claude ends a turn while its background commands run, then
            // carries on, so this is not necessarily the end of the run.
            AgentEvent::Finished { ok: true, summary } => {
                span.ok { "Turn ended" } @if let Some(s) = summary { ": " (clip(s)) }
            },
            AgentEvent::Status(text) => span.muted { (clip(text)) },
            AgentEvent::Background(tasks) => span.muted { "Background: " (tasks.join("; ")) },
            AgentEvent::Finished { ok: false, summary } => {
                span.bad { "Agent failed" @if let Some(s) = summary { ": " (clip(s)) } }
            },
        }
    }
}

/// What a job's agent is doing, in a few words.
fn job_activity(job: &ActiveJob) -> String {
    if !job.background.is_empty() {
        return "Waiting on background work".to_string();
    }
    match job.events.back() {
        Some(AgentEvent::ToolUse { name, detail, .. }) => activity(name, detail),
        Some(AgentEvent::Finished { .. }) => "Wrapping up".to_string(),
        None => "Starting".to_string(),
        Some(_) => "Thinking".to_string(),
    }
}

/// What the agent is doing right now, and for how long: waiting on
/// background commands, running a step, or thinking; then its own latest
/// account of where it stands.
fn now_line(job: &ActiveJob) -> Markup {
    html! {
        div.now {
            @if !job.background.is_empty() {
                span.warn { "Waiting on " (job.background.join("; ")) }
                " " span.timer { (elapsed(job.background_since.unwrap_or(job.last_event))) }
            } @else {
                @match job.events.back() {
                    Some(AgentEvent::ToolUse { name, detail, .. }) => {
                        strong { (activity(name, detail)) }
                        " " span.timer { (elapsed(job.last_event)) }
                        @if !detail.is_empty() { div { code { (clip_to(detail, 120)) } } }
                    }
                    Some(AgentEvent::Finished { .. }) => {
                        strong { "Wrapping up" } " " span.timer { (elapsed(job.last_event)) }
                    }
                    None => { strong { "Starting" } " " span.timer { (elapsed(job.started)) } }
                    Some(_) => { strong { "Thinking" } " " span.timer { (elapsed(job.last_event)) } }
                }
            }
            @if let Some(status) = &job.status {
                div.muted { "Agent's status: " (status) }
            }
        }
    }
}

/// A plain description of a tool call: for shell commands, what the
/// command is for when it is a common one.
fn activity(tool: &str, detail: &str) -> String {
    if is_shell(tool) {
        let command = detail.trim_start();
        let label = if command.contains("clippy") {
            "Linting (clippy)"
        } else if command.contains("nextest") || command.contains("cargo test") {
            "Running tests"
        } else if command.contains("cargo build") || command.contains("cargo check") {
            "Building"
        } else if command.contains("cargo fmt") || command.contains("rustfmt") {
            "Formatting"
        } else if command.contains("check-parser-combinators") {
            "Running Gate A"
        } else if command.starts_with("git ") {
            "Running git"
        } else if command.starts_with("gh ") {
            "Querying GitHub"
        } else {
            "Running a command"
        };
        return label.to_string();
    }
    let label = match tool.to_ascii_lowercase().as_str() {
        "read" | "view_file" | "read_file" => "Reading",
        "edit" | "write" | "multiedit" | "write_file" | "replace" => "Editing",
        "grep" | "glob" | "search" | "grep_search" | "find_by_name" => "Searching",
        "webfetch" | "websearch" | "web_search" | "read_url_content" => "Looking it up",
        "todowrite" => "Planning",
        "task" | "agent" => "Delegating to a subagent",
        _ => return format!("Using {tool}"),
    };
    label.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_commands_get_plain_names() {
        assert_eq!(
            activity(
                "Bash",
                "cargo clippy --workspace --all-targets -- -D warnings"
            ),
            "Linting (clippy)"
        );
        assert_eq!(
            activity("Bash", "cargo nextest run -p engine"),
            "Running tests"
        );
        assert_eq!(activity("shell", "git status"), "Running git");
        assert_eq!(activity("Bash", "ls -la"), "Running a command");
        assert_eq!(activity("view_file", "/a.rs"), "Reading");
        assert_eq!(activity("Monitor", ""), "Using Monitor");
    }
}
