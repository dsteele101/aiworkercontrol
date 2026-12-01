//! Keeping the issue an item came from informed, for projects whose issue
//! source asks for it: a comment when an agent picks the item up, then a
//! summary with the pull request's link and the issue closed once its work
//! is merged. A failure to reach the issue is shown but stops nothing.

use work_queue::{RESULT_SUFFIX, State as ItemState, WorkItem};

use super::Shared;
use crate::github;
use crate::history::EventKind;
use crate::{ItemMeta, PoolError, Project};

/// The most of the agent's summary quoted in the closing comment.
const MAX_SUMMARY: usize = 3000;

impl Shared {
    /// Tells the issue of the in-progress `item` that an agent has picked it
    /// up, once.
    pub(super) async fn note_pickup(&self, item: &WorkItem, project: &Project) {
        let meta = self.item_meta(ItemState::InProgress, item);
        let Some(url) = pickup_issue(project, &meta).filter(|_| !meta.issue_noted) else {
            return;
        };
        let body = pickup_comment(reporting_issue(project, &meta).is_some());
        let gh = github::program(self.config.borrow().cli_dir.as_deref());
        let result = github::comment_on_issue(&gh, &url, body).await;
        if self.shown(item, EventKind::IssueCommented, &url, result) {
            let mut meta = meta;
            meta.issue_noted = true;
            let saved = meta.save(&self.queue, ItemState::InProgress, item);
            self.shown_err(item, saved);
        }
    }

    /// Comments on the issue of the finished `item`, now in `state`, with
    /// what was done and where, then closes it.
    pub(super) async fn report_done(&self, item: &WorkItem, state: ItemState, project: &Project) {
        let meta = self.item_meta(state, item);
        let Some(url) = reporting_issue(project, &meta) else {
            return;
        };
        let summary = std::fs::read_to_string(self.queue.sidecar_path(state, item, RESULT_SUFFIX))
            .ok()
            .and_then(|report| agent_summary(&report));
        let body = completion_comment(meta.pr_url.as_deref(), summary.as_deref());
        let gh = github::program(self.config.borrow().cli_dir.as_deref());
        let commented = github::comment_on_issue(&gh, &url, &body).await;
        self.shown(item, EventKind::IssueCommented, &url, commented);
        let closed = github::close_issue(&gh, &url).await;
        self.shown(item, EventKind::IssueClosed, &url, closed);
    }

    /// `item`'s metadata, or the default when it cannot be read. An item
    /// imported before its issue's link was kept in the metadata has it read
    /// from the item's text.
    fn item_meta(&self, state: ItemState, item: &WorkItem) -> ItemMeta {
        let mut meta = ItemMeta::load(&self.queue, state, item).unwrap_or_default();
        if meta.issue_url.is_none() {
            meta.issue_url = self
                .queue
                .read(state, item)
                .ok()
                .and_then(|body| issue_link(&body));
        }
        meta
    }

    /// Records `event` for the issue at `url` in the work history if
    /// `result` succeeded, and returns whether it did.
    fn shown(
        &self,
        item: &WorkItem,
        event: EventKind,
        url: &str,
        result: Result<(), PoolError>,
    ) -> bool {
        let done = self.shown_err(item, result);
        if done {
            self.record(item, event, Some(url.to_string()));
        }
        done
    }

    /// Whether `result` succeeded; a failure is shown as the pool's last error.
    fn shown_err(&self, item: &WorkItem, result: Result<(), PoolError>) -> bool {
        match result {
            Ok(()) => true,
            Err(e) => {
                self.lock().last_error = Some(format!("{item}: issue update: {e}"));
                false
            }
        }
    }
}

/// The link of the issue behind `meta`'s item, when its project wants it
/// kept informed and the link is a GitHub issue's.
fn reporting_issue(project: &Project, meta: &ItemMeta) -> Option<String> {
    let reports = project.issues.as_ref().is_some_and(|s| s.report_back);
    let url = meta
        .issue_url
        .as_deref()
        .filter(|u| github::is_issue_url(u))?;
    reports.then(|| url.to_string())
}

/// The link of the issue to tell that an agent picked `meta`'s item up: the
/// reported-to one, or any GitHub issue the item was imported by hand from
/// with that asked for.
fn pickup_issue(project: &Project, meta: &ItemMeta) -> Option<String> {
    if meta.pickup_note {
        meta.issue_url.clone().filter(|u| github::is_issue_url(u))
    } else {
        reporting_issue(project, meta)
    }
}

/// The pickup comment, which promises a closing summary only when one will
/// follow.
fn pickup_comment(reports_back: bool) -> &'static str {
    if reports_back {
        "An AI worker has picked up this issue and is working on it. \
         A summary and the pull request link will follow here."
    } else {
        "An AI worker has picked up this issue and is working on it."
    }
}

/// The GitHub issue link on a line of its own in the text of an item made
/// from an issue.
fn issue_link(body: &str) -> Option<String> {
    body.lines()
        .map(str::trim)
        .find(|l| github::is_issue_url(l))
        .map(str::to_string)
}

/// The closing comment: the pull request that resolves the issue, and what
/// the agent said it did.
fn completion_comment(pr_url: Option<&str>, summary: Option<&str>) -> String {
    let mut body = match pr_url {
        Some(url) => format!("This issue was resolved by {url}, which has been merged.\n"),
        None => "An AI worker has finished this issue.\n".to_string(),
    };
    if let Some(summary) = summary {
        body.push_str("\n## Summary\n\n");
        body.push_str(summary);
        body.push('\n');
    }
    body
}

/// The agent's summary in a result report, shortened.
fn agent_summary(report: &str) -> Option<String> {
    let start = report.find("\n## Agent summary")?;
    let section = &report[start + 1..];
    let text = section.split_once('\n')?.1;
    let text = text.split("\n## ").next().unwrap_or(text).trim();
    if text.is_empty() {
        return None;
    }
    let mut cut = text.len().min(MAX_SUMMARY);
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    Some(if cut < text.len() {
        format!("{}…", &text[..cut])
    } else {
        text.to_string()
    })
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;
    use crate::{IssueOrder, IssueSource};

    fn project(report_back: bool) -> Project {
        let mut project = Project::new("p", "spec", "repo");
        project.issues = Some(IssueSource {
            url: "https://github.com/o/r/issues".into(),
            limit: 1,
            order: IssueOrder::Fifo,
            token: None,
            report_back,
        });
        project
    }

    fn meta(url: &str) -> ItemMeta {
        ItemMeta {
            issue_url: Some(url.into()),
            ..ItemMeta::default()
        }
    }

    #[test]
    fn only_asked_for_github_issues_are_reported_to() {
        let url = "https://github.com/o/r/issues/4";
        assert_eq!(
            reporting_issue(&project(true), &meta(url)).as_deref(),
            Some(url)
        );
        assert_eq!(reporting_issue(&project(false), &meta(url)), None);
        assert_eq!(
            reporting_issue(&project(true), &meta("https://gitlab.com/g/p/-/issues/4")),
            None
        );
        assert_eq!(reporting_issue(&project(true), &ItemMeta::default()), None);
    }

    #[test]
    fn a_hand_imported_issue_can_ask_for_the_pickup_note() {
        let url = "https://github.com/o/r/issues/4";
        let asked = ItemMeta {
            pickup_note: true,
            ..meta(url)
        };
        assert_eq!(pickup_issue(&project(false), &asked).as_deref(), Some(url));
        assert_eq!(pickup_issue(&project(true), &asked).as_deref(), Some(url));
        assert_eq!(pickup_issue(&project(false), &meta(url)), None);
        let page = ItemMeta {
            pickup_note: true,
            ..meta("https://example.com/tickets/4")
        };
        assert_eq!(pickup_issue(&project(true), &page), None);
    }

    #[test]
    fn only_a_reported_to_issue_is_promised_a_summary() {
        assert!(pickup_comment(true).contains("will follow"));
        assert!(!pickup_comment(false).contains("will follow"));
    }

    #[test]
    fn the_link_is_found_in_an_imported_items_text() {
        let body = "Resolve issue #4: T\n\nhttps://github.com/o/r/issues/4\n\nDetails\n";
        assert_eq!(
            issue_link(body).as_deref(),
            Some("https://github.com/o/r/issues/4")
        );
        assert_eq!(issue_link("Resolve it\n\nno link"), None);
    }

    #[test]
    fn the_summary_is_the_agent_section_of_the_report() {
        let report = "# issue-4.txt\n\n- Project: p\n\n## Commits\n\n- abc\n\n\
                      ## Agent summary (rework)\n\nFixed it.\n\nMore.\n\n## Other\n\nx\n";
        assert_eq!(agent_summary(report).as_deref(), Some("Fixed it.\n\nMore."));
        assert_eq!(agent_summary("# r\n\n## Commits\n"), None);
    }

    #[test]
    fn the_closing_comment_links_the_pull_request() {
        let body = completion_comment(Some("https://github.com/o/r/pull/9"), Some("Done."));
        assert!(body.contains("https://github.com/o/r/pull/9"));
        assert!(body.ends_with("Done.\n"));
    }
}
