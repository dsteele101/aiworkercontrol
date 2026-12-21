//! The work page, where work comes into the queue from outside, and the
//! history dashboard.

use maud::{Markup, html};

use super::{icon, layout};
use crate::Notice;

/// The work page: where work comes into the queue from outside.
pub(crate) fn work(notice: Option<Notice>, projects: &[String]) -> Markup {
    let body = html! {
        div.pagehead {
            div { h1 { "Work" } div.sub { "Add tasks, issues and pull requests to the queue" } }
        }
        div.wsec {
            section.panel {
                h2 { (icon("import")) "New task" }
                p.muted.small {
                    "Writes the description to the project's open work as a new item, for a worker to pick up."
                }
                form method="post" action="/work/new" {
                    select name="project" required aria-label="Project" {
                        @for name in projects { option value=(name) { (name) } }
                    }
                    input type="text" name="name" required
                        placeholder="task-name (saved as task-name.md)"
                        aria-label="Task name";
                    textarea name="description" required rows="6"
                        style="flex-basis:100%"
                        placeholder="Describe the task"
                        aria-label="Task description" {}
                    button.primary { "Create" }
                }
            }
            section.panel {
                h2 { (icon("import")) "Import an issue" }
                p.muted.small {
                    "Adds the issue at a link to the queue as open work. Issues on GitHub, GitLab, Bitbucket Cloud and "
                    "Gitea/Forgejo are read through the service's API; any other web page is read as text. "
                    "The project is detected from the link's repository, or is the only one there is, unless you choose it."
                }
                form method="post" action="/import/issue" {
                    input type="text" name="url" required
                        placeholder="https://github.com/owner/repo/issues/123"
                        aria-label="Issue link";
                    select name="project" aria-label="Project" {
                        option value="" { "Project: detect" }
                        @for name in projects { option value=(name) { (name) } }
                    }
                    button.primary { "Import" }
                    label.switch style="flex-basis:100%; margin-top:6px" {
                        input type="checkbox" name="pickup_note" checked;
                        div { b { "Note the pickup on the issue" } span { "GitHub only: comment that an AI worker has picked it up when one starts on it." } }
                    }
                }
            }
            section.panel {
                h2 { (icon("pr")) "Import a pull request" }
                p.muted.small {
                    "Adds an open pull request to the queue, in review, for the project that opens pull requests "
                    "against its repository. Its branch must be on that project's push remote. Changes requested on "
                    "it and failing checks are then reworked like those on the app's own pull requests."
                }
                form method="post" action="/import" {
                    input type="text" name="url" required
                        placeholder="https://github.com/owner/repo/pull/123"
                        aria-label="Pull request link";
                    button.primary { "Import" }
                }
            }
        }
    };
    layout("Work", "work", false, notice, body)
}

/// The history dashboard's page. Its filters, figures and charts are drawn
/// in the browser from `/history.json`.
pub(crate) fn history(notice: Option<Notice>) -> Markup {
    let chart = |id: &str, title: &str| {
        html! { div.panel.chart { h3 { (title) } div { canvas #(id) {} } } }
    };
    let field = |id: &str, label: &str| {
        html! { div { label for=(id) { (label) } select #(id) {} } }
    };
    let body = html! {
        div.pagehead {
            div { h1 { "History" } div.sub { "Every agent run: what it cost, how long it took and how it ended" } }
        }
        p #error.bad hidden {}
        noscript { p.bad { "The history dashboard needs JavaScript." } }
        div.panel {
            div.filters {
                div.wide { label for="f-q" { "Search" }
                    input #f-q type="text" placeholder="Item, model, error, pull request…"; }
                (field("f-project", "Project"))
                (field("f-provider", "Provider"))
                (field("f-model", "Model"))
                (field("f-effort", "Effort"))
                (field("f-state", "State"))
                div { label for="f-from" { "From" } input #f-from type="date"; }
                div { label for="f-to" { "To" } input #f-to type="date"; }
                div { button #f-clear type="button" { "Clear filters" } }
            }
        }
        h2 { "Summary" }
        div.stats #stats {}
        h2 { "Charts" }
        div.charts {
            (chart("c-turns", "Runs per day, by provider"))
            (chart("c-tokens", "Tokens per day (as the CLIs count them)"))
            (chart("c-cost", "Cost per day, as the CLIs estimate it"))
            (chart("c-models", "Agent hours by model and effort"))
            div.panel.chart {
                h3 { "Run length per day" }
                div.series #duration-series {
                    label.check { input type="checkbox" value="mean" checked; "Average" }
                    label.check { input type="checkbox" value="median" checked; "Median" }
                    label.check { input type="checkbox" value="p95" checked; "95th percentile" }
                }
                div { canvas #c-durations {} }
            }
            (chart("c-quota", "Plan usage spent, by provider"))
            (chart("c-outcomes", "How runs ended"))
            (chart("c-failures", "Why runs failed"))
            (chart("c-turns-per-item", "Runs needed per finished item"))
        }
        h2 { "Breakdown" }
        div.panel {
            label for="group-by" { "Group runs by" }
            select #group-by style="max-width:280px" {}
            div.scroll #breakdown {}
        }
        h2 { "Bodies of work " span.muted #count {} }
        div.panel.scroll #items {}
        p.muted.small {
            "Plan usage is the change in the provider's reported session and weekly allowance across \
             a run; providers report it for the whole plan, not per model, so with several workers \
             on one provider the figures overlap."
        }
        script src="/static/chart.umd.js" {}
        script src="/static/history.js" {}
    };
    layout("History", "history", false, notice, body)
}
