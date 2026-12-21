//! Plan usage: a page with a card per provider, and the strip that sums it
//! up on the dashboard.

use agent_backend::{PlanUsage, Provider, UsageWindow};
use maud::{Markup, html};
use worker_pool::{PoolSnapshot, ResearchSpend, Span, StopHit, UsageLimits};

use super::{clip, duration, icon, layout, provider_mark, provider_value, unix_now};
use crate::{AppState, Notice, Settings};

/// How far back the usage page sums up research runs.
const RESEARCH_SPEND_DAYS: u64 = 7;

/// The usage page: each enabled provider's windows against its limits, and
/// what research runs took of them. A `live` request is the page's own
/// refresh, which skips reading the work history.
pub(crate) fn usage(app: &AppState, notice: Option<Notice>, live: bool) -> Markup {
    let snapshot = app.pool().snapshot();
    let settings = app.settings();
    let since = unix_now().saturating_sub(RESEARCH_SPEND_DAYS * 86_400);
    let research = if live {
        None
    } else {
        app.pool().research_spend(since).ok()
    };
    let body = html! {
        div.pagehead {
            div {
                h1 { "Usage" }
                div.sub { "How much of each provider's plan is spent, against the warning and stop levels" }
            }
            div.acts { a.btn href="/settings#s-limits" { (icon("sliders")) "Edit limits" } }
        }
        div #usage data-live {
            (usage_panel(&snapshot, &settings))
            p.muted.small style="margin-top:14px" { "Balancing: " (settings.balancing.scheme.label()) }
        }
        @if let Some(spend) = &research {
            (research_panel(spend, settings.research.workers))
        }
    };
    layout("Usage", "usage", true, notice, body)
}

/// What research runs took of each provider's plan over the last week.
fn research_panel(spend: &[ResearchSpend], workers: usize) -> Markup {
    html! {
        section.panel.rspend #research style="margin-top:18px" {
            h3 { "Research, last " (RESEARCH_SPEND_DAYS) " days" }
            @if spend.is_empty() {
                p.muted {
                    @if workers == 0 {
                        "No research runs. "
                        a href="/suggestions#research" { "Put workers in research mode" }
                        " to have them study the projects."
                    } @else {
                        "No research runs yet."
                    }
                }
            } @else {
                div.scroll { table {
                    tr {
                        th { "Provider" }
                        th.num { "Runs" }
                        th.num { "Failed" }
                        th.num title="New findings" { "Findings" }
                        th.num title="Agent time" { "Time" }
                        th.num title="Points of the session window" { "Session" }
                        th.num title="Points of the weekly window" { "Weekly" }
                        th.num { "Cost" }
                    }
                    @for s in spend {
                        tr {
                            td { span.inline-mark { (provider_mark(s.provider)) (s.provider.label()) } }
                            td.num { (s.runs) }
                            td.num { (s.failed) }
                            td.num { (s.findings) }
                            td.num { (duration(s.agent_s)) }
                            td.num { (s.session_points) }
                            td.num {
                                (s.weekly_points)
                                @if s.all_weekly_points > 0 {
                                    span.muted.small { " of " (s.all_weekly_points) }
                                }
                            }
                            td.num { "$" (format!("{:.2}", s.cost_micro_usd as f64 / 1e6)) }
                        }
                    }
                } }
                p.muted.small {
                    "Points are how far each run moved the provider's usage windows. Providers report usage "
                    "for the whole plan, so with other runs going at the same time they are upper bounds; "
                    "\"of\" is what every run took in the same days. "
                    a href="/history" { "Each run is in the history." }
                }
            }
        }
    }
}

/// Where a provider stands against its limits.
struct Standing<'a> {
    usage: Option<&'a PlanUsage>,
    limits: UsageLimits,
    /// The stop level it passed, if it did.
    hit: Option<StopHit>,
    overridden: bool,
    warning: Option<u8>,
    /// Why it is set aside as a fallback, while it is.
    set_aside: Option<&'a String>,
}

fn standing<'a>(
    snapshot: &'a PoolSnapshot,
    settings: &Settings,
    provider: Provider,
    now: u64,
) -> Standing<'a> {
    let usage = snapshot
        .usage
        .iter()
        .find(|u| u.provider == provider)
        .map(|u| &u.usage);
    let limits = settings.limits.for_provider(provider);
    Standing {
        hit: usage.and_then(|u| limits.stop_hit(u, now)),
        warning: usage.and_then(|u| limits.plan_warning(u, now)),
        overridden: snapshot.overridden.contains(&provider),
        set_aside: snapshot
            .suspended
            .iter()
            .find(|(p, _)| *p == provider)
            .map(|(_, error)| error),
        usage,
        limits,
    }
}

/// One chip per enabled provider: its fullest window and whether it can run.
/// Each links to the usage page, which has the details.
pub(super) fn usage_strip(snapshot: &PoolSnapshot, settings: &Settings) -> Markup {
    let now = unix_now();
    html! {
        @if let Some(limited) = &snapshot.limited {
            div.banner {
                (icon("alert"))
                span { "Workers are waiting: " (limited) ". " }
                a href="/usage" { "Review plan usage" }
            }
        }
        div.ustrip {
            @for provider in Provider::ALL.into_iter().filter(|p| settings.is_enabled(*p)) {
                @let s = standing(snapshot, settings, provider, now);
                @let percent = s.usage.and_then(|u| {
                    [u.session, u.weekly].into_iter().flatten().map(|w| w.percent_at(now)).max()
                });
                @let (tone, state) = if s.hit.is_some() && !s.overridden {
                    ("bad", "Stopped")
                } else if s.set_aside.is_some() {
                    ("warn", "Set aside")
                } else if s.usage.is_none() {
                    ("idle", "Unreported")
                } else if s.hit.is_some() || s.warning.is_some() {
                    ("warn", "Watch")
                } else {
                    ("ok", "Healthy")
                };
                a.uchip.(tone) href="/usage" title={ (provider.label()) ": " (state) } {
                    (provider_mark(provider))
                    span { (provider.label()) }
                    @if let Some(percent) = percent {
                        span.mini { i style={ "width: " (percent.min(100)) "%" } {} }
                        b { (percent) "%" }
                    } @else {
                        span.muted { "—" }
                    }
                }
            }
            span.more { "Balancing: " (settings.balancing.scheme.label()) }
        }
    }
}

fn usage_panel(snapshot: &PoolSnapshot, settings: &Settings) -> Markup {
    let now = unix_now();
    html! {
        @if let Some(limited) = &snapshot.limited {
            div.banner { (icon("alert")) span { "Workers are waiting: " (limited) ". Override a provider below to let runs start on it again." } }
        }
        div.usage {
            @for provider in Provider::ALL.into_iter().filter(|p| settings.is_enabled(*p)) {
                @let s = standing(snapshot, settings, provider, now);
                div.ucard.limited[s.hit.is_some() && !s.overridden] {
                    div.uhead {
                        (provider_mark(provider))
                        h3 { (provider.label()) }
                        @if s.hit.is_some() && !s.overridden {
                            span.pill.bad { "Stopped" }
                        } @else if s.set_aside.is_some() {
                            span.pill.warn { "Set aside" }
                        } @else if s.usage.is_none() {
                            span.pill.idle { "Unreported" }
                        } @else if s.hit.is_some() || s.warning.is_some() {
                            span.pill.warn { "Watch" }
                        } @else {
                            span.pill.ok { "Healthy" }
                        }
                    }
                    (meter(s.usage.and_then(|u| u.session), Span::Window, now, &s.limits))
                    (meter(s.usage.and_then(|u| u.weekly), Span::Week, now, &s.limits))
                    @if let Some(hit) = s.hit {
                        div.ustate {
                            @if s.overridden {
                                span.warn { "Past the " (hit.level) "% " (hit.span.label()) " stop level; overridden until the window resets" }
                            } @else {
                                span.bad { "Stopped at the " (hit.level) "% " (hit.span.label()) " level " }
                                form.inline method="post" action="/usage/override" {
                                    input type="hidden" name="provider" value=(provider_value(provider));
                                    button { "Override" }
                                }
                            }
                        }
                    } @else if let Some(level) = s.warning {
                        div.ustate { span.warn { "Past the " (level) "% warning" } }
                    }
                    @if let Some(error) = s.set_aside {
                        div.ustate {
                            span.warn { "Set aside as a fallback until the active provider can run again. Its last run failed: " (clip(error)) }
                        }
                    }
                }
            }
        }
    }
}

/// A bar for one usage window, with a tick at its stop level.
fn meter(window: Option<UsageWindow>, span: Span, now: u64, limits: &UsageLimits) -> Markup {
    let name = match span {
        Span::Window => "Session",
        Span::Week => "Week",
    };
    let Some(w) = window else {
        return html! { div.meter { div.mtop { span.mlab { (name) } span.muted { "not reported" } } } };
    };
    let percent = w.percent_at(now);
    let class = if limits.stopped(span, percent) {
        Some("bad")
    } else {
        limits.warning(span, percent).map(|_| "warn")
    };
    let stop = limits.stop_at(span).min(100);
    html! {
        div.meter {
            div.mtop {
                span.mlab {
                    (name)
                    span.muted {
                        @if let Some(reset) = w.resets_at.filter(|r| *r > now) {
                            " · resets in " (duration(reset - now))
                        } @else if w.resets_at.is_some() {
                            " · reset since last report"
                        }
                    }
                }
                strong class=[class] { (percent) "%" }
            }
            div.mbar.(class.unwrap_or_default()) {
                b style={ "width: " (percent.min(100)) "%" } {}
                i style={ "left: " (stop) "%" } title={ "Runs stop at " (stop) "%" } {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    fn idle_snapshot() -> PoolSnapshot {
        PoolSnapshot {
            running: false,
            intake: true,
            target_workers: 1,
            workers: Vec::new(),
            last_error: None,
            usage: Vec::new(),
            limited: None,
            overridden: Vec::new(),
            suspended: Vec::new(),
        }
    }

    #[test]
    fn usage_panel_lists_enabled_providers_without_usage() {
        let mut settings = Settings::default();
        settings.provider_mut(Provider::Deepseek).enabled = false;
        let page = usage_panel(&idle_snapshot(), &settings).into_string();
        assert!(page.contains("Mistral (Vibe)"), "{page}");
        assert!(page.contains("Unreported"), "{page}");
        assert!(!page.contains(Provider::Deepseek.label()), "{page}");
    }

    #[test]
    fn usage_panel_marks_a_set_aside_provider() {
        let mut snapshot = idle_snapshot();
        snapshot
            .suspended
            .push((Provider::Mistral, "vibe exited with 1".into()));
        let page = usage_panel(&snapshot, &Settings::default()).into_string();
        assert!(page.contains("Set aside</span>"), "{page}");
        assert!(
            page.contains("Its last run failed: vibe exited with 1"),
            "{page}"
        );
    }

    #[test]
    fn usage_strip_has_a_chip_per_enabled_provider() {
        let mut settings = Settings::default();
        settings.provider_mut(Provider::Deepseek).enabled = false;
        let strip = usage_strip(&idle_snapshot(), &settings).into_string();
        assert!(strip.contains("Mistral (Vibe)"), "{strip}");
        assert!(!strip.contains(Provider::Deepseek.label()), "{strip}");
        assert!(strip.contains(r#"href="/usage""#), "{strip}");
    }
}
