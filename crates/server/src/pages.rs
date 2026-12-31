//! HTML pages: the shell every page shares, and the helpers they draw with.
//! Each page lives in its own module below.

use std::time::{SystemTime, UNIX_EPOCH};

use agent_backend::Provider;
use maud::{DOCTYPE, Markup, PreEscaped, html};
use work_queue::WorkItem;

use crate::{Level, Notice};

mod commands;
mod dashboard;
mod map;
mod settings;
mod suggestions;
mod usage;
mod work;

pub(crate) use commands::commands;
pub(crate) use dashboard::dashboard;
pub(crate) use map::map;
pub(crate) use settings::settings;
pub(crate) use suggestions::{notes, suggestions};
pub(crate) use usage::usage;
pub(crate) use work::{history, work};

/// Longest event text shown before it is cut.
const EVENT_CHARS: usize = 240;

/// Runs before the page is drawn, so the saved theme and sidebar width
/// apply without a flash.
const HEAD_SCRIPT: &str = "(function(){var d=document.documentElement;d.classList.add('js');\
try{var t=localStorage.getItem('theme');if(t)d.dataset.theme=t;\
if(localStorage.getItem('nav')==='collapsed')d.classList.add('nav-collapsed');}catch(e){}})();";

/// The sidebar's links: path, page key, label and icon.
const NAV: [(&str, &str, &str, &str); 8] = [
    ("/", "dashboard", "Dashboard", "grid"),
    ("/work", "work", "Work", "import"),
    ("/map", "map", "Map", "map"),
    ("/usage", "usage", "Usage", "gauge"),
    ("/history", "history", "History", "history"),
    ("/commands", "commands", "Commands", "terminal"),
    ("/suggestions", "suggestions", "Suggestions", "bulb"),
    ("/settings", "settings", "Settings", "sliders"),
];

/// The page shell: a sidebar that collapses to an icon rail, a top bar with
/// where the user is, and the page's content. With `refresh`, the page's
/// `data-live` sections keep themselves current.
fn layout(title: &str, here: &str, refresh: bool, notice: Option<Notice>, body: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                @if refresh {
                    // Without scripts, the whole page reloads instead.
                    noscript { meta http-equiv="refresh" content="2"; }
                }
                title { (title) " · AI Worker Control" }
                script { (PreEscaped(HEAD_SCRIPT)) }
                link rel="stylesheet" href="/static/app.css";
            }
            body data-refresh[refresh] {
                div.app {
                    aside.side {
                        div.brand {
                            span.logo { (icon("logo")) }
                            span.label { "AI Worker Control" }
                        }
                        nav aria-label="Main" {
                            @for (href, key, label, ico) in NAV {
                                a.nav.here[here == key] href=(href)
                                    aria-current=[(here == key).then_some("page")] title=(label) {
                                    (icon(ico)) span.label { (label) }
                                }
                            }
                        }
                        div.foot {
                            button.js-only type="button" data-action="theme" title="Switch between light and dark" {
                                span.theme-dark { (icon("moon")) } span.theme-light { (icon("sun")) }
                                span.label { "Theme" }
                            }
                        }
                    }
                    div {
                        header.top {
                            button.ghost.nav-toggle.js-only type="button" data-action="nav"
                                title="Collapse or expand the sidebar" aria-label="Collapse or expand the sidebar" { (icon("panel")) }
                            div.crumbs {
                                span { "AI Worker Control" } span.sep { "/" } b { (title) }
                            }
                            @if here == "dashboard" && title == "Dashboard" {
                                label.search.js-only {
                                    (icon("search"))
                                    input #q type="search" placeholder="Filter items by name, project or status" aria-label="Filter items";
                                }
                            }
                        }
                        main.content { (body) }
                    }
                }
                // Pops up at the bottom right and closes itself; the script
                // adds to it the notices of forms it sends in place.
                div #toasts.toasts aria-live="polite" {
                    @if let Some(notice) = notice { (toast(&notice)) }
                }
                script src="/static/app.js" {}
            }
        }
    }
}

/// A notice as a pop-up, colored by how serious it is.
fn toast(notice: &Notice) -> Markup {
    let (class, ico) = match notice.level {
        Level::Info => ("info", "info"),
        Level::Warning => ("warning", "alert"),
        Level::Error => ("error", "alert"),
    };
    html! {
        div class={ "toast " (class) } role=(if notice.level == Level::Error { "alert" } else { "status" }) {
            (icon(ico))
            div { (notice.text) }
            button.ghost.js-only type="button" data-action="dismiss" title="Dismiss" aria-label="Dismiss" { (icon("x")) }
        }
    }
}

/// A line icon, drawn in the current text color.
fn icon(name: &str) -> Markup {
    let paths = match name {
        "logo" => {
            r#"<circle cx="12" cy="12" r="3.2"/><path d="M12 3v3.4M12 17.6V21M3 12h3.4M17.6 12H21"/>"#
        }
        "grid" => {
            r#"<rect x="3.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.5"/>"#
        }
        "import" | "download" => {
            r#"<path d="M12 3.5v10.5"/><path d="m7.5 9.5 4.5 4.5 4.5-4.5"/><path d="M4 14.5V19a1.5 1.5 0 0 0 1.5 1.5h13A1.5 1.5 0 0 0 20 19v-4.5"/>"#
        }
        "history" => {
            r#"<path d="M3.5 12a8.5 8.5 0 1 0 2.6-6.1"/><path d="M3.5 4v4.5H8"/><path d="M12 7.5V12l3 2"/>"#
        }
        "map" => {
            r#"<rect x="8.5" y="3.5" width="7" height="5" rx="1.2"/><rect x="3" y="15.5" width="7" height="5" rx="1.2"/><rect x="14" y="15.5" width="7" height="5" rx="1.2"/><path d="M12 8.5V12M6.5 15.5V12h11v3.5"/>"#
        }
        "bulb" => {
            r#"<path d="M9 18h6"/><path d="M10 21h4"/><path d="M12 3a6 6 0 0 0-3.6 10.8c.7.6 1.1 1.3 1.1 2.2h5c0-.9.4-1.6 1.1-2.2A6 6 0 0 0 12 3z"/>"#
        }
        "gauge" => {
            r#"<path d="M3.5 17a8.5 8.5 0 1 1 17 0"/><path d="m12.9 12.6 3.6-4.1"/><circle cx="12" cy="13.5" r="1.4"/>"#
        }
        "sliders" => {
            r#"<path d="M4 6h9M17 6h3M4 12h3M11 12h9M4 18h11M19 18h1"/><circle cx="15" cy="6" r="2"/><circle cx="9" cy="12" r="2"/><circle cx="17" cy="18" r="2"/>"#
        }
        "panel" => {
            r#"<rect x="3.5" y="4.5" width="17" height="15" rx="2"/><path d="M9 4.5v15"/><path d="m15.5 10-2 2 2 2"/>"#
        }
        "sun" => {
            r#"<circle cx="12" cy="12" r="4"/><path d="M12 2.5v2M12 19.5v2M4.6 4.6 6 6M18 18l1.4 1.4M2.5 12h2M19.5 12h2M4.6 19.4 6 18M18 6l1.4-1.4"/>"#
        }
        "moon" => r#"<path d="M20 14.5A8 8 0 0 1 9.5 4 8 8 0 1 0 20 14.5z"/>"#,
        "alert" => {
            r#"<path d="M10.3 4.2 2.8 17.5a2 2 0 0 0 1.7 3h15a2 2 0 0 0 1.7-3L13.7 4.2a2 2 0 0 0-3.4 0z"/><path d="M12 9.5v4M12 17h.01"/>"#
        }
        "check" => r#"<path d="m5 12.5 4.5 4.5L19 7.5"/>"#,
        "external" => {
            r#"<path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/>"#
        }
        "clock" => r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/>"#,
        "zap" => r#"<path d="M13 2.5 4.5 13.5H12l-1 8 8.5-11H12z"/>"#,
        "play" => r#"<path d="M7.5 5v14l11-7z"/>"#,
        "pause" => r#"<path d="M9 5.5v13M15 5.5v13"/>"#,
        "stop" => r#"<rect x="6" y="6" width="12" height="12" rx="2"/>"#,
        "eye" => {
            r#"<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="2.8"/>"#
        }
        "pr" => {
            r#"<circle cx="6" cy="6" r="2.2"/><circle cx="6" cy="18" r="2.2"/><circle cx="18" cy="18" r="2.2"/><path d="M6 8.2v7.6M18 15.8V9a3 3 0 0 0-3-3h-4"/><path d="m13 3.5-2.5 2.5L13 8.5"/>"#
        }
        "file" => {
            r#"<path d="M14 3.5H7A1.5 1.5 0 0 0 5.5 5v14A1.5 1.5 0 0 0 7 20.5h10a1.5 1.5 0 0 0 1.5-1.5V8z"/><path d="M14 3.5V8h4.5M9 13h6M9 16.5h4"/>"#
        }
        "x" => r#"<path d="M6 6l12 12M18 6 6 18"/>"#,
        "search" => r#"<circle cx="11" cy="11" r="6.5"/><path d="m20 20-4.2-4.2"/>"#,
        "chev" => r#"<path d="m6 9 6 6 6-6"/>"#,
        "terminal" => r#"<path d="m5 7.5 4.5 4.5L5 16.5M12 17h7"/>"#,
        "edit" => r#"<path d="M4 20h4L19 9a2.8 2.8 0 0 0-4-4L4 16z"/>"#,
        "text" => r#"<path d="M5 6h14M5 11h14M5 16h9"/>"#,
        "retry" => r#"<path d="M20 11.5a8 8 0 1 0-2.3 5.6"/><path d="M20 5v6.5h-6.5"/>"#,
        "hold" => r#"<circle cx="12" cy="12" r="8.5"/><path d="M10 9v6M14 9v6"/>"#,
        "info" => r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 11v5M12 8h.01"/>"#,
        "filter" => r#"<path d="M4 5h16l-6.5 7.5V19l-3-1.5v-5z"/>"#,
        _ => r#"<circle cx="12" cy="12" r="2.5"/>"#,
    };
    html! { svg.ico viewBox="0 0 24 24" aria-hidden="true" { (PreEscaped(paths)) } }
}

/// The result of an item's latest run.
pub(crate) fn result(item: &WorkItem, body: &str) -> Markup {
    let body = html! {
        div.pagehead {
            div { h1 { (item) } div.sub { "The agent's report of its latest run" } }
            div.acts { a.btn href={ "/?item=" (url_encode(&item.to_string())) } { "Open in dashboard" } }
        }
        pre.panel { (body) }
    };
    layout("Result", "dashboard", false, None, body)
}

/// A provider's logo on its brand color, or its initial when it has none.
fn provider_mark(provider: Provider) -> Markup {
    // The file, and whether it is a full-color picture rather than a mark
    // that is drawn in white on the brand color.
    let (color, logo) = match provider {
        Provider::Anthropic => ("#d97757", Some(("claude.svg", false))),
        Provider::OpenAi => ("#0d0d0d", Some(("openai.svg", false))),
        Provider::Gemini => ("#3b6df0", Some(("googlegemini.svg", false))),
        Provider::Cloudflare => ("#f38020", Some(("cloudflare.svg", false))),
        Provider::OpenRouter => ("#000000", Some(("openrouter.png", true))),
        Provider::Freebuff => ("#000000", Some(("freebuff.png", true))),
        Provider::Kilo => ("#ffdd00", Some(("kilo.png", true))),
        Provider::Deepseek => ("#ffffff", Some(("deepseek.png", true))),
        Provider::Mistral => ("#ffffff", Some(("mistral.svg", true))),
        _ => ("#5d6580", None),
    };
    let initial = provider.label().chars().next().unwrap_or('?');
    html! {
        span.pmark.light[color == "#ffffff"] style={ "--pbg: " (color) } aria-hidden="true" {
            @match logo {
                Some((file, true)) => img src={ "/static/" (file) } alt="";
                Some((file, false)) => i style={ "--logo: url(/static/" (file) ")" } {}
                None => (initial)
            }
        }
    }
}

/// `YYYY-MM-DD HH:MM`, in UTC, for Unix seconds.
pub(crate) fn utc(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    // Days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        secs / 3_600 % 24,
        secs / 60 % 60
    )
}

fn clip(text: &str) -> String {
    clip_to(text, EVENT_CHARS)
}

/// `text`, trimmed and cut to `chars` characters.
fn clip_to(text: &str, chars: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(chars) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

/// A project's accent color, the same each time it is drawn.
fn project_hue(name: &str) -> u32 {
    name.bytes()
        .fold(7_u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)))
        % 360
}

/// `name` as a fragment of an HTML id or class.
fn slug(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// The current time in Unix seconds.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A rough length of time: `3d 4h`, `2h 14m` or `9m`.
fn duration(secs: u64) -> String {
    let (days, hours, mins) = (secs / 86_400, secs / 3_600 % 24, secs / 60 % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

/// How long ago something `secs` old happened: `just now`, `5m ago`,
/// `3h ago` or `2d ago`.
fn ago(secs: u64) -> String {
    match secs {
        0..60 => "just now".to_string(),
        60..3_600 => format!("{}m ago", secs / 60),
        3_600..86_400 => format!("{}h ago", secs / 3_600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

fn elapsed(started: SystemTime) -> String {
    clock(started.elapsed().map(|d| d.as_secs()).unwrap_or(0))
}

/// `m:ss`, or `h:mm:ss` from an hour on.
fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3_600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The form value of a provider, matching its serde name.
pub(crate) fn provider_value(provider: Provider) -> &'static str {
    match provider {
        Provider::Anthropic => "anthropic",
        Provider::Gemini => "gemini",
        Provider::OpenAi => "open_ai",
        Provider::Deepseek => "deepseek",
        Provider::OpenRouter => "open_router",
        Provider::OpenAiCompatible => "open_ai_compatible",
        Provider::Mistral => "mistral",
        Provider::Cloudflare => "cloudflare",
        Provider::Freebuff => "freebuff",
        Provider::Kilo => "kilo",
    }
}

pub(crate) fn url_encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    #[test]
    fn clock_shows_hours_once_past_one() {
        assert_eq!(clock(5), "0:05");
        assert_eq!(clock(59 * 60 + 9), "59:09");
        assert_eq!(clock(3_600 + 62), "1:01:02");
    }

    #[test]
    fn ago_rounds_down_to_the_largest_unit() {
        assert_eq!(ago(30), "just now");
        assert_eq!(ago(5 * 60 + 59), "5m ago");
        assert_eq!(ago(3 * 3_600), "3h ago");
        assert_eq!(ago(2 * 86_400 + 5), "2d ago");
    }

    #[test]
    fn utc_formats_unix_seconds() {
        assert_eq!(utc(0), "1970-01-01 00:00");
        assert_eq!(utc(951_782_400 + 3_600 * 13 + 60 * 5), "2000-02-29 13:05");
        assert_eq!(utc(1_700_000_000), "2023-11-14 22:13");
    }

    #[test]
    fn clip_cuts_long_text_on_a_char_boundary() {
        let long = "é".repeat(EVENT_CHARS + 5);
        let clipped = clip(&long);
        assert_eq!(clipped.chars().count(), EVENT_CHARS + 1);
        assert!(clipped.ends_with('…'));
        assert_eq!(clip(" short "), "short");
    }

    #[test]
    fn provider_values_match_serde_names() {
        for p in Provider::ALL {
            let json = format!("\"{}\"", provider_value(p));
            assert_eq!(serde_json_like(&json), p);
        }
    }

    fn serde_json_like(json: &str) -> Provider {
        #[derive(serde::Deserialize)]
        struct W {
            p: Provider,
        }
        let w: W = toml::from_str(&format!("p = {json}")).unwrap();
        w.p
    }

    #[test]
    fn slug_makes_ids_from_project_names() {
        assert_eq!(slug("Docs Site_2"), "docs-site-2");
        assert_eq!(slug("phase"), "phase");
    }

    #[test]
    fn project_hue_is_stable_and_in_range() {
        assert_eq!(project_hue("phase"), project_hue("phase"));
        assert!(project_hue("anything at all") < 360);
    }

    #[test]
    fn url_encode_escapes_separators() {
        assert_eq!(url_encode("phase/a b.txt"), "phase%2Fa%20b.txt");
    }
}
