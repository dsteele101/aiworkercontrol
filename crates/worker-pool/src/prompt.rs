//! The prompt an agent receives for one work item.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use work_queue::WorkItem;

use crate::{NOTES_FILE, PoolError, Project};

/// Builds the prompt for `item`, whose text is `body`. Spec files are listed
/// by absolute path rather than inlined: some are far too large to send
/// whole, and the agent reads what it needs.
pub(crate) fn build(project: &Project, item: &WorkItem, body: &str) -> Result<String, PoolError> {
    let branch = Project::branch(item);
    let base = &project.base_ref;
    let mut prompt = format!(
        "You are an autonomous coding agent working on the project \"{name}\".\n\
         Carry out this work item ({item}):\n\n\
         <work-item>\n{body}\n</work-item>\n\n",
        name = project.name,
        body = body.trim(),
    );

    prompt.push_str(&specs_section(project)?);
    prompt.push_str(&format!(
        "Also follow this repository's own agent instructions and contribution \
         rules (CLAUDE.md, AGENTS.md, GEMINI.md or similar) wherever they apply.\n\n\
         You are in a dedicated git worktree on branch `{branch}`, cut from `{base}`.\n\
         - Implement the work item completely, with tests, in the repository's style.\n\
         {CHECKS}\
         - When the spec files ask you to record notes in a spec file, edit that \
           file in place in the spec directory.\n\
         - Commit your work on `{branch}` using the repository's commit message \
           conventions. Do not push, and do not switch branches.\n\
         - Finish with a short summary of what you changed and how you verified it.\n\
         {WAITING}"
    ));
    if let Some(pr) = &project.pr {
        prompt.push_str(&format!(
            "\nWhen your work is complete and committed, write the pull request for it \
             to {draft}: the title on the first line, then a blank line, then the \
             description. Follow the repository's pull request template and \
             contribution guidelines for both (e.g. .github/PULL_REQUEST_TEMPLATE.md, \
             CONTRIBUTING.md). The pull request will be opened against {repo} \
             `{base}` for you once you finish, so do not push or open it yourself.\n",
            draft = project.pr_draft_path(item).display(),
            repo = pr.repo,
            base = pr.base,
        ));
    }
    Ok(prompt)
}

/// Builds the prompt for reworking `item` in its existing worktree after
/// its pull request at `pr_url` received `feedback` on its latest commit.
/// With `reassess`, the agent first steps back and weighs all the feedback
/// the pull request has had, not just this round's.
pub(crate) fn build_rework(
    project: &Project,
    item: &WorkItem,
    body: &str,
    pr_url: &str,
    feedback: &str,
    reassess: bool,
) -> Result<String, PoolError> {
    let branch = Project::branch(item);
    let mut prompt = format!(
        "You are an autonomous coding agent continuing work on the project \"{name}\".\n\
         You earlier carried out this work item ({item}):\n\n\
         <work-item>\n{body}\n</work-item>\n\n\
         That work is on branch `{branch}` in this worktree, proposed in the pull \
         request {pr_url}. Its latest commit received this feedback:\n\n\
         <review-feedback>\n{feedback}\n</review-feedback>\n\n",
        name = project.name,
        body = body.trim(),
        feedback = feedback.trim(),
    );
    prompt.push_str(&specs_section(project)?);
    if reassess {
        prompt.push_str(&reassess_section(pr_url, &branch));
    }
    prompt.push_str(&format!(
        "Also follow this repository's own agent instructions and contribution \
         rules (CLAUDE.md, AGENTS.md, GEMINI.md or similar) wherever they apply.\n\n\
         - Address each point of the feedback that is correct, and fix failing CI. \
           If you disagree with a point, leave the code as it is and say why in \
           your summary.\n\
         {CHECKS}\
         - Commit the changes on `{branch}` as new commits, using the repository's \
           commit message conventions; do not rewrite or squash the existing ones. \
           Do not push, and do not switch branches: the pull request is updated \
           for you once you finish.\n\
         - Finish with a short summary of how you handled each point.\n\
         {WAITING}"
    ));
    Ok(prompt)
}

/// The extra step of a rework that has run for several turns: before acting
/// on the latest feedback, look at all of it together, because patching each
/// round on its own is what keeps a pull request open for many rounds.
fn reassess_section(pr_url: &str, branch: &str) -> String {
    format!(
        "This pull request has already been through several rounds of review, so do \
         not just patch this round's points. First step back and reassess:\n\
         1. Read every review, review comment and CI result on {pr_url} (for \
            example with `gh pr view {pr_url} --json reviews,comments` and \
            `gh api` for the inline comments), and `git log` on `{branch}`.\n\
         2. Group the requests by theme. Find the findings that came back more \
            than once, and the places where a fix was applied to one code path \
            while a sibling path still has the same flaw.\n\
         3. Decide on the root cause behind each theme, and what the reviewers \
            actually require: one shared invariant, helper or type that fixes a \
            whole class at once is better than another per-site patch.\n\
         4. Choose the action you believe is best and carry it out: fix the root \
            cause across every affected path, narrow the change by removing or \
            refusing the parts you cannot make correct, or, where a request is \
            wrong or out of scope, leave it and explain why. Add a test for each \
            theme that covers every path, not only the one reviewed.\n\
         Begin your summary with a short account of the themes you found and the \
         action you chose, and why.\n\n"
    )
}

/// The check an agent makes before starting on a new item in a project with
/// [`Project::duplicate_protection`]. Its rejection is read back by
/// [`rejection`].
pub(crate) const DUPLICATE_CHECK: &str = "\nDuplication protection is on for this project. \
     Before you change anything, check whether the repository already has what the work \
     item asks for: search the code, its tests and its documentation by what the \
     functionality does, not only by the names the item uses.\n\
     - If it does not exist, or only part of it does, carry out the work item.\n\
     - If it exists, consider whether it is broken and the item is about fixing it. Check \
     that it really works rather than assuming so from the code being there.\n\
     - If it exists and works, consider whether the item is about improving or altering \
     it. Refactoring, performance, tests and documentation count as improvements.\n\
     - If the item creates, fixes or improves something, or you cannot tell, carry it \
     out.\n\
     - Only if it does none of these, reject it: change and commit nothing, write no pull \
     request, and make your final message just this JSON object, its text in plain \
     words for the person who will decide what to do with the item:\n\
     {\"rejected\": \"<what already exists and where, and why the item is neither new \
     functionality, a fix nor an improvement>\"}\n";

/// Tells the agent that a person overrode an earlier rejection of the item.
pub(crate) const DUPLICATE_ALLOWED: &str = "\nAn earlier run rejected this work item because \
     the repository already has what it asks for. The user has seen that and wants the \
     work done anyway, so carry it out: do not stop because something like it exists.\n";

/// Why the agent rejected its item as a duplicate, if its final `message`
/// does, as [`DUPLICATE_CHECK`] asks.
pub(crate) fn rejection(message: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Rejection {
        rejected: String,
    }
    let reason = find_json::<Rejection>(message)?.rejected.trim().to_string();
    (!reason.is_empty()).then_some(reason)
}

/// How to verify a change without spending the run on whole test suites,
/// which on a large repository can take longer than the change itself.
const CHECKS: &str = "- Run the repository's own checks for what you changed, at the \
     narrowest scope that covers it: the tests for the code you touched, selected by \
     package, test binary or test name, rather than whole test suites. While you are \
     still editing, confirm the code compiles with the cheapest check the toolchain \
     offers (for Rust, `cargo check -p <package>` on the packages you touched) instead \
     of building and linking test binaries, and build only the targets your checks \
     need: skip builds for other platforms or artifacts, such as a WebAssembly or \
     release build, unless your change affects them. Leave full \
     suites to CI unless the repository's instructions require them before you \
     commit; then run each one once, last. Save the output of any long run to a file \
     and search that file for the failures. After fixing a failure, rerun only the \
     tests that failed, not the whole suite. `CARGO_TARGET_DIR` points at a build \
     cache kept between your runs, and `CARGO_BUILD_JOBS` sets how many build jobs \
     you may use; leave both as they are.\n";

/// How to wait for long-running commands without hanging the run.
pub(crate) const WAITING: &str = "- When you start a command in the background, rely on your tool's \
     notification that it finished, or wait with a bounded loop (e.g. under \
     `timeout`). Never poll with `pgrep -f` or `pkill -f` for text from your own \
     command line: the pattern matches the polling shell itself, so the loop never \
     ends. Nothing must still be running when you give your summary.\n\
     - Never stop, kill or restart a process you did not start, above all \
     AI Worker Control (`aiworkercontrol`) itself, which is running you: killing \
     it ends every agent's run. Stop only what you started, by its own pid.\n";

/// The first JSON object in an agent's final `message` that reads as a `T`.
/// The agent may have wrapped it in a code fence or put it after some words
/// of its own.
pub(crate) fn find_json<T: DeserializeOwned>(message: &str) -> Option<T> {
    message.match_indices('{').find_map(|(start, _)| {
        serde_json::Deserializer::from_str(&message[start..])
            .into_iter::<T>()
            .next()
            .and_then(Result::ok)
    })
}

/// The list of the project's spec files, by absolute path.
pub(crate) fn specs_section(project: &Project) -> Result<String, PoolError> {
    let specs = spec_files(&project.spec_dir)?;
    if specs.is_empty() {
        return Ok(String::new());
    }
    let mut text = String::from(
        "The project's spec files give direction for this work. Read the ones \
         relevant to the task and follow them:\n",
    );
    let mut has_notes = false;
    for spec in specs {
        has_notes |= spec.file_name().is_some_and(|n| n == NOTES_FILE)
            && std::fs::read_to_string(&spec).is_ok_and(|t| !t.trim().is_empty());
        text.push_str(&format!("- {}\n", spec.display()));
    }
    if has_notes {
        text.push_str(&format!(
            "{NOTES_FILE} holds lessons from earlier runs on this project that went \
             wrong. Read it before you start.\n"
        ));
    }
    text.push('\n');
    Ok(text)
}

/// The non-hidden files directly inside `dir`, sorted, as absolute paths.
fn spec_files(dir: &Path) -> Result<Vec<PathBuf>, PoolError> {
    let dir = std::path::absolute(dir).map_err(PoolError::io("resolve", dir))?;
    let entries = std::fs::read_dir(&dir).map_err(PoolError::io("list", &dir))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(PoolError::io("list", &dir))?;
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if !hidden && entry.path().is_file() {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    #[test]
    fn lists_specs_and_names_branch() {
        let spec = tempfile::tempdir().unwrap();
        std::fs::write(spec.path().join("B.md"), "").unwrap();
        std::fs::write(spec.path().join("A.txt"), "").unwrap();
        std::fs::write(spec.path().join(".hidden"), "").unwrap();
        let project = Project::new("phase", spec.path(), "/dev/phase");
        let item = WorkItem::new("phase", "timesifter.txt");

        let prompt = build(&project, &item, "  No extra turns.\n").unwrap();

        assert!(prompt.contains("<work-item>\nNo extra turns.\n</work-item>"));
        let a = prompt.find("A.txt").unwrap();
        let b = prompt.find("B.md").unwrap();
        assert!(a < b);
        assert!(!prompt.contains(".hidden"));
        assert!(prompt.contains("branch `ai/timesifter`, cut from `main`"));
        assert!(prompt.contains("Never stop, kill or restart a process you did not start"));
    }

    #[test]
    fn points_at_the_notes_file_only_when_it_has_notes() {
        let spec = tempfile::tempdir().unwrap();
        let notes = spec.path().join(NOTES_FILE);
        let project = Project::new("phase", spec.path(), "/dev/phase");
        let item = WorkItem::new("phase", "timesifter.txt");

        std::fs::write(&notes, "\n").unwrap();
        assert!(!build(&project, &item, "x").unwrap().contains("lessons"));

        std::fs::write(&notes, "- Run the tests.\n").unwrap();
        let prompt = build(&project, &item, "x").unwrap();
        assert!(prompt.contains("AGENT-NOTES.md holds lessons from earlier runs"));
    }

    #[test]
    fn asks_for_a_pr_draft_only_when_publishing() {
        let spec = tempfile::tempdir().unwrap();
        let mut project = Project::new("phase", spec.path(), "/dev/phase");
        let item = WorkItem::new("phase", "timesifter.txt");
        assert!(
            !build(&project, &item, "x")
                .unwrap()
                .contains("pull request")
        );

        project.pr = Some(crate::PullRequests {
            push_remote: "fork".into(),
            repo: "phase-rs/phase".into(),
            base: "main".into(),
            draft: false,
        });
        let prompt = build(&project, &item, "x").unwrap();
        assert!(prompt.contains("to /dev/phase-worktrees/.pr/timesifter.md: the title"));
        assert!(prompt.contains("against phase-rs/phase `main`"));
        assert!(prompt.contains("do not push or open it yourself"));
    }

    #[test]
    fn rework_prompt_carries_the_feedback() {
        let spec = tempfile::tempdir().unwrap();
        std::fs::write(spec.path().join("SPEC.md"), "").unwrap();
        let project = Project::new("phase", spec.path(), "/dev/phase");
        let item = WorkItem::new("phase", "timesifter.txt");
        let prompt = build_rework(
            &project,
            &item,
            "No extra turns.",
            "https://github.com/up/repo/pull/7",
            "### Review by maint (CHANGES_REQUESTED)\n\nRename it.",
            false,
        )
        .unwrap();
        assert!(prompt.contains("<work-item>\nNo extra turns.\n</work-item>"));
        assert!(prompt.contains("pull request https://github.com/up/repo/pull/7"));
        assert!(prompt.contains("<review-feedback>\n### Review by maint"));
        assert!(prompt.contains("SPEC.md"));
        assert!(prompt.contains("do not rewrite or squash the existing ones"));
        assert!(!prompt.contains("step back and reassess"));
    }

    #[test]
    fn reassessing_rework_prompt_asks_for_the_whole_history() {
        let spec = tempfile::tempdir().unwrap();
        std::fs::write(spec.path().join("SPEC.md"), "").unwrap();
        let project = Project::new("phase", spec.path(), "/dev/phase");
        let item = WorkItem::new("phase", "timesifter.txt");
        let pr = "https://github.com/up/repo/pull/7";
        let prompt = build_rework(&project, &item, "x", pr, "Rename it.", true).unwrap();
        assert!(prompt.contains("step back and reassess"));
        assert!(prompt.contains(&format!("gh pr view {pr}")));
        assert!(prompt.contains("<review-feedback>\nRename it.\n</review-feedback>"));
        assert!(prompt.contains("Begin your summary"));
    }

    #[test]
    fn both_prompts_ask_for_targeted_checks() {
        let spec = tempfile::tempdir().unwrap();
        let project = Project::new("phase", spec.path(), "/dev/phase");
        let item = WorkItem::new("phase", "timesifter.txt");
        let first = build(&project, &item, "x").unwrap();
        let rework = build_rework(&project, &item, "x", "pr", "Rename it.", false).unwrap();
        for prompt in [first, rework] {
            assert!(prompt.contains("rather than whole test suites"));
            assert!(prompt.contains("rerun only the tests that failed"));
            assert!(prompt.contains("`CARGO_TARGET_DIR` points at a build cache"));
        }
    }

    #[test]
    fn a_rejection_is_read_only_with_its_reason() {
        let fenced = "It exists.\n```json\n{\"rejected\": \" `a.rs` does it. \"}\n```";
        assert_eq!(rejection(fenced).as_deref(), Some("`a.rs` does it."));
        assert_eq!(rejection(r#"{"rejected": " "}"#), None);
        assert_eq!(rejection("I rejected nothing {really}."), None);
    }

    #[test]
    fn missing_spec_dir_is_an_error() {
        let project = Project::new("p", "/nonexistent/spec", "/dev/p");
        let err = build(&project, &WorkItem::new("p", "a.txt"), "x").unwrap_err();
        assert!(matches!(err, PoolError::Io { op: "list", .. }));
    }
}
