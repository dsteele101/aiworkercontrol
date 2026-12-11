//! Suggested improvements to the agents' instructions, and the history of
//! each project's notes file.

use maud::{Markup, html};
use worker_pool::{Author, NotesVersion, ProjectSuggestions, Suggestion, SuggestionStatus};

use super::{icon, layout, url_encode, utc};
use crate::AppState;

/// The suggestions page: those awaiting a decision, and the rejected ones
/// still kept.
pub(crate) fn suggestions(app: &AppState, notice: Option<String>) -> Markup {
    let days = app.settings().suggestion_retention_days;
    let projects = app.pool().suggestions().unwrap_or_default();
    let body = html! {
        div.pagehead {
            div {
                h1 { "Suggestions" }
                div.sub { "Improvements to the agents' instructions, proposed after runs that went wrong" }
            }
        }
        div #suggestions data-live {
            (suggestions_panel(&projects, days))
        }
    };
    layout("Suggestions", "suggestions", true, notice, body)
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
pub(crate) fn notes(project: &str, versions: &[NotesVersion], notice: Option<String>) -> Markup {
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
