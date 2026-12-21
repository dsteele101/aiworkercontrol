//! Taking over a pull request opened elsewhere: it joins the queue in review,
//! where feedback on it is reworked like on any other item's.

use work_queue::{State as ItemState, WorkItem};

use super::Supervisor;
use crate::github::{self, PrState};
use crate::history::EventKind;
use crate::issues::{self, Issue};
use crate::{IssueSource, ItemMeta, PoolError, Project, git};

impl Supervisor {
    /// Adds the open pull request at `link` to the queue, in review, as the
    /// item `pr-<number>.txt` of the project that opens pull requests
    /// against its repository. The pull request's branch must be on that
    /// project's push remote: it is fetched as the item's `ai/` branch, and
    /// reworks are pushed back to it without replacing anything.
    pub async fn import_pull_request(&self, link: &str) -> Result<WorkItem, PoolError> {
        let (url, owner, repo, number) = canonical_link(link)?;
        let config = self.config();
        let full_name = format!("{owner}/{repo}");
        let (project, pr) = config
            .projects
            .iter()
            .find_map(|p| {
                let pr = p.pr.as_ref()?;
                pr.repo.eq_ignore_ascii_case(&full_name).then_some((p, pr))
            })
            .ok_or(PoolError::NoProjectForRepo(full_name))?;

        let queue = self.queue();
        for state in ItemState::ALL {
            for item in queue.list(state)? {
                if self.pull_request(state, &item).as_deref() == Some(url.as_str()) {
                    return Err(PoolError::AlreadyImported { url, item });
                }
            }
        }

        let gh = github::program(config.cli_dir.as_deref());
        let info = github::pr_info(&gh, &url).await?;
        if info.state != PrState::Open {
            return Err(PoolError::PullRequestNotOpen(url));
        }
        let remote_url = git::remote_url(&project.repo, &pr.push_remote).await?;
        let remote_owner =
            github::owner_from_url(&remote_url).ok_or_else(|| PoolError::NotGitHub {
                remote: pr.push_remote.clone(),
                url: remote_url.clone(),
            })?;
        if !info.head_owner.eq_ignore_ascii_case(&remote_owner) {
            return Err(PoolError::ForeignBranch {
                url,
                head: format!("{}:{}", info.head_owner, info.head_branch),
                remote: pr.push_remote.clone(),
            });
        }

        let item = WorkItem::new(&project.name, format!("pr-{number}.txt"));
        let body = format!(
            "Imported pull request: {title}\n\n{url}\n",
            title = info.title
        );
        // Creating the item file claims its name before anything else is touched.
        queue.add(ItemState::InReview, &item, &body)?;
        let meta = ItemMeta {
            title: Some(info.title.clone()),
            pr_url: Some(url),
            pr_title: Some(info.title.clone()),
            pushed_head: Some(info.head),
            remote_branch: Some(info.head_branch.clone()),
            ..ItemMeta::default()
        };
        let imported = async {
            let source = git::push_url(&project.repo, &pr.push_remote).await?;
            git::fetch_into(
                &project.repo,
                &source,
                &info.head_branch,
                &Project::branch(&item),
            )
            .await?;
            meta.save(queue, ItemState::InReview, &item)
        }
        .await;
        if let Err(e) = imported {
            // Leave nothing behind that would block a retry.
            let _ = std::fs::remove_file(queue.path(ItemState::InReview, &item));
            return Err(e);
        }
        self.shared.record(&item, EventKind::Imported, None);
        self.shared.touched();
        Ok(item)
    }

    /// Adds the issue or page at `link` to the queue, in `open`, as an item of
    /// `project`. A link to an issue on GitHub, GitLab, Bitbucket Cloud or
    /// Gitea/Forgejo is read through the service's API and named
    /// `issue-<number>.txt`, like the issues a project's issue source brings
    /// in; any other page is read as a web page and named `url-<…>.txt`.
    ///
    /// Without `project`, the one whose pull requests or issue source are for
    /// the link's repository takes it, or the only project there is.
    ///
    /// With `pickup_note`, a GitHub issue gets a comment when an agent picks
    /// the item up, whether or not the project keeps its issues informed.
    pub async fn import_issue_link(
        &self,
        link: &str,
        project: Option<&str>,
        pickup_note: bool,
    ) -> Result<WorkItem, PoolError> {
        let link = link.trim();
        let config = self.config();
        let project = match project.filter(|p| !p.is_empty()) {
            Some(name) => config
                .projects
                .iter()
                .find(|p| p.name == name)
                .ok_or_else(|| PoolError::UnknownProject(name.to_string()))?,
            None => {
                let repo = issues::linked_repo(link);
                let by_repo = repo.as_deref().and_then(|repo| {
                    config.projects.iter().find(|p| {
                        p.pr.as_ref()
                            .is_some_and(|pr| pr.repo.eq_ignore_ascii_case(repo))
                            || p.issues
                                .as_ref()
                                .is_some_and(|s| issues::same_repo(link, &s.url))
                    })
                });
                match (by_repo, config.projects.as_slice()) {
                    (Some(p), _) | (None, [p]) => p,
                    _ => return Err(PoolError::NoProjectForLink(link.to_string())),
                }
            }
        };

        let queue = self.queue();
        let known = |file: &str| -> Result<Option<WorkItem>, PoolError> {
            for state in ItemState::ALL {
                if let Some(item) = queue
                    .list(state)?
                    .into_iter()
                    .find(|i| i.project == project.name && i.file == file)
                {
                    return Ok(Some(item));
                }
            }
            Ok(None)
        };
        let already = |item| PoolError::AlreadyImported {
            url: link.to_string(),
            item,
        };

        // The token of the project's issue source serves the same service.
        let token = project
            .issues
            .as_ref()
            .filter(|s| issues::same_repo(link, &s.url))
            .and_then(|s| s.token.as_deref());
        let issue = issues::fetch_link(link, token).await?;
        let file = match issue.number {
            Some(number) => issue_file(number),
            None => page_file(&issue.url),
        };
        if let Some(item) = known(&file)? {
            return Err(already(item));
        }

        let item = WorkItem::new(&project.name, file);
        let body = match issue.number {
            Some(number) => issue_body(number, &issue.title, &issue.url, &issue.body),
            None => format!(
                "Do the work described at {url}: {title}\n\n{description}\n",
                title = issue.title,
                url = issue.url,
                description = issue.body.trim(),
            ),
        };
        queue.add(ItemState::Open, &item, &body)?;
        let saved = ItemMeta {
            title: Some(issue.title.clone()),
            issue_url: Some(issue.url.clone()),
            pickup_note,
            ..ItemMeta::default()
        }
        .save(queue, ItemState::Open, &item);
        if let Err(e) = saved {
            // Leave nothing behind that would block a retry.
            let _ = std::fs::remove_file(queue.path(ItemState::Open, &item));
            return Err(e);
        }
        self.shared
            .record(&item, EventKind::Imported, Some(issue.url));
        self.shared.touched();
        Ok(item)
    }

    /// Tops up each active project's open items with issues from its issue source:
    /// as many as it takes to have the source's `limit` imported issues
    /// waiting, chosen in its order and added as `issue-<number>.txt`. An
    /// issue already in the queue in any state is not brought in again.
    /// Returns the new items, and why any project's issues could not be read.
    pub async fn import_issues(&self) -> (Vec<WorkItem>, Vec<PoolError>) {
        let mut added = Vec::new();
        let mut errors = Vec::new();
        for project in self.config().projects {
            let Some(source) = project.issues.as_ref().filter(|_| project.active) else {
                continue;
            };
            match self.import_project_issues(&project.name, source).await {
                Ok(items) => added.extend(items),
                Err(e) => errors.push(e),
            }
        }
        if !added.is_empty() {
            self.shared.touched();
        }
        (added, errors)
    }

    async fn import_project_issues(
        &self,
        project: &str,
        source: &IssueSource,
    ) -> Result<Vec<WorkItem>, PoolError> {
        let queue = self.queue();
        let waiting = queue
            .list(ItemState::Open)?
            .iter()
            .filter(|i| i.project == project && i.file.starts_with(ISSUE_PREFIX))
            .count();
        let room = (source.limit as usize).saturating_sub(waiting);
        if room == 0 {
            return Ok(Vec::new());
        }
        let mut known = std::collections::HashSet::new();
        for state in ItemState::ALL {
            known.extend(
                queue
                    .list(state)?
                    .into_iter()
                    .filter(|i| i.project == project)
                    .map(|i| i.file),
            );
        }
        // Issues opened from research findings wait for the user's word,
        // or were left for others.
        let held = self.shared.issues_held_by_findings(project)?;
        let open = untaken(issues::fetch_open(source).await?, &known, &held);
        let mut added = Vec::new();
        for issue in issues::ordered(open, source.order).into_iter().take(room) {
            let item = WorkItem::new(project, issue_file(issue.number));
            let body = issue_body(issue.number, &issue.title, &issue.url, &issue.body);
            queue.add(ItemState::Open, &item, &body)?;
            ItemMeta {
                title: Some(issue.title.clone()),
                issue_url: Some(issue.url.clone()),
                ..ItemMeta::default()
            }
            .save(queue, ItemState::Open, &item)?;
            self.shared
                .record(&item, EventKind::Imported, Some(issue.url));
            added.push(item);
        }
        Ok(added)
    }
}

/// What names the items made from issues.
const ISSUE_PREFIX: &str = "issue-";

/// The `open` issues the issue source may bring in: those with no item in
/// the queue (`known` files) and not `held` by research findings.
fn untaken(
    mut open: Vec<Issue>,
    known: &std::collections::HashSet<String>,
    held: &std::collections::BTreeSet<u64>,
) -> Vec<Issue> {
    open.retain(|issue| {
        !known.contains(&issue_file(issue.number)) && !held.contains(&issue.number)
    });
    open
}

/// The file of the item made from issue `number`.
pub(super) fn issue_file(number: u64) -> String {
    format!("{ISSUE_PREFIX}{number}.txt")
}

/// The text of the item made from issue `number`.
pub(super) fn issue_body(number: u64, title: &str, url: &str, description: &str) -> String {
    format!(
        "Resolve issue #{number}: {title}\n\n{url}\n\n{description}\n",
        description = description.trim(),
    )
}

/// What names the items made from any other page: its link, as a short
/// readable name and a hash that tells links apart.
fn page_file(url: &str) -> String {
    let slug: String = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let slug = slug
        .get(..slug.len().min(40))
        .unwrap_or(slug)
        .trim_end_matches('-');
    // FNV-1a: stable across runs, so the same link is found again.
    let hash = url.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("url-{slug}-{:08x}.txt", hash & 0xffff_ffff)
}

/// `(url, owner, repo, number)` of a pull request link, with any trailing
/// page (`/files`), query or fragment dropped.
fn canonical_link(link: &str) -> Result<(String, String, String, String), PoolError> {
    let bad = || PoolError::NotPullRequestLink(link.trim().to_string());
    let trimmed = link.trim();
    let path = trimmed
        .strip_prefix("http://")
        .map(|rest| format!("https://{rest}"))
        .unwrap_or_else(|| trimmed.to_string());
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let (owner, repo, number) = github::parse_pr_url(path).ok_or_else(bad)?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    Ok((
        format!("https://github.com/{owner}/{repo}/pull/{number}"),
        owner.to_string(),
        repo.to_string(),
        number.to_string(),
    ))
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    #[test]
    fn issues_in_the_queue_or_held_by_findings_are_not_taken_in() {
        let issue = |number| Issue {
            number,
            title: format!("t{number}"),
            body: String::new(),
            url: String::new(),
        };
        let known = std::collections::HashSet::from([issue_file(1)]);
        let held = std::collections::BTreeSet::from([2]);
        let left: Vec<u64> = untaken(vec![issue(1), issue(2), issue(3)], &known, &held)
            .into_iter()
            .map(|i| i.number)
            .collect();
        assert_eq!(left, [3]);
    }

    #[test]
    fn pages_are_named_after_their_links() {
        let a = page_file("https://example.com/tickets/42?x=1");
        assert!(
            a.starts_with("url-example-com-tickets-42-") && a.ends_with(".txt"),
            "{a}"
        );
        assert_eq!(a, page_file("https://example.com/tickets/42?x=1"));
        assert_ne!(a, page_file("https://example.com/tickets/42?x=2"));
    }

    #[test]
    fn links_are_reduced_to_the_pull_request() {
        for link in [
            "https://github.com/up/repo/pull/7",
            "  https://github.com/up/repo/pull/7/files\n",
            "https://github.com/up/repo/pull/7#issuecomment-1",
            "https://github.com/up/repo/pull/7?diff=split",
            "http://github.com/up/repo/pull/7",
        ] {
            let (url, owner, repo, number) = canonical_link(link).unwrap();
            assert_eq!(url, "https://github.com/up/repo/pull/7", "{link}");
            assert_eq!(
                (owner.as_str(), repo.as_str(), number.as_str()),
                ("up", "repo", "7")
            );
        }
    }

    #[test]
    fn other_links_are_refused() {
        for link in [
            "",
            "up/repo#7",
            "https://github.com/up/repo/issues/7",
            "https://github.com/up/repo/pull/seven",
            "https://gitlab.com/up/repo/pull/7",
        ] {
            assert!(
                matches!(canonical_link(link), Err(PoolError::NotPullRequestLink(_))),
                "{link}"
            );
        }
    }
}
