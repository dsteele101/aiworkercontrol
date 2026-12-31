//! Pointing an item's run at the component guides, and noting which of them
//! its agent opened.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::ProjectMap;

/// How a run used the component guides it was given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuideUse {
    /// The commit the guides described.
    pub commit: String,
    /// The ids of the components whose guides the agent opened, as far as
    /// its tool calls tell; empty if it opened none.
    #[serde(default)]
    pub components: Vec<String>,
}

/// The part of an item's prompt that points the agent at the guides of
/// `map`, kept in the directory `dir`.
pub(crate) fn section(map: &ProjectMap, dir: &Path) -> String {
    let mut text = format!(
        "\nThis project has been mapped. Its components are listed below, each with a \
         guide file that says what it is responsible for, where things are, what it \
         depends on and how to test it. Use the map as your guide to the codebase: before \
         you explore the code, pick the components this work touches and read their guide \
         files, one file per path, and leave the others unread. The map describes commit \
         {commit}; where it and the code disagree, trust the code. Do not edit the guide \
         files.\n\n\
         <project-map>\n{overview}\n\n",
        commit = map.commit,
        overview = map.overview,
    );
    for c in &map.components {
        text.push_str(&format!(
            "- {name} ({paths}): {summary} Guide: {guide}\n",
            name = c.name,
            paths = c
                .paths
                .iter()
                .map(|p| if p.is_empty() { "." } else { p })
                .collect::<Vec<_>>()
                .join(", "),
            summary = c.summary,
            guide = dir.join(format!("{}.md", c.id)).display(),
        ));
    }
    text.push_str("</project-map>\n");
    text
}

/// The guides a run was given, and those its agent has opened so far.
#[derive(Debug)]
pub(crate) struct GuideReads {
    /// The directory the guides are in.
    pub dir: PathBuf,
    commit: String,
    known: Vec<String>,
    opened: BTreeSet<String>,
}

impl GuideReads {
    pub fn new(map: &ProjectMap, dir: PathBuf) -> Self {
        Self {
            dir,
            commit: map.commit.clone(),
            known: map.components.iter().map(|c| c.id.clone()).collect(),
            opened: BTreeSet::new(),
        }
    }

    /// Notes the guides a tool call opens, given its salient argument: a
    /// path, or a command that names one or more. Once a command mentions the
    /// guides' directory, bare file names in it count too, as after a `cd`.
    pub fn observe(&mut self, detail: &str) {
        let dir = self.dir.to_string_lossy().into_owned();
        if !detail.contains(&dir) {
            return;
        }
        let words = detail.split(|c: char| c.is_whitespace() || "\"'`;|&()<>".contains(c));
        for word in words {
            for path in braces(word) {
                let name = match path.rsplit_once('/') {
                    Some((parent, name)) if parent.ends_with(&dir) => name,
                    Some(_) => continue,
                    None => &path,
                };
                let Some(pattern) = name.strip_suffix(".md").or(name.strip_suffix('*')) else {
                    continue;
                };
                for id in &self.known {
                    let hit = match name.split_once('*') {
                        Some((start, _)) => id.starts_with(start),
                        None => id == pattern,
                    };
                    if hit {
                        self.opened.insert(id.clone());
                    }
                }
            }
        }
    }

    /// What to record of them.
    pub fn into_use(self) -> GuideUse {
        GuideUse {
            commit: self.commit,
            components: self.opened.into_iter().collect(),
        }
    }
}

/// `word` with its first `{a,b}` spelled out, as a shell would.
fn braces(word: &str) -> Vec<String> {
    let parts = word
        .split_once('{')
        .and_then(|(start, rest)| rest.split_once('}').map(|(mid, end)| (start, mid, end)));
    match parts {
        Some((start, mid, end)) => mid.split(',').map(|m| format!("{start}{m}{end}")).collect(),
        None => vec![word.to_string()],
    }
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::super::Component;
    use super::*;

    fn map() -> ProjectMap {
        let component = |id: &str| Component {
            id: id.into(),
            name: id.to_uppercase(),
            paths: vec![format!("crates/{id}")],
            files: 1,
            summary: format!("Does {id}."),
            guide: String::new(),
            depends_on: Vec::new(),
        };
        ProjectMap {
            commit: "abc".into(),
            mapped_at: 1,
            mapped_by: "Claude".into(),
            overview: "Three parts.".into(),
            components: ["pool", "pool-api", "server"].map(component).into(),
            unmapped: 0,
        }
    }

    fn opened(details: &[&str]) -> Vec<String> {
        let mut reads = GuideReads::new(&map(), "/w/maps/demo/guide".into());
        for detail in details {
            reads.observe(detail);
        }
        reads.into_use().components
    }

    #[test]
    fn the_prompt_lists_each_component_with_its_guide() {
        let text = section(&map(), Path::new("/w/maps/demo/guide"));
        assert!(text.contains("The map describes commit abc;"));
        assert!(text.contains("<project-map>\nThree parts.\n"));
        assert!(
            text.contains("- POOL (crates/pool): Does pool. Guide: /w/maps/demo/guide/pool.md\n")
        );
    }

    #[test]
    fn opened_guides_are_read_from_paths_and_commands() {
        assert_eq!(opened(&["/w/maps/demo/guide/pool.md"]), ["pool"]);
        assert_eq!(
            opened(&["cat /w/maps/demo/guide/server.md && ls crates/pool.md"]),
            ["server"]
        );
        assert_eq!(
            opened(&["cat '/w/maps/demo/guide/pool.md' \"/w/maps/demo/guide/server.md\""]),
            ["pool", "server"]
        );
        assert_eq!(
            opened(&["cd /w/maps/demo/guide; head -50 pool-api.md server.md"]),
            ["pool-api", "server"]
        );
        assert_eq!(
            opened(&["cat /w/maps/demo/guide/{pool,server}.md"]),
            ["pool", "server"]
        );
        assert_eq!(
            opened(&["cat /w/maps/demo/guide/pool*.md"]),
            ["pool", "pool-api"]
        );
        assert_eq!(opened(&["cat /w/maps/demo/guide/*"]).len(), 3);
    }

    #[test]
    fn other_calls_open_no_guide() {
        assert!(opened(&["cat server.md", "ls /w/maps/demo/guide"]).is_empty());
        assert!(opened(&["cat /w/maps/demo/guide/nothing.md"]).is_empty());
    }
}
