//! Research findings about the projects, suggested improvements to the
//! agents' instructions, and the history of each project's notes file.

use std::collections::BTreeMap;

use maud::{Markup, html};
use worker_pool::{
    Author, Finding, NotesVersion, ProjectFindings, ProjectSuggestions, Research, Suggestion,
    SuggestionStatus,
};

use super::{icon, layout, url_encode, utc};
use crate::routes::MAX_WORKERS;
use crate::{AppState, Notice};

/// The suggestions page: research findings and instruction suggestions
/// awaiting a decision, and the rejected ones still kept.
pub(crate) fn suggestions(app: &AppState, notice: Option<Notice>) -> Markup {
    let settings = app.settings();
    let days = settings.suggestion_retention_days;
    let projects = app.pool().suggestions().unwrap_or_default();
    let findings = app.pool().findings().unwrap_or_default();
    let names: Vec<String> = settings.projects.iter().map(|p| p.name.clone()).collect();
    let issue_repos: IssueRepos = settings
        .projects
        .iter()
        .map(|p| (p.name.clone(), p.issue_repo()))
        .collect();
    let body = html! {
        div.pagehead {
            div {
                h1 { "Suggestions" }
                div.sub { "What research workers found in the projects, and improvements to the agents' instructions" }
            }
        }
        div.sectionhead #research {
            h2 { "Research findings" }
            p.lead {
                "Workers in research mode study a project instead of taking work items: they read it, "
                "build and run it, try it out, and report what could be better. Make a finding a work "
                "item to have the other workers act on it."
            }
        }
        // Outside the live section, so a refresh never swaps out what is being typed.
        (research_form(&settings.research, settings.workers, &names))
        div #findings data-live {
            (findings_panel(&findings, &issue_repos, days, settings.research.workers > 0))
        }
        div.sectionhead {
            h2 { "Instruction suggestions" }
            p.lead { "Improvements to the agents' instructions, proposed after runs that went wrong" }
        }
        div #suggestions data-live {
            (suggestions_panel(&projects, days))
        }
    };
    layout("Suggestions", "suggestions", true, notice, body)
}

/// How many workers research, on what, and the user's focus for them.
fn research_form(research: &Research, workers: usize, projects: &[String]) -> Markup {
    let researching = research.workers.min(workers);
    html! {
        div.panel.research-form {
            form method="post" action="/research" {
                input type="hidden" name="back" value="suggestions";
                div.research-fields {
                    div {
                        label for="research-workers" { "Research workers" }
                        input #research-workers type="number" name="workers" min="0"
                            max=(MAX_WORKERS) value=(research.workers);
                    }
                    div {
                        label for="research-project" { "Project" }
                        select #research-project name="project" {
                            option value="" selected[research.project.is_none()] { "Every project in turn" }
                            @for name in projects {
                                option value=(name) selected[research.project.as_deref() == Some(name.as_str())] { (name) }
                            }
                        }
                    }
                }
                label for="research-instructions" { "Focus for every project (added to every research prompt)" }
                textarea #research-instructions name="instructions"
                    placeholder="For example: try the main screens in a phone-sized window and look for layout bugs; check what happens when the server is restarted mid-task." {
                    (research.instructions)
                }
                details.research-limits {
                    summary.muted {
                        "Limits: "
                        @if research.time_limit_minutes == 0 { "no time limit" } @else { (research.time_limit_minutes) " minutes a run" }
                        ", " (research.findings_per_run) " findings a run, " (research.max_pending) " waiting at most"
                    }
                    div.research-fields {
                        (number_field("research-time-limit", "time_limit_minutes", "Time limit per run (minutes, 0 for none)", research.time_limit_minutes, 0))
                        (number_field("research-per-run", "findings_per_run", "Findings per run, at most", research.findings_per_run, 1))
                        (number_field("research-max-pending", "max_pending", "Findings waiting, at most", research.max_pending, 1))
                        (number_field("research-failure-pause", "failure_pause_minutes", "Pause after a failed run (minutes)", research.failure_pause_minutes, 0))
                        (number_field("research-idle-pause", "idle_pause_minutes", "Pause after a run that found nothing new (minutes)", research.idle_pause_minutes, 0))
                    }
                    p.muted.small {
                        "A run past its time limit is stopped and reports nothing. A project with that many "
                        "findings waiting is not researched until some are decided."
                    }
                }
                div.actions {
                    button.primary { "Save research settings" }
                    @if research.workers == 0 {
                        span.muted { "Research mode is off." }
                    } @else if researching >= workers {
                        span.warn {
                            "All " (workers) " workers research, so none take work items. "
                            "Add workers on the dashboard to keep work going."
                        }
                    } @else {
                        span.muted {
                            (researching) " of " (workers) " workers research; "
                            (workers - researching) " take work items."
                        }
                    }
                }
            }
            @if !projects.is_empty() {
                @let set = projects.iter().filter(|p| !research.focus_for(p).is_empty()).count();
                details.research-focus open[set > 0] {
                    summary.muted {
                        "Focus per project"
                        @if set > 0 { " (" (set) " set)" }
                    }
                    p.muted.small { "Added after the focus for every project, for research on that project only." }
                    @for name in projects {
                        @let id = format!("focus-{}", url_encode(name));
                        form method="post" action="/research/focus" {
                            input type="hidden" name="project" value=(name);
                            label for=(id) { (name) }
                            textarea id=(id) name="focus" placeholder="What research on this project should look at" {
                                (research.focus_for(name))
                            }
                            div.actions { button { "Save focus for " (name) } }
                        }
                    }
                }
            }
        }
    }
}

fn number_field<T: std::fmt::Display>(
    id: &str,
    name: &str,
    label: &str,
    value: T,
    min: u32,
) -> Markup {
    html! {
        div {
            label for=(id) { (label) }
            input id=(id) type="number" name=(name) min=(min) value=(value);
        }
    }
}

/// The GitHub repository each project's issues are opened in, if any.
type IssueRepos = BTreeMap<String, Option<String>>;

fn findings_panel(
    projects: &[ProjectFindings],
    issue_repos: &IssueRepos,
    retention_days: u32,
    on: bool,
) -> Markup {
    let none = projects
        .iter()
        .all(|p| p.open.is_empty() && p.rejected.is_empty() && p.filed.is_empty());
    html! {
        @if none {
            div.panel.empty-state {
                (icon("eye"))
                p {
                    @if on {
                        "No findings waiting. Research workers report what they find here."
                    } @else {
                        "No findings waiting. Put some workers in research mode above to have them study a project."
                    }
                }
            }
        }
        @for project in projects {
            @let repo = issue_repos.get(&project.project).cloned().flatten();
            div.projhead {
                h2 { (project.project) }
                @if project.accepted > 0 {
                    span.muted.small { (project.accepted) " made into work items" }
                }
            }
            @if !project.filed.is_empty() {
                p.muted.small.filed-lead {
                    "Opened as issues. Add each to the work queue for the workers to take on, or leave it for others."
                }
                div.grid.filed-grid {
                    @for f in &project.filed { (filed_card(&project.project, f, false)) }
                }
            }
            div.grid {
                @for f in &project.open { (finding_card(&project.project, f, false, repo.as_deref())) }
            }
            @if !project.rejected.is_empty() {
                details style="margin-top:10px" {
                    summary.muted {
                        "Rejected (" (project.rejected.len()) "), kept for " (retention_days) " days"
                    }
                    div.grid style="margin-top:10px" {
                        @for f in &project.rejected { (finding_card(&project.project, f, true, repo.as_deref())) }
                    }
                }
            }
            @if !project.left.is_empty() {
                details style="margin-top:10px" {
                    summary.muted { "Left as issues (" (project.left.len()) ")" }
                    div.grid style="margin-top:10px" {
                        @for f in &project.left { (filed_card(&project.project, f, true)) }
                    }
                }
            }
        }
    }
}

/// The head of a finding's card: its title, tags and where it came from.
fn finding_head(f: &Finding) -> Markup {
    html! {
        h3 {
            span {
                (f.title)
                span class={ "tag sev-" (f.severity.label()) } title="Severity" { (f.severity.label()) }
                span.tag { (f.kind.label()) }
            }
            span.muted.small { "#" (f.id) " · " (utc(f.created_at)) " · " (f.found_by) }
        }
    }
}

/// A finding opened as an issue: a link to the issue, and the choice of
/// adding it to the work queue. One `left` for others offers only that.
fn filed_card(project: &str, f: &Finding, left: bool) -> Markup {
    let hidden = html! {
        input type="hidden" name="project" value=(project);
        input type="hidden" name="id" value=(f.id);
    };
    html! {
        div.panel.card.suggestion.finding.filed {
            (finding_head(f))
            @if let Some(issue) = &f.issue {
                p.issue-link {
                    (icon("check"))
                    @if left { "Left as " } @else { "Opened as " }
                    a href=(issue.url) target="_blank" rel="noopener" { "issue #" (issue.number) }
                }
            }
            details {
                summary.muted.small { "The finding" }
                p.text { (f.detail) }
            }
            div.actions {
                form.inline method="post" action="/research/queue-issue" {
                    (hidden)
                    button.primary title="Add the issue to the project's open work items, for the workers to take on" {
                        (icon("check")) "Add to work queue"
                    }
                }
                @if !left {
                    form.inline method="post" action="/research/leave-issue" {
                        (hidden)
                        button title="Keep it as an issue only: the workers do not take it, and the issue source does not bring it in" {
                            "Leave as issue"
                        }
                    }
                }
            }
        }
    }
}

/// A finding waiting for a decision, or a `rejected` one. It can be opened
/// as an issue when its project has a GitHub `issue_repo`.
fn finding_card(project: &str, f: &Finding, rejected: bool, issue_repo: Option<&str>) -> Markup {
    let hidden = html! {
        input type="hidden" name="project" value=(project);
        input type="hidden" name="id" value=(f.id);
    };
    html! {
        div.panel.card.suggestion.finding {
            (finding_head(f))
            p.text { (f.detail) }
            @if !f.evidence.is_empty() {
                details {
                    summary.muted.small { "What the research saw" }
                    pre { (f.evidence) }
                }
            }
            div.actions {
                form.inline method="post" action="/research/accept" {
                    (hidden)
                    button.primary title="Add it to the project's open work items" { (icon("check")) "Make a work item" }
                }
                (file_button(&hidden, issue_repo))
                @if rejected {
                    form.inline method="post" action="/research/restore" {
                        (hidden)
                        button { "Restore" }
                    }
                } @else {
                    form.inline method="post" action="/research/reject" {
                        (hidden)
                        button title="Turn it down; it is kept for a while, and research does not report it again" { "Reject" }
                    }
                }
            }
            details.comment {
                summary { "Add direction or a note" }
                form method="post" action="/research/accept" {
                    (hidden)
                    textarea name="comment" required placeholder="What the worker should do or keep in mind, or a note for the issue" {}
                    div.actions {
                        button { "Make a work item" }
                        @if let Some(repo) = issue_repo {
                            button formaction="/research/file" title={ "Open it as an issue in " (repo) ", with this as a note" } {
                                "Open as issue"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The button that opens a finding as an issue in `issue_repo`, or says why
/// it cannot be.
fn file_button(hidden: &Markup, issue_repo: Option<&str>) -> Markup {
    html! {
        @if let Some(repo) = issue_repo {
            form.inline method="post" action="/research/file" {
                (hidden)
                button title={ "Open it as an issue in " (repo) "; then choose whether the workers take it on" } {
                    (icon("external")) "Open as issue"
                }
            }
        } @else {
            button disabled title="Give the project a GitHub issue source or a pull request repository in Settings to open issues" {
                (icon("external")) "Open as issue"
            }
        }
    }
}

fn suggestions_panel(projects: &[ProjectSuggestions], retention_days: u32) -> Markup {
    let none = projects
        .iter()
        .all(|p| p.open.is_empty() && p.rejected.is_empty());
    html! {
        @if none {
            div.panel.empty-state {
                (icon("bulb"))
                p {
                    "None. When a run fails for a reason within the agent's control, an agent "
                    "suggests how to improve the project's instructions, and the suggestion "
                    "appears here."
                }
            }
        }
        @for project in projects {
            @if !project.open.is_empty() || !project.rejected.is_empty() || project.versions > 0 {
                div.projhead {
                    h2 { (project.project) }
                    @if project.versions > 0 {
                        a.small href={ "/notes?project=" (url_encode(&project.project)) } {
                            "Notes history (" (project.versions) " versions)"
                        }
                        span.spacer {}
                        @if project.compacting {
                            span.muted { "An agent is compacting the notes…" }
                        } @else {
                            form.inline method="post" action="/notes/compact" {
                                input type="hidden" name="project" value=(project.project);
                                button title="Have an agent merge overlapping entries and tighten the notes file. The current file is kept in the notes history, so you can revert to it." {
                                    "Compact notes"
                                }
                            }
                        }
                    }
                }
            }
            div.grid {
                @for s in &project.open { (suggestion_card(&project.project, s, false)) }
            }
            @if !project.rejected.is_empty() {
                details style="margin-top:10px" {
                    summary.muted {
                        "Rejected (" (project.rejected.len()) "), kept for " (retention_days) " days"
                    }
                    div.grid style="margin-top:10px" {
                        @for s in &project.rejected { (suggestion_card(&project.project, s, true)) }
                    }
                }
            }
        }
    }
}

fn suggestion_card(project: &str, s: &Suggestion, rejected: bool) -> Markup {
    let hidden = html! {
        input type="hidden" name="project" value=(project);
        input type="hidden" name="id" value=(s.id);
    };
    html! {
        div.panel.card.suggestion {
            h3 {
                span { (s.item) span.tag { (s.failure) } }
                span.muted.small { "#" (s.id) " · " (utc(s.created_at)) }
            }
            p.text { (s.text) }
            @if !s.error.is_empty() {
                details {
                    summary.muted.small { @if s.failure == "review" { "The reviewer's feedback" } @else { "The failure" } }
                    pre { (s.error) }
                }
            }
            @for remark in &s.remarks {
                div.remark.small {
                    strong { @match remark.by { Author::User => "You", Author::Agent => "Agent" } }
                    ": " (remark.text)
                }
            }
            @if let Some(error) = &s.evaluation_error {
                p.warn.small { "The agent could not evaluate it: " (error) }
            }
            @if s.status == SuggestionStatus::Evaluating {
                p.muted { "The agent is evaluating your comment…" }
            } @else if rejected {
                div.actions {
                    form.inline method="post" action="/suggestions/restore" {
                        (hidden)
                        button { "Restore" }
                    }
                    form.inline method="post" action="/suggestions/accept" {
                        (hidden)
                        button.primary { "Accept" }
                    }
                }
            } @else {
                div.actions {
                    form.inline method="post" action="/suggestions/accept" {
                        (hidden)
                        button.primary title="Add it to the project's notes file now" { (icon("check")) "Accept" }
                    }
                    form.inline method="post" action="/suggestions/reject" {
                        (hidden)
                        button title="Turn it down; it is kept for a while in case you change your mind" { "Reject" }
                    }
                }
                details.comment {
                    summary { "Comment" }
                    form method="post" action="/suggestions/comment" {
                        (hidden)
                        textarea name="comment" required placeholder="Your comment" {}
                        div.actions {
                            button name="mode" value="add"
                                title="Add your comment to the suggestion and put it in the notes file" {
                                "Add to suggestion and accept"
                            }
                            button name="mode" value="evaluate"
                                title="Send the suggestion and your comment to the agent to reconsider" {
                                "Ask the agent to evaluate"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A project's notes file over time: each version, newest first, with a
/// button to put the file back as it was then.
pub(crate) fn notes(project: &str, versions: &[NotesVersion], notice: Option<Notice>) -> Markup {
    let body = html! {
        div.pagehead {
            div { h1 { (project) " notes history" } div.sub { "Every version of the notes file the agents read" } }
            div.acts { a.btn href="/suggestions" { "← Suggestions" } }
        }
        @if versions.is_empty() {
            div.panel.empty-state { p { "No suggestion has been accepted yet, so the notes file has no history." } }
        }
        div.stack {
            @for (i, v) in versions.iter().enumerate() {
                div.panel {
                    div.bar {
                        strong { "Version " (v.id) }
                        span.muted { (utc(v.at)) " UTC · " (v.note) }
                        span.spacer {}
                        @if i == 0 {
                            span.pill.ok { "current" }
                        } @else {
                            form.inline method="post" action="/notes/revert" {
                                input type="hidden" name="project" value=(project);
                                input type="hidden" name="version" value=(v.id);
                                button title="Put the notes file back as this version had it. This becomes a new version, so nothing is lost." {
                                    "Revert to this version"
                                }
                            }
                        }
                    }
                    details {
                        summary.muted.small style="cursor:pointer; margin-top:8px" { "Show the file" }
                        pre { @if v.content.is_empty() { "(empty)" } @else { (v.content) } }
                    }
                }
            }
        }
    };
    layout("Notes history", "suggestions", false, notice, body)
}
