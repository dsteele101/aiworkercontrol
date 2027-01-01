//! Request handlers. Every form posts, applies its change, sets a notice
//! when there is something to say, and redirects back to a page.

use std::collections::HashMap;

use agent_backend::{Cli, Provider};
use axum::Router;
use axum::extract::{Form, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use work_queue::{RESULT_SUFFIX, State as ItemState, WorkItem};
use worker_pool::{
    Balancing, BranchOutcome, ClaimOrder, IssueOrder, IssueSource, PoolError, Project,
    ProviderLimits, PullRequests, ReviewChange, Scheme,
};

use crate::{AppState, Level, pages};

/// The most workers the UI allows.
pub(crate) const MAX_WORKERS: usize = 32;
/// The highest turn limit the UI allows.
pub(crate) const MAX_TURNS: u32 = 50;
/// The highest limit on items on hold the UI allows.
pub(crate) const MAX_HELD: usize = 1000;
/// The most days a rejected suggestion may be kept.
pub(crate) const MAX_RETENTION_DAYS: u32 = 365;
/// The highest provider weight the UI allows.
pub(crate) const MAX_WEIGHT: u32 = 100;
/// The most build jobs a project's agents may run at once.
pub(crate) const MAX_BUILD_JOBS: u32 = 64;
pub(crate) const MAX_ISSUE_BATCH: u32 = 100;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(dashboard))
        .route("/usage", get(usage_page))
        .route("/history", get(history_page))
        .route("/history.json", get(history_json))
        .route("/commands", get(commands_page))
        .route("/commands.json", get(commands_json))
        .route("/map", get(map_page))
        .route("/map.json", get(map_json))
        .route("/map/history.json", get(map_history_json))
        .route("/map/export", get(map_export))
        .route("/map/run", post(run_map))
        .route("/map/auto", post(set_auto_map))
        .route("/static/{name}", get(static_file))
        .route("/settings", get(settings_page))
        .route("/result", get(result))
        .route("/start", post(start))
        .route("/stop", post(stop))
        .route("/intake", post(intake))
        .route("/workers", post(set_workers))
        .route("/resume", post(resume))
        .route("/close", post(close))
        .route("/top", post(move_to_top))
        .route("/resume-all", post(resume_all))
        .route("/close-all", post(close_all))
        .route("/work", get(work_page))
        .route("/work/new", post(create_item))
        .route("/import", post(import_pull_request))
        .route("/import/issue", post(import_issue_link))
        .route("/review/check", post(check_review))
        .route("/review/rework", post(rework_review))
        .route("/review/bump", post(bump_review))
        .route("/suggestions", get(suggestions_page))
        .route("/suggestions/accept", post(accept_suggestion))
        .route("/suggestions/reject", post(reject_suggestion))
        .route("/suggestions/restore", post(restore_suggestion))
        .route("/suggestions/comment", post(comment_suggestion))
        .route("/research", post(set_research))
        .route("/research/focus", post(set_research_focus))
        .route("/research/accept", post(accept_finding))
        .route("/research/reject", post(reject_finding))
        .route("/research/restore", post(restore_finding))
        .route("/research/file", post(file_finding))
        .route("/research/queue-issue", post(queue_filed_finding))
        .route("/research/leave-issue", post(leave_filed_finding))
        .route("/notes", get(notes_page))
        .route("/notes/revert", post(revert_notes))
        .route("/notes/compact", post(compact_notes))
        .route("/settings/max-turns", post(set_max_turns))
        .route("/settings/max-held", post(set_max_held))
        .route("/settings/reassess-after", post(set_reassess_after))
        .route(
            "/settings/max-unreviewed-reworks",
            post(set_max_unreviewed_reworks),
        )
        .route("/settings/suggestion-retention", post(set_retention))
        .route("/settings/review-comments", post(set_review_comments))
        .route("/settings/ci-logs", post(set_ci_logs))
        .route("/settings/auto-update", post(set_auto_update))
        .route("/settings/claim-order", post(set_claim_order))
        .route("/settings/limits", post(set_limits))
        .route("/settings/provider-limits", post(set_provider_limits))
        .route("/settings/balancing", post(set_balancing))
        .route("/usage/override", post(override_stop))
        .route("/cleanup", post(clean_up))
        .route("/settings/active", post(set_active))
        .route("/settings/provider", post(save_provider))
        .route("/settings/provider/enabled", post(set_provider_enabled))
        .route("/settings/projects", post(add_project))
        .route("/settings/projects/delete", post(delete_project))
        .route("/settings/projects/active", post(set_project_active))
        .route("/login", post(start_login))
        .route("/login/input", post(login_input))
}

#[derive(Deserialize)]
struct DashboardQuery {
    /// Set by the page's own refresh, which must not use up a notice meant
    /// for the next page the user opens.
    #[serde(default)]
    live: Option<String>,
    /// The item open in the dashboard's inspector.
    #[serde(default)]
    item: Option<String>,
}

async fn dashboard(State(app): State<AppState>, Query(q): Query<DashboardQuery>) -> Html<String> {
    let notice = if q.live.is_some() {
        None
    } else {
        app.take_notice()
    };
    Html(pages::dashboard(&app, notice, q.item.as_deref(), q.live.is_some()).into_string())
}

async fn usage_page(State(app): State<AppState>, Query(q): Query<DashboardQuery>) -> Html<String> {
    let notice = if q.live.is_some() {
        None
    } else {
        app.take_notice()
    };
    Html(pages::usage(&app, notice, q.live.is_some()).into_string())
}

async fn settings_page(State(app): State<AppState>) -> Html<String> {
    let notice = app.take_notice();
    let settings = app.settings();
    let cli_dir = settings.cli_dir.as_deref();
    let logins = app.logins();
    let (claude, codex, antigravity, vibe, freebuff, kilo) = tokio::join!(
        logins.status(Cli::Claude, cli_dir),
        logins.status(Cli::Codex, cli_dir),
        logins.status(Cli::Antigravity, cli_dir),
        logins.status(Cli::Vibe, cli_dir),
        logins.status(Cli::Freebuff, cli_dir),
        logins.status(Cli::Kilo, cli_dir),
    );
    let status = |cli| match cli {
        Cli::Claude => claude,
        Cli::Codex => codex,
        Cli::Antigravity => antigravity,
        Cli::Vibe => vibe,
        Cli::Freebuff => freebuff,
        Cli::Kilo => kilo,
    };
    Html(pages::settings(&app, &settings, status, notice).into_string())
}

async fn history_page(State(app): State<AppState>) -> Html<String> {
    Html(pages::history(app.take_notice()).into_string())
}

/// Every item's history summary, for the history page to draw.
async fn history_json(State(app): State<AppState>) -> Response {
    #[derive(serde::Serialize)]
    struct History {
        generated_at: u64,
        items: Vec<worker_pool::ItemSummary>,
    }
    match app.pool().history() {
        Ok(items) => {
            let generated_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            axum::Json(History {
                generated_at,
                items,
            })
            .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn commands_page(State(app): State<AppState>) -> Html<String> {
    Html(pages::commands(app.take_notice()).into_string())
}

/// Every tool call in the command log, each with the key it is grouped
/// under, for the commands page to draw.
async fn commands_json(State(app): State<AppState>) -> Response {
    #[derive(serde::Serialize)]
    struct Call {
        #[serde(flatten)]
        record: worker_pool::CommandRecord,
        key: String,
    }
    #[derive(serde::Serialize)]
    struct Commands {
        generated_at: u64,
        commands: Vec<Call>,
    }
    match app.pool().commands() {
        Ok(records) => {
            let generated_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let commands = records
                .into_iter()
                .map(|record| Call {
                    key: record.key(),
                    record,
                })
                .collect();
            axum::Json(Commands {
                generated_at,
                commands,
            })
            .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct MapQuery {
    #[serde(default)]
    live: Option<String>,
    #[serde(default)]
    project: Option<String>,
}

async fn map_page(State(app): State<AppState>, Query(q): Query<MapQuery>) -> Html<String> {
    let notice = if q.live.is_some() {
        None
    } else {
        app.take_notice()
    };
    Html(pages::map(&app, q.project.as_deref(), notice).into_string())
}

/// A project's map and the pull requests on it, for the map page to draw.
async fn map_json(State(app): State<AppState>, Query(q): Query<MapQuery>) -> Response {
    match app.pool().map(q.project.as_deref().unwrap_or_default()) {
        Ok(view) => axum::Json(view).into_response(),
        Err(e @ PoolError::UnknownProject(_)) => {
            (StatusCode::NOT_FOUND, e.to_string()).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// The versions a project's map has gone through, for the map page to draw.
async fn map_history_json(State(app): State<AppState>, Query(q): Query<MapQuery>) -> Response {
    match app
        .pool()
        .map_history(q.project.as_deref().unwrap_or_default())
    {
        Ok(history) => axum::Json(history).into_response(),
        Err(e @ PoolError::UnknownProject(_)) => {
            (StatusCode::NOT_FOUND, e.to_string()).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct MapExportQuery {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

/// Exports a project's finished map as HTML, PDF or Markdown for download.
async fn map_export(State(app): State<AppState>, Query(q): Query<MapExportQuery>) -> Response {
    let raw_format = q.format.as_deref().unwrap_or_default();
    let Some(format) = crate::map_export::ExportFormat::parse(raw_format) else {
        return (
            StatusCode::BAD_REQUEST,
            "Unsupported export format (expected html, pdf, or markdown).",
        )
            .into_response();
    };
    let project = q.project.as_deref().unwrap_or_default();
    let view = match app.pool().map(project) {
        Ok(view) => view,
        Err(e @ PoolError::UnknownProject(_)) => {
            return (StatusCode::NOT_FOUND, e.to_string()).into_response();
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let Some(map) = &view.map else {
        return (
            StatusCode::NOT_FOUND,
            format!("{} has no finished map yet.", view.project),
        )
            .into_response();
    };
    let history = match app.pool().map_history(project) {
        Ok(history) => history,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let exported = crate::map_export::export(map, &view.pulls, &history, format);
    let disposition = format!("attachment; filename=\"{}\"", exported.filename);
    (
        [
            (header::CONTENT_TYPE, exported.content_type.to_string()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CACHE_CONTROL, "no-store".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        exported.body,
    )
        .into_response()
}

/// The map page of `project`.
fn to_map(project: &str) -> Redirect {
    Redirect::to(&format!("/map?project={}", pages::url_encode(project)))
}

#[derive(Deserialize)]
struct RunMapForm {
    project: String,
    /// Whether to draw a new map rather than bring the old one up to date.
    afresh: bool,
}

async fn run_map(State(app): State<AppState>, Form(f): Form<RunMapForm>) -> Redirect {
    let outcome = match app.pool().map_project(&f.project, f.afresh) {
        Ok(()) => Ok(format!(
            "Mapping {}. If nothing changed since it was last mapped, the map stays as it is.",
            f.project
        )),
        Err(e) => Err(format!("Could not map {}: {e}", f.project)),
    };
    app.notify_outcome(outcome);
    to_map(&f.project)
}

#[derive(Deserialize)]
struct AutoMapForm {
    project: String,
    on: bool,
}

async fn set_auto_map(State(app): State<AppState>, Form(f): Form<AutoMapForm>) -> Redirect {
    let saved = app.update_settings(|s| {
        let project = s
            .projects
            .iter_mut()
            .find(|p| p.name == f.project)
            .ok_or(format!("No project named {}.", f.project))?;
        project.auto_map = f.on;
        Ok(())
    });
    if saved.is_ok() {
        app.notify(if f.on {
            format!(
                "{} is mapped as changes land, while workers run.",
                f.project
            )
        } else {
            format!("{} is mapped only when you ask for it.", f.project)
        });
    }
    report(&app, saved);
    to_map(&f.project)
}

/// The stylesheet, the pages' scripts and the provider logos, compiled in
/// so they work offline.
async fn static_file(Path(name): Path<String>) -> Response {
    const JS: &str = "text/javascript; charset=utf-8";
    const CSS: &str = "text/css; charset=utf-8";
    const SVG: &str = "image/svg+xml";
    const PNG: &str = "image/png";
    let (body, kind): (&'static [u8], &str) = match name.as_str() {
        "app.css" => (include_bytes!("../assets/app.css"), CSS),
        "app.js" => (include_bytes!("../assets/app.js"), JS),
        "chart.umd.js" => (include_bytes!("../assets/chart.umd.js"), JS),
        "history.js" => (include_bytes!("../assets/history.js"), JS),
        "commands.js" => (include_bytes!("../assets/commands.js"), JS),
        "map.js" => (include_bytes!("../assets/map.js"), JS),
        "map_history.js" => (include_bytes!("../assets/map_history.js"), JS),
        "map_history.css" => (include_bytes!("../assets/map_history.css"), CSS),
        "d3.min.js" => (include_bytes!("../assets/d3.min.js"), JS),
        "fallbacks.js" => (include_bytes!("../assets/fallbacks.js"), JS),
        "limits.js" => (include_bytes!("../assets/limits.js"), JS),
        "claude.svg" => (include_bytes!("../assets/providers/claude.svg"), SVG),
        "openai.svg" => (include_bytes!("../assets/providers/openai.svg"), SVG),
        "googlegemini.svg" => (include_bytes!("../assets/providers/googlegemini.svg"), SVG),
        "cloudflare.svg" => (include_bytes!("../assets/providers/cloudflare.svg"), SVG),
        "deepseek.png" => (include_bytes!("../assets/providers/deepseek.png"), PNG),
        "mistral.svg" => (include_bytes!("../assets/providers/mistral.svg"), SVG),
        "freebuff.png" => (include_bytes!("../assets/providers/freebuff.png"), PNG),
        "kilo.png" => (include_bytes!("../assets/providers/kilo.png"), PNG),
        "openrouter.png" => (include_bytes!("../assets/providers/openrouter.png"), PNG),
        _ => return (StatusCode::NOT_FOUND, "no such file").into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, kind),
            // Revalidated each time, so an upgrade shows at once.
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

#[derive(Deserialize)]
struct ItemQuery {
    item: String,
}

async fn result(State(app): State<AppState>, Query(q): Query<ItemQuery>) -> Response {
    let queue = app.pool().queue();
    // Only items actually listed in some state are served, so the query
    // cannot name an arbitrary path.
    let found = ItemState::ALL.into_iter().find_map(|state| {
        let items = queue.list(state).unwrap_or_default();
        items
            .into_iter()
            .find(|i| i.to_string() == q.item)
            .map(|item| (state, item))
    });
    let Some((state, item)) = found else {
        return (StatusCode::NOT_FOUND, "no such item").into_response();
    };
    let path = queue.sidecar_path(state, &item, RESULT_SUFFIX);
    let body = std::fs::read_to_string(&path).unwrap_or_else(|e| format!("(no result file: {e})"));
    Html(pages::result(&item, &body).into_string()).into_response()
}

async fn start(State(app): State<AppState>) -> Redirect {
    let settings = app.settings();
    if let Err(e) = settings.active_config() {
        app.notify_at(Level::Error, format!("Not started: {e}."));
    } else if settings.projects.is_empty() {
        app.notify_at(
            Level::Error,
            "Not started: add a project in Settings first.",
        );
    } else {
        app.pool().start();
    }
    Redirect::to("/")
}

async fn stop(State(app): State<AppState>) -> Redirect {
    app.pool().stop();
    app.notify("Stopping: workers finish their current item, then stop.");
    Redirect::to("/")
}

#[derive(Deserialize)]
struct IntakeForm {
    on: bool,
}

async fn intake(State(app): State<AppState>, Form(f): Form<IntakeForm>) -> Redirect {
    app.pool().set_intake(f.on);
    if !f.on {
        app.notify("New work paused: workers only rework items in review.");
    }
    Redirect::to("/")
}

#[derive(Deserialize)]
struct WorkersForm {
    count: usize,
    #[serde(default)]
    back: Option<String>,
}

async fn set_workers(State(app): State<AppState>, Form(f): Form<WorkersForm>) -> Redirect {
    let count = f.count.min(MAX_WORKERS);
    report(
        &app,
        app.update_settings(|s| {
            s.workers = count;
            Ok(())
        }),
    );
    back(f.back.as_deref())
}

#[derive(Deserialize)]
struct ItemForm {
    item: String,
}

async fn resume(State(app): State<AppState>, Form(f): Form<ItemForm>) -> Redirect {
    if let Some((project, file)) = f.item.split_once('/') {
        let item = WorkItem::new(project, file);
        let outcome = match app.pool().resume(&item).await {
            Ok(()) => Ok(format!(
                "Returned {item} to the agents with a fresh turn count."
            )),
            Err(e) => Err(format!("Could not return {item}: {e}")),
        };
        app.notify_outcome(outcome);
    }
    Redirect::to("/")
}

async fn close(State(app): State<AppState>, Form(f): Form<ItemForm>) -> Redirect {
    if let Some((project, file)) = f.item.split_once('/') {
        let item = WorkItem::new(project, file);
        let outcome = match app.pool().close(&item) {
            Ok(()) => Ok(format!("Closed {item}.")),
            Err(e) => Err(format!("Could not close {item}: {e}")),
        };
        app.notify_outcome(outcome);
    }
    Redirect::to("/")
}

async fn move_to_top(State(app): State<AppState>, Form(f): Form<ItemForm>) -> Redirect {
    if let Some((project, file)) = f.item.split_once('/') {
        let item = WorkItem::new(project, file);
        let outcome = match app.pool().queue().move_to_top(&item) {
            Ok(true) => Ok(format!("Moved {item} to the top of the queue.")),
            Ok(false) => Err(format!(
                "Could not move {item} to the top of the queue: it is no longer waiting there."
            )),
            Err(e) => Err(format!(
                "Could not move {item} to the top of the queue: {e}"
            )),
        };
        app.notify_outcome(outcome);
    }
    Redirect::to("/")
}

async fn resume_all(State(app): State<AppState>) -> Redirect {
    let held = app.pool().queue().list(ItemState::Hold).unwrap_or_default();
    let (mut done, mut failed) = (0, 0);
    for item in &held {
        match app.pool().resume(item).await {
            Ok(()) => done += 1,
            Err(_) => failed += 1,
        }
    }
    notify_bulk(&app, "Returned", "to the agents", done, failed);
    Redirect::to("/")
}

async fn close_all(State(app): State<AppState>) -> Redirect {
    let held = app.pool().queue().list(ItemState::Hold).unwrap_or_default();
    let (mut done, mut failed) = (0, 0);
    for item in &held {
        match app.pool().close(item) {
            Ok(()) => done += 1,
            Err(_) => failed += 1,
        }
    }
    notify_bulk(&app, "Closed", "", done, failed);
    Redirect::to("/")
}

/// Says how many held items a bulk action changed; a warning when some
/// could not be.
fn notify_bulk(app: &AppState, verb: &str, suffix: &str, done: usize, failed: usize) {
    let mut message = format!("{verb} {done} held item(s) {suffix}")
        .trim_end()
        .to_string();
    message.push('.');
    if failed > 0 {
        message.push_str(&format!(" {failed} could not be changed."));
    }
    let level = if failed > 0 {
        Level::Warning
    } else {
        Level::Info
    };
    app.notify_at(level, message);
}

#[derive(Deserialize)]
struct ImportForm {
    url: String,
}

async fn import_pull_request(State(app): State<AppState>, Form(f): Form<ImportForm>) -> Redirect {
    let outcome = match app.pool().import_pull_request(&f.url).await {
        Ok(item) => Ok(format!(
            "Imported the pull request as {item}; it is in review."
        )),
        Err(e) => Err(format!("Could not import the pull request: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/work")
}

#[derive(Deserialize)]
struct ImportIssueForm {
    url: String,
    #[serde(default)]
    project: String,
    /// Present when the box asking for a pickup comment is ticked.
    pickup_note: Option<String>,
}

async fn import_issue_link(
    State(app): State<AppState>,
    Form(f): Form<ImportIssueForm>,
) -> Redirect {
    let imported = app
        .pool()
        .import_issue_link(&f.url, Some(&f.project), f.pickup_note.is_some())
        .await;
    let outcome = match imported {
        Ok(item) => Ok(format!("Imported the issue as {item}; it is open.")),
        Err(e) => Err(format!("Could not import the issue: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/work")
}

#[derive(Deserialize)]
struct NewItemForm {
    project: String,
    name: String,
    description: String,
}

async fn create_item(State(app): State<AppState>, Form(f): Form<NewItemForm>) -> Redirect {
    let name = f.name.trim();
    let outcome = if !is_plain_name(name) {
        Err("Task name must be a plain file name: letters, digits, - _ and . only.".to_string())
    } else if f.description.trim().is_empty() {
        Err("Describe the task.".to_string())
    } else if !app
        .pool()
        .config()
        .projects
        .iter()
        .any(|p| p.name == f.project)
    {
        Err(format!("There is no project named {}.", f.project))
    } else {
        let item = WorkItem::new(&f.project, format!("{name}.md"));
        let body = format!("{}\n", f.description.trim());
        app.pool()
            .queue()
            .create_open(&item, &body)
            .map(|()| format!("Created {item}; it is open."))
            .map_err(|e| format!("Could not create the task: {e}"))
    };
    app.notify_outcome(outcome);
    Redirect::to("/work")
}

async fn check_review(State(app): State<AppState>, Form(f): Form<ItemForm>) -> Redirect {
    if let Some((project, file)) = f.item.split_once('/') {
        let item = WorkItem::new(project, file);
        let result = app.pool().check_review(&item).await;
        app.notify_outcome(review_message(&item, result));
    }
    Redirect::to("/")
}

async fn rework_review(State(app): State<AppState>, Form(f): Form<ItemForm>) -> Redirect {
    if let Some((project, file)) = f.item.split_once('/') {
        let item = WorkItem::new(project, file);
        let result = app.pool().rework_again(&item).await;
        app.notify_outcome(review_message(&item, result));
    }
    Redirect::to("/")
}

fn review_message(
    item: &WorkItem,
    result: Result<Option<ReviewChange>, PoolError>,
) -> Result<String, String> {
    let change = result.map_err(|e| format!("Could not check {item}: {e}"))?;
    Ok(match change {
        Some(ReviewChange::Merged) => format!("The pull request of {item} was merged."),
        Some(ReviewChange::ClosedUnmerged) => {
            format!("The pull request of {item} was closed without merging; it is on hold.")
        }
        Some(ReviewChange::ChangesRequested) => {
            format!("Feedback found on {item}; it waits for a worker to rework it.")
        }
        Some(ReviewChange::AlreadyAnswered) => format!(
            "The feedback on {item} still stands: its last rework changed nothing on the \
             pull request. Use Rework again to have a worker act on it."
        ),
        Some(ReviewChange::Held(comment)) => {
            let words = comment.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = words.chars().take(300).collect();
            let more = if short.len() < words.len() { "..." } else { "" };
            format!("A reviewer is holding {item}; no rework queued. They said: {short}{more}")
        }
        Some(ReviewChange::Failed(e)) => return Err(format!("Could not check {item}: {e}")),
        None => format!(
            "Nothing new to act on for {item}: no changes requested, failing checks or \
             inline comments on the latest commit."
        ),
    })
}

async fn bump_review(State(app): State<AppState>, Form(f): Form<ItemForm>) -> Redirect {
    if let Some((project, file)) = f.item.split_once('/') {
        let item = WorkItem::new(project, file);
        let outcome = match app.pool().bump(&item).await {
            Ok(()) => Ok(format!(
                "Pushed an empty commit to the pull request of {item}."
            )),
            Err(e) => Err(format!("Could not bump {item}: {e}")),
        };
        app.notify_outcome(outcome);
    }
    Redirect::to("/")
}

#[derive(Deserialize)]
struct SuggestionForm {
    project: String,
    id: u32,
}

async fn work_page(State(app): State<AppState>) -> Html<String> {
    let projects: Vec<String> = app
        .pool()
        .config()
        .projects
        .into_iter()
        .map(|p| p.name)
        .collect();
    Html(pages::work(app.take_notice(), &projects).into_string())
}

async fn suggestions_page(
    State(app): State<AppState>,
    Query(q): Query<DashboardQuery>,
) -> Html<String> {
    let notice = if q.live.is_some() {
        None
    } else {
        app.take_notice()
    };
    Html(pages::suggestions(&app, notice).into_string())
}

async fn accept_suggestion(State(app): State<AppState>, Form(f): Form<SuggestionForm>) -> Redirect {
    let outcome = match app.pool().accept_suggestion(&f.project, f.id) {
        Ok(()) => Ok(format!(
            "Added suggestion {} to the {} notes, where the next runs will read it.",
            f.id, f.project
        )),
        Err(e) => Err(format!("Could not accept the suggestion: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions")
}

async fn reject_suggestion(State(app): State<AppState>, Form(f): Form<SuggestionForm>) -> Redirect {
    let outcome = match app.pool().reject_suggestion(&f.project, f.id) {
        Ok(()) => Ok(format!(
            "Rejected suggestion {}. It is kept for {} days in case you change your mind.",
            f.id,
            app.settings().suggestion_retention_days
        )),
        Err(e) => Err(format!("Could not reject the suggestion: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions")
}

async fn restore_suggestion(
    State(app): State<AppState>,
    Form(f): Form<SuggestionForm>,
) -> Redirect {
    let outcome = match app.pool().restore_suggestion(&f.project, f.id) {
        Ok(()) => Ok(format!(
            "Suggestion {} is waiting for a decision again.",
            f.id
        )),
        Err(e) => Err(format!("Could not restore the suggestion: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions")
}

/// The longest research run that can be set, in minutes: a day.
const MAX_RESEARCH_MINUTES: u32 = 24 * 60;

/// The most findings that can be allowed per run.
const MAX_FINDINGS_PER_RUN: usize = 50;

/// The most findings that can be allowed to wait.
const MAX_PENDING_FINDINGS: usize = 500;

/// The research settings. A field left out keeps its value, so the
/// dashboard's stepper can post the worker count alone.
#[derive(Deserialize)]
struct ResearchForm {
    workers: usize,
    /// The project to research; empty for every project in turn.
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    time_limit_minutes: Option<u32>,
    #[serde(default)]
    findings_per_run: Option<usize>,
    #[serde(default)]
    max_pending: Option<usize>,
    #[serde(default)]
    failure_pause_minutes: Option<u32>,
    #[serde(default)]
    idle_pause_minutes: Option<u32>,
    #[serde(default)]
    back: Option<String>,
}

/// Checks that `value`, named `what`, is within `range`.
fn within<T: PartialOrd + std::fmt::Display>(
    what: &str,
    value: T,
    range: std::ops::RangeInclusive<T>,
) -> Result<T, String> {
    if range.contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "{what} must be from {} to {}",
            range.start(),
            range.end()
        ))
    }
}

async fn set_research(State(app): State<AppState>, Form(f): Form<ResearchForm>) -> Redirect {
    let count = f.workers.min(MAX_WORKERS);
    let result = app.update_settings(|s| {
        s.research.workers = count;
        if let Some(project) = f.project.as_deref().map(str::trim) {
            if !project.is_empty() && !s.projects.iter().any(|p| p.name == project) {
                return Err(format!("there is no project named {project}"));
            }
            s.research.project = Some(project.to_string()).filter(|p| !p.is_empty());
        }
        if let Some(instructions) = &f.instructions {
            s.research.instructions = instructions.replace("\r\n", "\n").trim().to_string();
        }
        let r = &mut s.research;
        if let Some(minutes) = f.time_limit_minutes {
            r.time_limit_minutes = within("The time limit", minutes, 0..=MAX_RESEARCH_MINUTES)?;
        }
        if let Some(n) = f.findings_per_run {
            r.findings_per_run = within("Findings per run", n, 1..=MAX_FINDINGS_PER_RUN)?;
        }
        if let Some(n) = f.max_pending {
            r.max_pending = within("Findings waiting", n, 1..=MAX_PENDING_FINDINGS)?;
        }
        if let Some(minutes) = f.failure_pause_minutes {
            r.failure_pause_minutes = within(
                "The pause after a failure",
                minutes,
                0..=MAX_RESEARCH_MINUTES,
            )?;
        }
        if let Some(minutes) = f.idle_pause_minutes {
            r.idle_pause_minutes = within(
                "The pause after nothing new",
                minutes,
                0..=MAX_RESEARCH_MINUTES,
            )?;
        }
        Ok(())
    });
    if result.is_ok() && (f.instructions.is_some() || f.time_limit_minutes.is_some()) {
        app.notify(match count {
            0 => "Saved. No worker researches.".to_string(),
            1 => "Saved. One worker researches.".to_string(),
            n => format!("Saved. {n} workers research."),
        });
    }
    report(&app, result);
    back(f.back.as_deref())
}

#[derive(Deserialize)]
struct FocusForm {
    project: String,
    #[serde(default)]
    focus: String,
}

/// What research on one project should look at, on top of the focus for
/// every project. Empty clears it.
async fn set_research_focus(State(app): State<AppState>, Form(f): Form<FocusForm>) -> Redirect {
    let focus = f.focus.replace("\r\n", "\n").trim().to_string();
    let cleared = focus.is_empty();
    let result = app.update_settings(|s| {
        if !s.projects.iter().any(|p| p.name == f.project) {
            return Err(format!("there is no project named {}", f.project));
        }
        if cleared {
            s.research.focus.remove(&f.project);
        } else {
            s.research.focus.insert(f.project.clone(), focus);
        }
        Ok(())
    });
    if result.is_ok() {
        app.notify(if cleared {
            format!("Research on {} has no focus of its own now.", f.project)
        } else {
            format!("Saved the research focus for {}.", f.project)
        });
    }
    report(&app, result);
    Redirect::to("/suggestions#research")
}

#[derive(Deserialize)]
struct FindingForm {
    project: String,
    id: u32,
    /// Direction for the worker, added to the work item.
    #[serde(default)]
    comment: String,
}

async fn accept_finding(State(app): State<AppState>, Form(f): Form<FindingForm>) -> Redirect {
    let outcome = match app.pool().accept_finding(&f.project, f.id, &f.comment) {
        Ok(item) => Ok(format!(
            "Finding {} is now the open work item {item}.",
            f.id
        )),
        Err(e) => Err(format!("Could not make a work item of the finding: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions")
}

async fn reject_finding(State(app): State<AppState>, Form(f): Form<FindingForm>) -> Redirect {
    let outcome = match app.pool().reject_finding(&f.project, f.id) {
        Ok(()) => Ok(format!(
            "Rejected finding {}. It is kept for {} days in case you change your mind, \
             and later research will not report it again meanwhile.",
            f.id,
            app.settings().suggestion_retention_days
        )),
        Err(e) => Err(format!("Could not reject the finding: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions")
}

async fn restore_finding(State(app): State<AppState>, Form(f): Form<FindingForm>) -> Redirect {
    let outcome = match app.pool().restore_finding(&f.project, f.id) {
        Ok(()) => Ok(format!("Restored finding {}.", f.id)),
        Err(e) => Err(format!("Could not restore the finding: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions")
}

async fn file_finding(State(app): State<AppState>, Form(f): Form<FindingForm>) -> Redirect {
    let outcome = match app.pool().file_finding(&f.project, f.id, &f.comment).await {
        Ok(issue) => Ok(format!(
            "Opened finding {} as issue #{} ({}). Add it to the work queue below, or leave it as an issue.",
            f.id, issue.number, issue.url
        )),
        Err(e) => Err(format!("Could not open the finding as an issue: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions#research")
}

async fn queue_filed_finding(State(app): State<AppState>, Form(f): Form<FindingForm>) -> Redirect {
    let outcome = match app.pool().queue_filed_finding(&f.project, f.id) {
        Ok(item) => Ok(format!(
            "The issue of finding {} is now the work item {item}.",
            f.id
        )),
        Err(e) => Err(format!("Could not add the issue to the work queue: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions#research")
}

async fn leave_filed_finding(State(app): State<AppState>, Form(f): Form<FindingForm>) -> Redirect {
    let outcome = match app.pool().leave_filed_finding(&f.project, f.id) {
        Ok(()) => Ok(format!(
            "Left the issue of finding {} for others. The workers will not take it, \
             and the issue source will not bring it in.",
            f.id
        )),
        Err(e) => Err(format!("Could not leave the issue: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions#research")
}

#[derive(Deserialize)]
struct CommentForm {
    project: String,
    id: u32,
    comment: String,
    /// `add`: the comment refines the suggestion, which is then accepted.
    /// `evaluate`: the agent evaluates the suggestion against the comment.
    mode: String,
}

async fn comment_suggestion(State(app): State<AppState>, Form(f): Form<CommentForm>) -> Redirect {
    if f.comment.trim().is_empty() {
        app.notify_at(Level::Warning, "Write a comment first.");
    } else if f.mode == "evaluate" {
        app.notify_outcome(
            match app.pool().evaluate_suggestion(&f.project, f.id, &f.comment) {
                Ok(()) => Ok(format!(
                    "Sent suggestion {} and your comment to the agent.",
                    f.id
                )),
                Err(e) => Err(format!("Could not send the suggestion: {e}")),
            },
        );
    } else {
        app.notify_outcome(
            match app.pool().amend_suggestion(&f.project, f.id, &f.comment) {
                Ok(()) => Ok(format!(
                    "Added suggestion {} with your comment to the {} notes.",
                    f.id, f.project
                )),
                Err(e) => Err(format!("Could not add the suggestion: {e}")),
            },
        );
    }
    Redirect::to("/suggestions")
}

#[derive(Deserialize)]
struct NotesQuery {
    project: String,
}

/// A project's notes file over time, with a button to go back to any version.
async fn notes_page(State(app): State<AppState>, Query(q): Query<NotesQuery>) -> Response {
    match app.pool().notes_versions(&q.project) {
        Ok(versions) => Html(pages::notes(&q.project, &versions, app.take_notice()).into_string())
            .into_response(),
        Err(e) => (StatusCode::NOT_FOUND, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct RevertForm {
    project: String,
    version: u32,
}

async fn revert_notes(State(app): State<AppState>, Form(f): Form<RevertForm>) -> Redirect {
    let outcome = match app.pool().revert_notes(&f.project, f.version) {
        Ok(()) => Ok(format!(
            "The {} notes are back as version {} had them.",
            f.project, f.version
        )),
        Err(e) => Err(format!("Could not revert the notes: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to(&format!("/notes?project={}", pages::url_encode(&f.project)))
}

#[derive(Deserialize)]
struct CompactForm {
    project: String,
}

async fn compact_notes(State(app): State<AppState>, Form(f): Form<CompactForm>) -> Redirect {
    let outcome = match app.pool().compact_notes(&f.project) {
        Ok(()) => Ok(format!(
            "An agent is compacting the {} notes. The version before stays in the notes history.",
            f.project
        )),
        Err(e) => Err(format!("Could not compact the notes: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/suggestions")
}

#[derive(Deserialize)]
struct RetentionForm {
    days: u32,
}

async fn set_retention(State(app): State<AppState>, Form(f): Form<RetentionForm>) -> Redirect {
    let days = f.days.clamp(1, MAX_RETENTION_DAYS);
    let saved = app.update_settings(|s| {
        s.suggestion_retention_days = days;
        Ok(())
    });
    if saved.is_ok() {
        app.notify(format!("Rejected suggestions are kept for {days} days."));
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct ReviewCommentsForm {
    #[serde(default)]
    follow_all_comments: Option<String>,
}

async fn set_review_comments(
    State(app): State<AppState>,
    Form(f): Form<ReviewCommentsForm>,
) -> Redirect {
    let follow = f.follow_all_comments.is_some();
    let saved = app.update_settings(|s| {
        s.follow_all_comments = follow;
        Ok(())
    });
    if saved.is_ok() {
        app.notify(if follow {
            "Review comments are followed even when no changes are requested."
        } else {
            "Only reviews requesting changes are followed."
        });
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct AutoUpdateForm {
    #[serde(default)]
    auto_update: Option<String>,
}

async fn set_auto_update(State(app): State<AppState>, Form(f): Form<AutoUpdateForm>) -> Redirect {
    let on = f.auto_update.is_some();
    let saved = app.update_settings(|s| {
        s.auto_update = on;
        Ok(())
    });
    if saved.is_ok() {
        app.notify(if on {
            "Auto-update is on: new commits on main are built and restarted into."
        } else {
            "Auto-update is off."
        });
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct CiLogsForm {
    #[serde(default)]
    follow_ci_logs: Option<String>,
}

async fn set_ci_logs(State(app): State<AppState>, Form(f): Form<CiLogsForm>) -> Redirect {
    let follow = f.follow_ci_logs.is_some();
    let saved = app.update_settings(|s| {
        s.follow_ci_logs = follow;
        Ok(())
    });
    if saved.is_ok() {
        app.notify(if follow {
            "Failing CI checks come with the tail of their logs."
        } else {
            "Failing CI checks are named, without their logs."
        });
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct ClaimOrderForm {
    order: ClaimOrder,
}

async fn set_claim_order(State(app): State<AppState>, Form(f): Form<ClaimOrderForm>) -> Redirect {
    let saved = app.update_settings(|s| {
        s.claim_order = f.order;
        Ok(())
    });
    if saved.is_ok() {
        app.notify(format!(
            "Workers now take new items in {} order.",
            f.order.label()
        ));
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct MaxTurnsForm {
    max_turns: u32,
}

async fn set_max_turns(State(app): State<AppState>, Form(f): Form<MaxTurnsForm>) -> Redirect {
    let max_turns = f.max_turns.clamp(1, MAX_TURNS);
    let saved = app.update_settings(|s| {
        s.max_turns = max_turns;
        Ok(())
    });
    if saved.is_ok() && max_turns != f.max_turns {
        app.notify_at(
            Level::Warning,
            format!("Max turns must be 1–{MAX_TURNS}; saved {max_turns}."),
        );
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct MaxHeldForm {
    max_held: usize,
}

async fn set_max_held(State(app): State<AppState>, Form(f): Form<MaxHeldForm>) -> Redirect {
    let max_held = f.max_held.clamp(1, MAX_HELD);
    let saved = app.update_settings(|s| {
        s.max_held = max_held;
        Ok(())
    });
    if saved.is_ok() {
        if max_held == f.max_held {
            app.notify(format!(
                "Workers stop taking new items while {max_held} or more are on hold."
            ));
        } else {
            app.notify_at(
                Level::Warning,
                format!("Most items on hold must be 1–{MAX_HELD}; saved {max_held}."),
            );
        }
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct ReassessForm {
    reassess_after: u32,
}

async fn set_reassess_after(State(app): State<AppState>, Form(f): Form<ReassessForm>) -> Redirect {
    let turns = f.reassess_after.min(MAX_TURNS);
    let saved = app.update_settings(|s| {
        s.reassess_after_turns = turns;
        Ok(())
    });
    if saved.is_ok() {
        app.notify(if turns == 0 {
            "Reworks no longer reassess all the feedback.".to_string()
        } else {
            format!("Reworks after {turns} turns now reassess all the feedback first.")
        });
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct MaxUnreviewedForm {
    max_unreviewed_reworks: u32,
}

async fn set_max_unreviewed_reworks(
    State(app): State<AppState>,
    Form(f): Form<MaxUnreviewedForm>,
) -> Redirect {
    let max = f.max_unreviewed_reworks.min(MAX_TURNS);
    let saved = app.update_settings(|s| {
        s.max_unreviewed_reworks = max;
        Ok(())
    });
    if saved.is_ok() {
        app.notify(if max == 0 {
            "Items are no longer held after reworks no reviewer asked for.".to_string()
        } else {
            format!("Items are held after {max} reworks in a row that no reviewer asked for.")
        });
    }
    report(&app, saved);
    Redirect::to("/settings")
}

/// Parses a comma-separated list of warning levels, each above 0 and below
/// `stop`.
fn warn_levels(text: &str, stop: u8, what: &str) -> Result<Vec<u8>, String> {
    if !(1..=100).contains(&stop) {
        return Err(format!("the {what} stop level must be between 1 and 100%"));
    }
    let mut warn = Vec::new();
    for level in text.split(',').map(str::trim).filter(|l| !l.is_empty()) {
        let level: u8 = level
            .trim_end_matches('%')
            .parse()
            .map_err(|_| format!("{level:?} is not a warning level"))?;
        if level == 0 || level >= stop {
            return Err(format!(
                "{what} warning levels must be above 0 and below the {stop}% stop level"
            ));
        }
        warn.push(level);
    }
    warn.sort_unstable();
    warn.dedup();
    Ok(warn)
}

/// A level from the limits form, which is read as plain text because the
/// number of `fallback<N>` fields is open-ended.
fn limits_level(fields: &HashMap<String, String>, name: &str) -> Result<u8, String> {
    fields
        .get(name)
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| format!("{name} must be a number"))
}

async fn set_limits(
    State(app): State<AppState>,
    Form(f): Form<HashMap<String, String>>,
) -> Redirect {
    let saved = app.update_settings(|s| {
        let text = |name: &str| f.get(name).map_or("", String::as_str);
        let stop = limits_level(&f, "stop")?;
        let week_stop = limits_level(&f, "week_stop")?;
        let warn = warn_levels(text("warn"), stop, "window")?;
        let week_warn = warn_levels(text("week_warn"), week_stop, "week")?;
        s.limits.warn = warn;
        s.limits.stop = stop;
        s.limits.week_warn = week_warn;
        s.limits.week_stop = week_stop;
        s.limits.failover = f.contains_key("failover");
        // `fallback1`, `fallback2`, ...: as many as the form sent, in number
        // order; a blank one is dropped.
        let mut chosen: Vec<(u32, &String)> = f
            .iter()
            .filter_map(|(k, v)| Some((k.strip_prefix("fallback")?.parse().ok()?, v)))
            .collect();
        chosen.sort_unstable_by_key(|(n, _)| *n);
        s.fallbacks = chosen
            .into_iter()
            .filter_map(|(_, v)| {
                Provider::ALL
                    .into_iter()
                    .find(|p| pages::provider_value(*p) == v)
            })
            .collect();
        Ok(())
    });
    if saved.is_ok() {
        app.notify("Saved the plan usage limits.");
    }
    report(&app, saved);
    Redirect::to("/settings")
}

/// Every field is text, so the per-provider `<provider>_<level>` fields can
/// be gathered by `flatten`.
#[derive(Deserialize)]
struct ProviderLimitsForm {
    #[serde(flatten)]
    fields: HashMap<String, String>,
}

/// A stop level from a field left blank to follow the global one.
fn optional_stop(text: &str, what: &str) -> Result<Option<u8>, String> {
    let text = text.trim().trim_end_matches('%');
    if text.is_empty() {
        return Ok(None);
    }
    text.parse()
        .ok()
        .filter(|l| (1..=100).contains(l))
        .map(Some)
        .ok_or_else(|| format!("{what} stop level must be between 1 and 100%"))
}

async fn set_provider_limits(
    State(app): State<AppState>,
    Form(f): Form<ProviderLimitsForm>,
) -> Redirect {
    let saved = app.update_settings(|s| {
        // Only the listed providers have fields; others keep their levels.
        for p in Provider::ALL {
            let field = |level: &str| {
                f.fields
                    .get(&format!("{}_{level}", pages::provider_value(p)))
            };
            if field("stop").is_none() {
                continue;
            }
            let label = p.label();
            let get = |level: &str| field(level).map_or("", String::as_str);
            let stop = optional_stop(get("stop"), &format!("{label}'s window"))?;
            let week_stop = optional_stop(get("week_stop"), &format!("{label}'s week"))?;
            let levels = |text: &str, stop: Option<u8>, global: &[u8], global_stop, what: &str| {
                let what = format!("{label}'s {what}");
                let stop = stop.unwrap_or(global_stop);
                if text.trim().is_empty() {
                    if global.iter().any(|w| *w >= stop) {
                        return Err(format!(
                            "{what} stop level must be above the global warning levels"
                        ));
                    }
                    return Ok(None);
                }
                warn_levels(text, stop, &what).map(Some)
            };
            let warn = levels(get("warn"), stop, &s.limits.warn, s.limits.stop, "window")?;
            let week_warn = levels(
                get("week_warn"),
                week_stop,
                &s.limits.week_warn,
                s.limits.week_stop,
                "week",
            )?;
            let own = ProviderLimits {
                warn,
                stop,
                week_warn,
                week_stop,
            };
            if own.is_empty() {
                s.limits.providers.remove(&p);
            } else {
                s.limits.providers.insert(p, own);
            }
        }
        Ok(())
    });
    if saved.is_ok() {
        app.notify("Saved the per-provider usage limits.");
    }
    report(&app, saved);
    Redirect::to("/settings")
}

/// Every field is text, so the per-provider `weight_<provider>` fields can
/// be gathered by `flatten`.
#[derive(Deserialize)]
struct BalancingForm {
    scheme: Scheme,
    #[serde(default)]
    rework_any_provider: Option<String>,
    #[serde(flatten)]
    weights: HashMap<String, String>,
}

async fn set_balancing(State(app): State<AppState>, Form(f): Form<BalancingForm>) -> Redirect {
    let saved = app.update_settings(|s| {
        // Only the listed providers have a field; others keep their weight.
        let mut weights = s.balancing.weights.clone();
        for p in Provider::ALL {
            let Some(value) = f
                .weights
                .get(&format!("weight_{}", pages::provider_value(p)))
            else {
                continue;
            };
            let weight: u32 = value
                .trim()
                .parse()
                .ok()
                .filter(|w| (1..=MAX_WEIGHT).contains(w))
                .ok_or_else(|| {
                    format!(
                        "{}'s weight must be a whole number from 1 to {MAX_WEIGHT}",
                        p.label()
                    )
                })?;
            if weight == 1 {
                weights.remove(&p);
            } else {
                weights.insert(p, weight);
            }
        }
        s.balancing = Balancing {
            scheme: f.scheme,
            weights,
            rework_any_provider: f.rework_any_provider.is_some(),
        };
        Ok(())
    });
    if saved.is_ok() {
        app.notify(format!("Workers now use {} balancing.", f.scheme.label()));
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct OverrideForm {
    provider: Provider,
}

async fn override_stop(State(app): State<AppState>, Form(f): Form<OverrideForm>) -> Redirect {
    app.pool().override_stop(f.provider);
    app.notify(format!(
        "Runs may start on {} again until its usage window resets.",
        f.provider.label()
    ));
    Redirect::to("/")
}

async fn clean_up(State(app): State<AppState>, Form(f): Form<ItemForm>) -> Redirect {
    let Some((project, file)) = f.item.split_once('/') else {
        return Redirect::to("/");
    };
    let item = WorkItem::new(project, file);
    let branch = Project::branch(&item);
    let outcome = match app.pool().clean_up(&item).await {
        Ok(done) => Ok({
            let worktree = if done.worktree_removed {
                "Removed the worktree"
            } else {
                "The worktree was already gone"
            };
            let branch = match done.branch {
                BranchOutcome::Deleted => format!("deleted merged branch {branch}"),
                BranchOutcome::KeptUnmerged => format!(
                    "kept {branch} because its changes are not all in the base branch \
                     (a squash merge looks like this); delete it yourself once merged"
                ),
                BranchOutcome::Missing => format!("{branch} was already deleted"),
            };
            format!("{worktree} of {item}; {branch}.")
        }),
        Err(e) => Err(format!("Could not clean up {item}: {e}")),
    };
    app.notify_outcome(outcome);
    Redirect::to("/")
}

#[derive(Deserialize)]
struct ActiveForm {
    provider: Provider,
}

async fn set_active(State(app): State<AppState>, Form(f): Form<ActiveForm>) -> Redirect {
    let saved = app.update_settings(|s| {
        if !s.is_enabled(f.provider) {
            return Err(format!("{} is disabled", f.provider.label()));
        }
        s.active = f.provider;
        Ok(())
    });
    if saved.is_ok() {
        app.notify(format!(
            "Workers now use {} for the next item they pick up.",
            f.provider.label()
        ));
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct EnabledForm {
    provider: Provider,
    enabled: bool,
}

async fn set_provider_enabled(State(app): State<AppState>, Form(f): Form<EnabledForm>) -> Redirect {
    let saved = app.update_settings(|s| {
        s.provider_mut(f.provider).enabled = f.enabled;
        Ok(())
    });
    if saved.is_ok() {
        let state = if f.enabled { "enabled" } else { "disabled" };
        app.notify(format!("{} is {state}.", f.provider.label()));
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct ProviderForm {
    provider: Provider,
    #[serde(default)]
    use_api_key: Option<String>,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    clear_key: Option<String>,
    #[serde(default)]
    model: String,
    #[serde(default)]
    effort: String,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    analytics_token: String,
    #[serde(default)]
    clear_analytics_token: Option<String>,
    #[serde(default)]
    alternatives: String,
}

async fn save_provider(State(app): State<AppState>, Form(f): Form<ProviderForm>) -> Redirect {
    let saved = app.update_settings(|s| {
        let p = s.provider_mut(f.provider);
        p.use_api_key = f.use_api_key.is_some() || !f.provider.supports_plan();
        // A blank key field keeps the saved key; it is never sent back to
        // the browser, so blank is what an untouched field submits.
        if f.clear_key.is_some() {
            p.api_key.clear();
        } else if !f.api_key.trim().is_empty() {
            p.api_key = f.api_key.trim().to_string();
        }
        p.model = f.model.trim().to_string();
        p.effort = f.effort.trim().to_string();
        p.base_url = f.base_url.trim().to_string();
        if f.clear_analytics_token.is_some() {
            p.analytics_token.clear();
        } else if !f.analytics_token.trim().is_empty() {
            p.analytics_token = f.analytics_token.trim().to_string();
        }
        p.alternatives = crate::settings::parse_alternatives(&f.alternatives);
        Ok(())
    });
    if saved.is_ok() {
        app.notify(format!("Saved {} settings.", f.provider.label()));
    }
    report(&app, saved);
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct ProjectForm {
    name: String,
    spec_dir: String,
    repo: String,
    #[serde(default)]
    base_ref: String,
    #[serde(default)]
    setup: String,
    #[serde(default)]
    pr_remote: String,
    #[serde(default)]
    pr_repo: String,
    #[serde(default)]
    pr_base: String,
    #[serde(default)]
    pr_draft: Option<String>,
    #[serde(default)]
    build_jobs: String,
    #[serde(default)]
    ignore_comments: String,
    #[serde(default)]
    env: String,
    #[serde(default)]
    issues_url: String,
    #[serde(default)]
    issues_limit: String,
    #[serde(default)]
    issues_order: IssueOrder,
    #[serde(default)]
    issues_token: String,
    #[serde(default)]
    issues_report_back: Option<String>,
    #[serde(default)]
    duplicate_protection: Option<String>,
    /// Set when editing a saved project, where a blank token keeps the saved one.
    #[serde(default)]
    edit: Option<String>,
}

/// Whether `name` is a plain file or directory name: letters, digits, `-`,
/// `_` and `.`, and not hidden.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !name.starts_with('.')
}

async fn add_project(State(app): State<AppState>, Form(f): Form<ProjectForm>) -> Redirect {
    let root = app.root().to_path_buf();
    let saved = app.update_settings(|s| {
        let name = f.name.trim();
        if !is_plain_name(name) {
            return Err("Project name must be a plain directory name.".into());
        }
        let mut project = Project::new(name, f.spec_dir.trim(), f.repo.trim());
        if !f.base_ref.trim().is_empty() {
            project.base_ref = f.base_ref.trim().to_string();
        }
        project.duplicate_protection = f.duplicate_protection.is_some();
        project.setup = Some(f.setup.trim().to_string()).filter(|s| !s.is_empty());
        project.ignore_comments = f
            .ignore_comments
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        for line in f.env.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let (key, value) = line
                .split_once('=')
                .map(|(k, v)| (k.trim(), v.trim()))
                .filter(|(k, _)| {
                    !k.is_empty()
                        && !k.starts_with(|c: char| c.is_ascii_digit())
                        && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                })
                .ok_or(format!(
                    "Environment line \"{line}\" must be NAME=value, the name letters, digits and underscores."
                ))?;
            project.env.insert(key.to_string(), value.to_string());
        }
        if !f.build_jobs.trim().is_empty() {
            project.build_jobs = f
                .build_jobs
                .trim()
                .parse()
                .ok()
                .filter(|j| (1..=MAX_BUILD_JOBS).contains(j))
                .ok_or(format!(
                    "Build jobs must be a number from 1 to {MAX_BUILD_JOBS}."
                ))?;
        }
        if !f.issues_url.trim().is_empty() {
            let limit = f
                .issues_limit
                .trim()
                .parse()
                .ok()
                .filter(|n| (1..=MAX_ISSUE_BATCH).contains(n))
                .ok_or(format!(
                    "Issues at a time must be a number from 1 to {MAX_ISSUE_BATCH}."
                ))?;
            let saved_token = f
                .edit
                .is_some()
                .then(|| {
                    s.projects
                        .iter()
                        .find(|p| p.name == project.name)
                        .and_then(|p| p.issues.as_ref())
                        .and_then(|i| i.token.clone())
                })
                .flatten();
            project.issues = Some(IssueSource {
                url: f.issues_url.trim().to_string(),
                limit,
                order: f.issues_order,
                token: Some(f.issues_token.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .or(saved_token),
                report_back: f.issues_report_back.is_some(),
            });
        }
        let (remote, repo) = (f.pr_remote.trim(), f.pr_repo.trim());
        project.pr = match (remote.is_empty(), repo.is_empty()) {
            (true, true) => None,
            (false, false) if repo.split('/').filter(|p| !p.is_empty()).count() == 2 => {
                Some(PullRequests {
                    push_remote: remote.to_string(),
                    repo: repo.to_string(),
                    base: Some(f.pr_base.trim())
                        .filter(|b| !b.is_empty())
                        .unwrap_or("main")
                        .to_string(),
                    draft: f.pr_draft.is_some(),
                })
            }
            _ => {
                return Err(
                    "Pull requests need both a push remote and a repository (owner/name).".into(),
                );
            }
        };
        if !root.join(&project.spec_dir).is_dir() {
            return Err(format!(
                "Spec directory {} not found.",
                project.spec_dir.display()
            ));
        }
        if !root.join(&project.repo).join(".git").exists() {
            return Err(format!(
                "{} is not a git repository.",
                project.repo.display()
            ));
        }
        let found = std::process::Command::new("git")
            .arg("-C")
            .arg(root.join(&project.repo))
            .args(["rev-parse", "--verify", "--quiet"])
            .arg(format!("{}^{{commit}}", project.base_ref))
            .output()
            .is_ok_and(|o| o.status.success());
        if !found {
            return Err(format!(
                "Base ref {} not found in {}.",
                project.base_ref,
                project.repo.display()
            ));
        }
        // Editing a project leaves it as active or inactive as it was, and
        // mapped as it was.
        if let Some(old) = s.projects.iter().find(|p| p.name == project.name) {
            project.active = old.active;
            project.auto_map = old.auto_map;
        }
        s.projects.retain(|p| p.name != project.name);
        s.projects.push(project);
        s.projects.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(())
    });
    if saved.is_ok() {
        app.notify(format!("Saved project {}.", f.name.trim()));
    }
    report(&app, saved);
    Redirect::to("/settings#s-projects")
}

#[derive(Deserialize)]
struct NameForm {
    name: String,
}

async fn delete_project(State(app): State<AppState>, Form(f): Form<NameForm>) -> Redirect {
    report(
        &app,
        app.update_settings(|s| {
            s.projects.retain(|p| p.name != f.name);
            Ok(())
        }),
    );
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct ProjectActiveForm {
    name: String,
    on: bool,
    #[serde(default)]
    back: Option<String>,
}

/// Makes a project active, so workers work on it, or inactive, so they leave
/// its items where they are.
async fn set_project_active(
    State(app): State<AppState>,
    Form(f): Form<ProjectActiveForm>,
) -> Redirect {
    let saved = app.update_settings(|s| {
        let project = s
            .projects
            .iter_mut()
            .find(|p| p.name == f.name)
            .ok_or(format!("No project named {}.", f.name))?;
        project.active = f.on;
        Ok(())
    });
    if saved.is_ok() && !f.on {
        app.notify(format!(
            "{} is inactive: workers leave its items where they are.",
            f.name
        ));
    }
    report(&app, saved);
    back(f.back.as_deref())
}

#[derive(Deserialize)]
struct LoginForm {
    provider: Provider,
}

async fn start_login(State(app): State<AppState>, Form(f): Form<LoginForm>) -> Redirect {
    let cli = f.provider.cli();
    let settings = app.settings();
    if !app.logins().start(cli, settings.cli_dir.as_deref()) {
        app.notify_at(
            Level::Warning,
            format!(
                "{} has no login command; run `{}` in a terminal to sign in.",
                cli.program(),
                cli.program()
            ),
        );
    }
    Redirect::to("/settings")
}

#[derive(Deserialize)]
struct LoginInputForm {
    provider: Provider,
    line: String,
}

async fn login_input(State(app): State<AppState>, Form(f): Form<LoginInputForm>) -> Redirect {
    if !app.logins().send(f.provider.cli(), &f.line).await {
        app.notify_at(Level::Warning, "That login is no longer running.");
    }
    Redirect::to("/settings")
}

fn report(app: &AppState, result: Result<(), String>) {
    if let Err(e) = result {
        app.notify_at(Level::Error, format!("Not saved: {e}"));
    }
}

/// Redirects to `/settings`, `/suggestions` or the dashboard, the only
/// pages that post a `back` value.
fn back(to: Option<&str>) -> Redirect {
    match to {
        Some("settings") => Redirect::to("/settings"),
        Some("projects") => Redirect::to("/settings#s-projects"),
        Some("suggestions") => Redirect::to("/suggestions"),
        _ => Redirect::to("/"),
    }
}
