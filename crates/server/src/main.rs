//! `aiworkercontrol`: serves the dashboard on the loopback interface.
//!
//! ```text
//! aiworkercontrol [--root DIR] [--port PORT]
//! ```
//!
//! `--root` is the directory holding `work/`, `spec/` and
//! `aiworkercontrol.toml` (default: the current directory); `--port`
//! defaults to 8787.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Context, bail};

mod shutdown;
mod update;

const DEFAULT_PORT: u16 = 8787;
/// How often the pull requests of items in review are checked.
const REVIEW_INTERVAL: std::time::Duration = std::time::Duration::from_secs(180);
/// How often merged worktrees are looked for.
const CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);
/// How often providers that can report plan usage between runs are asked.
const USAGE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

/// How often projects' issue sources are asked for issues to top up the queue.
const ISSUES_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

/// How often projects are looked at for changes to map.
const MAP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

fn main() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Runtime::new().context("starting the runtime")?;
    let restart = runtime.block_on(serve())?;
    // Dropping the runtime drops every worker's run, which stops each agent's
    // whole process group. Items left in progress go back to open on the next
    // start.
    drop(runtime);
    match restart {
        Some(Restart {
            binary,
            running,
            intake,
        }) => Err(update::restart(&binary, running, intake))
            .with_context(|| format!("restarting as {}", binary.display())),
        None => Ok(()),
    }
}

/// A new build to replace this process with, and how to leave the pool.
struct Restart {
    binary: PathBuf,
    running: bool,
    intake: bool,
}

/// Serves the dashboard until the user stops the app, or a new build is
/// ready to take over.
async fn serve() -> anyhow::Result<Option<Restart>> {
    let (root, port) = parse_args(std::env::args().skip(1))?;
    let root =
        std::path::absolute(&root).with_context(|| format!("resolving {}", root.display()))?;
    if !root.join("work").is_dir() {
        bail!("{} has no work/ directory; pass --root", root.display());
    }

    let state = server::AppState::new(&root, port)?;
    // Loopback only: the app runs agents with shell access and holds API keys.
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    println!(
        "AI Worker Control: http://{addr}/ (root {})",
        root.display()
    );
    tokio::spawn(backfill_history(state.clone()));
    tokio::spawn(clean_up_merged(state.clone()));
    tokio::spawn(watch_reviews(state.clone()));
    tokio::spawn(refresh_usage(state.clone()));
    tokio::spawn(import_issues(state.clone()));
    tokio::spawn(map_changes(state.clone()));
    update::resume(&state);
    let (restart_to, restart) = tokio::sync::oneshot::channel();
    let updates = state.clone();
    let stopped = async move {
        tokio::select! {
            () = stop_requested() => {}
            binary = update::ready(updates.clone()) => {
                // Read last, so a Start or Stop clicked while draining counts.
                let pool = updates.pool().snapshot();
                let _ = restart_to.send(Restart {
                    binary,
                    running: pool.running,
                    intake: pool.intake,
                });
            }
        }
    };
    axum::serve(listener, server::router(state))
        .with_graceful_shutdown(stopped)
        .await?;
    Ok(restart.await.ok())
}

/// Resolves when the user stops the app with Ctrl-C or SIGTERM, so it exits
/// normally and its agents are stopped rather than left running unsupervised.
async fn stop_requested() {
    shutdown::requested().await;
    println!("shutting down: stopping agents");
}

/// Every few minutes, checks the pull requests of items in review: merged
/// ones close, closed ones hold, and requested changes or failing CI queue a
/// rework for the next free worker.
async fn watch_reviews(state: server::AppState) {
    let mut every = tokio::time::interval(REVIEW_INTERVAL);
    loop {
        every.tick().await;
        match state.pool().check_reviews().await {
            Ok(changes) => {
                for (item, change) in changes {
                    println!("review of {item}: {change:?}");
                }
            }
            Err(e) => eprintln!("review watcher: {e}"),
        }
    }
}

/// Every few minutes, asks providers that report plan usage between runs
/// (Antigravity) for it, so the limits see usage spent elsewhere too.
async fn refresh_usage(state: server::AppState) {
    let mut every = tokio::time::interval(USAGE_INTERVAL);
    loop {
        every.tick().await;
        for e in state.pool().refresh_usage().await {
            eprintln!("usage: {e}");
        }
    }
}

/// Every few minutes, tops the queue up with issues from the projects' issue
/// sources.
async fn import_issues(state: server::AppState) {
    let mut every = tokio::time::interval(ISSUES_INTERVAL);
    loop {
        every.tick().await;
        let (items, errors) = state.pool().import_issues().await;
        for item in items {
            println!("imported issue as {item}");
        }
        for e in errors {
            eprintln!("issues: {e}");
        }
    }
}

/// Every few minutes, has projects that ask for it mapped again if their base
/// has moved on, and reads mapped projects' latest pull requests.
async fn map_changes(state: server::AppState) {
    let mut every = tokio::time::interval(MAP_INTERVAL);
    loop {
        every.tick().await;
        for e in state.pool().map_changes().await {
            eprintln!("map: {e}");
        }
    }
}

/// Fills the work history in once, at start-up, for runs made before it was
/// kept. Reading the agents' logs can take a moment, so it is off the
/// runtime's threads.
async fn backfill_history(state: server::AppState) {
    let pool = state.pool().clone();
    match tokio::task::spawn_blocking(move || pool.backfill_history()).await {
        Ok(Ok(0)) => {}
        Ok(Ok(runs)) => println!("work history: filled in {runs} earlier runs"),
        Ok(Err(e)) => eprintln!("work history: {e}"),
        Err(e) => eprintln!("work history: {e}"),
    }
}

/// Every few minutes, frees the worktrees of closed items whose branches
/// have been merged.
async fn clean_up_merged(state: server::AppState) {
    let mut every = tokio::time::interval(CLEANUP_INTERVAL);
    loop {
        every.tick().await;
        match state.pool().clean_up_merged().await {
            Ok(items) => {
                for item in items {
                    println!("cleaned up merged {item}");
                }
            }
            Err(e) => eprintln!("worktree cleanup: {e}"),
        }
    }
}

fn parse_args(mut args: impl Iterator<Item = String>) -> anyhow::Result<(PathBuf, u16)> {
    let mut root = PathBuf::from(".");
    let mut port = DEFAULT_PORT;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = args.next().context("--root needs a directory")?.into(),
            "--port" => {
                port = args
                    .next()
                    .context("--port needs a number")?
                    .parse()
                    .context("--port needs a number")?;
            }
            "-h" | "--help" => {
                println!("usage: aiworkercontrol [--root DIR] [--port PORT]");
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}; see --help"),
        }
    }
    Ok((root, port))
}
