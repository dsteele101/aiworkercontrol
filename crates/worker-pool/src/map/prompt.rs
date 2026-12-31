//! What a mapping agent is asked, and how its report is read.

use serde::Deserialize;

use super::{Dependency, ProjectMap};
use crate::Project;
use crate::prompt::{WAITING, find_json};

/// The most changed files listed in the prompt for an update.
const CHANGED_LIMIT: usize = 400;

/// A mapping agent's report: the whole map, or for an update, what changed.
#[derive(Debug, Deserialize)]
pub(crate) struct Report {
    #[serde(default)]
    pub overview: String,
    pub components: Vec<Reported>,
    /// For an update, the ids of components that are no more.
    #[serde(default)]
    pub removed: Vec<String>,
}

/// A component as the agent reports it.
#[derive(Debug, Deserialize)]
pub(crate) struct Reported {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub guide: String,
    #[serde(default)]
    pub depends_on: Vec<Dependency>,
}

impl Report {
    /// Reads the report out of the agent's final message.
    pub fn parse(message: &str) -> Option<Self> {
        find_json(message)
    }
}

/// What the agent is there for, and the rules it works under.
fn opening(project: &Project) -> String {
    format!(
        "You are an autonomous mapping agent. You map the codebase of the project \
         \"{name}\", so that the people and coding agents who work on it can see how it \
         ties together and find their way around it.\n\n\
         You are in a scratch git worktree of the repository at `{base}`. It is thrown \
         away when you finish.\n\n\
         Rules:\n\
         - Do not change, commit or push anything, and do not switch branches.\n\
         - Learn the project by reading it: its documentation and agent instructions \
           (README, CLAUDE.md, AGENTS.md or similar), its manifests and build files, and \
           the code itself. You do not need to build or run it.\n\
         - Write down only what you saw in the repository, never guesses.\n\
         {WAITING}\n",
        name = project.name,
        base = project.base_ref,
    )
}

/// What a component is, and the JSON each one is reported as.
const COMPONENTS: &str = "\
     A component is a part of the project someone would work on as a unit: a crate or \
     package, a service, a layer or group of modules, the user interface, the build and \
     CI setup, the documentation. Split a large crate or package into the parts it is \
     made of, and keep small, closely tied things together. A small project may have \
     three components, a large one up to forty.\n\n\
     Report each component as:\n\
     {\"id\": \"...\", \"name\": \"...\", \"paths\": [\"...\"], \"summary\": \"...\", \
     \"guide\": \"...\", \"depends_on\": [{\"on\": \"...\", \"why\": \"...\"}]}\n\
     - \"id\": a short unique name in lowercase letters, digits and dashes.\n\
     - \"name\": the name people on the project would use for it.\n\
     - \"paths\": the files and directories it is made of, relative to the repository's \
       root, without wildcards. A file belongs to the component with the most specific \
       path. Between them the components should cover every file in the repository.\n\
     - \"summary\": what it does, in one or two sentences.\n\
     - \"guide\": what an agent should know before changing it, in Markdown, in 150 to \
       400 words: what it is responsible for and what it leaves to others; the key files, \
       types and functions, by name; how it works; the conventions and invariants to \
       keep; the exact commands that check and test it; and what is easy to get wrong.\n\
     - \"depends_on\": the ids of the components it uses directly, each with a few words \
       on what for. Take these from the code: imports, manifests, calls, files read.\n";

/// The prompt for mapping `project` from nothing.
pub(crate) fn full_prompt(project: &Project) -> String {
    format!(
        "{opening}{COMPONENTS}\n\
         Finish with the map as a single JSON object and nothing after it:\n\
         {{\"overview\": \"...\", \"components\": [...]}}\n\
         - \"overview\": how the project is put together as a whole and how its \
           components work with each other, in a paragraph or two.\n",
        opening = opening(project),
    )
}

/// The prompt for bringing `map` up to date after the base changed the files
/// `changed` since.
pub(crate) fn update_prompt(project: &Project, map: &ProjectMap, changed: &[String]) -> String {
    let mut listed: String = changed
        .iter()
        .take(CHANGED_LIMIT)
        .map(|f| format!("- {f}\n"))
        .collect();
    if changed.len() > CHANGED_LIMIT {
        listed.push_str(&format!(
            "- and {} more; see `git diff --stat`\n",
            changed.len() - CHANGED_LIMIT
        ));
    }
    // Serializing these plain structs cannot fail.
    let components = serde_json::to_string(&map.components).unwrap_or_default();
    format!(
        "{opening}The project was mapped at commit {commit}. Since then these files \
         changed:\n{listed}\n\
         Bring the map up to date with that: look at `git diff {commit}..HEAD` and \
         `git log {commit}..HEAD`, and read the code where you need more. Leave alone \
         what the changes do not make wrong or incomplete.\n\n\
         The map as it is:\n\
         <overview>\n{overview}\n</overview>\n\
         <components>\n{components}\n</components>\n\n\
         {COMPONENTS}\n\
         Finish with what changes on the map as a single JSON object and nothing after \
         it:\n\
         {{\"overview\": \"...\", \"components\": [...], \"removed\": [\"...\"]}}\n\
         - \"overview\": the new overview, or \"\" if the old one still holds.\n\
         - \"components\": only the new components and those that need changing, each in \
           full, since it replaces the old one with the same id. Keep the ids of \
           components that are still there. Empty if nothing on the map changes.\n\
         - \"removed\": the ids of components that are no more, or that you split or \
           merged into others.\n",
        opening = opening(project),
        commit = map.commit,
        overview = map.overview,
    )
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    #[test]
    fn reads_a_report_after_other_words_and_a_fence() {
        let report = Report::parse(
            "Here {it} is:\n```json\n{\"overview\": \"o\", \"components\": \
             [{\"id\": \"a\", \"paths\": [\"a\"], \"depends_on\": [{\"on\": \"b\"}]}]}\n```",
        )
        .unwrap();
        assert_eq!(report.overview, "o");
        assert_eq!(report.components[0].depends_on[0].on, "b");
        assert!(report.removed.is_empty());
        // One component alone is not a report.
        assert!(Report::parse("{\"id\": \"a\", \"paths\": []}").is_none());
    }

    #[test]
    fn an_update_names_the_changes_and_shows_the_map() {
        let project = Project::new("demo", "/spec", "/dev/demo");
        let map = ProjectMap {
            commit: "abc123".into(),
            mapped_at: 1,
            mapped_by: "Claude".into(),
            overview: "Two parts.".into(),
            components: Vec::new(),
            unmapped: 0,
        };
        let changed: Vec<String> = (0..CHANGED_LIMIT + 2).map(|n| format!("f{n}")).collect();
        let prompt = update_prompt(&project, &map, &changed);
        assert!(prompt.contains("git diff abc123..HEAD"));
        assert!(prompt.contains("- f0\n"));
        assert!(prompt.contains("- and 2 more"));
        assert!(prompt.contains("<overview>\nTwo parts.\n</overview>"));
        assert!(!full_prompt(&project).contains("removed"));
    }
}
