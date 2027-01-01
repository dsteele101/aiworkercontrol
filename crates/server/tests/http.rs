//! The app over HTTP, through the router.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

use std::fs;

use agent_backend::Provider;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use server::{AppState, SETTINGS_FILE, Settings};
use tower::ServiceExt;
use worker_pool::Scheme;

const PORT: u16 = 8787;
const HOST: &str = "127.0.0.1:8787";

struct App {
    dir: tempfile::TempDir,
    state: AppState,
}

/// An app over an empty work queue. Agent CLIs are looked up in an empty
/// directory, so login status checks never reach a real CLI.
/// A real git repository `repo` under `root`, with a commit on `main` and
/// a branch `develop`.
fn init_repo(root: &std::path::Path) {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
        &["branch", "develop"],
    ] {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("work/open")).unwrap();
    fs::create_dir_all(dir.path().join("no-clis")).unwrap();
    let settings = Settings {
        cli_dir: Some(dir.path().join("no-clis")),
        ..Settings::default()
    };
    settings.save(dir.path()).unwrap();
    let state = AppState::new(dir.path(), PORT).unwrap();
    App { dir, state }
}

impl App {
    async fn send(&self, req: Request<Body>) -> (StatusCode, String) {
        let res = server::router(self.state.clone())
            .oneshot(req)
            .await
            .unwrap();
        let status = res.status();
        let body = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    async fn get(&self, path: &str) -> (StatusCode, String) {
        self.send(
            Request::get(path)
                .header(header::HOST, HOST)
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    async fn get_raw(&self, path: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
        let req = Request::get(path)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap();
        let res = server::router(self.state.clone())
            .oneshot(req)
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, headers, body.to_vec())
    }

    async fn post(&self, path: &str, form: &str) -> StatusCode {
        let req = Request::post(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("http://{HOST}"))
            .header("sec-fetch-site", "same-origin")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form.to_string()))
            .unwrap();
        self.send(req).await.0
    }

    fn saved(&self) -> Settings {
        Settings::load(self.dir.path()).unwrap()
    }
}

#[tokio::test]
async fn dashboard_renders() {
    let app = app();
    let (status, body) = app.get("/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Workers"));
    assert!(body.contains(r#"action="/start""#), "{body}");
    assert!(
        body.contains(r#"<noscript><meta http-equiv="refresh" content="2"></noscript>"#),
        "{body}"
    );
    for id in ["status", "usage", "queue"] {
        assert!(
            body.contains(&format!(r#"<div id="{id}" data-live>"#)),
            "{id}"
        );
    }
    assert!(body.contains(r#"<body data-refresh>"#), "{body}");
    assert!(body.contains(r#"src="/static/app.js""#), "{body}");
    assert!(body.contains(r#"href="/work""#), "{body}");
    assert!(
        !body.contains(r#"action="/import""#),
        "importing lives on the work page"
    );

    // The settings page has nothing live.
    let (_, settings) = app.get("/settings").await;
    assert!(!settings.contains("data-live") && !settings.contains("data-refresh"));
}

#[tokio::test]
async fn importing_a_pull_request_reports_why_it_cannot() {
    let app = app();
    let (_, body) = app.get("/work").await;
    assert!(body.contains(r#"action="/import""#), "{body}");

    let status = app.post("/import", "url=not+a+link").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, page) = app.get("/work").await;
    assert!(page.contains("is not a GitHub pull request link"), "{page}");

    app.post(
        "/import",
        "url=https%3A%2F%2Fgithub.com%2Fup%2Frepo%2Fpull%2F9",
    )
    .await;
    let (_, page) = app.get("/work").await;
    assert!(
        page.contains("no project opens pull requests against up/repo"),
        "{page}"
    );
}

#[tokio::test]
async fn importing_an_issue_reports_why_it_cannot() {
    let app = app();
    let (_, body) = app.get("/work").await;
    assert!(body.contains(r#"action="/import/issue""#), "{body}");
    // The pickup note is asked for unless the box is cleared.
    assert!(body.contains(r#"name="pickup_note" checked"#), "{body}");

    let status = app.post("/import/issue", "url=not+a+link&project=").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, page) = app.get("/work").await;
    assert!(page.contains("Could not import the issue"), "{page}");
    assert!(page.contains("cannot tell which project"), "{page}");
}

#[tokio::test]
async fn a_new_task_is_written_to_open_work() {
    let app = app();
    let (_, body) = app.get("/work").await;
    assert!(body.contains(r#"action="/work/new""#), "{body}");
    fs::create_dir_all(app.dir.path().join("spec/demo")).unwrap();
    init_repo(app.dir.path());
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo",
    )
    .await;

    let form = "project=demo&name=fix-it&description=Fix+the+bug";
    assert_eq!(app.post("/work/new", form).await, StatusCode::SEE_OTHER);
    let file = app.dir.path().join("work/open/demo/fix-it.md");
    assert_eq!(fs::read_to_string(file).unwrap(), "Fix the bug\n");
    let (_, page) = app.get("/work").await;
    assert!(page.contains("Created demo/fix-it.md"), "{page}");

    app.post("/work/new", form).await;
    let (_, page) = app.get("/work").await;
    assert!(page.contains("already exists"), "{page}");

    app.post("/work/new", "project=demo&name=..%2Fx&description=y")
        .await;
    let (_, page) = app.get("/work").await;
    assert!(page.contains("plain file name"), "{page}");
    assert!(!app.dir.path().join("work/open/x.md").exists());

    app.post("/work/new", "project=nope&name=a&description=y")
        .await;
    let (_, page) = app.get("/work").await;
    assert!(page.contains("no project named nope"), "{page}");
}

#[tokio::test]
async fn live_refresh_leaves_notices_for_the_next_page() {
    let app = app();
    app.post("/settings/active", "provider=anthropic").await;
    let notice = "Workers now use Anthropic (Claude)";
    let (_, live) = app.get("/?live=1").await;
    assert!(!live.contains(notice));
    let (_, page) = app.get("/").await;
    assert!(page.contains(notice), "{page}");
}

#[tokio::test]
async fn notices_pop_up_marked_by_how_serious_they_are() {
    let app = app();
    app.post("/settings/active", "provider=anthropic").await;
    let (_, page) = app.get("/settings").await;
    assert!(
        page.contains(r#"<div class="toast info" role="status">"#),
        "{page}"
    );

    // Saving fails with no project to research.
    app.post("/research", "workers=1&project=nothing-here")
        .await;
    let (_, page) = app.get("/").await;
    assert!(
        page.contains(r#"<div class="toast error" role="alert">"#),
        "{page}"
    );
    assert!(
        page.contains("Not saved: there is no project named nothing-here"),
        "{page}"
    );

    app.post("/login/input", "provider=anthropic&line=x").await;
    let (_, page) = app.get("/settings").await;
    assert!(
        page.contains(r#"<div class="toast warning" role="status">"#),
        "{page}"
    );

    // Taken: the next page has none.
    let (_, page) = app.get("/settings").await;
    assert!(!page.contains(r#"class="toast "#), "{page}");
}

#[tokio::test]
async fn usage_page_shows_recorded_plan_usage() {
    let app = app();
    let (_, body) = app.get("/usage").await;
    assert!(body.contains("Unreported"), "{body}");

    // A window that resets far in the future, and one that already has.
    fs::write(
        app.dir.path().join("work/usage.json"),
        r#"{"anthropic":{"session":{"percent":64,"resets_at":4000000000},"weekly":{"percent":9,"resets_at":1}}}"#,
    )
    .unwrap();
    let app = App {
        state: AppState::new(app.dir.path(), PORT).unwrap(),
        ..app
    };
    let (_, dashboard) = app.get("/").await;
    assert!(
        dashboard.contains("<b>64%</b>"),
        "the usage strip: {dashboard}"
    );
    let (_, body) = app.get("/usage").await;
    assert!(
        body.contains(r#"<strong class="warn">64%</strong>"#),
        "{body}"
    );
    assert!(body.contains("Past the 50% warning"));
    assert!(body.contains("resets in "));
    assert!(body.contains("<strong>0%</strong>"));
    assert!(body.contains("reset since last report"));
}

#[tokio::test]
async fn new_work_can_be_paused_and_resumed() {
    let app = app();
    let (_, body) = app.get("/").await;
    assert!(body.contains("Pause new work"), "{body}");
    assert!(!body.contains("New work paused"));

    assert_eq!(app.post("/intake", "on=false").await, StatusCode::SEE_OTHER);
    assert!(!app.state.pool().snapshot().intake);
    let (_, body) = app.get("/").await;
    assert!(body.contains("New work paused"), "{body}");
    assert!(body.contains("Resume new work"));

    assert_eq!(app.post("/intake", "on=true").await, StatusCode::SEE_OTHER);
    assert!(app.state.pool().snapshot().intake);
}

#[tokio::test]
async fn stop_level_offers_an_override() {
    let app = app();
    fs::write(
        app.dir.path().join("work/usage.json"),
        r#"{"anthropic":{"session":{"percent":86,"resets_at":4000000000}}}"#,
    )
    .unwrap();
    let app = App {
        state: AppState::new(app.dir.path(), PORT).unwrap(),
        ..app
    };
    let (_, body) = app.get("/usage").await;
    assert!(
        body.contains(r#"<strong class="bad">86%</strong>"#),
        "{body}"
    );
    assert!(body.contains("Stopped at the 85% current window level"));
    assert!(body.contains(r#"action="/usage/override""#));

    let status = app.post("/usage/override", "provider=anthropic").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        app.state.pool().snapshot().overridden,
        vec![Provider::Anthropic]
    );
    let (_, body) = app.get("/usage").await;
    assert!(body.contains("overridden until the window resets"));
}

#[tokio::test]
async fn the_week_has_its_own_stop_level() {
    let app = app();
    app.post(
        "/settings/limits",
        "warn=50&stop=95&week_warn=40&week_stop=60&failover=on",
    )
    .await;
    fs::write(
        app.dir.path().join("work/usage.json"),
        r#"{"anthropic":{"session":{"percent":70,"resets_at":4000000000},"weekly":{"percent":61,"resets_at":4000000000}}}"#,
    )
    .unwrap();
    let app = App {
        state: AppState::new(app.dir.path(), PORT).unwrap(),
        ..app
    };
    let (_, body) = app.get("/usage").await;
    assert!(body.contains("Stopped at the 60% week level"), "{body}");
}

#[tokio::test]
async fn a_provider_can_override_the_global_limits() {
    let app = app();
    app.post(
        "/settings/limits",
        "warn=50&stop=85&week_warn=50&week_stop=85&failover=on",
    )
    .await;
    let (active, name) = (Provider::Gemini, "gemini");
    app.post(
        "/settings/provider-limits",
        &format!("{name}_warn=&{name}_stop=95&{name}_week_warn=20&{name}_week_stop="),
    )
    .await;
    let own = app.saved().limits.providers[&active].clone();
    assert_eq!((own.warn, own.stop), (None, Some(95)));
    assert_eq!((own.week_warn, own.week_stop), (Some(vec![20]), None));
    assert_eq!(
        app.state.pool().config().limits.for_provider(active).stop,
        95
    );

    // A stop level at or below the global warning levels is refused.
    app.post(
        "/settings/provider-limits",
        &format!("{name}_warn=&{name}_stop=40&{name}_week_warn=&{name}_week_stop="),
    )
    .await;
    assert_eq!(app.saved().limits.providers[&active].stop, Some(95));

    // Clearing every field goes back to the global levels.
    app.post(
        "/settings/provider-limits",
        &format!("{name}_warn=&{name}_stop=&{name}_week_warn=&{name}_week_stop="),
    )
    .await;
    assert!(app.saved().limits.providers.is_empty());
}

#[tokio::test]
async fn every_provider_has_limit_fields_active_or_not() {
    let app = app();
    let (_, page) = app.get("/settings").await;
    for p in Provider::ALL {
        let value = serde_json::to_string(&p).unwrap();
        let name = format!(r#"name="{}_week_stop""#, value.trim_matches('"'));
        assert!(page.contains(&name), "{name} missing: {page}");
    }
}

#[tokio::test]
async fn usage_limits_are_saved_and_checked() {
    let app = app();
    let status = app
        .post(
            "/settings/limits",
            "warn=70%2C+60%2C+60&stop=90&week_warn=30&week_stop=60&fallback1=gemini&fallback2=&fallback3=open_ai&fallback4=",
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let saved = app.saved();
    assert_eq!(saved.limits.warn, vec![60, 70]);
    assert_eq!(saved.limits.stop, 90);
    assert_eq!(saved.limits.week_warn, vec![30]);
    assert_eq!(saved.limits.week_stop, 60);
    assert!(!saved.limits.failover, "an unticked box turns failover off");
    assert_eq!(saved.fallbacks, vec![Provider::Gemini, Provider::OpenAi]);
    assert_eq!(app.state.pool().config().limits.stop, 90);

    let (_, page) = app.get("/settings").await;
    assert!(page.contains(r#"value="60, 70""#), "{page}");

    // A warning at or above the stop level is refused, and nothing changes.
    app.post(
        "/settings/limits",
        "warn=95&stop=90&week_warn=30&week_stop=60&failover=on",
    )
    .await;
    assert_eq!(app.saved().limits.warn, vec![60, 70]);
    let (_, page) = app.get("/settings").await;
    assert!(
        page.contains(
            "Not saved: window warning levels must be above 0 and below the 90% stop level"
        )
    );
}

#[tokio::test]
async fn balancing_is_saved_with_weights() {
    let app = app();
    app.post(
        "/settings/limits",
        "warn=50&stop=85&week_warn=50&week_stop=85&failover=on&fallback1=gemini",
    )
    .await;
    let (_, page) = app.get("/settings").await;
    assert!(page.contains(r#"name="weight_gemini""#), "{page}");
    assert!(!page.contains(r#"name="weight_open_ai""#));

    let status = app
        .post(
            "/settings/balancing",
            "scheme=weighted&weight_anthropic=3&weight_gemini=1",
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let saved = app.saved().balancing;
    assert_eq!(saved.scheme, Scheme::Weighted);
    assert_eq!(saved.weight(Provider::Anthropic), 3);
    assert_eq!(saved.weight(Provider::Gemini), 1);
    assert!(
        !saved.rework_any_provider,
        "an unticked box keeps reworks on their provider"
    );
    assert_eq!(app.state.pool().config().balancing, saved);
    let (_, page) = app.get("/").await;
    assert!(page.contains("Balancing: Weighted"));

    app.post("/settings/balancing", "scheme=pace&weight_anthropic=0")
        .await;
    assert_eq!(app.saved().balancing.scheme, Scheme::Weighted);
    let (_, page) = app.get("/settings").await;
    assert!(
        page.contains("weight must be a whole number from 1 to 100"),
        "{page}"
    );
}

#[tokio::test]
async fn foreign_host_is_refused() {
    let app = app();
    let req = Request::get("/")
        .header(header::HOST, "attacker.test:8787")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.send(req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn cross_site_post_is_refused() {
    let app = app();
    let req = Request::post("/workers")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, "https://attacker.test")
        .header("sec-fetch-site", "cross-site")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("count=9"))
        .unwrap();
    assert_eq!(app.send(req).await.0, StatusCode::FORBIDDEN);
    assert_eq!(app.saved().workers, 1);
}

#[tokio::test]
async fn worker_count_is_saved_and_applied() {
    let app = app();
    assert_eq!(app.post("/workers", "count=3").await, StatusCode::SEE_OTHER);
    assert_eq!(app.saved().workers, 3);
    assert_eq!(app.state.pool().config().workers, 3);

    // Capped at the UI's maximum.
    app.post("/workers", "count=500").await;
    assert_eq!(app.saved().workers, 32);
}

#[tokio::test]
async fn analytics_token_is_saved_but_never_shown() {
    let app = app();
    app.post(
        "/settings/provider",
        "provider=cloudflare&api_key=k&analytics_token=cf-secret",
    )
    .await;
    let saved = app.saved();
    let cloudflare = saved.provider(Provider::Cloudflare).unwrap();
    assert_eq!(cloudflare.analytics_token, "cf-secret");
    assert_eq!(
        cloudflare.config().analytics_token.as_deref(),
        Some("cf-secret")
    );
    let (_, page) = app.get("/settings").await;
    assert!(!page.contains("cf-secret"));
    assert!(page.contains("Remove analytics token"));

    // A blank field keeps the token; the checkbox removes it.
    app.post("/settings/provider", "provider=cloudflare&analytics_token=")
        .await;
    let kept = app.saved();
    assert_eq!(
        kept.provider(Provider::Cloudflare).unwrap().analytics_token,
        "cf-secret"
    );
    app.post(
        "/settings/provider",
        "provider=cloudflare&clear_analytics_token=on",
    )
    .await;
    let cleared = app.saved();
    assert!(
        cleared
            .provider(Provider::Cloudflare)
            .unwrap()
            .analytics_token
            .is_empty()
    );
}

#[tokio::test]
async fn api_key_is_saved_but_never_shown() {
    let app = app();
    let status = app
        .post(
            "/settings/provider",
            "provider=open_ai&use_api_key=on&api_key=sk-very-secret&model=gpt-5&effort=high",
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let saved = app.saved();
    let openai = saved.provider(Provider::OpenAi).unwrap();
    assert_eq!(openai.api_key, "sk-very-secret");
    assert!(openai.use_api_key);
    assert_eq!(openai.model, "gpt-5");
    assert_eq!(openai.effort, "high");
    assert_eq!(openai.config().effort.as_deref(), Some("high"));

    let (_, page) = app.get("/settings").await;
    assert!(!page.contains("sk-very-secret"));
    assert!(page.contains("saved — leave blank to keep"));
    assert!(page.contains(r#"<option value="high" selected>high</option>"#));

    // A blank key field keeps the key.
    app.post(
        "/settings/provider",
        "provider=open_ai&use_api_key=on&api_key=",
    )
    .await;
    assert_eq!(
        app.saved().provider(Provider::OpenAi).unwrap().api_key,
        "sk-very-secret"
    );
}

#[tokio::test]
async fn disabling_a_provider_is_saved_and_the_active_one_is_protected() {
    let app = app();
    app.post(
        "/settings/provider/enabled",
        "provider=gemini&enabled=false",
    )
    .await;
    assert!(!app.saved().provider(Provider::Gemini).unwrap().enabled);

    // Disabled providers can't be made active.
    app.post("/settings/active", "provider=gemini").await;
    assert_ne!(app.saved().active, Provider::Gemini);

    // The active provider can't be disabled.
    app.post(
        "/settings/provider/enabled",
        "provider=anthropic&enabled=false",
    )
    .await;
    assert!(app.saved().provider(Provider::Anthropic).unwrap().enabled);

    app.post("/settings/provider/enabled", "provider=gemini&enabled=true")
        .await;
    assert!(app.saved().provider(Provider::Gemini).unwrap().enabled);
}

#[tokio::test]
async fn unrunnable_active_provider_is_rejected() {
    let app = app();
    app.post("/settings/active", "provider=deepseek").await;
    assert_eq!(app.saved().active, Provider::Anthropic);
    let (_, page) = app.get("/settings").await;
    assert!(
        page.contains("Not saved: Deepseek needs an API key"),
        "{page}"
    );

    app.post("/settings/provider", "provider=deepseek&api_key=sk-ds")
        .await;
    app.post("/settings/active", "provider=deepseek").await;
    assert_eq!(app.saved().active, Provider::Deepseek);
    assert_eq!(
        app.state.pool().config().provider.provider,
        Provider::Deepseek
    );
}

#[tokio::test]
async fn start_needs_a_project() {
    let app = app();
    app.post("/start", "").await;
    assert!(!app.state.pool().snapshot().running);
    let (_, page) = app.get("/").await;
    assert!(page.contains("add a project in Settings first"));
}

#[tokio::test]
async fn projects_are_validated() {
    let app = app();
    fs::create_dir_all(app.dir.path().join("spec/demo")).unwrap();
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=nowhere",
    )
    .await;
    assert!(app.saved().projects.is_empty());
    let (_, page) = app.get("/settings").await;
    assert!(page.contains("nowhere is not a git repository"), "{page}");

    init_repo(app.dir.path());
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&base_ref=develop&setup=make+data",
    )
    .await;
    let projects = app.saved().projects;
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].base_ref, "develop");
    assert_eq!(projects[0].setup.as_deref(), Some("make data"));
    assert_eq!(projects[0].pr, None);
    assert_eq!(projects[0].build_jobs, 4);

    // A base ref the repository does not have is rejected.
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&base_ref=nope",
    )
    .await;
    assert_eq!(app.saved().projects[0].base_ref, "develop");
    let (_, page) = app.get("/settings").await;
    assert!(page.contains("Base ref nope not found in repo"), "{page}");

    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&build_jobs=8",
    )
    .await;
    assert_eq!(app.saved().projects[0].build_jobs, 8);
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&ignore_comments=pr-review-deferred%0D%0A%0D%0A+skip-me+",
    )
    .await;
    assert_eq!(
        app.saved().projects[0].ignore_comments,
        vec!["pr-review-deferred", "skip-me"]
    );
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&env=RUSTFLAGS%3D-C+link-arg%3D-fuse-ld%3Dmold%0D%0A%0D%0A+A_1+%3D+x%3Dy+",
    )
    .await;
    let env = app.saved().projects[0].env.clone();
    assert_eq!(env["RUSTFLAGS"], "-C link-arg=-fuse-ld=mold");
    assert_eq!(env["A_1"], "x=y");
    assert_eq!(env.len(), 2);
    // A line that is not NAME=value is rejected, keeping the last settings.
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&env=no-equals",
    )
    .await;
    assert_eq!(app.saved().projects[0].env, env);
    let (_, page) = app.get("/settings").await;
    assert!(page.contains("must be NAME=value"), "{page}");
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&build_jobs=8",
    )
    .await;
    // Out of range is rejected, keeping the last settings.
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&build_jobs=0",
    )
    .await;
    assert_eq!(app.saved().projects[0].build_jobs, 8);

    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&pr_remote=fork&pr_repo=up%2Frepo",
    )
    .await;
    let pr = app.saved().projects[0].pr.clone().unwrap();
    assert_eq!(
        (pr.push_remote.as_str(), pr.repo.as_str(), pr.base.as_str()),
        ("fork", "up/repo", "main")
    );
    assert!(!pr.draft);

    // A remote without a repository is rejected, keeping the last settings.
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&pr_remote=fork",
    )
    .await;
    assert!(app.saved().projects[0].pr.is_some());

    app.post(
        "/settings/projects",
        "name=..%2Fx&spec_dir=spec/demo&repo=repo",
    )
    .await;
    assert_eq!(app.saved().projects.len(), 1);

    app.post("/settings/projects/delete", "name=demo").await;
    assert!(app.saved().projects.is_empty());
}

#[tokio::test]
async fn projects_can_be_made_inactive_and_active_again() {
    let app = app();
    fs::create_dir_all(app.dir.path().join("spec/demo")).unwrap();
    init_repo(app.dir.path());
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo",
    )
    .await;
    assert!(app.saved().projects[0].active);
    let toml = fs::read_to_string(app.dir.path().join(SETTINGS_FILE)).unwrap();
    assert!(!toml.contains("active = true"), "{toml}");
    let open = app.dir.path().join("work/open/demo");
    fs::create_dir_all(&open).unwrap();
    fs::write(open.join("a.txt"), "item").unwrap();

    let status = app
        .post("/settings/projects/active", "name=demo&on=false")
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(!app.saved().projects[0].active);
    assert!(!app.state.pool().config().projects[0].active);
    let (_, page) = app.get("/").await;
    assert!(page.contains("demo is inactive"), "{page}");
    assert!(page.contains(r#"aria-pressed="false""#), "{page}");
    assert!(page.contains("project “demo” is inactive"), "{page}");
    let (_, settings) = app.get("/settings").await;
    assert!(settings.contains("Make active"), "{settings}");

    // Editing the project leaves it inactive.
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&build_jobs=8&edit=1",
    )
    .await;
    assert!(!app.saved().projects[0].active);

    app.post(
        "/settings/projects/active",
        "name=demo&on=true&back=projects",
    )
    .await;
    assert!(app.saved().projects[0].active);

    app.post("/settings/projects/active", "name=nope&on=false")
        .await;
    let (_, page) = app.get("/").await;
    assert!(page.contains("No project named nope"), "{page}");
}

#[tokio::test]
async fn result_serves_only_closed_items() {
    let app = app();
    let closed = app.dir.path().join("work/closed/demo");
    fs::create_dir_all(&closed).unwrap();
    fs::write(closed.join("a.txt"), "item").unwrap();
    fs::write(closed.join("a.result.md"), "# all good").unwrap();

    let (status, body) = app.get("/result?item=demo%2Fa.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("# all good"));

    let (status, _) = app.get("/result?item=..%2F..%2Fetc%2Fpasswd").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn settings_file_is_not_written_by_reads() {
    let app = app();
    let before = fs::read_to_string(app.dir.path().join(SETTINGS_FILE)).unwrap();
    app.get("/settings").await;
    app.get("/").await;
    let after = fs::read_to_string(app.dir.path().join(SETTINGS_FILE)).unwrap();
    assert_eq!(before, after);
}

#[tokio::test]
async fn clean_up_refuses_items_that_are_not_closed() {
    let app = app();
    let open = app.dir.path().join("work/open/demo");
    fs::create_dir_all(&open).unwrap();
    fs::write(open.join("a.txt"), "item").unwrap();

    assert_eq!(
        app.post("/cleanup", "item=demo%2Fa.txt").await,
        StatusCode::SEE_OTHER
    );
    let (_, page) = app.get("/").await;
    assert!(
        page.contains("Could not clean up demo/a.txt: demo/a.txt is not closed"),
        "{page}"
    );
    assert!(open.join("a.txt").is_file());
}

#[tokio::test]
async fn held_items_show_their_reason_and_can_be_returned() {
    let app = app();
    let hold = app.dir.path().join("work/hold/demo");
    fs::create_dir_all(&hold).unwrap();
    fs::write(hold.join("a.txt"), "item").unwrap();
    fs::write(
        hold.join("a.meta.json"),
        r#"{"turns": 3, "last_error": "boom", "hold_reason": "used 3 of 3 turns; the last one failed: boom"}"#,
    )
    .unwrap();

    let (_, page) = app.get("/").await;
    assert!(
        page.contains("on hold: used 3 of 3 turns; the last one failed: boom"),
        "{page}"
    );
    assert!(page.contains("Return to agent"));

    assert_eq!(
        app.post("/resume", "item=demo%2Fa.txt").await,
        StatusCode::SEE_OTHER
    );
    let open = app.dir.path().join("work/open/demo");
    assert!(open.join("a.txt").is_file());
    let meta = fs::read_to_string(open.join("a.meta.json")).unwrap();
    assert!(meta.contains(r#""turns": 0"#), "{meta}");
    assert!(!meta.contains("hold_reason"), "{meta}");
}

#[tokio::test]
async fn a_rejected_item_shows_why_and_the_rejection_can_be_overridden() {
    let app = app();
    let hold = app.dir.path().join("work/hold/demo");
    fs::create_dir_all(&hold).unwrap();
    fs::write(hold.join("a.txt"), "item").unwrap();
    fs::write(
        hold.join("a.meta.json"),
        r#"{"turns": 1, "duplicate": true, "hold_reason": "rejected as a duplicate: a.rs does it"}"#,
    )
    .unwrap();

    let (_, page) = app.get("/").await;
    let group = &page[page.find(r#"id="grp-attention""#).unwrap()..];
    let group = &group[..group.find("</section>").unwrap()];
    assert!(
        group.contains("on hold: rejected as a duplicate: a.rs does it"),
        "{group}"
    );
    assert!(group.contains("Override rejection"), "{group}");
    assert!(!group.contains("Return to agent"), "{group}");

    app.post("/resume", "item=demo%2Fa.txt").await;
    let meta = fs::read_to_string(app.dir.path().join("work/open/demo/a.meta.json")).unwrap();
    assert!(meta.contains(r#""allow_duplicate": true"#), "{meta}");
    assert!(!meta.contains("hold_reason"), "{meta}");
}

#[tokio::test]
async fn duplication_protection_is_set_per_project() {
    let app = app();
    fs::create_dir_all(app.dir.path().join("spec/demo")).unwrap();
    init_repo(app.dir.path());
    let checked = r#"name="duplicate_protection" checked"#;
    let form = "name=demo&spec_dir=spec/demo&repo=repo";
    app.post("/settings/projects", form).await;
    assert!(!app.saved().projects[0].duplicate_protection);
    assert!(!app.get("/settings").await.1.contains(checked));

    let on = format!("{form}&edit=1&duplicate_protection=on");
    app.post("/settings/projects", &on).await;
    assert!(app.saved().projects[0].duplicate_protection);
    assert!(app.state.pool().config().projects[0].duplicate_protection);
    assert!(app.get("/settings").await.1.contains(checked));

    app.post("/settings/projects", &format!("{form}&edit=1"))
        .await;
    assert!(!app.saved().projects[0].duplicate_protection);
}

#[tokio::test]
async fn a_held_item_can_be_closed() {
    let app = app();
    let hold = app.dir.path().join("work/hold/demo");
    fs::create_dir_all(&hold).unwrap();
    fs::write(hold.join("a.txt"), "Fix it").unwrap();

    let (_, page) = app.get("/").await;
    assert!(page.contains(r#"action="/close""#), "{page}");

    assert_eq!(
        app.post("/close", "item=demo%2Fa.txt").await,
        StatusCode::SEE_OTHER
    );
    assert!(app.dir.path().join("work/closed/demo/a.txt").is_file());
    assert!(!hold.join("a.txt").exists());
}

#[tokio::test]
async fn a_queued_item_can_be_moved_to_the_top() {
    let app = app();
    let open = app.dir.path().join("work/open/demo");
    fs::create_dir_all(&open).unwrap();
    for name in ["a.txt", "b.txt"] {
        fs::write(open.join(name), "Fix it").unwrap();
    }
    let form = r#"action="/top""#;
    let first = |page: &str| {
        let row = &page[page.find(form).unwrap()..];
        row[..row.find("</form>").unwrap()].to_string()
    };

    let (_, page) = app.get("/").await;
    assert_eq!(page.matches(form).count(), 2, "{page}");
    assert!(first(&page).contains("demo/a.txt"), "{page}");

    assert_eq!(
        app.post("/top", "item=demo%2Fb.txt").await,
        StatusCode::SEE_OTHER
    );
    let (_, page) = app.get("/").await;
    assert!(
        page.contains("Moved demo/b.txt to the top of the queue."),
        "{page}"
    );
    assert!(first(&page).contains("demo/b.txt"), "{page}");

    app.post("/top", "item=demo%2Fgone.txt").await;
    let (_, page) = app.get("/").await;
    assert!(
        page.contains("Could not move demo/gone.txt to the top of the queue"),
        "{page}"
    );
}

#[tokio::test]
async fn all_held_items_can_be_returned_or_closed_at_once() {
    let app = app();
    let hold = app.dir.path().join("work/hold/demo");
    fs::create_dir_all(&hold).unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fs::write(hold.join(name), "item").unwrap();
    }

    let (_, page) = app.get("/").await;
    assert!(page.contains(r#"action="/resume-all""#), "{page}");
    assert!(page.contains(r#"action="/close-all""#), "{page}");
    assert!(page.contains("onsubmit=\"return confirm("), "{page}");

    assert_eq!(app.post("/resume-all", "").await, StatusCode::SEE_OTHER);
    let open = app.dir.path().join("work/open/demo");
    assert!(open.join("a.txt").is_file() && open.join("d.txt").is_file());
    assert!(!hold.join("a.txt").exists());

    fs::create_dir_all(&hold).unwrap();
    fs::write(hold.join("e.txt"), "item").unwrap();
    assert_eq!(app.post("/close-all", "").await, StatusCode::SEE_OTHER);
    assert!(app.dir.path().join("work/closed/demo/e.txt").is_file());
    assert!(!hold.join("e.txt").exists());
}

#[tokio::test]
async fn max_turns_is_saved_and_clamped() {
    let app = app();
    assert_eq!(app.saved().max_turns, 3);
    app.post("/settings/max-turns", "max_turns=5").await;
    assert_eq!(app.saved().max_turns, 5);
    assert_eq!(app.state.pool().config().max_turns, 5);
    app.post("/settings/max-turns", "max_turns=0").await;
    assert_eq!(app.saved().max_turns, 1);
    let (_, page) = app.get("/settings").await;
    assert!(page.contains(r#"<div class="toast warning""#), "{page}");
    assert!(page.contains("Max turns must be 1–50; saved 1."), "{page}");
    app.post("/settings/max-turns", "max_turns=999").await;
    assert_eq!(app.saved().max_turns, 50);
    let (_, page) = app.get("/settings").await;
    assert!(page.contains("Max turns must be 1–50; saved 50."), "{page}");
    app.post("/settings/max-turns", "max_turns=50").await;
    let (_, page) = app.get("/settings").await;
    assert!(!page.contains("Max turns must be"), "{page}");
}

#[tokio::test]
async fn max_held_is_saved_and_clamped() {
    let app = app();
    assert_eq!(app.saved().max_held, 10);
    let (_, page) = app.get("/settings").await;
    assert!(page.contains(r#"name="max_held""#), "{page}");
    app.post("/settings/max-held", "max_held=4").await;
    assert_eq!(app.saved().max_held, 4);
    assert_eq!(app.state.pool().config().max_held, 4);
    app.post("/settings/max-held", "max_held=0").await;
    assert_eq!(app.saved().max_held, 1);
    let (_, page) = app.get("/settings").await;
    assert!(page.contains(r#"<div class="toast warning""#), "{page}");
    assert!(
        page.contains("Most items on hold must be 1–1000; saved 1."),
        "{page}"
    );
    app.post("/settings/max-held", "max_held=5000").await;
    assert_eq!(app.saved().max_held, 1000);
    let (_, page) = app.get("/settings").await;
    assert!(
        page.contains("Most items on hold must be 1–1000; saved 1000."),
        "{page}"
    );
    app.post("/settings/max-held", "max_held=1000").await;
    let (_, page) = app.get("/settings").await;
    assert!(page.contains("1000 or more are on hold"), "{page}");
    assert!(!page.contains("Most items on hold must be"), "{page}");
}

#[tokio::test]
async fn a_full_hold_is_shown_on_the_dashboard() {
    let app = app();
    app.post("/settings/max-held", "max_held=2").await;
    write_items(&app, "hold", "stuck", 1);
    let (_, page) = app.get("/").await;
    assert!(!page.contains("Hold is full"), "{page}");
    write_items(&app, "hold", "stuck", 2);
    let (_, page) = app.get("/").await;
    assert!(page.contains("Hold is full"), "{page}");
}

#[tokio::test]
async fn reassess_after_turns_is_saved_and_clamped() {
    let app = app();
    assert_eq!(app.saved().reassess_after_turns, 0);
    app.post("/settings/reassess-after", "reassess_after=4")
        .await;
    assert_eq!(app.saved().reassess_after_turns, 4);
    assert_eq!(app.state.pool().config().reassess_after_turns, 4);
    app.post("/settings/reassess-after", "reassess_after=999")
        .await;
    assert_eq!(app.saved().reassess_after_turns, 50);
    app.post("/settings/reassess-after", "reassess_after=0")
        .await;
    assert_eq!(app.saved().reassess_after_turns, 0);
}

#[tokio::test]
async fn max_unreviewed_reworks_is_saved_clamped_and_shown() {
    let app = app();
    assert_eq!(app.saved().max_unreviewed_reworks, 5);
    app.post(
        "/settings/max-unreviewed-reworks",
        "max_unreviewed_reworks=8",
    )
    .await;
    assert_eq!(app.saved().max_unreviewed_reworks, 8);
    assert_eq!(app.state.pool().config().max_unreviewed_reworks, 8);
    app.post(
        "/settings/max-unreviewed-reworks",
        "max_unreviewed_reworks=999",
    )
    .await;
    assert_eq!(app.saved().max_unreviewed_reworks, 50);
    app.post(
        "/settings/max-unreviewed-reworks",
        "max_unreviewed_reworks=0",
    )
    .await;
    assert_eq!(app.saved().max_unreviewed_reworks, 0);
    assert!(
        app.get("/settings")
            .await
            .1
            .contains("max_unreviewed_reworks")
    );
}

#[tokio::test]
async fn in_review_items_show_their_pull_request_and_status() {
    let app = app();
    let review = app.dir.path().join("work/inreview/demo");
    fs::create_dir_all(&review).unwrap();
    fs::write(review.join("a.txt"), "item").unwrap();
    fs::write(review.join("a.result.md"), "# reworked once").unwrap();
    fs::write(
        review.join("a.meta.json"),
        r#"{"turns": 2, "pr_url": "https://github.com/up/repo/pull/7", "needs_rework": "Rename it."}"#,
    )
    .unwrap();
    fs::write(review.join("b.txt"), "item").unwrap();
    fs::write(
        review.join("b.meta.json"),
        r#"{"turns": 1, "pr_url": "https://github.com/up/repo/pull/8"}"#,
    )
    .unwrap();
    fs::write(review.join("c.txt"), "item").unwrap();
    fs::write(
        review.join("c.meta.json"),
        r#"{"turns": 1, "pr_url": "https://github.com/up/repo/pull/9", "ci_running": true}"#,
    )
    .unwrap();

    let (_, page) = app.get("/").await;
    assert!(
        page.contains("waiting for CI to finish (1 of 3 turns used)"),
        "{page}"
    );
    assert!(
        page.contains("changes requested; waiting for a worker (2 of 3 turns used)"),
        "{page}"
    );
    assert!(page.contains("in review (1 of 3 turns used)"), "{page}");
    assert!(page.contains(r#"href="https://github.com/up/repo/pull/7""#));
    assert!(page.contains("Next action"), "{page}");
    assert!(page.contains(r#"action="/review/check""#), "{page}");
    assert!(page.contains(r#"action="/review/bump""#), "{page}");

    let (status, body) = app.get("/result?item=demo%2Fa.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("# reworked once"));
}

#[tokio::test]
async fn checking_an_item_says_when_answered_feedback_still_stands() {
    use std::os::unix::fs::PermissionsExt;

    let app = app();
    // A `gh` that reports a request for changes on commit `abc`.
    let gh = app.dir.path().join("no-clis/gh");
    fs::write(
        &gh,
        r#"#!/bin/sh
case "$1 $2" in
  "pr view") echo '{"state":"OPEN","headRefOid":"abc","reviews":[{"state":"CHANGES_REQUESTED","author":{"login":"m"},"body":"Rename it.","commit":{"oid":"abc"}}]}' ;;
  "api --paginate") echo '[[]]' ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    let review = app.dir.path().join("work/inreview/demo");
    fs::create_dir_all(&review).unwrap();
    fs::write(review.join("a.txt"), "item").unwrap();
    fs::write(
        review.join("a.meta.json"),
        r####"{"turns": 2, "pr_url": "https://github.com/up/repo/pull/7", "pushed_head": "abc",
            "answered_head": "abc", "answered_feedback": "### Review by m (CHANGES_REQUESTED)\n\nRename it."}"####,
    )
    .unwrap();

    app.post("/review/check", "item=demo%2Fa.txt").await;
    let (_, page) = app.get("/").await;
    assert!(page.contains("still stands"), "{page}");
    assert!(!page.contains("Nothing new to act on"), "{page}");
}

#[tokio::test]
async fn history_page_loads_its_scripts_from_the_app() {
    let app = app();
    let (status, body) = app.get("/history").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#"src="/static/chart.umd.js""#));
    assert!(body.contains(r#"src="/static/history.js""#));
    assert!(body.contains(r#"href="/history""#));
    // The run-length chart, with a toggle for each of its lines.
    assert!(body.contains(r#"id="c-durations""#));
    for series in ["mean", "median", "p95"] {
        assert!(
            body.contains(&format!(r#"value="{series}" checked"#)),
            "{series}"
        );
    }
    assert!(
        !body.contains("https://") && !body.contains("http://cdn"),
        "{body}"
    );

    for (name, marker) in [
        ("chart.umd.js", "Chart.js v4"),
        ("history.js", "history dashboard"),
    ] {
        let (status, script) = app.get(&format!("/static/{name}")).await;
        assert_eq!(status, StatusCode::OK, "{name}");
        assert!(script.contains(marker), "{name}");
    }
    assert_eq!(
        app.get("/static/settings.toml").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.get("/static/..%2fCargo.toml").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn history_json_summarizes_the_ledger() {
    let app = app();
    let (status, body) = app.get("/history.json").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["items"], serde_json::json!([]));

    let turn = r#"{"kind":"turn","project":"demo","item":"a.txt","turn":1,"reason":"first","provider":"anthropic","fallback":false,"models":["claude-x"],"effort":"medium","started_at":1000,"ended_at":1100,"duration_ms":100000,"agent_ms":90000,"outcome":"closed","metrics":{"input_tokens":7,"output_tokens":3},"commits":1}"#;
    fs::write(
        app.dir.path().join("work/history.jsonl"),
        format!("{turn}\n"),
    )
    .unwrap();
    let (_, body) = app.get("/history.json").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let item = &json["items"][0];
    assert_eq!(item["item"], "a.txt");
    assert_eq!(item["finished"], "closed");
    assert_eq!(item["providers"], serde_json::json!(["anthropic"]));
    assert_eq!(item["models"], serde_json::json!(["claude-x"]));
    assert_eq!(item["input_tokens"], 7);
    assert_eq!(item["records"][0]["effort"], "medium");
}

#[tokio::test]
async fn an_ended_research_run_opens_in_the_inspector() {
    let app = app_with_suggestion();
    let (status, page) = app.get("/?item=demo%2F.research-1").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains(r#"aria-label="Research inspector""#),
        "{page}"
    );
    assert!(page.contains("This research run has ended."), "{page}");
    assert!(page.contains(r#"href="/history#state=research""#), "{page}");
    // A plain item that is not in the queue opens nothing.
    let (_, page) = app.get("/?item=demo%2Fa.txt").await;
    assert!(!page.contains("Research inspector"), "{page}");
}

#[tokio::test]
async fn research_runs_are_in_the_history_and_on_the_usage_page() {
    let app = app();
    let (_, page) = app.get("/usage").await;
    assert!(page.contains("Research, last 7 days"), "{page}");
    assert!(page.contains("No research runs."), "{page}");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let turn = format!(
        r#"{{"kind":"turn","project":"demo","item":".research","turn":1,"reason":"research","provider":"anthropic","fallback":false,"started_at":{now},"ended_at":{now},"duration_ms":600000,"agent_ms":590000,"outcome":"reported","metrics":{{"cost_micro_usd":1500000}},"commits":0,"findings":3,"quota_before":{{"session":{{"percent":10,"resets_at":4000000000}},"weekly":{{"percent":20,"resets_at":4000000000}}}},"quota_after":{{"session":{{"percent":14,"resets_at":4000000000}},"weekly":{{"percent":22,"resets_at":4000000000}}}}}}"#
    );
    fs::write(
        app.dir.path().join("work/history.jsonl"),
        format!("{turn}\n"),
    )
    .unwrap();
    let (_, body) = app.get("/history.json").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let item = &json["items"][0];
    assert_eq!(item["research"], true);
    assert_eq!(item["findings"], 3);
    assert_eq!(item["records"][0]["outcome"], "reported");

    let (_, page) = app.get("/usage").await;
    let at = page.find("Research, last 7 days").unwrap();
    let section = &page[at..];
    assert!(section.contains("<td class=\"num\">3</td>"), "{section}");
    assert!(section.contains("$1.50"), "{section}");
    assert!(
        section.contains("<td class=\"num\">4</td>"),
        "session points: {section}"
    );
    // The page's own refresh does not read the history.
    let (_, live) = app.get("/usage?live=1").await;
    assert!(!live.contains("Research, last 7 days"), "{live}");
}

#[tokio::test]
async fn commands_page_loads_its_scripts_from_the_app() {
    let app = app();
    let (status, body) = app.get("/commands").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#"src="/static/chart.umd.js""#));
    assert!(body.contains(r#"src="/static/commands.js""#));
    assert!(body.contains(r#"href="/commands""#));
    for chart in ["c-total", "c-spread", "c-over-time", "c-timeline"] {
        assert!(body.contains(&format!(r#"id="{chart}""#)), "{chart}");
    }
    let (status, script) = app.get("/static/commands.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(script.contains("/commands.json"));
}

#[tokio::test]
async fn commands_json_lists_the_log_with_each_calls_key() {
    let app = app();
    let (status, body) = app.get("/commands.json").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["commands"], serde_json::json!([]));

    let call = r#"{"project":"demo","item":"a.txt","turn":1,"turn_started_at":1000,"provider":"anthropic","tool":"Bash","command":"cd /wt && cargo test -p x","started_at_ms":1000500,"ended_at_ms":1002500,"duration_ms":2000,"ok":false,"result":"FAILED"}"#;
    fs::write(
        app.dir.path().join("work/commands.jsonl"),
        format!("{call}\n"),
    )
    .unwrap();
    let (_, body) = app.get("/commands.json").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let call = &json["commands"][0];
    assert_eq!(call["key"], "cargo test");
    assert_eq!(call["item"], "a.txt");
    assert_eq!(call["duration_ms"], 2000);
    assert_eq!(call["ok"], false);
}

#[tokio::test]
async fn a_rework_in_the_inspector_opens_to_its_feedback() {
    let app = app();
    let review = app.dir.path().join("work/inreview/demo");
    fs::create_dir_all(&review).unwrap();
    fs::write(review.join("a.txt"), "item").unwrap();
    fs::write(review.join("a.meta.json"), r#"{"turns": 3}"#).unwrap();
    let first = r#"{"kind":"turn","project":"demo","item":"a.txt","turn":1,"reason":"first","provider":"anthropic","fallback":false,"started_at":1000,"ended_at":1100,"duration_ms":100000,"agent_ms":90000,"outcome":"review","metrics":{},"commits":1}"#;
    // A rework from before the feedback's text was kept.
    let older = r#"{"kind":"turn","project":"demo","item":"a.txt","turn":2,"reason":"rework","feedback":["ci"],"provider":"anthropic","fallback":false,"started_at":1500,"ended_at":1600,"duration_ms":100000,"agent_ms":90000,"outcome":"review","metrics":{},"commits":1}"#;
    let rework = r####"{"kind":"turn","project":"demo","item":"a.txt","turn":3,"reason":"rework","feedback":["review"],"feedback_text":"### Review by maint\nRename <it>.","provider":"anthropic","fallback":false,"started_at":2000,"ended_at":2100,"duration_ms":100000,"agent_ms":90000,"outcome":"review","metrics":{},"commits":1}"####;
    fs::write(
        app.dir.path().join("work/history.jsonl"),
        format!("{first}\n{older}\n{rework}\n"),
    )
    .unwrap();

    let (_, page) = app.get("/?item=demo%2Fa.txt").await;
    let runs = &page[page.find("id=\"ins-runs\"").unwrap()..];
    // Only the reworks open, and the feedback is escaped.
    assert_eq!(runs.matches("<details>").count(), 2, "{runs}");
    assert!(
        runs.contains("### Review by maint\nRename &lt;it&gt;."),
        "{runs}"
    );
    assert!(
        runs.contains("Not recorded") && runs.contains("It was made of: ci."),
        "{runs}"
    );
    assert!(runs.contains(r#"<div class="row">"#), "{runs}");
}

/// An app with the project `demo` and one pending suggestion for it.
fn app_with_suggestion() -> App {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("work/suggestions")).unwrap();
    fs::create_dir_all(dir.path().join("spec/demo")).unwrap();
    fs::create_dir_all(dir.path().join("no-clis")).unwrap();
    fs::write(
        dir.path().join("work/suggestions/demo.json"),
        r#"{"next_id": 1, "versions": [], "suggestions": [{
            "id": 1, "item": "a.txt", "failure": "agent", "error": "tests failed",
            "text": "Run the tests before committing.", "created_at": 1700000000,
            "status": "pending"}]}"#,
    )
    .unwrap();
    let settings = Settings {
        cli_dir: Some(dir.path().join("no-clis")),
        projects: vec![worker_pool::Project::new("demo", "spec/demo", "repo")],
        ..Settings::default()
    };
    settings.save(dir.path()).unwrap();
    let state = AppState::new(dir.path(), PORT).unwrap();
    App { dir, state }
}

#[tokio::test]
async fn suggestions_are_shown_and_accepted_into_the_notes_file() {
    let app = app_with_suggestion();
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("Run the tests before committing."), "{page}");
    assert!(page.contains("tests failed"), "{page}");
    for button in ["Accept", "Reject", "Comment", "Ask the agent to evaluate"] {
        assert!(page.contains(button), "{button}");
    }

    assert_eq!(
        app.post("/suggestions/accept", "project=demo&id=1").await,
        StatusCode::SEE_OTHER
    );
    let notes = fs::read_to_string(app.dir.path().join("spec/demo/AGENT-NOTES.md")).unwrap();
    assert!(
        notes.contains("- Run the tests before committing."),
        "{notes}"
    );
    let (_, page) = app.get("/suggestions").await;
    assert!(
        page.contains("Added suggestion 1 to the demo notes"),
        "{page}"
    );
    assert!(!page.contains(r#"<p class="text">"#), "{page}");

    // The history lists the versions, and a revert empties the file again.
    let (status, history) = app.get("/notes?project=demo").await;
    assert_eq!(status, StatusCode::OK);
    assert!(history.contains("accepted suggestion 1") && history.contains("current"));
    assert_eq!(
        app.post("/notes/revert", "project=demo&version=1").await,
        StatusCode::SEE_OTHER
    );
    let notes = fs::read_to_string(app.dir.path().join("spec/demo/AGENT-NOTES.md")).unwrap();
    assert_eq!(notes, "");
    let (_, history) = app.get("/notes?project=demo").await;
    assert!(history.contains("reverted to version 1"), "{history}");
}

#[tokio::test]
async fn compacting_needs_notes_and_offers_the_button_once_there_is_history() {
    let app = app_with_suggestion();
    let (_, page) = app.get("/suggestions").await;
    assert!(!page.contains("Compact notes"), "{page}");

    app.post("/suggestions/accept", "project=demo&id=1").await;
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("Compact notes"), "{page}");

    // The test has no agent to run, so only the refusal can be seen.
    app.post("/notes/revert", "project=demo&version=1").await;
    assert_eq!(
        app.post("/notes/compact", "project=demo").await,
        StatusCode::SEE_OTHER
    );
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("the notes file is empty"), "{page}");
}

#[tokio::test]
async fn rejected_suggestions_are_listed_and_can_be_restored() {
    let app = app_with_suggestion();
    app.post("/suggestions/reject", "project=demo&id=1").await;
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("Rejected (1), kept for 14 days"), "{page}");
    assert!(page.contains("Restore"));

    app.post("/suggestions/restore", "project=demo&id=1").await;
    let (_, page) = app.get("/suggestions").await;
    assert!(!page.contains("Rejected ("), "{page}");
}

#[tokio::test]
async fn a_comment_can_be_added_to_the_suggestion() {
    let app = app_with_suggestion();
    app.post(
        "/suggestions/comment",
        "project=demo&id=1&mode=add&comment=%20",
    )
    .await;
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("Write a comment first."), "{page}");

    app.post(
        "/suggestions/comment",
        "project=demo&id=1&mode=add&comment=Only+the+changed+crates.",
    )
    .await;
    let notes = fs::read_to_string(app.dir.path().join("spec/demo/AGENT-NOTES.md")).unwrap();
    assert!(
        notes.contains("- Run the tests before committing.\n  Only the changed crates.\n"),
        "{notes}"
    );
}

#[tokio::test]
async fn retention_is_saved_and_clamped() {
    let app = app();
    app.post("/settings/suggestion-retention", "days=30").await;
    assert_eq!(app.saved().suggestion_retention_days, 30);
    app.post("/settings/suggestion-retention", "days=0").await;
    assert_eq!(app.saved().suggestion_retention_days, 1);
}

#[tokio::test]
async fn following_all_review_comments_is_saved() {
    let app = app();
    assert!(!app.saved().follow_all_comments);
    app.post("/settings/review-comments", "follow_all_comments=on")
        .await;
    assert!(app.saved().follow_all_comments);
    app.post("/settings/review-comments", "").await;
    assert!(!app.saved().follow_all_comments);
}

#[tokio::test]
async fn following_ci_logs_is_saved() {
    let app = app();
    assert!(!app.saved().follow_ci_logs);
    app.post("/settings/ci-logs", "follow_ci_logs=on").await;
    assert!(app.saved().follow_ci_logs);
    app.post("/settings/ci-logs", "").await;
    assert!(!app.saved().follow_ci_logs);
}

#[tokio::test]
async fn auto_update_is_off_until_saved_on() {
    let app = app();
    assert!(!app.saved().auto_update);
    app.post("/settings/auto-update", "auto_update=on").await;
    assert!(app.saved().auto_update);
    app.post("/settings/auto-update", "").await;
    assert!(!app.saved().auto_update);
}

#[tokio::test]
async fn project_issue_source_is_saved_and_validated() {
    let app = app();
    fs::create_dir_all(app.dir.path().join("spec/demo")).unwrap();
    init_repo(app.dir.path());
    let base = "name=demo&spec_dir=spec/demo&repo=repo&issues_url=https%3A%2F%2Fgitlab.com%2Fg%2Fp%2Fissues";
    app.post(
        "/settings/projects",
        &format!("{base}&issues_limit=3&issues_order=random&issues_token=+tok+"),
    )
    .await;
    let source = app.saved().projects[0].issues.clone().unwrap();
    assert_eq!(source.url, "https://gitlab.com/g/p/issues");
    assert_eq!(source.limit, 3);
    assert_eq!(source.order, worker_pool::IssueOrder::Random);
    assert_eq!(source.token.as_deref(), Some("tok"));

    // A missing or out-of-range batch size is rejected, keeping the last settings.
    app.post("/settings/projects", &format!("{base}&issues_limit=0"))
        .await;
    assert_eq!(app.saved().projects[0].issues.as_ref().unwrap().limit, 3);

    // Saving without a link turns the source off.
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo",
    )
    .await;
    assert_eq!(app.saved().projects[0].issues, None);
}

#[tokio::test]
async fn claim_order_is_saved() {
    let app = app();
    assert_eq!(
        app.saved().claim_order,
        worker_pool::ClaimOrder::Alphanumeric
    );
    app.post("/settings/claim-order", "order=lifo").await;
    assert_eq!(app.saved().claim_order, worker_pool::ClaimOrder::Lifo);
}

#[tokio::test]
async fn suggestions_have_their_own_page_and_not_a_dashboard_section() {
    let app = app_with_suggestion();
    let (_, dashboard) = app.get("/").await;
    assert!(!dashboard.contains("Run the tests before committing."));
    assert!(dashboard.contains(r#"href="/suggestions""#));
    let (status, page) = app.get("/suggestions").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains(r#"<div id="suggestions" data-live>"#),
        "{page}"
    );
}

/// Writes `count` items, `prefix0`.. `prefixN`, into a project's state directory.
fn write_items(app: &App, state: &str, prefix: &str, count: usize) {
    let dir = app.dir.path().join(format!("work/{state}/demo"));
    fs::create_dir_all(&dir).unwrap();
    for n in 0..count {
        fs::write(dir.join(format!("{prefix}{n}.txt")), "item").unwrap();
    }
}

#[tokio::test]
async fn a_long_group_keeps_its_overflow_behind_a_more_row() {
    let app = app();
    // Items of a project that is set up are on track, not in need of attention.
    fs::create_dir_all(app.dir.path().join("spec/demo")).unwrap();
    init_repo(app.dir.path());
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo",
    )
    .await;
    write_items(&app, "open", "item", 10);
    let (_, page) = app.get("/").await;
    assert!(page.contains("+3 more"), "{page}");
    assert_eq!(page.matches(r#" extra" data-text="#).count(), 3, "{page}");
    assert!(page.contains(r#"for="m-open""#), "{page}");

    write_items(&app, "closed", "done", 8);
    let (_, page) = app.get("/").await;
    assert!(
        !page.contains(r#"<label class="rmore rm" for="m-closed""#),
        "eight fit in a group: {page}"
    );
}

#[tokio::test]
async fn held_items_are_never_tucked_away() {
    let app = app();
    write_items(&app, "hold", "stuck", 12);
    let (_, page) = app.get("/").await;
    assert!(!page.contains(r#"class="rmore rm""#), "{page}");
    assert!(page.contains(r#"class="qrow p-demo attn""#), "{page}");
    assert!(page.contains(r#"id="qa""#), "the attention filter: {page}");
}

#[tokio::test]
async fn provider_logos_are_served_from_the_app() {
    let app = app();
    for name in [
        "claude.svg",
        "openai.svg",
        "freebuff.png",
        "openrouter.png",
        "deepseek.png",
        "mistral.svg",
    ] {
        let (status, _) = app.get(&format!("/static/{name}")).await;
        assert_eq!(status, StatusCode::OK, "{name}");
    }
    let (status, _) = app.get("/static/nope.svg").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn settings_are_grouped_into_sections_with_limit_bars() {
    let app = app();
    let (status, page) = app.get("/settings").await;
    assert_eq!(status, StatusCode::OK);
    for section in ["workers", "providers", "limits", "balance", "projects"] {
        assert!(
            page.contains(&format!(r##"href="#s-{section}""##)),
            "{section}"
        );
        assert!(page.contains(&format!(r#"id="s-{section}""#)), "{section}");
    }
    assert_eq!(page.matches(r#"class="range""#).count(), 2, "{page}");
    assert!(page.contains("/static/claude.svg"), "provider logos");
    assert!(
        page.contains(r#"data-warn="warn" data-stop="stop""#),
        "{page}"
    );
    assert!(page.contains(r#"src="/static/limits.js""#), "{page}");
    let (status, script) = app.get("/static/limits.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(script.contains("data-warn") || script.contains("dataset.warn"));
}

#[tokio::test]
async fn a_saved_project_can_be_edited_keeping_its_token() {
    let app = app();
    fs::create_dir_all(app.dir.path().join("spec/demo")).unwrap();
    init_repo(app.dir.path());
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&setup=make&issues_url=https%3A%2F%2Fgitlab.com%2Fg%2Fp%2Fissues&issues_limit=3&issues_token=tok",
    )
    .await;

    // The edit form starts from what is saved, with the name fixed and the token hidden.
    let (_, page) = app.get("/settings").await;
    assert!(page.contains(r#"name="edit""#), "{page}");
    assert!(
        page.contains(r#"name="name" placeholder="phase" value="demo" readonly"#),
        "{page}"
    );
    assert!(page.contains(r#"value="spec/demo""#), "{page}");
    assert!(page.contains(r#"value="make""#), "{page}");
    assert!(page.contains("saved — leave blank to keep"), "{page}");
    assert!(!page.contains("tok\""), "the token is never shown");

    // Saving an edit with the token left blank keeps it; the other fields change.
    app.post(
        "/settings/projects",
        "edit=1&name=demo&spec_dir=spec/demo&repo=repo&setup=make+all&build_jobs=2&issues_url=https%3A%2F%2Fgitlab.com%2Fg%2Fp%2Fissues&issues_limit=5",
    )
    .await;
    let saved = app.saved();
    let project = &saved.projects[0];
    assert_eq!(saved.projects.len(), 1);
    assert_eq!(project.setup.as_deref(), Some("make all"));
    assert_eq!(project.build_jobs, 2);
    let issues = project.issues.as_ref().unwrap();
    assert_eq!((issues.limit, issues.token.as_deref()), (5, Some("tok")));
    let (_, page) = app.get("/settings").await;
    assert!(page.contains("Saved project demo."), "{page}");
}

/// [`app_with_suggestion`], plus one pending research finding for `demo`.
fn app_with_finding() -> App {
    let app = app_with_suggestion();
    let dir = app.dir.path().join("work/research");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("demo.json"),
        r#"{"next_id": 1, "findings": [{
            "id": 1, "title": "Save loses the file", "kind": "bug",
            "detail": "Saving twice drops the first edit.", "evidence": "clicked save twice",
            "found_by": "Anthropic (Claude)", "created_at": 1700000000, "status": "pending"}, {
            "id": 2, "title": "Crash on start", "kind": "reliability", "severity": "critical",
            "detail": "It panics.", "found_by": "Anthropic (Claude)", "created_at": 1700000500,
            "status": "pending"}]}"#,
    )
    .unwrap();
    app
}

#[tokio::test]
async fn a_finding_opens_as_an_issue_then_joins_the_queue_or_not() {
    let mut app = app_with_finding();
    // With no GitHub repository, the button says where to set one.
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("in Settings to open issues\"><svg"), "{page}");
    assert!(!page.contains(r#"action="/research/file""#), "{page}");

    let mut settings = app.saved();
    settings.projects[0].pr = Some(worker_pool::PullRequests {
        push_remote: "origin".into(),
        repo: "up/repo".into(),
        base: "main".into(),
        draft: false,
    });
    settings.save(app.dir.path()).unwrap();
    app.state = AppState::new(app.dir.path(), PORT).unwrap();
    let gh = app.dir.path().join("no-clis/gh");
    fs::write(
        &gh,
        "#!/bin/sh\necho \"$@\" >> \"$(dirname \"$0\")/gh.calls\"\n\
         [ \"$1 $2\" = 'issue create' ] || exit 1\n\
         echo https://github.com/up/repo/issues/12\n",
    )
    .unwrap();
    fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains(r#"action="/research/file""#), "{page}");
    assert!(page.contains("Open it as an issue in up/repo"), "{page}");

    let status = app
        .post(
            "/research/file",
            "project=demo&id=1&comment=Check+autosave.",
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let calls = fs::read_to_string(app.dir.path().join("no-clis/gh.calls")).unwrap();
    assert!(
        calls.contains("--repo up/repo --title Save loses the file"),
        "{calls}"
    );
    assert!(calls.contains("Check autosave."), "{calls}");
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("Opened finding 1 as issue #12"), "{page}");
    assert!(
        page.contains(r#"href="https://github.com/up/repo/issues/12""#),
        "{page}"
    );
    assert!(page.contains("Add to work queue"), "{page}");
    assert!(page.contains("Leave as issue"), "{page}");
    // Nothing is queued yet.
    assert!(!app.dir.path().join("work/open/demo/issue-12.txt").exists());

    app.post("/research/leave-issue", "project=demo&id=1").await;
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("Left as issues (1)"), "{page}");
    assert!(!page.contains("Leave as issue<"), "{page}");

    app.post("/research/queue-issue", "project=demo&id=1").await;
    let text = fs::read_to_string(app.dir.path().join("work/open/demo/issue-12.txt")).unwrap();
    assert!(
        text.starts_with("Resolve issue #12: Save loses the file"),
        "{text}"
    );
    let (_, page) = app.get("/suggestions").await;
    assert!(
        page.contains("now the work item demo/issue-12.txt"),
        "{page}"
    );
    assert!(page.contains("1 made into work items"), "{page}");
    assert!(!page.contains("Left as issues"), "{page}");
}

#[tokio::test]
async fn research_settings_are_saved_from_the_form_and_the_stepper() {
    let app = app_with_suggestion();
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains(r#"action="/research""#), "{page}");
    assert!(page.contains("Research mode is off."), "{page}");

    let status = app
        .post(
            "/research",
            "workers=1&project=demo&instructions=Try+the+login+page.%0D%0A&back=suggestions",
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let research = app.saved().research;
    assert_eq!(research.workers, 1);
    assert_eq!(research.project.as_deref(), Some("demo"));
    assert_eq!(research.instructions, "Try the login page.");
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("Try the login page.</textarea>"), "{page}");
    assert!(page.contains("All 1 workers research"), "{page}");

    // The dashboard's stepper changes the count and keeps the rest.
    let (_, dashboard) = app.get("/").await;
    assert!(dashboard.contains("Fewer research workers"), "{dashboard}");
    app.post("/research", "workers=0").await;
    let research = app.saved().research;
    assert_eq!(research.workers, 0);
    assert_eq!(research.instructions, "Try the login page.");

    app.post("/research", "workers=1&project=nope").await;
    assert_eq!(
        app.saved().research.workers,
        0,
        "an unknown project is refused"
    );
    app.post("/research", "workers=1&project=").await;
    assert_eq!(app.saved().research.project, None);
}

#[tokio::test]
async fn research_limits_are_saved_and_kept_in_range() {
    let app = app_with_suggestion();
    let (_, page) = app.get("/suggestions").await;
    assert!(
        page.contains("Limits: 90 minutes a run, 8 findings a run, 20 waiting at most"),
        "{page}"
    );

    app.post(
        "/research",
        "workers=1&instructions=&time_limit_minutes=0&findings_per_run=3&max_pending=40\
         &failure_pause_minutes=5&idle_pause_minutes=0",
    )
    .await;
    let research = app.saved().research;
    assert_eq!(research.time_limit_minutes, 0);
    assert_eq!(research.findings_per_run, 3);
    assert_eq!(research.max_pending, 40);
    assert_eq!(research.failure_pause_minutes, 5);
    assert_eq!(research.idle_pause_minutes, 0);
    let (_, page) = app.get("/suggestions").await;
    assert!(
        page.contains("Limits: no time limit, 3 findings a run, 40 waiting at most"),
        "{page}"
    );

    app.post("/research", "workers=1&findings_per_run=0").await;
    assert_eq!(app.saved().research.findings_per_run, 3, "out of range");
    let (_, page) = app.get("/suggestions").await;
    assert!(
        page.contains("Findings per run must be from 1 to 50"),
        "{page}"
    );
    // The stepper leaves the limits alone.
    app.post("/research", "workers=0").await;
    assert_eq!(app.saved().research.max_pending, 40);
}

#[tokio::test]
async fn each_project_can_have_a_research_focus_of_its_own() {
    let app = app_with_suggestion();
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains(r#"action="/research/focus""#), "{page}");

    let status = app
        .post("/research/focus", "project=demo&focus=+Try+saving.%0D%0A")
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(app.saved().research.focus_for("demo"), "Try saving.");
    let (_, page) = app.get("/suggestions").await;
    assert!(
        page.contains("Saved the research focus for demo."),
        "{page}"
    );
    assert!(page.contains("Try saving.</textarea>"), "{page}");
    assert!(page.contains("Focus per project (1 set)"), "{page}");

    app.post("/research/focus", "project=nope&focus=x").await;
    assert!(!app.saved().research.focus.contains_key("nope"));
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("there is no project named nope"), "{page}");

    app.post("/research/focus", "project=demo&focus=").await;
    assert!(app.saved().research.focus.is_empty());
}

#[tokio::test]
async fn findings_are_shown_apart_from_suggestions_and_become_work_items() {
    let app = app_with_finding();
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains(r#"<div id="findings" data-live>"#), "{page}");
    let findings_at = page.find("Save loses the file").unwrap();
    let suggestions_at = page.find(r#"<div id="suggestions" data-live>"#).unwrap();
    assert!(findings_at < suggestions_at, "findings come first, apart");
    assert!(page.contains("clicked save twice"), "{page}");
    // The most severe first; one saved without a severity is medium.
    let crash_at = page.find("Crash on start").unwrap();
    assert!(crash_at < findings_at, "most severe first");
    assert!(page.contains(r#"class="tag sev-critical""#), "{page}");
    assert!(page.contains(r#"class="tag sev-medium""#), "{page}");

    assert_eq!(
        app.post("/research/accept", "project=demo&id=1&comment=Add+a+test.")
            .await,
        StatusCode::SEE_OTHER
    );
    let item = app
        .dir
        .path()
        .join("work/open/demo/research-1-save-loses-the-file.txt");
    let body = fs::read_to_string(item).unwrap();
    assert!(
        body.contains("Saving twice drops the first edit."),
        "{body}"
    );
    assert!(body.contains("Add a test."), "{body}");
    assert!(body.contains("(bug, medium severity)"), "{body}");
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("is now the open work item"), "{page}");
    assert!(page.contains("1 made into work items"), "{page}");
}

#[tokio::test]
async fn rejected_findings_are_listed_and_can_be_restored() {
    let app = app_with_finding();
    app.post("/research/reject", "project=demo&id=1").await;
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("Rejected finding 1."), "{page}");
    assert!(page.contains(r#"action="/research/restore""#), "{page}");

    app.post("/research/restore", "project=demo&id=1").await;
    let (_, page) = app.get("/suggestions").await;
    assert!(page.contains("Restored finding 1."), "{page}");
    assert!(page.contains(r#"action="/research/reject""#), "{page}");
}

/// An app with the project `demo`, over a real repository.
async fn app_with_project() -> App {
    let app = app();
    fs::create_dir_all(app.dir.path().join("spec/demo")).unwrap();
    init_repo(app.dir.path());
    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo",
    )
    .await;
    app
}

#[tokio::test]
async fn the_map_page_offers_to_map_a_project() {
    let empty = app();
    let (status, page) = empty.get("/map").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("to map it."), "{page}");

    let app = app_with_project().await;
    let (_, page) = app.get("/map").await;
    assert!(
        page.contains(r#"href="/map" aria-current="page""#),
        "{page}"
    );
    assert!(page.contains("demo has no map yet"), "{page}");
    assert!(page.contains("Map project"), "{page}");
    assert!(page.contains(r#"src="/static/map.js""#), "{page}");
    let (status, _) = app.get("/static/map.js").await;
    assert_eq!(status, StatusCode::OK);

    let (_, body) = app.get("/map.json?project=demo").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["map"], serde_json::Value::Null);
    assert_eq!(json["mapping"], false);
    let (status, _) = app.get("/map.json?project=nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_saved_map_is_served_with_its_pull_requests() {
    let app = app_with_project().await;
    let dir = app.dir.path().join("work/maps/demo");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("map.json"),
        r#"{"commit":"0123456789abcdef","mapped_at":1700000000,"mapped_by":"Anthropic","overview":"All of it.",
            "components":[{"id":"core","name":"Core","paths":["src"],"files":4,"summary":"Does it.","guide":"Mind it.","depends_on":[]}],
            "unmapped":2}"#,
    )
    .unwrap();
    fs::write(
        dir.join("pulls.json"),
        r#"[{"number":3,"title":"fix: it","url":"https://github.com/up/repo/pull/3","state":"open","author":"me","branch":"ai/it","files":["src/a.rs","b"]}]"#,
    )
    .unwrap();

    let (_, page) = app.get("/map?project=demo").await;
    assert!(
        page.contains("1 components, mapped 2023-11-14 22:13 UTC"),
        "{page}"
    );
    assert!(page.contains("<code>0123456789</code>"), "{page}");
    assert!(page.contains("2 files belong to none"), "{page}");
    assert!(page.contains("Update map"), "{page}");

    let (_, body) = app.get("/map.json?project=demo").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["map"]["components"][0]["guide"], "Mind it.");
    let pull = &json["pulls"][0];
    assert_eq!(pull["components"], serde_json::json!(["core"]));
    assert_eq!(pull["unmapped"], 1);
    assert_eq!(pull["from_worker"], true);

    // One that cannot be read can still be drawn anew.
    fs::write(dir.join("map.json"), "{").unwrap();
    let (status, page) = app.get("/map?project=demo").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("The map could not be read"), "{page}");
    assert!(page.contains("Map from scratch"), "{page}");
}

#[tokio::test]
async fn the_versions_of_a_map_are_served_and_exported() {
    let app = app_with_project().await;
    let (status, body) = app.get("/map/history.json?project=demo").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["revisions"], serde_json::json!([]));
    let (status, _) = app.get("/map/history.json?project=nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let dir = app.dir.path().join("work/maps/demo");
    fs::create_dir_all(dir.join("history")).unwrap();
    let version = |at: u32, summary: &str| {
        format!(
            r#"{{"commit":"c{at}","mapped_at":{at},"mapped_by":"Anthropic","overview":"All.","unmapped":0,
                "components":[{{"id":"core","name":"Core","paths":["src"],"files":4,"summary":"{summary}","guide":"","depends_on":[]}}]}}"#
        )
    };
    fs::write(dir.join("history/1.json"), version(1, "Then.")).unwrap();
    fs::write(dir.join("history/2.json"), version(2, "Now.")).unwrap();
    fs::write(dir.join("map.json"), version(2, "Now.")).unwrap();

    let (_, body) = app.get("/map/history.json?project=demo").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["revisions"].as_array().unwrap().len(), 2);
    assert_eq!(json["revisions"][0]["components"], serde_json::json!([0]));
    assert_eq!(json["components"][0]["summary"], "Then.");
    assert_eq!(json["components"][1]["summary"], "Now.");

    let (_, page) = app.get("/map?project=demo").await;
    for file in ["map_history.css", "d3.min.js", "map_history.js"] {
        assert!(page.contains(&format!("/static/{file}")), "{page}");
        let (status, _) = app.get(&format!("/static/{file}")).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (_, _, html) = app.get_raw("/map/export?project=demo&format=html").await;
    let html = String::from_utf8(html).unwrap();
    assert!(html.contains(r#""summary":"Then.""#));
}

#[tokio::test]
async fn mapping_changes_is_saved_and_survives_editing_the_project() {
    let app = app_with_project().await;
    assert!(!app.saved().projects[0].auto_map);
    app.post("/map/auto", "project=demo&on=true").await;
    assert!(app.saved().projects[0].auto_map);
    let (_, page) = app.get("/map").await;
    assert!(page.contains("Mapped again as changes land"), "{page}");

    app.post(
        "/settings/projects",
        "name=demo&spec_dir=spec/demo&repo=repo&build_jobs=8&edit=1",
    )
    .await;
    assert!(app.saved().projects[0].auto_map);
    app.post("/map/auto", "project=demo&on=false").await;
    assert!(!app.saved().projects[0].auto_map);
    app.post("/map/auto", "project=nope&on=true").await;
    let (_, page) = app.get("/map").await;
    assert!(page.contains("No project named nope"), "{page}");
}

#[tokio::test]
async fn a_mapping_run_reports_how_it_went() {
    let app = app_with_project().await;
    app.post("/map/run", "project=nope&afresh=false").await;
    let (_, page) = app.get("/map").await;
    assert!(page.contains("Could not map nope"), "{page}");

    // There is no CLI to run, so the run fails and says so.
    let status = app.post("/map/run", "project=demo&afresh=false").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let mut changes = app.state.pool().subscribe();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while app.state.pool().map("demo").unwrap().mapping {
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let (_, page) = app.get("/map").await;
    assert!(page.contains("The last mapping run went wrong"), "{page}");
    let (_, page) = app.get("/").await;
    assert!(page.contains("Mapping of demo"), "{page}");
}

#[tokio::test]
async fn the_guides_a_run_opened_are_in_the_history() {
    let app = app_with_project().await;
    let open = app.dir.path().join("work/open/demo");
    fs::create_dir_all(&open).unwrap();
    fs::write(open.join("a.txt"), "item").unwrap();
    let turn = r#"{"kind":"turn","project":"demo","item":"a.txt","turn":1,"reason":"first","provider":"anthropic","fallback":false,"started_at":1000,"ended_at":1100,"duration_ms":100000,"agent_ms":90000,"outcome":"failed","metrics":{},"commits":0,"guide":{"commit":"abc","components":["core","ui"]}}"#;
    fs::write(
        app.dir.path().join("work/history.jsonl"),
        format!("{turn}\n"),
    )
    .unwrap();
    let (_, body) = app.get("/history.json").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let guide = &json["items"][0]["records"][0]["guide"];
    assert_eq!(guide["components"], serde_json::json!(["core", "ui"]));
    assert_eq!(json["items"][0]["mapping"], false);
    let (_, page) = app.get("/?item=demo%2Fa.txt").await;
    assert!(page.contains("guided by core, ui"), "{page}");
}

#[tokio::test]
async fn finished_map_can_be_exported_as_html_pdf_and_markdown() {
    let app = app_with_project().await;

    // Without a finished map, the Map page hides Export and /map/export says 404.
    let (_, page) = app.get("/map?project=demo").await;
    assert!(!page.contains("/map/export"), "{page}");
    let (status, _) = app.get("/map/export?project=demo&format=html").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = app.get("/map/export?project=demo&format=pdf").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = app.get("/map/export?project=nope&format=pdf").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = app.get("/map/export?project=demo&format=csv").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = app.get("/map/export?project=demo").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Save a finished map with components, dependencies, guides and a PR.
    let dir = app.dir.path().join("work/maps/demo");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("map.json"),
        r###"{
            "commit": "0123456789abcdef0123456789abcdef01234567",
            "mapped_at": 1700000000,
            "mapped_by": "Anthropic",
            "overview": "A two-crate service.",
            "components": [
                {
                    "id": "api",
                    "name": "Web API",
                    "paths": ["src/api"],
                    "files": 3,
                    "summary": "Handles HTTP requests.",
                    "guide": "## Responsibility\nRoutes traffic to `core`.",
                    "depends_on": [{"on": "core", "why": "Loads state"}]
                },
                {
                    "id": "core",
                    "name": "Core",
                    "paths": ["src/core"],
                    "files": 4,
                    "summary": "Runs the engine.",
                    "guide": "## Testing\nRun `cargo test`.",
                    "depends_on": []
                }
            ],
            "unmapped": 1
        }"###,
    )
    .unwrap();
    fs::write(
        dir.join("pulls.json"),
        r#"[{"number":7,"title":"feat: export","url":"https://github.com/up/repo/pull/7","state":"open","author":"me","branch":"ai/export","files":["src/api/mod.rs"]}]"#,
    )
    .unwrap();

    // Map page now shows the Export menu with links for all formats.
    let (_, page) = app.get("/map?project=demo").await;
    assert!(
        page.contains("/map/export?project=demo&amp;format=html"),
        "{page}"
    );
    assert!(
        page.contains("/map/export?project=demo&amp;format=pdf"),
        "{page}"
    );
    assert!(
        page.contains("/map/export?project=demo&amp;format=markdown"),
        "{page}"
    );

    // HTML export.
    let (status, headers, body) = app.get_raw("/map/export?project=demo&format=html").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "text/html; charset=utf-8"
    );
    assert_eq!(
        headers.get(header::CONTENT_DISPOSITION).unwrap(),
        r#"attachment; filename="demo-map.html""#
    );
    assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(
        headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    let html = String::from_utf8(body).unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("<svg "));
    assert!(html.contains("Web API"));
    assert!(html.contains("A two-crate service."));
    assert!(html.contains("https://github.com/up/repo/pull/7"));

    // PDF export.
    let (status, headers, body) = app.get_raw("/map/export?project=demo&format=pdf").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "application/pdf"
    );
    assert_eq!(
        headers.get(header::CONTENT_DISPOSITION).unwrap(),
        r#"attachment; filename="demo-map.pdf""#
    );
    assert!(body.starts_with(b"%PDF-1.4\n"));
    assert!(body.ends_with(b"%%EOF\n"));
    let pdf_text = String::from_utf8_lossy(&body);
    assert!(pdf_text.contains("(Web API)"));
    assert!(pdf_text.contains("(Core)"));
    assert!(pdf_text.contains("/Type /Outlines"));

    // Markdown export.
    let (status, headers, body) = app.get_raw("/map/export?project=demo&format=md").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "text/markdown; charset=utf-8"
    );
    assert_eq!(
        headers.get(header::CONTENT_DISPOSITION).unwrap(),
        r#"attachment; filename="demo-map.md""#
    );
    let md = String::from_utf8(body).unwrap();
    assert!(md.contains("# demo — Project Map"));
    assert!(md.contains("c_api --> c_core"));

    // Request guard protects /map/export from foreign Host headers.
    let (status, _) = app
        .send(
            Request::get("/map/export?project=demo&format=pdf")
                .header(header::HOST, "evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Corrupted map.json surfaces as 500 rather than panicking.
    fs::write(dir.join("map.json"), "{").unwrap();
    let (status, _) = app.get("/map/export?project=demo&format=pdf").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}
