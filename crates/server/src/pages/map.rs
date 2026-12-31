//! The map page: a project's components, how they depend on each other, the
//! guide to each, and the pull requests that change them. The figures are
//! drawn in the browser from `/map.json`, and how the map changed over time
//! from `/map/history.json`.

use maud::{Markup, html};
use worker_pool::{AUTO_MAP_INTERVAL, MapView};

use super::{icon, layout, url_encode, utc};
use crate::{AppState, Notice};

/// The map page for `project`, or for the first one if there is no such
/// project.
pub(crate) fn map(app: &AppState, project: Option<&str>, notice: Option<Notice>) -> Markup {
    let projects = app.settings().projects;
    let chosen = projects
        .iter()
        .find(|p| Some(p.name.as_str()) == project)
        .or(projects.first());
    let body = html! {
        div.pagehead {
            div {
                h1 { "Map" }
                div.sub { "What each project is made of and how it ties together. Workers use it as a guide." }
            }
        }
        @if let Some(chosen) = chosen {
            @if projects.len() > 1 {
                nav.maptabs aria-label="Project" {
                    @for p in &projects {
                        a.btn.here[p.name == chosen.name] href={ "/map?project=" (url_encode(&p.name)) }
                            aria-current=[(p.name == chosen.name).then_some("page")] { (p.name) }
                    }
                }
            }
            div #map-status data-live {
                @match app.pool().map(&chosen.name) {
                    Ok(view) => (status(&view, chosen.pr.is_some())),
                    Err(e) => {
                        p.bad { "The map could not be read: " (e) }
                        (run_form(&chosen.name, true, "Map from scratch", true))
                    }
                }
            }
            p #error.bad hidden {}
            noscript { p.bad { "Drawing the map needs JavaScript." } }
            div #map data-project=(chosen.name) hidden {
                p.lead #overview {}
                div.mapview {
                    div.panel {
                        div.chart-head {
                            h3 { "Components and what they depend on" }
                            span.muted.small { "An arrow points at what a component uses. Choose one to read its guide." }
                        }
                        div.scroll #graph {}
                    }
                    aside.panel #component aria-live="polite" aria-label="Component" {}
                }
                h2 { "Changes over time" }
                link rel="stylesheet" href="/static/map_history.css";
                div.panel #history {}
                h2 { "Components" }
                div.panel.scroll #components {}
                h2 { "Pull requests " span.muted #pull-count {} }
                div.panel.scroll #pulls {}
            }
            script src="/static/d3.min.js" {}
            script src="/static/map_history.js" {}
            script src="/static/map.js" {}
        } @else {
            div.panel.empty-state {
                (icon("map"))
                p { "Add a project in " a href="/settings#s-projects" { "Settings" } " to map it." }
            }
        }
    };
    layout("Map", "map", true, notice, body)
}

/// How the project's mapping stands, and the controls for it.
fn status(view: &MapView, has_repo: bool) -> Markup {
    let hours = AUTO_MAP_INTERVAL.as_secs() / 3_600;
    html! {
        div.panel.mapstatus {
            div {
                @if view.mapping {
                    p { strong { "An agent is mapping " (view.project) "…" } }
                }
                @match &view.map {
                    Some(map) => p.muted {
                        (map.components.len()) " components, mapped " (utc(map.mapped_at)) " UTC by "
                        (map.mapped_by) " at " code { (map.commit.get(..10).unwrap_or(&map.commit)) }
                        @if map.unmapped > 0 { " · " (map.unmapped) " files belong to none" }
                    },
                    None if !view.mapping => p {
                        (view.project) " has no map yet. An agent reads the repository and works out its "
                        "components; until then, workers find their own way as before."
                    },
                    None => {},
                }
                @if let Some(error) = &view.error {
                    p.bad { "The last mapping run went wrong: " (error) }
                }
                p.muted.small {
                    @if view.auto {
                        "Mapped again as changes land on its base branch, at most every "
                        @if hours == 1 { "hour" } @else { (hours) " hours" }
                        " while the workers run."
                    } @else {
                        "Mapped only when you ask for it."
                    }
                    @if !has_repo { " Give the project a pull request repository in Settings to see its pull requests here." }
                }
            }
            div.actions {
                @if view.map.is_some() {
                    (run_form(&view.project, false, "Update map", !view.mapping))
                    (run_form(&view.project, true, "Map from scratch", !view.mapping))
                    details.menu {
                        summary.btn { (icon("download")) "Export" (icon("chev")) }
                        div {
                            a.btn href={ "/map/export?project=" (url_encode(&view.project)) "&format=html" } download { "HTML (.html)" }
                            a.btn href={ "/map/export?project=" (url_encode(&view.project)) "&format=pdf" } download { "PDF (.pdf)" }
                            a.btn href={ "/map/export?project=" (url_encode(&view.project)) "&format=markdown" } download { "Markdown (.md)" }
                        }
                    }
                } @else {
                    (run_form(&view.project, false, "Map project", !view.mapping))
                }
                form.inline method="post" action="/map/auto" {
                    input type="hidden" name="project" value=(view.project);
                    input type="hidden" name="on" value=(!view.auto);
                    button {
                        @if view.auto { "Stop mapping changes" } @else { "Map changes as they land" }
                    }
                }
            }
        }
    }
}

/// The button that starts a mapping run.
fn run_form(project: &str, afresh: bool, label: &str, enabled: bool) -> Markup {
    let title = if afresh {
        "Have an agent draw a new map, leaving the old one out of it"
    } else {
        "Have an agent read what changed since the last map"
    };
    html! {
        form.inline method="post" action="/map/run" {
            input type="hidden" name="project" value=(project);
            input type="hidden" name="afresh" value=(afresh);
            button.primary[!afresh] title=(title) disabled[!enabled] { (label) }
        }
    }
}
