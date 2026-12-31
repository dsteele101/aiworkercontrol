//! The few git operations a worker needs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use tokio::process::Command;

use crate::PoolError;

/// One lock per repository, by its common git directory, which its
/// worktrees share: fetches into one repository take turns, because two
/// fetches updating the same remote-tracking ref at once fail to lock it.
static FETCH_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// The fetch lock of the repository `dir` (the repository or one of its
/// worktrees) is in.
async fn fetch_lock(dir: &Path) -> Arc<tokio::sync::Mutex<()>> {
    let common = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    .map(|out| PathBuf::from(out.trim()))
    .unwrap_or_else(|_| dir.to_path_buf());
    let mut locks = FETCH_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(locks.entry(common).or_default())
}

/// Checks out a fresh worktree of `repo` at `path` on `branch`, reset to
/// `base`, which is first brought up to date with its remote (see
/// [`fetch_base`]). A worktree left at `path` by an earlier, failed attempt
/// is removed first.
pub(crate) async fn prepare_worktree(
    repo: &Path,
    base: &str,
    path: &Path,
    branch: &str,
) -> Result<(), PoolError> {
    fetch_base(repo, base).await?;
    remove_worktree(repo, path).await?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(PoolError::io("create", parent))?;
    }
    let path = path.to_string_lossy();
    git(repo, &["worktree", "add", "-B", branch, &path, base])
        .await
        .map(drop)
}

/// Checks out a fresh worktree of `repo` at `path` with a detached head at
/// `base`, first brought up to date with its remote (see [`fetch_base`]),
/// for work that is never committed. A worktree left at `path` by an earlier
/// run is removed first.
pub(crate) async fn prepare_scratch_worktree(
    repo: &Path,
    base: &str,
    path: &Path,
) -> Result<(), PoolError> {
    fetch_base(repo, base).await?;
    remove_worktree(repo, path).await?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(PoolError::io("create", parent))?;
    }
    let path = path.to_string_lossy();
    git(repo, &["worktree", "add", "--detach", &path, base])
        .await
        .map(drop)
}

/// Brings `base` up to date when it names a branch of one of `repo`'s remotes
/// (`origin/main`), so an item starts from that remote's current tip rather
/// than from wherever the last fetch left it. A base that is not one (`main`,
/// a tag, a commit) is left alone. A failed fetch is an error: starting on a
/// stale base is what this exists to prevent. Workers starting at once,
/// such as research workers when the pool starts, fetch one at a time.
async fn fetch_base(repo: &Path, base: &str) -> Result<(), PoolError> {
    let Some((remote, branch)) = base.split_once('/') else {
        return Ok(());
    };
    if !git(repo, &["remote"]).await?.lines().any(|r| r == remote) {
        return Ok(());
    }
    let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
    let lock = fetch_lock(repo).await;
    let _turn = lock.lock().await;
    git(repo, &["fetch", "--quiet", remote, &refspec])
        .await
        .map(drop)
}

/// What bringing a branch up to its base did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseMerge {
    /// The branch already had everything on the base.
    UpToDate,
    /// The base's new commits were merged in.
    Merged,
    /// The base conflicts with the branch; nothing was changed.
    Conflict,
}

/// Merges `base`, first brought up to date with its remote (see
/// [`fetch_base`]), into the worktree's branch. A merge, not a rebase, so a
/// branch that is already under review keeps the commits that were read. A
/// conflict is aborted, leaving the branch as it was.
pub(crate) async fn merge_base(worktree: &Path, base: &str) -> Result<BaseMerge, PoolError> {
    fetch_base(worktree, base).await?;
    if check(worktree, &["merge-base", "--is-ancestor", base, "HEAD"]).await? {
        return Ok(BaseMerge::UpToDate);
    }
    if merge(worktree, base, &merge_message(base)).await? {
        Ok(BaseMerge::Merged)
    } else {
        Ok(BaseMerge::Conflict)
    }
}

/// Merges `commit` into the worktree's branch. Returns `false`, leaving the
/// branch as it was, when they conflict.
async fn merge(worktree: &Path, commit: &str, message: &str) -> Result<bool, PoolError> {
    let args = ["merge", "--no-edit", "-m", message, commit];
    let output = run(worktree, &args).await?;
    if output.status.success() {
        return Ok(true);
    }
    // No merge to abort means it failed for another reason, such as
    // uncommitted changes in the way: report that rather than a conflict.
    if run(worktree, &["merge", "--abort"]).await?.status.success() {
        Ok(false)
    } else {
        Err(failed(&args, &output))
    }
}

/// The message [`merge_base`] gives its merge commits.
fn merge_message(base: &str) -> String {
    format!("chore: merge {base}")
}

/// The message [`merge_fetched`] gives its merge commits.
const FETCHED_MERGE_MESSAGE: &str = "chore: merge the pull request's branch";

/// Whether all the worktree's branch has that neither `since` nor `base` does
/// is merges [`merge_base`] and [`merge_fetched`] made, such as one left by an
/// earlier run that added nothing to it.
pub(crate) async fn only_own_merges(
    worktree: &Path,
    since: &str,
    base: &str,
) -> Result<bool, PoolError> {
    let message = merge_message(base);
    let args = ["log", "--format=%s", "HEAD", "--not", since, base];
    let subjects = git(worktree, &args).await?;
    Ok(subjects
        .lines()
        .all(|subject| subject == message || subject == FETCHED_MERGE_MESSAGE))
}

/// Removes the worktree at `path` if there is one, discarding anything
/// uncommitted in it, and forgets any worktree whose folder is gone.
/// Returns whether a worktree folder was removed.
pub(crate) async fn remove_worktree(repo: &Path, path: &Path) -> Result<bool, PoolError> {
    let existed = path.exists();
    if existed {
        let path = path.to_string_lossy();
        git(repo, &["worktree", "remove", "--force", &path]).await?;
    }
    git(repo, &["worktree", "prune"]).await?;
    Ok(existed)
}

/// Whether `repo` has a local branch named `branch`.
pub(crate) async fn branch_exists(repo: &Path, branch: &str) -> Result<bool, PoolError> {
    let reference = format!("refs/heads/{branch}");
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show-ref", "--verify", "--quiet", &reference])
        .status()
        .await
        .map_err(|source| PoolError::Spawn {
            program: "git".into(),
            source,
        })?;
    Ok(status.success())
}

/// Whether every commit on `branch` is in `base`, either itself (a merge or
/// fast-forward) or as an identical change (a rebase or cherry-pick). A
/// squash of several commits is not recognized.
pub(crate) async fn is_merged(repo: &Path, base: &str, branch: &str) -> Result<bool, PoolError> {
    let out = git(repo, &["cherry", base, branch]).await?;
    Ok(!out.lines().any(|line| line.starts_with('+')))
}

/// Deletes `branch`. Callers check [`is_merged`] first: `git branch -d`
/// would judge against the repo's current branch rather than the base.
pub(crate) async fn delete_branch(repo: &Path, branch: &str) -> Result<(), PoolError> {
    git(repo, &["branch", "-D", branch]).await.map(drop)
}

/// The fetch URL of `remote` in `repo`.
pub(crate) async fn remote_url(repo: &Path, remote: &str) -> Result<String, PoolError> {
    Ok(git(repo, &["remote", "get-url", remote])
        .await?
        .trim()
        .to_string())
}

/// Pushes `branch` from `worktree` to `remote`, replacing what is there:
/// `ai/*` branches belong to the app, and a retry rewrites them.
pub(crate) async fn push(worktree: &Path, remote: &str, branch: &str) -> Result<(), PoolError> {
    let refspec = format!("{branch}:refs/heads/{branch}");
    git(worktree, &["push", "--force", remote, &refspec])
        .await
        .map(drop)
}

/// Pushes `branch` from `worktree` to `remote_branch` on `remote` without
/// replacing anything: it is refused if the remote branch has commits the
/// worktree lacks.
pub(crate) async fn push_ahead(
    worktree: &Path,
    remote: &str,
    branch: &str,
    remote_branch: &str,
) -> Result<(), PoolError> {
    let refspec = format!("{branch}:refs/heads/{remote_branch}");
    git(worktree, &["push", remote, &refspec]).await.map(drop)
}

/// The URL `remote` is pushed to, which is also where an imported pull
/// request's branch is read from: the place it will be pushed back to.
pub(crate) async fn push_url(repo: &Path, remote: &str) -> Result<String, PoolError> {
    Ok(git(repo, &["remote", "get-url", "--push", remote])
        .await?
        .trim()
        .to_string())
}

/// Fetches `remote_branch` from `source` (a remote or URL) into the local
/// `branch`, replacing it. `branch` must not be checked out.
pub(crate) async fn fetch_into(
    repo: &Path,
    source: &str,
    remote_branch: &str,
    branch: &str,
) -> Result<(), PoolError> {
    let refspec = format!("+refs/heads/{remote_branch}:refs/heads/{branch}");
    git(repo, &["fetch", source, &refspec]).await.map(drop)
}

/// Brings the worktree's branch up to `remote_branch` at `source` (a remote
/// or URL), which must contain it: the remote may have moved on since the
/// branch was last fetched.
pub(crate) async fn fast_forward(
    worktree: &Path,
    source: &str,
    remote_branch: &str,
) -> Result<(), PoolError> {
    fetch(worktree, source, remote_branch).await?;
    git(worktree, &["merge", "--ff-only", "FETCH_HEAD"])
        .await
        .map(drop)
}

/// Fetches `remote_branch` from `source` (a remote or URL) into the
/// worktree's `FETCH_HEAD`.
pub(crate) async fn fetch(
    worktree: &Path,
    source: &str,
    remote_branch: &str,
) -> Result<(), PoolError> {
    git(worktree, &["fetch", source, remote_branch])
        .await
        .map(drop)
}

/// Merges what was last fetched into the worktree's branch, fast-forwarding
/// it when it has nothing the fetched one lacks. A merge, not a rebase: the
/// branch may hold a merge of its base, and a rebase would copy every one of
/// the base's commits onto the fetched branch. Returns `false`, leaving the
/// branch as it was, when they conflict.
pub(crate) async fn merge_fetched(worktree: &Path) -> Result<bool, PoolError> {
    merge(worktree, "FETCH_HEAD", FETCHED_MERGE_MESSAGE).await
}

/// Whether the worktree's `HEAD` is, or descends from, `commit`. A commit
/// the repository does not have is not contained.
pub(crate) async fn contains(worktree: &Path, commit: &str) -> Result<bool, PoolError> {
    let object = format!("{commit}^{{commit}}");
    Ok(
        check(worktree, &["rev-parse", "--verify", "--quiet", &object]).await?
            && check(worktree, &["merge-base", "--is-ancestor", commit, "HEAD"]).await?,
    )
}

/// Commits nothing on the worktree's branch, to give it a new head.
pub(crate) async fn commit_empty(worktree: &Path, message: &str) -> Result<(), PoolError> {
    git(worktree, &["commit", "--allow-empty", "-m", message])
        .await
        .map(drop)
}

/// Makes sure the worktree at `path` exists, checking out the existing
/// `branch` there if it does not. Returns whether it had to be created.
pub(crate) async fn ensure_worktree(
    repo: &Path,
    path: &Path,
    branch: &str,
) -> Result<bool, PoolError> {
    if path.exists() {
        return Ok(false);
    }
    git(repo, &["worktree", "prune"]).await?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(PoolError::io("create", parent))?;
    }
    let path = path.to_string_lossy();
    git(repo, &["worktree", "add", &path, branch]).await?;
    Ok(true)
}

/// The commit the worktree has checked out.
pub(crate) async fn head(worktree: &Path) -> Result<String, PoolError> {
    Ok(git(worktree, &["rev-parse", "HEAD"])
        .await?
        .trim()
        .to_string())
}

/// The commit `base` is at, once brought up to date with its remote (see
/// [`fetch_base`]).
pub(crate) async fn base_head(repo: &Path, base: &str) -> Result<String, PoolError> {
    fetch_base(repo, base).await?;
    let commit = format!("{base}^{{commit}}");
    Ok(git(repo, &["rev-parse", "--verify", &commit])
        .await?
        .trim()
        .to_string())
}

/// The files the worktree's `HEAD` holds, relative to its root.
pub(crate) async fn files(worktree: &Path) -> Result<Vec<String>, PoolError> {
    let args = ["ls-tree", "-r", "-z", "--name-only", "HEAD"];
    Ok(names(&git(worktree, &args).await?))
}

/// The files that differ between `commit` and the worktree's `HEAD`,
/// relative to its root; a renamed one under both names.
pub(crate) async fn changed_files(worktree: &Path, commit: &str) -> Result<Vec<String>, PoolError> {
    let range = format!("{commit}..HEAD");
    let args = ["diff", "--name-only", "--no-renames", "-z", &range];
    Ok(names(&git(worktree, &args).await?))
}

/// The names in git's `-z` output.
fn names(out: &str) -> Vec<String> {
    out.split('\0')
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect()
}

/// The commits on the worktree's branch that `base` does not have, newest
/// first, as `<short hash> <subject>`.
pub(crate) async fn commits_since(worktree: &Path, base: &str) -> Result<Vec<String>, PoolError> {
    let range = format!("{base}..HEAD");
    let out = git(worktree, &["log", "--format=%h %s", &range]).await?;
    Ok(out.lines().map(str::to_string).collect())
}

/// The commits on the worktree's branch that neither `base` nor any remote
/// other than `own_remote` has, newest first, as `<short hash> <subject>`:
/// the branch's own work, without upstream commits an agent brought onto it
/// by catching up with a remote. Commits on `own_remote`, where the app
/// pushes its branches, still count.
pub(crate) async fn own_commits(
    worktree: &Path,
    base: &str,
    own_remote: Option<&str>,
) -> Result<Vec<String>, PoolError> {
    let exclude = own_remote.map(|remote| format!("--exclude={remote}/*"));
    let mut args = vec!["log", "--format=%h %s", "HEAD", "--not", base];
    args.extend(exclude.as_deref());
    args.push("--remotes");
    let out = git(worktree, &args).await?;
    Ok(out.lines().map(str::to_string).collect())
}

/// How many paths in the worktree have changes that are not committed,
/// untracked files included.
pub(crate) async fn uncommitted(worktree: &Path) -> Result<usize, PoolError> {
    let out = git(worktree, &["status", "--porcelain"]).await?;
    Ok(out.lines().count())
}

/// Whether tracked files in the worktree have changes that are not committed.
/// Untracked files do not count: builds and tests leave some behind.
pub(crate) async fn has_edits(worktree: &Path) -> Result<bool, PoolError> {
    let args = ["status", "--porcelain", "--untracked-files=no"];
    Ok(!git(worktree, &args).await?.trim().is_empty())
}

/// What the worktree's `HEAD` changed since `base`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DiffStat {
    pub added: u64,
    pub removed: u64,
    pub files: u64,
}

/// Lines added and removed, and files touched, between `base` and `HEAD`.
/// Binary files count as touched, with no lines.
pub(crate) async fn diff_stat(worktree: &Path, base: &str) -> Result<DiffStat, PoolError> {
    let range = format!("{base}..HEAD");
    let out = git(worktree, &["diff", "--numstat", &range]).await?;
    let mut stat = DiffStat::default();
    for line in out.lines() {
        let mut cols = line.split('\t');
        stat.added += cols.next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
        stat.removed += cols.next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
        stat.files += 1;
    }
    Ok(stat)
}

/// Makes `dir` a git repository if it is not one, for runs that need no
/// repository but whose CLI refuses to start outside one.
pub(crate) async fn ensure_repo(dir: &Path) -> Result<(), PoolError> {
    if dir.join(".git").exists() {
        return Ok(());
    }
    git(dir, &["init", "-q"]).await.map(|_| ())
}

async fn git(dir: &Path, args: &[&str]) -> Result<String, PoolError> {
    let output = run(dir, args).await?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(failed(args, &output))
    }
}

/// Runs a git command that answers yes (exit 0) or no (exit 1).
async fn check(dir: &Path, args: &[&str]) -> Result<bool, PoolError> {
    let output = run(dir, args).await?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(failed(args, &output)),
    }
}

async fn run(dir: &Path, args: &[&str]) -> Result<std::process::Output, PoolError> {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await
        .map_err(|source| PoolError::Spawn {
            program: "git".into(),
            source,
        })
}

fn failed(args: &[&str], output: &std::process::Output) -> PoolError {
    PoolError::Git {
        args: args.join(" "),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// An `upstream` repo with one commit on `main`, and a `repo` cloned from it.
    fn clone_of_upstream(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let (upstream, repo) = (root.join("upstream"), root.join("repo"));
        std::fs::create_dir(&upstream).unwrap();
        sh(&upstream, &["init", "-q", "-b", "main"]);
        sh(&upstream, &["commit", "-q", "--allow-empty", "-m", "first"]);
        sh(
            root,
            &[
                "clone",
                "-q",
                upstream.to_str().unwrap(),
                repo.to_str().unwrap(),
            ],
        );
        (upstream, repo)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fetches_into_one_repository_take_turns() {
        let dir = tempfile::tempdir().unwrap();
        let (upstream, repo) = clone_of_upstream(dir.path());
        for round in 0..5 {
            sh(
                &upstream,
                &["commit", "-q", "--allow-empty", "-m", &format!("r{round}")],
            );
            // From the repository and from one of its worktrees, all at once.
            let worktree = dir.path().join(format!("wt{round}"));
            sh(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--detach",
                    worktree.to_str().unwrap(),
                ],
            );
            let fetches: Vec<_> = (0..8)
                .map(|i| {
                    let at = if i % 2 == 0 {
                        repo.clone()
                    } else {
                        worktree.clone()
                    };
                    tokio::spawn(async move { fetch_base(&at, "origin/main").await })
                })
                .collect();
            for fetch in fetches {
                fetch.await.unwrap().unwrap();
            }
        }
        assert_eq!(
            sh(&repo, &["rev-parse", "origin/main"]),
            sh(&upstream, &["rev-parse", "main"])
        );
        // Both lead to the same lock.
        let worktree = dir.path().join("wt0");
        assert!(Arc::ptr_eq(
            &fetch_lock(&repo).await,
            &fetch_lock(&worktree).await
        ));
    }

    #[tokio::test]
    async fn a_remote_base_is_fetched_before_the_worktree_is_cut() {
        let dir = tempfile::tempdir().unwrap();
        let (upstream, repo) = clone_of_upstream(dir.path());
        sh(
            &upstream,
            &["commit", "-q", "--allow-empty", "-m", "second"],
        );
        let tip = sh(&upstream, &["rev-parse", "main"]);
        assert_ne!(
            sh(&repo, &["rev-parse", "origin/main"]),
            tip,
            "starts stale"
        );

        let path = dir.path().join("wt");
        prepare_worktree(&repo, "origin/main", &path, "ai/item")
            .await
            .unwrap();

        assert_eq!(sh(&path, &["rev-parse", "HEAD"]), tip);
    }

    #[tokio::test]
    async fn a_local_base_is_used_as_it_is_without_touching_the_remote() {
        let dir = tempfile::tempdir().unwrap();
        let (upstream, repo) = clone_of_upstream(dir.path());
        let local = sh(&repo, &["rev-parse", "main"]);
        sh(
            &upstream,
            &["commit", "-q", "--allow-empty", "-m", "second"],
        );
        // A remote that cannot be reached would fail any fetch.
        sh(&repo, &["remote", "set-url", "origin", "/nonexistent"]);

        let path = dir.path().join("wt");
        prepare_worktree(&repo, "main", &path, "ai/item")
            .await
            .unwrap();

        assert_eq!(sh(&path, &["rev-parse", "HEAD"]), local);
    }

    #[tokio::test]
    async fn a_slashed_base_that_is_no_remote_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (_, repo) = clone_of_upstream(dir.path());
        sh(&repo, &["branch", "release/1.0"]);
        let local = sh(&repo, &["rev-parse", "release/1.0"]);

        let path = dir.path().join("wt");
        prepare_worktree(&repo, "release/1.0", &path, "ai/item")
            .await
            .unwrap();

        assert_eq!(sh(&path, &["rev-parse", "HEAD"]), local);
    }

    #[tokio::test]
    async fn an_unreachable_remote_fails_rather_than_starting_on_a_stale_base() {
        let dir = tempfile::tempdir().unwrap();
        let (_, repo) = clone_of_upstream(dir.path());
        sh(&repo, &["remote", "set-url", "origin", "/nonexistent"]);

        let path = dir.path().join("wt");
        let result = prepare_worktree(&repo, "origin/main", &path, "ai/item").await;

        assert!(result.is_err());
        assert!(!path.exists(), "no worktree was cut");
    }

    #[tokio::test]
    async fn merge_base_merges_new_base_commits_and_aborts_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let (upstream, repo) = clone_of_upstream(dir.path());
        let path = dir.path().join("wt");
        prepare_worktree(&repo, "origin/main", &path, "ai/item")
            .await
            .unwrap();
        assert_eq!(
            merge_base(&path, "origin/main").await.unwrap(),
            BaseMerge::UpToDate
        );

        // The branch and the base each add a commit: a clean merge.
        std::fs::write(path.join("mine"), "1").unwrap();
        sh(&path, &["add", "mine"]);
        sh(&path, &["commit", "-q", "-m", "mine"]);
        std::fs::write(upstream.join("theirs"), "1").unwrap();
        sh(&upstream, &["add", "theirs"]);
        sh(&upstream, &["commit", "-q", "-m", "theirs"]);
        assert_eq!(
            merge_base(&path, "origin/main").await.unwrap(),
            BaseMerge::Merged
        );
        assert!(path.join("theirs").exists());

        // Both change one file: the merge is undone and the branch untouched.
        std::fs::write(path.join("shared"), "mine").unwrap();
        sh(&path, &["add", "shared"]);
        sh(&path, &["commit", "-q", "-m", "mine shared"]);
        std::fs::write(upstream.join("shared"), "theirs").unwrap();
        sh(&upstream, &["add", "shared"]);
        sh(&upstream, &["commit", "-q", "-m", "theirs shared"]);
        let head = sh(&path, &["rev-parse", "HEAD"]);
        assert_eq!(
            merge_base(&path, "origin/main").await.unwrap(),
            BaseMerge::Conflict
        );
        assert_eq!(sh(&path, &["rev-parse", "HEAD"]), head);
        assert_eq!(sh(&path, &["status", "--porcelain"]), "");
    }

    #[tokio::test]
    async fn merge_base_reports_uncommitted_changes_as_an_error_not_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let (upstream, repo) = clone_of_upstream(dir.path());
        std::fs::write(upstream.join("f"), "base").unwrap();
        sh(&upstream, &["add", "f"]);
        sh(&upstream, &["commit", "-q", "-m", "f"]);
        sh(&repo, &["pull", "-q"]);
        let path = dir.path().join("wt");
        prepare_worktree(&repo, "origin/main", &path, "ai/item")
            .await
            .unwrap();
        std::fs::write(upstream.join("f"), "changed upstream").unwrap();
        sh(&upstream, &["commit", "-q", "-am", "f again"]);
        std::fs::write(path.join("g"), "1").unwrap();
        sh(&path, &["add", "g"]);
        sh(&path, &["commit", "-q", "-m", "g"]);
        std::fs::write(path.join("f"), "dirty").unwrap();

        assert!(merge_base(&path, "origin/main").await.is_err());
    }
}
