//! Standalone, offline-ready HTML export of a project map.
//!
//! Renders a complete HTML5 document with inline CSS (light, dark and print
//! modes), an embedded SVG dependency graph with clickable links to component
//! guides, summary tables, pull requests and Markdown-rendered guides. All
//! project, agent and GitHub text is escaped through `maud`. How the map
//! changed over time is drawn by the same script as on the Map page, which is
//! inlined with D3 and its data.

use std::fmt::Write as _;

use maud::{DOCTYPE, Markup, PreEscaped, html};
use worker_pool::{Component, MapHistory, MappedPull, ProjectMap};

use super::layout::{self, GraphLayout, PathSegment};
use super::markdown::{self, Block, Inline};
use super::{
    clip_chars, files_label, is_http_url, open_pulls_on, pull_state_label, pulls_on, short_commit,
    total_dependencies, total_mapped_files, used_by,
};
use crate::pages::utc;

/// D3, with the license that has to go along with every copy.
const D3: &str = concat!(
    "/*\n",
    include_str!("../../assets/d3.LICENSE.md"),
    "*/\n",
    include_str!("../../assets/d3.min.js"),
);
const HISTORY_SCRIPT: &str = include_str!("../../assets/map_history.js");
const HISTORY_STYLESHEET: &str = include_str!("../../assets/map_history.css");

const STYLESHEET: &str = r#"
:root {
  color-scheme: light dark;
  --bg: #f8fafc; --surface: #ffffff; --raise: #f1f5f9; --code: #eef2f7;
  --text: #0f172a; --muted: #475569; --faint: #94a3b8;
  --border: #e2e8f0; --strong: #cbd5e1;
  --accent: #2563eb; --accent-soft: #eff6ff;
  --ok: #15803d; --ok-soft: #dcfce7;
  --warn: #a16207; --warn-soft: #fef9c3;
  --bad: #b91c1c; --bad-soft: #fee2e2;
  --mono: ui-monospace, "SF Mono", "JetBrains Mono", Menlo, Consolas, monospace;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #0b1220; --surface: #111a2b; --raise: #162136; --code: #18233a;
    --text: #e5e9f0; --muted: #94a3b8; --faint: #64748b;
    --border: #1e2a3f; --strong: #2a3852;
    --accent: #60a5fa; --accent-soft: #172554;
    --ok: #4ade80; --ok-soft: #052e16;
    --warn: #fbbf24; --warn-soft: #422006;
    --bad: #f87171; --bad-soft: #450a0a;
  }
}
* { box-sizing: border-box; }
html { scroll-behavior: smooth; }
body {
  margin: 0; background: var(--bg); color: var(--text);
  font: 14.5px/1.6 Inter, ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif;
  -webkit-font-smoothing: antialiased;
}
.page { max-width: 1120px; margin: 0 auto; padding: 32px 24px 56px; }
a { color: var(--accent); text-decoration: none; }
a:hover { text-decoration: underline; }
code, pre { font-family: var(--mono); font-size: 12.5px; }
code { background: var(--code); padding: 1px 5px; border-radius: 4px; }
pre {
  background: var(--code); border: 1px solid var(--border); border-radius: 8px;
  padding: 12px 14px; overflow-x: auto; white-space: pre-wrap; overflow-wrap: anywhere;
  margin: 10px 0;
}
pre code { background: none; padding: 0; border-radius: 0; }

.doc-head {
  background: var(--surface); border: 1px solid var(--border); border-radius: 12px;
  padding: 24px 28px; margin-bottom: 24px;
  border-top: 4px solid var(--accent);
}
.eyebrow {
  font-size: 11.5px; font-weight: 700; letter-spacing: .08em; text-transform: uppercase;
  color: var(--accent); margin-bottom: 6px;
}
.doc-head h1 { margin: 0 0 8px; font-size: 28px; line-height: 1.2; letter-spacing: -.02em; }
.meta { color: var(--muted); font-size: 13.5px; display: flex; flex-wrap: wrap; gap: 6px 16px; }
.stats {
  display: grid; grid-template-columns: repeat(auto-fit, minmax(140px, 1fr));
  gap: 10px; margin-top: 18px;
}
.stat {
  background: var(--raise); border: 1px solid var(--border); border-radius: 8px;
  padding: 10px 14px;
}
.stat .k { font-size: 11.5px; color: var(--muted); text-transform: uppercase; letter-spacing: .04em; }
.stat .v { font-size: 20px; font-weight: 700; margin-top: 2px; }
.toc { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 16px; padding-top: 14px; border-top: 1px solid var(--border); }
.toc a {
  display: inline-block; padding: 3px 10px; border-radius: 99px; font-size: 12.5px; font-weight: 500;
  background: var(--raise); border: 1px solid var(--border); color: var(--text);
}
.toc a:hover { border-color: var(--accent); color: var(--accent); text-decoration: none; }

.section { margin-top: 28px; }
.section > h2 {
  font-size: 18px; margin: 0 0 12px; padding-bottom: 6px;
  border-bottom: 1px solid var(--border); letter-spacing: -.01em;
}
.panel {
  background: var(--surface); border: 1px solid var(--border); border-radius: 10px;
  padding: 18px 20px;
}
.overview p { margin: 0 0 12px; max-width: 86ch; }
.overview p:last-child { margin-bottom: 0; }
.caption { color: var(--muted); font-size: 13px; margin: 0 0 12px; }

.graph-wrap { overflow-x: auto; }
.graph-wrap svg { display: block; max-width: 100%; height: auto; margin: 0 auto; }
.graph-wrap .link .line { fill: none; stroke: var(--faint); stroke-width: 1.5; }
.graph-wrap marker path { fill: var(--faint); }
.graph-wrap .node rect { fill: var(--surface); stroke: var(--strong); stroke-width: 1.3; transition: stroke .15s, fill .15s; }
.graph-wrap .node:hover rect { stroke: var(--accent); stroke-width: 2; fill: var(--accent-soft); }
.graph-wrap .node .name { fill: var(--text); font-size: 12.5px; font-weight: 650; }
.graph-wrap .node .size { fill: var(--muted); font-size: 11px; }

.scroll { overflow-x: auto; }
table { width: 100%; border-collapse: collapse; font-size: 13.5px; }
th, td { text-align: left; padding: 9px 10px; border-bottom: 1px solid var(--border); vertical-align: top; }
th { font-size: 12px; font-weight: 650; color: var(--muted); text-transform: uppercase; letter-spacing: .04em; background: var(--raise); }
tr:last-child td { border-bottom: 0; }
.num { text-align: right; font-variant-numeric: tabular-nums; white-space: nowrap; }
.muted { color: var(--muted); }

.badge {
  display: inline-block; padding: 1px 8px; border-radius: 99px; font-size: 11.5px; font-weight: 600;
  background: var(--raise); color: var(--muted); border: 1px solid var(--border); white-space: nowrap;
}
.badge.open { background: var(--ok-soft); color: var(--ok); border-color: transparent; }
.badge.merged { background: var(--accent-soft); color: var(--accent); border-color: transparent; }
.badge.closed { background: var(--bad-soft); color: var(--bad); border-color: transparent; }
.badge.worker { margin-left: 6px; background: var(--accent-soft); color: var(--accent); border-color: transparent; }

.guides { display: flex; flex-direction: column; gap: 16px; }
.comp-card {
  background: var(--surface); border: 1px solid var(--border); border-radius: 10px;
  border-left: 4px solid var(--accent); padding: 18px 22px;
}
.comp-head { display: flex; flex-wrap: wrap; align-items: baseline; justify-content: space-between; gap: 8px; margin-bottom: 8px; }
.comp-head h3 { margin: 0; font-size: 16.5px; }
.comp-summary { margin: 0 0 12px; color: var(--text); }
.paths { display: flex; flex-wrap: wrap; gap: 6px; margin-bottom: 12px; }
.rel-grid {
  display: grid; grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
  gap: 12px 24px; margin: 12px 0; padding: 12px 14px;
  background: var(--raise); border-radius: 8px; border: 1px solid var(--border);
}
.rel-grid h4 { margin: 0 0 6px; font-size: 12px; text-transform: uppercase; letter-spacing: .04em; color: var(--muted); }
.rel-grid ul { margin: 0; padding-left: 18px; }
.rel-grid li { margin: 3px 0; font-size: 13.5px; }
.guide-body { margin-top: 12px; padding-top: 12px; border-top: 1px solid var(--border); }
.guide-body h4 { margin: 14px 0 6px; font-size: 14px; color: var(--text); }
.guide-body h4:first-child { margin-top: 0; }
.guide-body h5 { margin: 12px 0 4px; font-size: 13px; color: var(--muted); }
.guide-body p { margin: 6px 0; }
.guide-body ul { margin: 6px 0; padding-left: 20px; }
.guide-body li { margin: 4px 0; }

.doc-foot {
  margin-top: 36px; padding-top: 14px; border-top: 1px solid var(--border);
  color: var(--muted); font-size: 12.5px; display: flex; flex-wrap: wrap; justify-content: space-between; gap: 8px;
}

@media print {
  :root {
    --bg: #ffffff; --surface: #ffffff; --raise: #f8fafc; --code: #f1f5f9;
    --text: #0f172a; --muted: #475569; --faint: #64748b;
    --border: #cbd5e1; --strong: #94a3b8; --accent: #1d4ed8; --accent-soft: #eff6ff;
  }
  body { background: #ffffff; font-size: 11pt; }
  .page { max-width: none; padding: 0; }
  .toc { display: none; }
  .doc-head, .panel, .comp-card { break-inside: avoid; }
  h2, h3, h4 { break-after: avoid; }
  a { color: var(--text); text-decoration: none; }
}
"#;

/// Renders a standalone HTML5 export of `map`, `pulls` and `history`.
pub(super) fn render(map: &ProjectMap, pulls: &[MappedPull], history: &MapHistory) -> Vec<u8> {
    let project = history.project.as_str();
    let graph = layout::compute(map, pulls, 960.0);
    let mapped_files = total_mapped_files(map);
    let deps_count = total_dependencies(map);
    let short = short_commit(&map.commit);

    let doc = html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (project) " — Project Map" }
                style { (PreEscaped(STYLESHEET)) (PreEscaped(HISTORY_STYLESHEET)) }
            }
            body {
                div.page {
                    header.doc-head {
                        div.eyebrow { "AI Worker Control · Project Map" }
                        h1 { (project) }
                        div.meta {
                            span { "Commit " code { (short) } }
                            span { "Mapped " (utc(map.mapped_at)) " UTC" }
                            span { "By " (map.mapped_by) }
                        }
                        div.stats {
                            div.stat { div.k { "Components" } div.v { (map.components.len()) } }
                            div.stat { div.k { "Mapped files" } div.v { (mapped_files) } }
                            @if map.unmapped > 0 {
                                div.stat { div.k { "Unmapped files" } div.v { (map.unmapped) } }
                            }
                            div.stat { div.k { "Dependencies" } div.v { (deps_count) } }
                            @if !pulls.is_empty() {
                                div.stat { div.k { "Pull requests" } div.v { (pulls.len()) } }
                            }
                        }
                        nav.toc aria-label="Sections" {
                            @if !map.overview.trim().is_empty() {
                                a href="#overview" { "Overview" }
                            }
                            @if !graph.nodes.is_empty() {
                                a href="#graph" { "Dependency graph" }
                                a href="#changes" { "Changes over time" }
                                a href="#components" { "Components" }
                            }
                            @if !pulls.is_empty() {
                                a href="#pulls" { "Pull requests" }
                            }
                            @if !map.components.is_empty() {
                                a href="#guides" { "Component guides" }
                            }
                        }
                    }

                    @if !map.overview.trim().is_empty() {
                        section.section #overview {
                            h2 { "Overview" }
                            div.panel.overview {
                                @for para in map.overview.trim().split("\n\n") {
                                    @let para = para.trim();
                                    @if !para.is_empty() {
                                        p { (render_inlines(para)) }
                                    }
                                }
                            }
                        }
                    }

                    @if !graph.nodes.is_empty() {
                        section.section #graph {
                            h2 { "Dependency Graph" }
                            div.panel {
                                p.caption { "Arrows point from a component to what it uses. Select a component to jump to its guide." }
                                div.graph-wrap { (render_svg(project, &graph)) }
                            }
                        }

                        section.section #changes {
                            h2 { "Changes Over Time" }
                            div.panel #map-history {
                                p.caption { "Showing how the map changed needs JavaScript." }
                            }
                        }

                        section.section #components {
                            h2 { "Components" }
                            div.panel.scroll {
                                (render_components_table(map, pulls))
                            }
                        }
                    }

                    @if !pulls.is_empty() {
                        section.section #pulls {
                            h2 { "Pull Requests (" (pulls.len()) ")" }
                            div.panel.scroll {
                                (render_pulls_table(map, pulls))
                            }
                        }
                    }

                    @if !map.components.is_empty() {
                        section.section #guides {
                            h2 { "Component Guides" }
                            div.guides {
                                @for c in &map.components {
                                    (render_component_card(map, pulls, c))
                                }
                            }
                        }
                    }

                    footer.doc-foot {
                        span { "Exported from AI Worker Control" }
                        span { "Commit " code { (map.commit) } }
                    }
                }
                @if !graph.nodes.is_empty() {
                    script { (PreEscaped(D3)) }
                    script { (PreEscaped(HISTORY_SCRIPT)) }
                    script {
                        "MapHistory.mount(document.getElementById('map-history'), "
                        (PreEscaped(script_json(history)))
                        ");"
                    }
                }
            }
        }
    };

    doc.into_string().into_bytes()
}

/// `history` as JSON that is safe inside a `<script>` element: without a `<`,
/// nothing in it can end the element or open a comment.
fn script_json(history: &MapHistory) -> String {
    // Serializing these plain structs cannot fail.
    serde_json::to_string(history)
        .unwrap_or_default()
        .replace('<', "\\u003c")
}

fn render_svg(project: &str, graph: &GraphLayout) -> Markup {
    let view_box = format!("0 0 {:.1} {:.1}", graph.width, graph.height);
    let label = format!("The components of {project} and what they depend on");
    html! {
        svg width=(format!("{:.0}", graph.width)) height=(format!("{:.0}", graph.height))
            viewBox=(view_box) role="img" aria-label=(label) {
            defs {
                marker #arrow viewBox="0 0 8 8" refX="5" refY="4" markerWidth="7" markerHeight="7" orient="auto" {
                    path d="M0 0.5 7 4 0 7.5z" {}
                }
            }
            @for e in &graph.edges {
                @let d = svg_path(&e.segments);
                @let tip = if e.why.is_empty() {
                    format!("{} uses {}", e.from_name, e.to_name)
                } else {
                    format!("{} uses {}: {}", e.from_name, e.to_name, e.why)
                };
                g.link {
                    title { (tip) }
                    path.line d=(d) marker-end="url(#arrow)" {}
                }
            }
            @for n in &graph.nodes {
                @let sub = if n.open_pulls > 0 {
                    format!(
                        "{} · {} open PR{}",
                        files_label(n.files),
                        n.open_pulls,
                        if n.open_pulls == 1 { "" } else { "s" }
                    )
                } else {
                    files_label(n.files)
                };
                @let tip = if n.summary.is_empty() {
                    n.name.clone()
                } else {
                    format!("{}\n{}", n.name, n.summary)
                };
                a.node href={ "#comp-" (n.id) } transform={ "translate(" (format!("{:.1}", n.x)) " " (format!("{:.1}", n.y)) ")" } {
                    title { (tip) }
                    rect width=(format!("{:.1}", n.w)) height=(format!("{:.1}", n.h)) rx="8" {}
                    text.name x="12" y="22" { (clip_chars(&n.name, 24)) }
                    text.size x="12" y="39" { (sub) }
                }
            }
        }
    }
}

fn svg_path(segments: &[PathSegment]) -> String {
    let mut d = String::new();
    for seg in segments {
        match *seg {
            PathSegment::Move(x, y) => {
                let _ = write!(d, "M{x:.1} {y:.1}");
            }
            PathSegment::Line(x, y) => {
                let _ = write!(d, "L{x:.1} {y:.1}");
            }
            PathSegment::Curve(x1, y1, x2, y2, x3, y3) => {
                let _ = write!(d, "C{x1:.1} {y1:.1} {x2:.1} {y2:.1} {x3:.1} {y3:.1}");
            }
        }
    }
    d
}

fn render_components_table(map: &ProjectMap, pulls: &[MappedPull]) -> Markup {
    html! {
        table {
            thead {
                tr {
                    th { "Component" }
                    th { "What it does" }
                    th { "Depends on" }
                    th { "Used by" }
                    th.num { "Files" }
                    th.num { "Open PRs" }
                }
            }
            tbody {
                @for c in &map.components {
                    @let users = used_by(map, &c.id);
                    @let open = open_pulls_on(pulls, &c.id);
                    tr {
                        td { a href={ "#comp-" (c.id) } { strong { (c.name) } } }
                        td { (c.summary) }
                        td {
                            @if c.depends_on.is_empty() {
                                span.muted { "—" }
                            } @else {
                                @for (i, d) in c.depends_on.iter().enumerate() {
                                    @if i > 0 { ", " }
                                    a href={ "#comp-" (d.on) } { (component_name(map, &d.on)) }
                                }
                            }
                        }
                        td {
                            @if users.is_empty() {
                                span.muted { "—" }
                            } @else {
                                @for (i, (u, _)) in users.iter().enumerate() {
                                    @if i > 0 { ", " }
                                    a href={ "#comp-" (u.id) } { (u.name) }
                                }
                            }
                        }
                        td.num { (c.files) }
                        td.num {
                            @if open > 0 { (open) } @else { span.muted { "—" } }
                        }
                    }
                }
            }
        }
    }
}

fn render_pulls_table(map: &ProjectMap, pulls: &[MappedPull]) -> Markup {
    html! {
        table {
            thead {
                tr {
                    th { "Pull request" }
                    th { "By" }
                    th { "State" }
                    th { "Components it changes" }
                }
            }
            tbody {
                @for p in pulls {
                    @let state = pull_state_label(p.state);
                    tr {
                        td { (render_pull_link(p)) }
                        td {
                            @if p.from_worker {
                                "a worker"
                                span.badge.worker { "worker" }
                            } @else if !p.author.is_empty() {
                                (p.author)
                            } @else {
                                span.muted { "—" }
                            }
                        }
                        td { span class={ "badge " (state) } { (state) } }
                        td {
                            @if p.components.is_empty() {
                                span.muted { "—" }
                            } @else {
                                @for (i, id) in p.components.iter().enumerate() {
                                    @if i > 0 { ", " }
                                    a href={ "#comp-" (id) } { (component_name(map, id)) }
                                }
                            }
                            @if p.unmapped > 0 {
                                " "
                                span.muted { "(" (files_label(p.unmapped)) " in no component)" }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_pull_link(p: &MappedPull) -> Markup {
    let label = format!("#{} {}", p.number, p.title);
    if is_http_url(&p.url) {
        html! { a href=(p.url) target="_blank" rel="noopener noreferrer" { (label) } }
    } else {
        html! { (label) }
    }
}

fn render_component_card(map: &ProjectMap, pulls: &[MappedPull], c: &Component) -> Markup {
    let users = used_by(map, &c.id);
    let comp_pulls = pulls_on(pulls, &c.id);
    let blocks = markdown::parse_blocks(&c.guide);
    html! {
        article.comp-card id={ "comp-" (c.id) } {
            div.comp-head {
                h3 { (c.name) }
                span.badge { (files_label(c.files)) }
            }
            @if !c.summary.is_empty() {
                p.comp-summary { (render_inlines(&c.summary)) }
            }
            @if !c.paths.is_empty() {
                div.paths {
                    @for p in &c.paths {
                        code { (if p.is_empty() { "." } else { p }) }
                    }
                }
            }
            @if !c.depends_on.is_empty() || !users.is_empty() || !comp_pulls.is_empty() {
                div.rel-grid {
                    @if !c.depends_on.is_empty() {
                        div {
                            h4 { "Depends on" }
                            ul {
                                @for d in &c.depends_on {
                                    li {
                                        a href={ "#comp-" (d.on) } { strong { (component_name(map, &d.on)) } }
                                        @if !d.why.is_empty() { ": " (d.why) }
                                    }
                                }
                            }
                        }
                    }
                    @if !users.is_empty() {
                        div {
                            h4 { "Used by" }
                            ul {
                                @for (u, why) in &users {
                                    li {
                                        a href={ "#comp-" (u.id) } { strong { (u.name) } }
                                        @if !why.is_empty() { ": " (why) }
                                    }
                                }
                            }
                        }
                    }
                    @if !comp_pulls.is_empty() {
                        div {
                            h4 { "Pull requests" }
                            ul {
                                @for p in comp_pulls.iter().take(8) {
                                    @let state = pull_state_label(p.state);
                                    li {
                                        (render_pull_link(p))
                                        " "
                                        span class={ "badge " (state) } { (state) }
                                    }
                                }
                            }
                            @if comp_pulls.len() > 8 {
                                p.muted { "and " (comp_pulls.len() - 8) " more in " a href="#pulls" { "Pull requests" } }
                            }
                        }
                    }
                }
            }
            @if !blocks.is_empty() {
                div.guide-body {
                    @for block in &blocks {
                        (render_block(block))
                    }
                }
            }
        }
    }
}

fn render_block(block: &Block) -> Markup {
    match block {
        Block::Heading { level, text } => {
            if *level <= 2 {
                html! { h4 { (render_inlines(text)) } }
            } else {
                html! { h5 { (render_inlines(text)) } }
            }
        }
        Block::Paragraph(text) => html! { p { (render_inlines(text)) } },
        Block::List(items) => html! {
            ul {
                @for item in items {
                    li { (render_inlines(item)) }
                }
            }
        },
        Block::Code(code) => html! { pre { code { (code) } } },
    }
}

fn render_inlines(text: &str) -> Markup {
    let spans = markdown::parse_inlines(text);
    html! {
        @for span in spans {
            @match span {
                Inline::Text(t) => (t),
                Inline::Code(c) => code { (c) },
                Inline::Strong(s) => strong { (s) },
            }
        }
    }
}

fn component_name<'a>(map: &'a ProjectMap, id: &'a str) -> &'a str {
    map.components
        .iter()
        .find(|c| c.id == id)
        .map_or(id, |c| c.name.as_str())
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;
    use crate::map_export::tests::sample_map;
    use worker_pool::MapRevision;

    /// The history of a `project` that has only had `map`.
    fn history(project: &str, map: &ProjectMap) -> MapHistory {
        MapHistory {
            project: project.to_string(),
            revisions: vec![MapRevision {
                commit: map.commit.clone(),
                mapped_at: map.mapped_at,
                mapped_by: map.mapped_by.clone(),
                overview: map.overview.clone(),
                unmapped: map.unmapped,
                components: (0..map.components.len()).collect(),
            }],
            components: map.components.clone(),
        }
    }

    #[test]
    fn inlines_all_it_takes_to_play_the_history_offline() {
        let (mut map, pulls) = sample_map();
        map.components[0].guide = "</script><!--<script>".to_string();
        let html = String::from_utf8(render(&map, &pulls, &history("demo", &map))).unwrap();
        assert!(html.contains("id=\"map-history\""));
        assert!(html.contains("MapHistory.mount(document.getElementById('map-history'), {"));
        assert!(html.contains(r"\u003c/script>\u003c!--\u003cscript>"));
        assert!(!html.contains(" src="));
        assert!(html.contains("Permission to use, copy, modify, and/or distribute"));
        // Nothing in the scripts or the data ends an element early.
        assert_eq!(html.matches("<script>").count(), 3);
        assert_eq!(html.matches("</script>").count(), 3);
    }

    #[test]
    fn renders_standalone_html_with_svg_tables_and_guides() {
        let (map, pulls) = sample_map();
        let html = String::from_utf8(render(&map, &pulls, &history("demo", &map))).unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<title>demo — Project Map</title>"));
        assert!(html.contains("<svg "));
        assert!(html.contains("href=\"#comp-api\""));
        assert!(html.contains("href=\"#comp-core\""));
        assert!(html.contains("id=\"comp-api\""));
        assert!(html.contains("<h4>Responsibility</h4>"));
        assert!(html.contains("<code>routes.rs</code>"));
        assert!(html.contains("<strong>Security</strong>"));
        assert!(html.contains("<pre><code>let ok = true;</code></pre>"));
        assert!(html.contains("https://github.com/example/repo/pull/42"));
        assert!(html.contains("2023-11-14 22:13 UTC"));
    }

    #[test]
    fn escapes_untrusted_text_and_blocks_unsafe_pull_urls() {
        let (mut map, mut pulls) = sample_map();
        map.overview = "<script>alert(1)</script>".to_string();
        map.components[0].guide = "Check `<img onerror=x>` & **<b>bold</b>**".to_string();
        pulls[0].url = "javascript:alert(1)".to_string();

        let html = String::from_utf8(render(&map, &pulls, &history("<proj>", &map))).unwrap();
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("&lt;proj&gt;"));
        assert!(!html.contains("javascript:alert(1)"));
        assert!(!html.contains("<img onerror=x>"));
    }
}
