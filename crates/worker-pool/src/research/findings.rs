//! A project's saved research findings.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Finding, FindingKind, FindingStatus, Severity};
use crate::PoolError;

/// Everything saved for one project's research.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Findings {
    /// The number the next finding gets.
    next_id: u32,
    pub findings: Vec<Finding>,
}

/// A finding as a research run reports it, before it is numbered.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct NewFinding {
    pub title: String,
    pub kind: FindingKind,
    #[serde(default)]
    pub severity: Severity,
    pub detail: String,
    #[serde(default)]
    pub evidence: String,
}

/// A title reduced to its words, lowercased, so titles that differ only in
/// case, punctuation or spacing compare equal.
pub(crate) fn title_key(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn file(dir: &Path, project: &str) -> PathBuf {
    dir.join(format!("{project}.json"))
}

impl Findings {
    /// The saved findings of `project`, kept in `dir`; empty if none are.
    pub fn load(dir: &Path, project: &str) -> Result<Self, PoolError> {
        let path = file(dir, project);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|source| PoolError::BadMeta { path, source })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(PoolError::io("read", path)(e)),
        }
    }

    /// Saves them, replacing the file in one step.
    pub fn save(&self, dir: &Path, project: &str) -> Result<(), PoolError> {
        std::fs::create_dir_all(dir).map_err(PoolError::io("create", dir))?;
        let path = file(dir, project);
        let temp = path.with_extension("json.tmp");
        // Serializing these plain structs cannot fail.
        let text = serde_json::to_string_pretty(self).unwrap_or_default();
        std::fs::write(&temp, text).map_err(PoolError::io("write", &temp))?;
        std::fs::rename(&temp, &path).map_err(PoolError::io("replace", path))
    }

    /// Adds `found` as pending findings by `found_by`, skipping any without
    /// a title or with the title of one already kept (see [`title_key`]).
    /// Returns how many were added.
    pub fn add(&mut self, found: Vec<NewFinding>, found_by: &str, now: u64) -> usize {
        let mut added = 0;
        for finding in found {
            let title = finding.title.trim();
            let key = title_key(title);
            let known = self.findings.iter().any(|f| title_key(&f.title) == key);
            if key.is_empty() || known {
                continue;
            }
            self.next_id += 1;
            self.findings.push(Finding {
                id: self.next_id,
                title: title.to_string(),
                kind: finding.kind,
                severity: finding.severity,
                detail: finding.detail.trim().to_string(),
                evidence: finding.evidence.trim().to_string(),
                found_by: found_by.to_string(),
                created_at: now,
                status: FindingStatus::Pending,
                decided_at: None,
                item: None,
                issue: None,
            });
            added += 1;
        }
        added
    }

    /// How many findings wait for a decision.
    pub fn pending(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.status == FindingStatus::Pending)
            .count()
    }

    /// The numbers of the issues findings were opened as that are not for
    /// the issue source to bring in: those waiting for the user's word, and
    /// those left for others. One queued is in the queue already.
    pub fn held_issues(&self) -> BTreeSet<u64> {
        self.findings
            .iter()
            .filter(|f| matches!(f.status, FindingStatus::Filed | FindingStatus::LeftAsIssue))
            .filter_map(|f| f.issue.as_ref().map(|i| i.number))
            .collect()
    }

    pub fn find_mut(&mut self, id: u32) -> Result<&mut Finding, PoolError> {
        self.findings
            .iter_mut()
            .find(|f| f.id == id)
            .ok_or(PoolError::NoFinding(id))
    }

    /// Forgets the findings rejected `retention_secs` ago or earlier.
    /// Returns whether any went.
    pub fn purge_rejected(&mut self, retention_secs: u64, now: u64) -> bool {
        let before = self.findings.len();
        self.findings.retain(|f| {
            f.status != FindingStatus::Rejected
                || f.decided_at
                    .is_none_or(|at| at.saturating_add(retention_secs) > now)
        });
        self.findings.len() != before
    }
}

/// The issue a finding is opened as: its title and its text, in Markdown.
/// The user's `comment`, if any, is added as a note.
pub(crate) fn issue(finding: &Finding, comment: &str) -> (String, String) {
    let mut body = format!(
        "{detail}\n\n- Kind: {kind}\n- Severity: {severity}\n",
        detail = finding.detail,
        kind = finding.kind.label(),
        severity = finding.severity.label(),
    );
    if !finding.evidence.is_empty() {
        // A fence longer than any run of backticks in the evidence.
        let longest = finding
            .evidence
            .split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        body.push_str(&format!(
            "\n### What the research saw\n\n{fence}\n{}\n{fence}\n",
            finding.evidence
        ));
    }
    let comment = comment.trim();
    if !comment.is_empty() {
        body.push_str(&format!("\n### Note\n\n{comment}\n"));
    }
    body.push_str(&format!(
        "\n---\nFound by an AI research run ({}) that studied the project, ran it and tried it out.\n",
        finding.found_by
    ));
    (finding.title.clone(), body)
}

/// The work item an accepted finding becomes: its file name and its text.
/// The user's `comment`, if any, is added as direction for the worker.
pub(crate) fn work_item(project: &str, finding: &Finding, comment: &str) -> (String, String) {
    let slug: String = finding
        .title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|w| !w.is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join("-");
    let file = if slug.is_empty() {
        format!("research-{}.txt", finding.id)
    } else {
        format!("research-{}-{slug}.txt", finding.id)
    };
    let mut body = format!(
        "{title}\n\n\
         A research run on {project} found this ({kind}, {severity} severity). \
         Confirm it is still the case on the current base before you change \
         anything; if it is not, say so in your summary.\n\n\
         {detail}\n",
        title = finding.title,
        kind = finding.kind.label(),
        severity = finding.severity.label(),
        detail = finding.detail,
    );
    if !finding.evidence.is_empty() {
        body.push_str(&format!(
            "\nWhat the research saw:\n\n{}\n",
            finding.evidence
        ));
    }
    let comment = comment.trim();
    if !comment.is_empty() {
        body.push_str(&format!("\nDirection from the user:\n\n{comment}\n"));
    }
    (file, body)
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;
    use crate::FiledIssue;

    fn found(title: &str) -> NewFinding {
        NewFinding {
            title: title.into(),
            kind: FindingKind::Bug,
            severity: Severity::High,
            detail: " It breaks. ".into(),
            evidence: String::new(),
        }
    }

    #[test]
    fn adds_numbered_findings_and_skips_repeats() {
        let mut findings = Findings::default();
        let added = findings.add(
            vec![
                found("Save fails"),
                found(" "),
                found("save FAILS"),
                found("Save: fails!"),
            ],
            "Anthropic",
            5,
        );
        assert_eq!(added, 1);
        assert_eq!(findings.add(vec![found("Load hangs")], "OpenAI", 6), 1);

        let ids: Vec<_> = findings.findings.iter().map(|f| f.id).collect();
        assert_eq!(ids, [1, 2]);
        assert_eq!(findings.findings[0].detail, "It breaks.");
        assert_eq!(findings.findings[0].severity, Severity::High);
        assert_eq!(findings.pending(), 2);
    }

    #[test]
    fn issues_waiting_or_left_are_held_from_the_issue_source() {
        let mut findings = Findings::default();
        findings.add(vec![found("a"), found("b"), found("c"), found("d")], "x", 0);
        for (id, status, number) in [
            (1, FindingStatus::Filed, Some(11)),
            (2, FindingStatus::LeftAsIssue, Some(12)),
            (3, FindingStatus::Accepted, Some(13)),
            (4, FindingStatus::Filed, None),
        ] {
            let f = findings.find_mut(id).unwrap();
            f.status = status;
            f.issue = number.map(|number| FiledIssue {
                number,
                url: format!("https://github.com/o/r/issues/{number}"),
            });
        }
        assert_eq!(findings.held_issues(), BTreeSet::from([11, 12]));
    }

    #[test]
    fn an_issue_carries_the_finding_and_the_note() {
        let mut findings = Findings::default();
        let mut new = found("Save fails");
        new.evidence = "ran ```save```".into();
        findings.add(vec![new], "Anthropic", 1);

        let (title, body) = issue(&findings.findings[0], " Check the autosave too. ");

        assert_eq!(title, "Save fails");
        assert!(
            body.starts_with("It breaks.\n\n- Kind: bug\n- Severity: high\n"),
            "{body}"
        );
        // The fence outlasts the backticks in the evidence.
        assert!(body.contains("\n````\nran ```save```\n````\n"), "{body}");
        assert!(
            body.contains("### Note\n\nCheck the autosave too.\n"),
            "{body}"
        );
        assert!(body.contains("research run (Anthropic)"), "{body}");
        let (_, plain) = issue(&findings.findings[0], "");
        assert!(!plain.contains("### Note"), "{plain}");
    }

    #[test]
    fn purges_only_expired_rejections() {
        let mut findings = Findings::default();
        findings.add(vec![found("Old"), found("Recent"), found("Open")], "x", 0);
        for (id, at) in [(1, 100), (2, 900)] {
            let f = findings.find_mut(id).unwrap();
            f.status = FindingStatus::Rejected;
            f.decided_at = Some(at);
        }

        assert!(findings.purge_rejected(500, 1000));

        let left: Vec<_> = findings.findings.iter().map(|f| f.id).collect();
        assert_eq!(left, [2, 3]);
        assert!(matches!(findings.find_mut(1), Err(PoolError::NoFinding(1))));
    }

    #[test]
    fn saves_and_loads() {
        let dir = tempfile::tempdir().unwrap();
        let mut findings = Findings::default();
        findings.add(vec![found("Save fails")], "x", 1);
        findings.save(dir.path(), "phase").unwrap();

        let loaded = Findings::load(dir.path(), "phase").unwrap();
        assert_eq!(loaded.findings, findings.findings);
        assert!(
            Findings::load(dir.path(), "other")
                .unwrap()
                .findings
                .is_empty()
        );
    }

    #[test]
    fn a_work_item_carries_the_finding_and_the_comment() {
        let mut findings = Findings::default();
        let mut new = found("Login button: does nothing!");
        new.evidence = "Clicked it twice.".into();
        findings.add(vec![new], "x", 1);
        let finding = &findings.findings[0];

        let (file, body) = work_item("phase", finding, " Keep it small. ");

        assert_eq!(file, "research-1-login-button-does-nothing.txt");
        assert!(body.starts_with("Login button: does nothing!\n"));
        assert!(body.contains("on phase found this (bug, high severity)"));
        assert!(body.contains("It breaks."));
        assert!(body.contains("Clicked it twice."));
        assert!(body.ends_with("Direction from the user:\n\nKeep it small.\n"));
        let (_, plain) = work_item("phase", finding, "");
        assert!(!plain.contains("Direction from the user"));
    }
}
