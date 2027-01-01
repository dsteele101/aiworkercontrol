//! The settings page: workers, providers, usage limits, balancing and
//! projects.

use agent_backend::{AuthStatus, Cli, Provider};
use maud::{Markup, html};
use worker_pool::{ClaimOrder, DEFAULT_BUILD_JOBS, IssueOrder, Project, Scheme};

use super::{layout, project_hue, provider_mark, provider_value};
use crate::routes::{
    MAX_BUILD_JOBS, MAX_HELD, MAX_ISSUE_BATCH, MAX_RETENTION_DAYS, MAX_TURNS, MAX_WEIGHT,
    MAX_WORKERS,
};
use crate::{AppState, Notice, Settings};

/// One draggable row of the fallback list; a blank one is the template that
/// "Add provider" clones.
fn fallback_row(chosen: Option<Provider>) -> Markup {
    html! {
        li draggable="true" {
            span.handle title="Drag to reorder" { "⠿" }
            select name="fallback" {
                @for p in Provider::ALL {
                    option value=(provider_value(p)) selected[chosen == Some(p)] { (p.label()) }
                }
            }
            button type="button" .remove { "Remove" }
        }
    }
}

/// The fields of a project, empty for a new one or filled in to edit one.
/// A saved project's name is fixed, since saving under a name replaces it.
fn project_fields(project: Option<&Project>) -> Markup {
    let pr = project.and_then(|p| p.pr.as_ref());
    let issues = project.and_then(|p| p.issues.as_ref());
    html! {
        div.fields {
            div { label.f { "Name" } input type="text" name="name" placeholder="phase" value=[project.map(|p| p.name.as_str())] readonly[project.is_some()] required; }
            div { label.f { "Spec directory" } input type="text" name="spec_dir" placeholder="spec/phase" value=[project.map(|p| p.spec_dir.display().to_string())] required; }
            div { label.f { "Repository" } input type="text" name="repo" placeholder="/home/me/dev/phase or ../phase" value=[project.map(|p| p.repo.display().to_string())] required; }
            div { label.f { "Branch from" } input type="text" name="base_ref" placeholder="main" value=[project.map(|p| p.base_ref.as_str())]; }
            div { label.f { "Build jobs" } input type="number" name="build_jobs" min="1" max=(MAX_BUILD_JOBS) placeholder=(DEFAULT_BUILD_JOBS) value=[project.map(|p| p.build_jobs)]; }
        }
        div.fields {
            div { label.f { "Push to remote (optional)" } input type="text" name="pr_remote" placeholder="fork" value=[pr.map(|pr| pr.push_remote.as_str())]; }
            div { label.f { "Open pull request against" } input type="text" name="pr_repo" placeholder="phase-rs/phase" value=[pr.map(|pr| pr.repo.as_str())]; }
            div { label.f { "Pull request base branch" } input type="text" name="pr_base" placeholder="main" value=[pr.map(|pr| pr.base.as_str())]; }
            div { label.switch { input type="checkbox" name="pr_draft" checked[pr.is_some_and(|pr| pr.draft)]; div { b { "Open as draft" } } } }
        }
        div.fields {
            div { label.f { "Issues link (optional)" } input type="text" name="issues_url" placeholder="https://github.com/phase-rs/phase/issues" value=[issues.map(|i| i.url.as_str())]; }
            div { label.f { "Issues at a time" } input type="number" name="issues_limit" min="1" max=(MAX_ISSUE_BATCH) placeholder="5" value=[issues.map(|i| i.limit)]; }
            div {
                label.f { "Take issues" }
                select name="issues_order" {
                    @for order in IssueOrder::ALL {
                        option value=(order.value()) selected[issues.is_some_and(|i| i.order == order)] { (order.label()) }
                    }
                }
            }
            div {
                label.f { "Access token (optional)" }
                input type="password" name="issues_token" autocomplete="off"
                    placeholder=(if issues.is_some_and(|i| i.token.is_some()) { "saved — leave blank to keep" } else { "" });
            }
        }
        label.switch {
            input type="checkbox" name="issues_report_back" checked[issues.is_some_and(|i| i.report_back)];
            div { b { "Keep the issue informed" } " (GitHub only): comment when a worker picks it up, then comment with a summary and the pull request link and close it once merged." }
        }
        p.hint {
            "Open issues of a GitHub, GitLab, Bitbucket or Gitea/Forgejo repository become work items "
            code { "issue-<number>.txt" } ", a few at a time: that many are kept waiting in "
            code { "open" } ", and more follow as workers take them. The token is only needed for private repositories."
        }
        label.switch {
            input type="checkbox" name="duplicate_protection" checked[project.is_some_and(|p| p.duplicate_protection)];
            div {
                b { "Duplication protection" }
                span {
                    "Before starting on a new item, the worker checks whether the repository already has what it asks for. "
                    "An item that would add, fix and improve nothing is rejected: it goes to Needs attention with the reason, and you can override that."
                }
            }
        }
        label.f style="margin-top:12px" { "Worktree setup command (optional)" }
        input type="text" name="setup" placeholder="e.g. cp \"$AIWC_REPO\"/data/*.json data/" value=[project.and_then(|p| p.setup.as_deref())];
        label.f style="margin-top:12px" { "Ignored comment markers (optional, one per line)" }
        textarea name="ignore_comments" rows="2" placeholder="pr-review-deferred" { (project.map(|p| p.ignore_comments.join("\n")).unwrap_or_default()) }
        p.hint {
            "A pull request comment or review containing any of these is not feedback, so it queues no rework. "
            "Use it for a bot's notice that asks for nothing."
        }
        label.f style="margin-top:12px" { "Environment (optional, one NAME=value per line)" }
        textarea name="env" rows="2" placeholder="CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS=-C link-arg=-fuse-ld=mold" {
            (project.map(|p| p.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n")).unwrap_or_default())
        }
        p.hint {
            "Set for the setup command and the agent, such as a faster linker for builds. "
            code { "CARGO_TARGET_DIR" } " and " code { "CARGO_BUILD_JOBS" } " are always the worker's own."
        }
    }
}

/// A bar for one usage window's levels: green up to the first warning,
/// amber up to the stop level and red beyond it, with a mark at each. With
/// scripts on, the marks drag, editing the fields `warn_field` and
/// `stop_field`; without, it shows the saved levels.
fn limit_bar(warn_field: &str, stop_field: &str, warn: &[u8], stop: u8) -> Markup {
    let stop = stop.min(100);
    let first = warn
        .iter()
        .copied()
        .filter(|w| *w < stop)
        .min()
        .unwrap_or(stop);
    html! {
        div.range data-warn=(warn_field) data-stop=(stop_field) style={ "--w: " (first) "%; --s: " (stop) "%" } {
            div.rail {}
            @for w in warn.iter().filter(|w| **w <= 100) {
                span.mk style={ "left: " (w) "%" } { span { "warn " (w) "%" } }
            }
            span.mk style={ "left: " (stop) "%" } { span { "stop " (stop) "%" } }
        }
    }
}

/// Levels as the comma-separated text a field takes.
fn levels_text(levels: &[u8]) -> String {
    levels
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn settings(
    app: &AppState,
    settings: &Settings,
    status: impl Fn(Cli) -> AuthStatus,
    notice: Option<Notice>,
) -> Markup {
    let body = html! {
        div.pagehead {
            div { h1 { "Settings" } div.sub { "Workers, providers, usage limits and projects" } }
        }
        div.slayout {
            nav.snav aria-label="Settings sections" {
                a href="#s-workers" { "Workers" }
                a href="#s-providers" { "AI providers" }
                a href="#s-limits" { "Usage limits" }
                a href="#s-balance" { "Load balancing" }
                a href="#s-projects" { "Projects" }
            }
            div.scontent {
                section.ssec #s-workers {
                    h2 { "Workers" }
                    p.lead { "How many agents run, how long an item may take, and how follow-up work is handled." }
                    form.srow method="post" action="/workers" data-autosave {
                        input type="hidden" name="back" value="settings";
                        div.sfield {
                            label.f for="count" { "Number of workers" }
                            input #count type="number" name="count" min="0" max=(MAX_WORKERS) value=(settings.workers) required;
                        }
                        noscript { button { "Save" } }
                    }
                    form.srow method="post" action="/settings/max-turns" data-autosave {
                        div.sfield {
                            label.f for="max_turns" { "Turns per item before hold" }
                            input #max_turns type="number" name="max_turns" min="1" max=(MAX_TURNS) value=(settings.max_turns) required;
                            p.hint {
                                "Every agent run on an item is a turn, failed ones included; failures retry until "
                                "the limit, then the item goes on hold for you to review and return."
                            }
                        }
                        noscript { button { "Save" } }
                    }
                    form.srow method="post" action="/settings/max-held" data-autosave {
                        div.sfield {
                            label.f for="max_held" { "Most items on hold" }
                            input #max_held type="number" name="max_held" min="1" max=(MAX_HELD) value=(settings.max_held) required;
                            p.hint {
                                "Once this many items are on hold, workers stop taking new items from open "
                                "until you return or close some. Reworks of items in review carry on."
                            }
                        }
                        noscript { button { "Save" } }
                    }
                    form.srow method="post" action="/settings/reassess-after" data-autosave {
                        div.sfield {
                            label.f for="reassess_after" { "Reassess feedback after turns" }
                            input #reassess_after type="number" name="reassess_after" min="0" max=(MAX_TURNS) value=(settings.reassess_after_turns) required;
                            p.hint {
                                "Once an item has used this many turns, each further rework first reads all the "
                                "feedback on its pull request, finds the recurring themes and their root cause, "
                                "and takes the action it judges best, instead of patching only the latest round. "
                                "0 turns this off."
                            }
                        }
                        noscript { button { "Save" } }
                    }
                    form.srow method="post" action="/settings/max-unreviewed-reworks" data-autosave {
                        div.sfield {
                            label.f for="max_unreviewed_reworks" { "Hold after reworks no reviewer asked for" }
                            input #max_unreviewed_reworks type="number" name="max_unreviewed_reworks" min="0" max=(MAX_TURNS) value=(settings.max_unreviewed_reworks) required;
                            p.hint {
                                "When an item has been reworked this many times in a row for merge conflicts, "
                                "bot comments or failing checks alone, with no reviewer asking for changes, "
                                "it goes on hold for you to look at. A review asking for changes starts the "
                                "count again. 0 never holds."
                            }
                        }
                        noscript { button { "Save" } }
                    }
                    form.srow method="post" action="/settings/suggestion-retention" data-autosave {
                        div.sfield {
                            label.f for="days" { "Days to keep rejected suggestions" }
                            input #days type="number" name="days" min="1" max=(MAX_RETENTION_DAYS) value=(settings.suggestion_retention_days) required;
                            p.hint {
                                "A rejected suggestion for the agent instructions can be restored from the "
                                "dashboard until this many days have passed."
                            }
                        }
                        noscript { button { "Save" } }
                    }
                    form.srow method="post" action="/settings/claim-order" data-autosave {
                        div.sfield {
                            label.f for="order" { "Take new items" }
                            select #order name="order" {
                                @for order in ClaimOrder::ALL {
                                    option value=(claim_order_value(order)) selected[order == settings.claim_order] { (order.label()) }
                                }
                            }
                            p.hint {
                                "Alphanumeric goes by project, then file name. The others go by when the item "
                                "file was last changed. Reworks of items in review always come first."
                            }
                        }
                        noscript { button { "Save" } }
                    }
                    form.srow method="post" action="/settings/review-comments" data-autosave {
                        label.switch {
                            input type="checkbox" name="follow_all_comments" checked[settings.follow_all_comments];
                            div {
                                b { "Follow review comments even if changes are not requested" }
                                span {
                                    "Only a maintainer can request changes. With this on, inline comments on a pull "
                                    "request's latest commit from anyone queue a rework too."
                                }
                            }
                        }
                        noscript { button { "Save" } }
                    }
                    form.srow method="post" action="/settings/auto-update" data-autosave {
                        label.switch {
                            input type="checkbox" name="auto_update" checked[settings.auto_update];
                            div {
                                b { "Auto-update" }
                                span {
                                    "When main moves on, build it, let running work finish, then restart into the "
                                    "new build. Progress and errors are in the app's log. Needs the app to run "
                                    "from a git checkout of itself."
                                }
                            }
                        }
                        noscript { button { "Save" } }
                    }
                    form.srow method="post" action="/settings/ci-logs" data-autosave {
                        label.switch {
                            input type="checkbox" name="follow_ci_logs" checked[settings.follow_ci_logs];
                            div {
                                b { "Give the agent the logs of failing CI runs" }
                                span {
                                    "A failing check already queues a rework. With this on, the tail of each failed "
                                    "run's log goes with it, so the agent can fix what CI actually reported."
                                }
                            }
                        }
                        noscript { button { "Save" } }
                    }
                }

                section.ssec #s-providers {
                    h2 { "AI providers" }
                    p.lead { "Choose which provider the workers use, and how each one signs in." }
                    form.srow method="post" action="/settings/active" data-autosave {
                        div.sfield {
                            label.f for="active" { "Workers use" }
                            select #active name="provider" {
                                @for p in Provider::ALL.into_iter().filter(|p| settings.is_enabled(*p)) {
                                    option value=(provider_value(p)) selected[p == settings.active] { (p.label()) }
                                }
                            }
                        }
                        noscript { button { "Use" } }
                    }
                    div.pcards {
                        @for p in &settings.providers {
                            div.pcard.active[p.provider == settings.active] {
                                div.phead {
                                    (provider_mark(p.provider))
                                    h3 { (p.provider.label()) }
                                    @if p.provider == settings.active { span.pill.ok { "Active" } }
                                    @if !p.enabled { span.pill.idle { "Disabled" } }
                                    form.inline method="post" action="/settings/provider/enabled" {
                                        input type="hidden" name="provider" value=(provider_value(p.provider));
                                        input type="hidden" name="enabled" value=(!p.enabled);
                                        button { @if p.enabled { "Disable" } @else { "Enable" } }
                                    }
                                }
                                @if p.provider.supports_plan() {
                                    (login_block(app, p.provider, status(p.provider.cli())))
                                } @else {
                                    p.hint { "API key only; this provider has no plan login." }
                                }
                                form method="post" action="/settings/provider" data-autosave {
                                    input type="hidden" name="provider" value=(provider_value(p.provider));
                                    @if p.provider.supports_plan() {
                                        label.switch {
                                            input type="checkbox" name="use_api_key" checked[p.use_api_key];
                                            div { b { "Use an API key instead of the plan login" } }
                                        }
                                    }
                                    div.fields {
                                        div {
                                            label.f { "API key" }
                                            input type="password" name="api_key" autocomplete="off"
                                                placeholder=(if p.api_key.is_empty() { "not set" } else { "saved — leave blank to keep" });
                                        }
                                        // `vibe` takes its model from its own config; Freebuff picks its own.
                                        @if !matches!(p.provider.cli(), Cli::Vibe | Cli::Freebuff) {
                                            div {
                                                label.f { "Model" }
                                                input type="text" name="model" value=(p.model) placeholder="CLI default";
                                            }
                                        }
                                        @let levels = p.provider.cli().effort_levels();
                                        @if !levels.is_empty() {
                                            div {
                                                label.f { "Effort" }
                                                select name="effort" {
                                                    option value="" selected[p.effort.is_empty()] { "CLI default" }
                                                    @for level in levels {
                                                        option value=(level) selected[p.effort == *level] { (level) }
                                                    }
                                                }
                                            }
                                        }
                                        @if !matches!(p.provider.cli(), Cli::Vibe | Cli::Freebuff) {
                                            div style="grid-column:1/-1" {
                                                label.f { "Other models" }
                                                textarea name="alternatives" rows="3"
                                                    placeholder="model | effort | when to use it" {
                                                    (crate::settings::alternatives_text(&p.alternatives))
                                                }
                                                p.hint {
                                                    "One per line; effort and description are optional. With any listed, an agent reads each item (and each rework) and picks from these and the model above."
                                                }
                                            }
                                        }
                                        @if matches!(p.provider, Provider::Deepseek | Provider::OpenRouter | Provider::OpenAiCompatible | Provider::Cloudflare) {
                                            div {
                                                label.f { "Base URL" }
                                                input type="text" name="base_url" value=(p.base_url)
                                                    placeholder=(if p.provider == Provider::Deepseek { "https://api.deepseek.com/anthropic" } else if p.provider == Provider::OpenRouter { "https://openrouter.ai/api" } else if p.provider == Provider::Cloudflare { "https://api.cloudflare.com/client/v4/accounts/<account id>/ai/v1" } else { "http://localhost:8000/v1 (Responses API)" });
                                            }
                                        }
                                        @if p.provider == Provider::Cloudflare {
                                            div {
                                                label.f { "Analytics token" }
                                                input type="password" name="analytics_token" autocomplete="off"
                                                    placeholder=(if p.analytics_token.is_empty() { "not set — usage is not shown" } else { "saved — leave blank to keep" });
                                                p.hint {
                                                    "An API token with Account Analytics: Read. It lets the dashboard show today's Workers AI neurons against the 10,000 free per day."
                                                }
                                            }
                                        }
                                    }
                                    p.bar style="margin-top:12px" {
                                        noscript { button { "Save" } }
                                        @if !p.api_key.is_empty() {
                                            label.check { input type="checkbox" name="clear_key"; "Remove saved key" }
                                        }
                                        @if !p.analytics_token.is_empty() {
                                            label.check { input type="checkbox" name="clear_analytics_token"; "Remove analytics token" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                section.ssec #s-limits {
                    h2 { "Usage limits" }
                    p.lead {
                        "At a warning level the dashboard flags a provider. At the stop level no new run starts on it; "
                        "running agents finish their item."
                    }
                    form method="post" action="/settings/limits" data-autosave {
                        h3 { "Current window" }
                        (limit_bar("warn", "stop", &settings.limits.warn, settings.limits.stop))
                        div.fields {
                            div {
                                label.f for="warn" { "Warn at (%, comma-separated)" }
                                input #warn type="text" name="warn" value=(levels_text(&settings.limits.warn));
                            }
                            div {
                                label.f for="stop" { "Stop at (%)" }
                                input #stop type="number" name="stop" min="1" max="100" value=(settings.limits.stop) required;
                            }
                        }
                        h3 { "Week" }
                        (limit_bar("week_warn", "week_stop", &settings.limits.week_warn, settings.limits.week_stop))
                        div.fields {
                            div {
                                label.f for="week_warn" { "Warn at (%, comma-separated)" }
                                input #week_warn type="text" name="week_warn" value=(levels_text(&settings.limits.week_warn));
                            }
                            div {
                                label.f for="week_stop" { "Stop at (%)" }
                                input #week_stop type="number" name="week_stop" min="1" max="100" value=(settings.limits.week_stop) required;
                            }
                        }
                        label.switch style="margin-top:8px" {
                            input type="checkbox" name="failover" checked[settings.limits.failover];
                            div {
                                b { "Fail over at the stop level" }
                                span { "Move on to the next provider below (priority failover; the other balancing schemes always share work across all of them)." }
                            }
                        }
                        h3 { "Fallback providers, in order" }
                        ul #fallbacks {
                            @for chosen in settings.fallbacks.iter().copied() {
                                (fallback_row(Some(chosen)))
                            }
                        }
                        template #fallback-template { (fallback_row(None)) }
                        p { button type="button" #add-fallback { "Add provider" } }
                        p.bar {
                            noscript { button.primary { "Save" } }
                            span.hint {
                                "Levels apply to each window a provider reports, the current one and the week. "
                                "Each fallback uses the model and effort on its card above, and is skipped unless it is set up. Drag a row by its handle to reorder. "
                                "Plan logins report their usage; a provider on an API key doesn't (except OpenRouter on a free model, which reports its daily free-request allowance, and Cloudflare with an analytics token, which reports its daily free neurons), so it is never stopped."
                            }
                        }
                        script src="/static/limits.js" {}
                        script src="/static/fallbacks.js" {}
                    }
                    details.ssub {
                        summary { "Per-provider usage limits" }
                        form method="post" action="/settings/provider-limits" data-autosave {
                            p.hint {
                                "Overrides the plan usage limits above for one provider, whether or not it is active. Leave a field blank to follow the global level."
                            }
                            div.scroll {
                                table {
                                    tr { th { "Provider" } th { "Window: warn at" } th { "Window: stop at" } th { "Week: warn at" } th { "Week: stop at" } }
                                    @for p in Provider::ALL {
                                        @let own = settings.limits.providers.get(&p).cloned().unwrap_or_default();
                                        @let levels = |l: &Option<Vec<u8>>| levels_text(l.as_deref().unwrap_or_default());
                                        @let name = |level: &str| format!("{}_{level}", provider_value(p));
                                        tr {
                                            td { span.inline-mark { (provider_mark(p)) (p.label()) } }
                                            td { input type="text" name=(name("warn")) value=(levels(&own.warn)) placeholder=(levels_text(&settings.limits.warn)); }
                                            td { input type="number" name=(name("stop")) min="1" max="100" value=[own.stop] placeholder=(settings.limits.stop); }
                                            td { input type="text" name=(name("week_warn")) value=(levels(&own.week_warn)) placeholder=(levels_text(&settings.limits.week_warn)); }
                                            td { input type="number" name=(name("week_stop")) min="1" max="100" value=[own.week_stop] placeholder=(settings.limits.week_stop); }
                                        }
                                    }
                                }
                            }
                            p.bar { noscript { button.primary { "Save" } } }
                        }
                    }
                }

                section.ssec #s-balance {
                    h2 { "Load balancing" }
                    p.lead {
                        "Spreads items across " (settings.active.label()) " and the fallbacks above, among those under their stop level."
                    }
                    form method="post" action="/settings/balancing" data-autosave {
                        div.fields {
                            div {
                                label.f for="scheme" { "Scheme" }
                                select #scheme name="scheme" {
                                    @for scheme in Scheme::ALL {
                                        option value=(scheme_value(scheme)) selected[scheme == settings.balancing.scheme] { (scheme.label()) }
                                    }
                                }
                            }
                            @for p in std::iter::once(settings.active).chain(settings.fallbacks.iter().copied().filter(|p| *p != settings.active && settings.is_enabled(*p))) {
                                div {
                                    @let name = format!("weight_{}", provider_value(p));
                                    label.f for=(name) { (p.label()) " weight" }
                                    input id=(name) type="number" name=(name) min="1" max=(MAX_WEIGHT) value=(settings.balancing.weight(p)) required;
                                }
                            }
                        }
                        label.switch style="margin-top:8px" {
                            input type="checkbox" name="rework_any_provider" checked[settings.balancing.rework_any_provider];
                            div {
                                b { "Reworks may run on any provider" }
                                span { "Off: a rework waits for the provider that opened its pull request." }
                            }
                        }
                        p.bar { noscript { button.primary { "Save" } } }
                        ul.hint {
                            li { strong { "Priority failover" } ": the active provider, then each fallback in order once the ones before it reach the stop level." }
                            li { strong { "Round robin" } ": each provider in turn." }
                            li { strong { "Weighted" } ": in proportion to the weights, spread evenly; weights only matter here." }
                            li { strong { "Pace-based" } ": the provider furthest below its pace, i.e. least used for how much of its plan window has passed. A provider that reports no usage, such as one on an API key, counts as exactly on pace." }
                        }
                    }
                }

                section.ssec #s-projects {
                    h2 { "Projects" }
                    p.lead {
                        "Work items for a project go in " code { "work/open/<name>/" } ". "
                        "Relative paths are relative to " code { (app.root().display()) } "."
                    }
                    div.projects {
                        @for project in &settings.projects {
                            article.proj style={ "--hue: hsl(" (project_hue(&project.name)) " 65% 55%)" } {
                                h3 {
                                    i {}
                                    (project.name)
                                    @if !project.active { span.pill.idle { "Inactive" } }
                                    form.inline method="post" action="/settings/projects/active" style="margin-left:auto" {
                                        input type="hidden" name="name" value=(project.name);
                                        input type="hidden" name="on" value=(!project.active);
                                        input type="hidden" name="back" value="projects";
                                        @if project.active {
                                            button title="Workers leave this project's items where they are" { "Make inactive" }
                                        } @else {
                                            button { "Make active" }
                                        }
                                    }
                                    form.inline method="post" action="/settings/projects/delete" {
                                        input type="hidden" name="name" value=(project.name);
                                        button { "Remove" }
                                    }
                                }
                                dl {
                                    dt { "Spec directory" } dd { code { (project.spec_dir.display()) } }
                                    dt { "Repository" } dd { code { (project.repo.display()) } }
                                    dt { "Branch from" } dd { code { (project.base_ref) } }
                                    dt { "Worktree setup" }
                                    dd {
                                        @if let Some(setup) = &project.setup { code { (setup) } }
                                        @else { span.muted { "none" } }
                                    }
                                    dt { "Build jobs" } dd { (project.build_jobs) }
                                    dt { "Duplication protection" }
                                    dd {
                                        @if project.duplicate_protection { "on" }
                                        @else { span.muted { "off" } }
                                    }
                                    dt { "Environment" }
                                    dd {
                                        @if project.env.is_empty() { span.muted { "none" } }
                                        @else {
                                            @for (key, value) in &project.env { code { (key) "=" (value) } " " }
                                        }
                                    }
                                    dt { "Pull requests" }
                                    dd {
                                        @if let Some(pr) = &project.pr {
                                            "push to " code { (pr.push_remote) } ", open against "
                                            code { (pr.repo) " " (pr.base) }
                                            @if pr.draft { " (draft)" }
                                        } @else { span.muted { "off" } }
                                    }
                                    dt { "Issues" }
                                    dd {
                                        @if let Some(issues) = &project.issues {
                                            code { (issues.url) } ", " (issues.limit) " at a time, "
                                            (issues.order.label())
                                        } @else { span.muted { "off" } }
                                    }
                                }
                                details.pedit {
                                    summary { span.on-closed { "Edit" } span.on-open { "Cancel" } }
                                    form method="post" action="/settings/projects" {
                                        input type="hidden" name="edit" value="1";
                                        (project_fields(Some(project)))
                                        p.bar {
                                            button.primary { "Save changes" }
                                            span.hint { "Leave the access token blank to keep the saved one." }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    details.ssub open[settings.projects.is_empty()] {
                        summary { "Add a project" }
                        form method="post" action="/settings/projects" {
                            (project_fields(None))
                            p.hint {
                                "Each item gets a fresh git worktree on its own " code { "ai/<item>" } " branch, beside the repo in "
                                code { "<repo>-worktrees/" } ". This command runs there with " code { "sh -c" } " before the agent "
                                "starts, to supply gitignored or generated files the build needs; "
                                code { "$AIWC_REPO" } " is your checkout and " code { "$AIWC_WORKTREE" } " the new worktree. "
                                "Each worker keeps its own " code { "CARGO_TARGET_DIR" } " build cache there too, and builds with "
                                code { "CARGO_BUILD_JOBS" } " set to the build jobs. "
                                "With a push remote set, finished work is pushed there and a pull request opened with "
                                code { "gh" } " (your GitHub login), titled and described by the agent following the repo's PR template. "
                                "To change a project, use its Edit button."
                            }
                            p { button.primary { "Add project" } }
                        }
                    }
                }
            }
        }
    };
    layout("Settings", "settings", false, notice, body)
}

fn login_block(app: &AppState, provider: Provider, status: AuthStatus) -> Markup {
    let cli = provider.cli();
    let session = app.logins().session(cli);
    html! {
        div {
            "Plan login (" code { (cli.program()) } "): "
            @match status {
                AuthStatus::LoggedIn => span.ok { "signed in" },
                AuthStatus::LoggedOut => span.bad { "not signed in" },
                AuthStatus::Unknown => span.muted { "unknown" },
            }
            " "
            @if agent_backend::login_invocation(cli).is_some() {
                form.inline method="post" action="/login" {
                    input type="hidden" name="provider" value=(provider_value(provider));
                    button { "Log in" }
                }
            } @else {
                div.muted { "Sign in by running " code { (cli.program()) } " once in a terminal." }
            }
        }
        @if let Some(session) = session {
            pre { (session.output) }
            @if session.running {
                form.bar method="post" action="/login/input" {
                    input type="hidden" name="provider" value=(provider_value(provider));
                    input type="text" name="line" placeholder="Paste a code if asked" style="width:auto;flex:1";
                    button { "Send" }
                    a href="/settings" { "Refresh" }
                }
            }
        }
    }
}

/// The form value of a scheme, matching its serde name.
fn claim_order_value(order: ClaimOrder) -> &'static str {
    match order {
        ClaimOrder::Alphanumeric => "alphanumeric",
        ClaimOrder::Fifo => "fifo",
        ClaimOrder::Lifo => "lifo",
    }
}

fn scheme_value(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Priority => "priority",
        Scheme::RoundRobin => "round_robin",
        Scheme::Weighted => "weighted",
        Scheme::Pace => "pace",
    }
}
