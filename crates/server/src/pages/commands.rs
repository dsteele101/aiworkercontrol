//! The commands page: every tool call agents made, timed, so the slow ones
//! can be found and compared across runs. Its figures, charts and tables
//! are drawn in the browser from `/commands.json`.

use maud::{Markup, html};

use super::layout;
use crate::Notice;

/// The commands page.
pub(crate) fn commands(notice: Option<Notice>) -> Markup {
    let field = |id: &str, label: &str| {
        html! { div { label for=(id) { (label) } select #(id) {} } }
    };
    let body = html! {
        div.pagehead {
            div { h1 { "Commands" } div.sub { "Every tool call an agent made: when it ran, how long it took and what it returned" } }
        }
        p #error.bad hidden {}
        noscript { p.bad { "The commands page needs JavaScript." } }
        div.panel {
            div.filters {
                div.wide { label for="f-q" { "Search" }
                    input #f-q type="text" placeholder="Command, item, issue, result…"; }
                (field("f-project", "Project"))
                (field("f-provider", "Provider"))
                (field("f-model", "Model"))
                (field("f-tool", "Tool"))
                div { label for="f-from" { "From" } input #f-from type="date"; }
                div { label for="f-to" { "To" } input #f-to type="date"; }
                div { button #f-clear type="button" { "Clear filters" } }
            }
        }
        h2 { "Summary" }
        div.stats #stats {}
        h2 { "Where the time goes" }
        div.charts {
            div.panel.chart { h3 { "Total time by command" } div { canvas #c-total {} } }
            div.panel.chart { h3 { "Typical and slow: median and 95th percentile" } div { canvas #c-spread {} } }
        }
        h2 { "Compare across runs" }
        div.panel.chart {
            div.chart-head {
                h3 { "How long one command took, run by run" }
                select #key aria-label="Command to compare" {}
            }
            div { canvas #c-over-time {} }
        }
        h2 { "Run timeline" }
        div.panel.chart {
            div.chart-head {
                h3 { "Each call in one run, from its start" }
                select #run aria-label="Run" {}
            }
            p.muted.small #run-note {}
            div.timeline #timeline-box { div { canvas #c-timeline {} } }
        }
        h2 { "By command" }
        div.panel.scroll #by-key {}
        h2 { "Calls " span.muted #count {} }
        div.panel.scroll #calls {}
        p.muted.small {
            "Times are when the app saw each call start and end in the agent's output. Kilo and Vibe "
            "report a call only once it is done, and Freebuff never reports the end, so their calls "
            "have no duration. A command is grouped with others by its program and subcommand, such "
            "as " code { "cargo test" } "; other tools by their name."
        }
        script src="/static/chart.umd.js" {}
        script src="/static/commands.js" {}
    };
    layout("Commands", "commands", false, notice, body)
}
