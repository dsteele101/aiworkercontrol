//! Self-update: when `main` moves on, build it, let the running agents
//! finish, and replace this process with the new build.
//!
//! The app's root must be a git checkout of the app itself. It is only
//! fetched into; builds happen in a worktree of their own under
//! `worktrees/`, so the user's files are never touched. A build from a commit
//! that is not on `main` is left alone, so local work is not replaced.

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::process::Command;
use worker_pool::Activity;

/// How often `main` is looked at.
const CHECK_INTERVAL: Duration = Duration::from_secs(180);
/// How often a waiting update looks for the runs to have finished.
const DRAIN_INTERVAL: Duration = Duration::from_secs(5);
/// The commit this build is from; empty when unknown.
const BUILT_FROM: &str = env!("AIWC_COMMIT");
/// Tells the new process how the old one left the pool.
const RESUME: &str = "AIWC_RESUME";
/// The most of a failed command's output that is logged.
const ERROR_TAIL: usize = 4000;

/// Returns once a new build is ready and no agent is running, with its path.
/// The pool is then draining. Does nothing while Auto-update is off.
pub async fn ready(state: server::AppState) -> PathBuf {
    let mut every = tokio::time::interval(CHECK_INTERVAL);
    // The commit that last failed to build, tried again only once `main`
    // has moved on, and the last error, logged only when it changes.
    let mut failed = None;
    let mut last_error = String::new();
    loop {
        every.tick().await;
        if !state.settings().auto_update {
            continue;
        }
        let checked = async {
            let Some(commit) = newer(state.root(), BUILT_FROM).await? else {
                return Ok(None);
            };
            if failed.as_ref() == Some(&commit) {
                return Ok(None);
            }
            println!("update: main is at {commit}; building it");
            match build(state.root(), &commit).await {
                Ok(binary) => Ok(Some(binary)),
                Err(e) => {
                    failed = Some(commit);
                    Err(e)
                }
            }
        };
        match checked.await {
            Ok(Some(binary)) => {
                if drain(&state).await {
                    return binary;
                }
            }
            Ok(None) => {}
            Err::<_, anyhow::Error>(e) => {
                let error = format!("{e:#}");
                if error != last_error {
                    eprintln!("update: {error}");
                    last_error = error;
                }
            }
        }
    }
}

/// Drains the pool, warning of the restart to come. `false` if Auto-update
/// was turned off while waiting, and the pool carries on.
async fn drain(state: &server::AppState) -> bool {
    let pool = state.pool();
    pool.set_draining(true);
    eprintln!("update: WARNING: the app will restart into the new build once running work is done");
    let mut waiting = None;
    loop {
        if !state.settings().auto_update {
            println!("update: Auto-update was turned off; not restarting");
            pool.set_draining(false);
            return false;
        }
        if pool.is_idle() {
            eprintln!("update: WARNING: restarting now");
            return true;
        }
        let busy = pool
            .snapshot()
            .workers
            .iter()
            .filter(|w| matches!(w.activity, Activity::Working(_)))
            .count();
        if waiting != Some(busy) {
            println!("update: waiting for running work to finish (busy workers: {busy})");
            waiting = Some(busy);
        }
        tokio::time::sleep(DRAIN_INTERVAL).await;
    }
}

/// The head of `origin/main`, if it is ahead of `built`.
async fn newer(root: &Path, built: &str) -> anyhow::Result<Option<String>> {
    git(root, &["fetch", "--quiet", "origin", "main"]).await?;
    let head = git(root, &["rev-parse", "FETCH_HEAD"]).await?;
    if head == built {
        return Ok(None);
    }
    if built.is_empty()
        || git(root, &["merge-base", "--is-ancestor", built, &head])
            .await
            .is_err()
    {
        bail!("not updating: this build is from a commit that is not on main");
    }
    Ok(Some(head))
}

/// Builds `commit` and checks that the result launches.
async fn build(root: &Path, commit: &str) -> anyhow::Result<PathBuf> {
    let dir = root.join("worktrees/.update");
    if dir.join(".git").exists() {
        git(
            &dir,
            &["checkout", "--quiet", "--force", "--detach", commit],
        )
        .await?;
    } else {
        let path = dir.to_str().context("the root's path is not UTF-8")?;
        git(
            root,
            &[
                "worktree", "add", "--quiet", "--force", "--detach", path, commit,
            ],
        )
        .await?;
    }
    let target = dir.join("target");
    run(Command::new("cargo")
        .args(["build", "--release", "--locked", "--bin", "aiworkercontrol"])
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(&dir))
    .await
    .with_context(|| format!("building {commit}"))?;
    let binary = target.join("release/aiworkercontrol");
    run(Command::new(&binary).arg("--help"))
        .await
        .with_context(|| format!("the build of {commit} does not launch"))?;
    Ok(binary)
}

async fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    run(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0"))
    .await
}

/// Runs `command` and returns what it printed, trimmed.
async fn run(command: &mut Command) -> anyhow::Result<String> {
    let program = command
        .as_std()
        .get_program()
        .to_string_lossy()
        .into_owned();
    let out = command
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        let error = String::from_utf8_lossy(&out.stderr);
        let skip = error.chars().count().saturating_sub(ERROR_TAIL);
        let tail: String = error.chars().skip(skip).collect();
        bail!("{program} failed ({}): {}", out.status, tail.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Replaces this process with `binary`, given the same arguments, and tells
/// it how the pool was left. Returns only if that fails.
pub fn restart(binary: &Path, running: bool, intake: bool) -> std::io::Error {
    std::process::Command::new(binary)
        .args(std::env::args_os().skip(1))
        .env(RESUME, resume_value(std::process::id(), running, intake))
        .exec()
}

/// Puts the pool back as the process this one replaced had it. Must be
/// called inside a Tokio runtime.
pub fn resume(state: &server::AppState) {
    let value = std::env::var(RESUME).unwrap_or_default();
    let Some((running, intake)) = resumed(&value, std::process::id()) else {
        return;
    };
    println!("update: now running {BUILT_FROM}");
    state.pool().set_intake(intake);
    if running {
        state.pool().start();
    }
}

fn resume_value(pid: u32, running: bool, intake: bool) -> String {
    format!("{pid}:{running}:{intake}")
}

/// `running` and `intake` from `value`, if it was meant for process `pid`.
/// A restart keeps the process id, so a copy of the app started by an agent,
/// which inherits the variable, does not start its workers.
fn resumed(value: &str, pid: u32) -> Option<(bool, bool)> {
    let mut parts = value.split(':');
    if parts.next()?.parse::<u32>().ok()? != pid {
        return None;
    }
    let running = parts.next()?.parse().ok()?;
    let intake = parts.next()?.parse().ok()?;
    Some((running, intake))
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::panic_in_result_fn)]

    use super::*;

    #[test]
    fn the_pool_is_resumed_only_by_the_process_restarted() {
        let value = resume_value(7, true, false);
        assert_eq!(resumed(&value, 7), Some((true, false)));
        assert_eq!(resumed(&value, 8), None);
        assert_eq!(resumed("", 7), None);
    }

    async fn commit(dir: &Path, message: &str) -> String {
        let args = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            message,
        ];
        git(dir, &args).await.unwrap();
        git(dir, &["rev-parse", "HEAD"]).await.unwrap()
    }

    #[tokio::test]
    async fn only_a_main_ahead_of_the_build_is_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]).await.unwrap();
        let first = commit(&origin, "one").await;
        git(dir.path(), &["clone", "-q", "origin", "app"])
            .await
            .unwrap();
        let app = dir.path().join("app");
        assert_eq!(newer(&app, &first).await.unwrap(), None);

        let second = commit(&origin, "two").await;
        assert_eq!(newer(&app, &first).await.unwrap(), Some(second));

        let local = commit(&app, "local work").await;
        assert!(newer(&app, &local).await.is_err());
        assert!(newer(&app, "").await.is_err());
    }
}
