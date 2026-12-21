//! What a research agent is asked, and how its report is read.

use serde::Deserialize;

use super::findings::{NewFinding, title_key};
use super::{Finding, FindingStatus, Research};
use crate::prompt::{WAITING, specs_section};
use crate::{PoolError, Project};

/// The most earlier findings listed in the prompt, newest first, so the
/// agent does not report them again.
const KNOWN_LIMIT: usize = 150;

/// The most work items listed in the prompt, those not yet done first.
const KNOWN_ITEMS_LIMIT: usize = 150;

/// The most open issues listed in the prompt, newest first.
const KNOWN_ISSUES_LIMIT: usize = 100;

/// A research agent's report.
#[derive(Debug, Deserialize)]
pub(crate) struct Report {
    pub findings: Vec<NewFinding>,
}

impl Report {
    /// Reads the report out of the agent's final message: the first JSON
    /// object in it that is one, which the agent may have wrapped in a code
    /// fence or put after some words of its own.
    pub fn parse(message: &str) -> Option<Self> {
        message.match_indices('{').find_map(|(start, _)| {
            serde_json::Deserializer::from_str(&message[start..])
                .into_iter::<Self>()
                .next()
                .and_then(Result::ok)
        })
    }
}

/// What is already known about a project, so research does not report it
/// again.
#[derive(Debug, Default)]
pub(crate) struct Known {
    /// Its research findings, in any state.
    pub findings: Vec<Finding>,
    /// Its work items, those not yet done first, as where each is and its
    /// title.
    pub items: Vec<(&'static str, String)>,
    /// The open issues in its tracker, newest first, as number and title.
    pub issues: Vec<(u64, String)>,
}

impl Known {
    /// What already covers a finding titled `title`, judged by the words of
    /// the titles alone: a work item or an open issue.
    pub fn covering(&self, title: &str) -> Option<String> {
        let key = title_key(title);
        if key.is_empty() {
            return None;
        }
        let item = self
            .items
            .iter()
            .find(|(_, t)| title_key(t) == key)
            .map(|(_, t)| format!("work item \"{}\"", one_line(t)));
        item.or_else(|| {
            self.issues
                .iter()
                .find(|(_, t)| title_key(t) == key)
                .map(|(n, _)| format!("issue #{n}"))
        })
    }
}

/// The prompt for researching `project` in a scratch worktree of its base,
/// with the user's research settings and focus, and what is already
/// `known` about it.
pub(crate) fn build(
    project: &Project,
    research: &Research,
    known: &Known,
) -> Result<String, PoolError> {
    let max_findings = research.findings_per_run.max(1);
    let mut prompt = format!(
        "You are an autonomous research agent studying the project \"{name}\". You are \
         not here to change it: study it, run it, try it out, and report what could be \
         better.\n\n\
         You are in a scratch git worktree of the repository at `{base}`. It is thrown \
         away when you finish.\n\n",
        name = project.name,
        base = project.base_ref,
    );
    if research.time_limit_minutes > 0 {
        prompt.push_str(&format!(
            "You have {} minutes in all. A run still going after that is stopped and \
             everything it found is lost, so leave yourself time to write your report.\n\n",
            research.time_limit_minutes
        ));
    }
    prompt.push_str(&specs_section(project)?);
    prompt.push_str(&format!(
        "Also read the repository's own documentation and agent instructions (README, \
         CLAUDE.md, AGENTS.md, CONTRIBUTING.md or similar) to learn how to build, run \
         and test it.\n\n\
         Do this:\n\
         1. Read enough of the code and documentation to understand what the \
            application does and how it is put together.\n\
         2. Build it and run it the way its documentation says. Use it as a user \
            would: start it, go through its main features, and try edge cases and bad \
            input. Drive a web interface in a browser if you have one; run a command \
            line tool's commands; write small throwaway programs or tests against a \
            library.\n\
         3. Run its tests, or the ones for the parts you looked at.\n\
         4. Note what does not work, is confusing or awkward, is slow, is untested, \
            or is missing.\n\n\
         Rules:\n\
         - Do not commit, push or switch branches, and do not open issues or pull \
           requests. Anything you change in this worktree is thrown away.\n\
         - `CARGO_TARGET_DIR` points at a build cache kept between your runs, and \
           `CARGO_BUILD_JOBS` sets how many build jobs you may use; leave both as they \
           are. Build only what you need to run and test the application.\n\
         {WAITING}\
         - Stop anything you started, such as a server, before you finish.\n\
         - Report only what you saw happen or can point to in the code, never \
           guesses. Make each finding specific enough that another agent could act on \
           it without redoing your research.\n\
         - A few findings that matter are worth more than many small ones. Report at \
           most {max_findings}, most important first, and none if you found nothing \
           worth acting on.\n\n"
    ));
    push_focus(
        &mut prompt,
        research.instructions.trim(),
        research.focus_for(&project.name),
    );
    push_known(&mut prompt, known);
    prompt.push_str(
        "Finish with your report as a single JSON object and nothing after it:\n\
         {\"findings\": [{\"title\": \"...\", \"kind\": \"...\", \"severity\": \"...\", \
         \"detail\": \"...\", \"evidence\": \"...\"}]}\n\
         - \"title\": one line saying what is wrong or missing.\n\
         - \"kind\": one of \"bug\", \"usability\", \"performance\", \"reliability\", \
           \"tests\", \"docs\", \"feature\" or \"other\".\n\
         - \"severity\": how much it matters: \"critical\" for data loss, a crash in a \
           main path, a security hole or a main feature that does not work at all; \
           \"high\" for a real problem many users would run into with no easy way \
           around it; \"medium\" for a problem with a way around it or that few users \
           meet; \"low\" for polish.\n\
         - \"detail\": what is wrong or missing, why it matters, and what to change. \
           Name the files, functions or screens involved.\n\
         - \"evidence\": how you saw it: the steps you took, the commands you ran and \
           what they printed, or the lines of code.\n",
    );
    Ok(prompt)
}

/// Adds the user's focus for every project and for this one, if any.
fn push_focus(prompt: &mut String, shared: &str, own: &str) {
    let focus = match (shared.is_empty(), own.is_empty()) {
        (true, true) => return,
        (false, true) => shared.to_string(),
        (true, false) => own.to_string(),
        (false, false) => format!("{shared}\n\nFor this project in particular:\n{own}"),
    };
    prompt.push_str(&format!(
        "The user asks you to focus your research as follows. Where this differs from \
         the steps above, follow it:\n\
         <research-focus>\n{focus}\n</research-focus>\n\n"
    ));
}

/// Lists what is already reported, queued or done, so the agent leaves it
/// out.
fn push_known(prompt: &mut String, known: &Known) {
    if !known.findings.is_empty() {
        prompt.push_str(
            "Earlier research reported these already. Do not report them again, nor \
             anything they cover:\n",
        );
        let mut newest: Vec<_> = known.findings.iter().collect();
        newest.sort_by_key(|f| std::cmp::Reverse(f.created_at));
        for finding in newest.into_iter().take(KNOWN_LIMIT) {
            let status = match finding.status {
                FindingStatus::Pending => "waiting for the user",
                FindingStatus::Accepted => "being worked on",
                FindingStatus::Rejected => "rejected by the user",
                FindingStatus::Filed | FindingStatus::LeftAsIssue => "opened as an issue",
            };
            prompt.push_str(&format!(
                "- [{}] {} ({status})\n",
                finding.kind.label(),
                one_line(&finding.title)
            ));
        }
        prompt.push('\n');
    }
    if !known.items.is_empty() {
        prompt.push_str(
            "These work items are queued, under way or done. Do not report what they \
             cover, unless you saw that one marked done did not fix what it names; then \
             say so in the finding:\n",
        );
        for (state, title) in known.items.iter().take(KNOWN_ITEMS_LIMIT) {
            prompt.push_str(&format!("- {} ({state})\n", one_line(title)));
        }
        prompt.push('\n');
    }
    if !known.issues.is_empty() {
        prompt.push_str(
            "These issues are open in the project's tracker. Do not report what they \
             cover:\n",
        );
        for (number, title) in known.issues.iter().take(KNOWN_ISSUES_LIMIT) {
            prompt.push_str(&format!("- #{number} {}\n", one_line(title)));
        }
        prompt.push('\n');
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;
    use crate::research::{FindingKind, Findings, Severity};

    #[test]
    fn reads_a_report_after_words_and_braces_of_its_own() {
        let message = "I tried {a few} things.\n```json\n{\"findings\": [{\"title\": \
                       \"Crash on {}\", \"kind\": \"bug\", \"detail\": \"d\"}, \
                       {\"title\": \"t\", \"kind\": \"mystery\", \"detail\": \"d\", \
                       \"evidence\": \"e\"}]}\n```\nDone.";
        let report = Report::parse(message).unwrap();
        assert_eq!(report.findings.len(), 2);
        assert_eq!(report.findings[0].title, "Crash on {}");
        assert_eq!(report.findings[0].evidence, "");
        assert_eq!(report.findings[1].kind, FindingKind::Other);
        assert!(Report::parse("nothing here").is_none());
        assert!(
            Report::parse("{\"findings\": []}")
                .unwrap()
                .findings
                .is_empty()
        );
    }

    #[test]
    fn a_missing_or_unknown_severity_is_medium() {
        let report = Report::parse(
            "{\"findings\": [{\"title\": \"a\", \"kind\": \"bug\", \"detail\": \"d\"}, \
             {\"title\": \"b\", \"kind\": \"bug\", \"severity\": \"dire\", \"detail\": \"d\"}, \
             {\"title\": \"c\", \"kind\": \"bug\", \"severity\": \"critical\", \"detail\": \"d\"}]}",
        )
        .unwrap();
        let severities: Vec<_> = report.findings.iter().map(|f| f.severity).collect();
        assert_eq!(
            severities,
            [Severity::Medium, Severity::Medium, Severity::Critical]
        );
    }

    fn known() -> Known {
        let mut findings = Findings::default();
        findings.add(
            vec![NewFinding {
                title: "Save fails".into(),
                kind: FindingKind::Bug,
                severity: Severity::High,
                detail: "d".into(),
                evidence: String::new(),
            }],
            "x",
            1,
        );
        Known {
            findings: findings.findings,
            items: vec![("in review", "Add a dark\nmode".into())],
            issues: vec![(12, "Login page is slow".into())],
        }
    }

    #[test]
    fn the_prompt_carries_the_focus_limits_and_what_is_known() {
        let spec = tempfile::tempdir().unwrap();
        std::fs::write(spec.path().join("AGENT.md"), "x").unwrap();
        let project = Project::new("phase", spec.path(), "/dev/phase");
        let mut research = Research {
            instructions: " Look at the login page. ".into(),
            findings_per_run: 3,
            time_limit_minutes: 45,
            ..Research::default()
        };
        research
            .focus
            .insert("phase".into(), " Try the deck builder. ".into());
        research.focus.insert("other".into(), "Not this.".into());

        let prompt = build(&project, &research, &known()).unwrap();

        assert!(prompt.contains("studying the project \"phase\""));
        assert!(prompt.contains("AGENT.md"));
        assert!(prompt.contains("You have 45 minutes in all."));
        assert!(prompt.contains("Report at most 3,"));
        assert!(prompt.contains(
            "<research-focus>\nLook at the login page.\n\nFor this project in particular:\n\
             Try the deck builder.\n</research-focus>"
        ));
        assert!(!prompt.contains("Not this."));
        assert!(prompt.contains("- [bug] Save fails (waiting for the user)"));
        assert!(prompt.contains("- Add a dark mode (in review)"));
        assert!(prompt.contains("- #12 Login page is slow"));
        assert!(prompt.contains("\"severity\": \"...\""));

        research.instructions.clear();
        let own = build(&project, &research, &Known::default()).unwrap();
        assert!(own.contains("<research-focus>\nTry the deck builder.\n</research-focus>"));

        let plain = build(
            &project,
            &Research {
                time_limit_minutes: 0,
                ..Research::default()
            },
            &Known::default(),
        )
        .unwrap();
        assert!(!plain.contains("<research-focus>"));
        assert!(!plain.contains("reported these already"));
        assert!(!plain.contains("work items are queued"));
        assert!(!plain.contains("minutes in all"));
    }

    #[test]
    fn known_work_covers_findings_with_the_same_title() {
        let known = known();
        assert_eq!(
            known.covering("add a dark mode!").as_deref(),
            Some("work item \"Add a dark mode\"")
        );
        assert_eq!(
            known.covering("Login page is slow.").as_deref(),
            Some("issue #12")
        );
        assert_eq!(known.covering("Login page is fast"), None);
        assert_eq!(known.covering("  "), None);
    }
}
