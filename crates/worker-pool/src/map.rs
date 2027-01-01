//! The map of a project: the components its codebase is made of, how they
//! depend on one another, and a guide to each for the agents to work from.
//!
//! An agent draws the map from the repository's base in a scratch worktree.
//! When the base has moved on since, a later run only brings the components
//! the changes touch up to date. A project's map is kept in
//! `maps/<project>/` in the work directory: `map.json`, the pull requests
//! last read from GitHub in `pulls.json`, one Markdown file per component
//! in `guide/`, which item runs are pointed at when there is a map, and the
//! versions the map has gone through in `history/`.

mod guide;
mod prompt;
mod revisions;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::PoolError;

pub use guide::GuideUse;
pub(crate) use guide::{GuideReads, section};
pub(crate) use prompt::{Report, full_prompt, update_prompt};
pub use revisions::{MapHistory, MapRevision};

/// The longest a component's id, and so its guide's file name, may be.
const ID_CHARS: usize = 60;

/// One part of a project that is worked on as a unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    /// Its name in links and its guide's file name: lowercase letters,
    /// digits and `-`, unique within the map.
    pub id: String,
    /// Its name.
    pub name: String,
    /// The files and directories it is made of, relative to the repository's
    /// root. A file belongs to the component with the most specific path.
    pub paths: Vec<String>,
    /// How many of the repository's files belong to it.
    pub files: u32,
    /// What it does, in a sentence or two.
    pub summary: String,
    /// What to know before changing it, in Markdown.
    pub guide: String,
    /// The components it relies on.
    pub depends_on: Vec<Dependency>,
}

/// A component's reliance on another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    /// The id of the component relied on.
    pub on: String,
    /// What for.
    #[serde(default)]
    pub why: String,
}

/// A project's components and how they tie together, as of one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMap {
    /// The commit of the project's base it describes.
    pub commit: String,
    /// When it was last brought up to date, in Unix seconds.
    pub mapped_at: u64,
    /// The provider whose agent did that, as its label.
    pub mapped_by: String,
    /// How the project is put together as a whole.
    pub overview: String,
    /// Its components, by name.
    pub components: Vec<Component>,
    /// How many of the repository's files belong to no component.
    pub unmapped: u32,
}

/// Where a pull request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    /// Waiting to be merged.
    Open,
    /// Merged.
    Merged,
    /// Closed without being merged.
    Closed,
}

/// A pull request as read from GitHub and kept beside the map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pull {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: PullState,
    pub author: String,
    pub branch: String,
    pub files: Vec<String>,
}

/// A pull request placed on the map: the components it changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MappedPull {
    /// Its number.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Its link.
    pub url: String,
    /// Where it stands.
    pub state: PullState,
    /// The GitHub login of who opened it.
    pub author: String,
    /// Whether it is on one of the workers' `ai/` branches rather than the
    /// project's own.
    pub from_worker: bool,
    /// The ids of the components it changes, those with most files first.
    pub components: Vec<String>,
    /// How many of its files belong to no component.
    pub unmapped: u32,
}

/// Everything the map page shows of a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MapView {
    /// The project.
    pub project: String,
    /// Its map, once it has one.
    pub map: Option<ProjectMap>,
    /// Its latest pull requests, newest first; empty until it has a map.
    pub pulls: Vec<MappedPull>,
    /// Whether an agent is mapping it now.
    pub mapping: bool,
    /// Whether it is mapped again as its base changes.
    pub auto: bool,
    /// Why the last attempt to map it failed, if it did.
    pub error: Option<String>,
}

/// The directory `project`'s map is kept in, under the queue's `root`.
pub(crate) fn dir(root: &Path, project: &str) -> PathBuf {
    root.join("maps").join(project)
}

/// The directory of the component guides in a map's directory `dir`.
pub(crate) fn guide_dir(dir: &Path) -> PathBuf {
    dir.join("guide")
}

/// `name` as an id: lowercase letters and digits, with single dashes for
/// everything else, so it is always safe as a file name.
fn slug(name: &str) -> String {
    let mut id = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c.to_ascii_lowercase());
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
        if id.len() == ID_CHARS {
            break;
        }
    }
    id.trim_end_matches('-').to_string()
}

/// `path` relative to the repository's root, without `./` or a trailing `/`;
/// empty for the root itself.
fn clean_path(path: &str) -> &str {
    let path = path.trim().trim_start_matches("./").trim_matches('/');
    if path == "." { "" } else { path }
}

/// Whether `file` is `path` or inside it.
fn covers(path: &str, file: &str) -> bool {
    path.is_empty()
        || file
            .strip_prefix(path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl ProjectMap {
    /// The map that `report` makes of `previous`, or on its own, for a
    /// repository holding `files` at `commit`. Paths that match no file are
    /// left out, and so are components with none left and dependencies on
    /// components that are not there. `None` if that leaves nothing.
    pub(crate) fn build(
        previous: Option<Self>,
        report: Report,
        files: &[String],
        commit: String,
        mapped_by: &str,
        now: u64,
    ) -> Option<Self> {
        let (old_overview, old) = previous
            .map(|m| (m.overview, m.components))
            .unwrap_or_default();
        let mut components: BTreeMap<String, Component> =
            old.into_iter().map(|c| (c.id.clone(), c)).collect();
        for id in &report.removed {
            components.remove(&slug(id));
        }
        for new in report.components {
            let id = match slug(&new.id) {
                id if id.is_empty() => slug(&new.name),
                id => id,
            };
            if id.is_empty() {
                continue;
            }
            let name = match new.name.trim() {
                "" => id.clone(),
                name => name.to_string(),
            };
            let component = Component {
                id: id.clone(),
                name,
                paths: new.paths,
                files: 0,
                summary: new.summary.trim().to_string(),
                guide: new.guide.trim().to_string(),
                depends_on: new.depends_on,
            };
            components.insert(id, component);
        }
        components.retain(|_, c| {
            let paths: BTreeSet<String> = c
                .paths
                .iter()
                .map(|p| clean_path(p))
                .filter(|p| files.iter().any(|f| covers(p, f)))
                .map(str::to_string)
                .collect();
            c.paths = paths.into_iter().collect();
            !c.paths.is_empty()
        });
        if components.is_empty() {
            return None;
        }
        let ids: BTreeSet<String> = components.keys().cloned().collect();
        for (id, c) in &mut components {
            let mut seen = BTreeSet::new();
            for d in &mut c.depends_on {
                d.on = slug(&d.on);
                d.why = d.why.trim().to_string();
            }
            c.depends_on
                .retain(|d| d.on != *id && ids.contains(&d.on) && seen.insert(d.on.clone()));
        }
        let overview = match report.overview.trim() {
            "" => old_overview,
            text => text.to_string(),
        };
        let mut map = Self {
            commit,
            mapped_at: now,
            mapped_by: mapped_by.to_string(),
            overview,
            components: components.into_values().collect(),
            unmapped: 0,
        };
        let (counts, unmapped) = map.tally(files);
        map.unmapped = unmapped;
        for c in &mut map.components {
            c.files = counts.get(&c.id).copied().unwrap_or(0);
        }
        map.components
            .sort_by_cached_key(|c| (c.name.to_lowercase(), c.id.clone()));
        Some(map)
    }

    /// The component `file` belongs to: the one with the most specific path.
    fn owner(&self, file: &str) -> Option<&Component> {
        self.components
            .iter()
            .flat_map(|c| c.paths.iter().map(move |p| (p, c)))
            .filter(|(p, _)| covers(p, file))
            .max_by_key(|(p, _)| p.len())
            .map(|(_, c)| c)
    }

    /// How many of `files` belong to each component, by id, and to none.
    fn tally(&self, files: &[String]) -> (BTreeMap<String, u32>, u32) {
        let mut counts = BTreeMap::new();
        let mut unmapped = 0;
        for file in files {
            match self.owner(file) {
                Some(c) => *counts.entry(c.id.clone()).or_default() += 1,
                None => unmapped += 1,
            }
        }
        (counts, unmapped)
    }

    /// `pull` placed on the map.
    pub(crate) fn place(&self, pull: Pull) -> MappedPull {
        let (counts, unmapped) = self.tally(&pull.files);
        let mut touched: Vec<(String, u32)> = counts.into_iter().collect();
        touched.sort_by_key(|(_, files)| std::cmp::Reverse(*files));
        MappedPull {
            number: pull.number,
            title: pull.title,
            url: pull.url,
            state: pull.state,
            author: pull.author,
            from_worker: pull.branch.starts_with("ai/"),
            components: touched.into_iter().map(|(id, _)| id).collect(),
            unmapped,
        }
    }

    /// `component`'s guide file, as an agent reads it.
    fn guide_file(&self, component: &Component) -> String {
        let mut text = format!("# {}\n\n{}\n\n", component.name, component.summary);
        let paths: Vec<String> = component
            .paths
            .iter()
            .map(|p| format!("`{}`", if p.is_empty() { "." } else { p }))
            .collect();
        // Writing to a string cannot fail.
        let _ = writeln!(text, "- Files: {}", paths.join(", "));
        let line = |name: &str, id: &str, why: &str| {
            let why = if why.is_empty() {
                String::new()
            } else {
                format!(": {why}")
            };
            format!("  - {name} (`{id}.md`){why}\n")
        };
        if !component.depends_on.is_empty() {
            text.push_str("- Depends on:\n");
            for d in &component.depends_on {
                let name = self
                    .components
                    .iter()
                    .find(|c| c.id == d.on)
                    .map_or(d.on.as_str(), |c| c.name.as_str());
                text.push_str(&line(name, &d.on, &d.why));
            }
        }
        let used_by: Vec<(&Component, &Dependency)> = self
            .components
            .iter()
            .flat_map(|c| c.depends_on.iter().map(move |d| (c, d)))
            .filter(|(_, d)| d.on == component.id)
            .collect();
        if !used_by.is_empty() {
            text.push_str("- Used by:\n");
            for (c, d) in used_by {
                text.push_str(&line(&c.name, &c.id, &d.why));
            }
        }
        let _ = write!(text, "\n{}\n", component.guide);
        text
    }

    /// The map saved in `dir`, if there is one.
    pub(crate) fn load(dir: &Path) -> Result<Option<Self>, PoolError> {
        read_json(&dir.join("map.json"))
    }

    /// Saves the map and its guide files in `dir`, keeps it as a version if
    /// it changed, and removes the guides of components no longer on it.
    pub(crate) fn save(&self, dir: &Path) -> Result<(), PoolError> {
        let guides = guide_dir(dir);
        std::fs::create_dir_all(&guides).map_err(PoolError::io("create", &guides))?;
        for c in &self.components {
            replace(&guides.join(format!("{}.md", c.id)), &self.guide_file(c))?;
        }
        revisions::record(dir, self)?;
        write_json(&dir.join("map.json"), self)?;
        let entries = std::fs::read_dir(&guides).map_err(PoolError::io("list", &guides))?;
        for entry in entries {
            let path = entry.map_err(PoolError::io("list", &guides))?.path();
            let known = path
                .file_name()
                .and_then(|n| n.to_str()?.strip_suffix(".md"))
                .is_some_and(|id| self.components.iter().any(|c| c.id == id));
            // Guides are files; an agent's sandbox can leave directories here.
            if !known && !path.is_dir() {
                std::fs::remove_file(&path).map_err(PoolError::io("remove", &path))?;
            }
        }
        Ok(())
    }
}

/// The pull requests last saved in the map directory `dir`.
pub(crate) fn load_pulls(dir: &Path) -> Result<Vec<Pull>, PoolError> {
    Ok(read_json(&dir.join("pulls.json"))?.unwrap_or_default())
}

/// Saves `pulls` in the map directory `dir`.
pub(crate) fn save_pulls(dir: &Path, pulls: &[Pull]) -> Result<(), PoolError> {
    write_json(&dir.join("pulls.json"), &pulls)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, PoolError> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|source| PoolError::BadMeta {
                path: path.to_path_buf(),
                source,
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(PoolError::io("read", path)(e)),
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<(), PoolError> {
    // Serializing these plain structs cannot fail.
    replace(
        path,
        &serde_json::to_string_pretty(value).unwrap_or_default(),
    )
}

/// Writes `text` to `path`, replacing the file in one step.
fn replace(path: &Path, text: &str) -> Result<(), PoolError> {
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, text).map_err(PoolError::io("write", &temp))?;
    std::fs::rename(&temp, path).map_err(PoolError::io("replace", path))
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    fn files(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn built(previous: Option<ProjectMap>, report: &str, names: &[&str]) -> Option<ProjectMap> {
        let report = Report::parse(report).unwrap();
        ProjectMap::build(previous, report, &files(names), "c1".into(), "Claude", 5)
    }

    const TREE: [&str; 4] = ["README.md", "app/main.rs", "app/ui/page.rs", "store/db.rs"];

    fn sample() -> ProjectMap {
        built(
            None,
            r#"{"overview": "An app.", "components": [
                {"id": "App", "name": "App", "paths": ["./app/"], "summary": "Runs it.", "guide": "Start at main.",
                 "depends_on": [{"on": "Store", "why": "saves"}, {"on": "store"}, {"on": "app"}, {"on": "ghost"}]},
                {"id": "ui", "name": "UI", "paths": ["app/ui"], "summary": "Pages."},
                {"id": "../Store", "name": "Store", "paths": ["store", "gone"], "summary": "Keeps it."},
                {"id": "ghost", "name": "Ghost", "paths": ["nowhere"], "summary": "Not there."}]}"#,
            &TREE,
        )
        .unwrap()
    }

    #[test]
    fn a_report_is_checked_against_the_files() {
        let map = sample();
        let seen: Vec<_> = map
            .components
            .iter()
            .map(|c| (c.id.as_str(), c.files))
            .collect();
        // The more specific path takes the file, and the made-up part goes.
        assert_eq!(seen, [("app", 1), ("store", 1), ("ui", 1)]);
        assert_eq!(map.unmapped, 1, "README.md");
        let app = &map.components[0];
        assert_eq!(app.paths, ["app"]);
        assert_eq!(app.depends_on.len(), 1, "{:?}", app.depends_on);
        assert_eq!(app.depends_on[0].on, "store");
        assert_eq!(map.components[1].paths, ["store"]);

        assert!(built(None, r#"{"components": []}"#, &TREE).is_none());
    }

    #[test]
    fn an_update_keeps_what_it_does_not_name() {
        let map = built(
            Some(sample()),
            r#"{"components": [{"id": "store", "name": "Store", "paths": ["store"], "summary": "Now SQL."}],
                "removed": ["ui"]}"#,
            &TREE,
        )
        .unwrap();
        let seen: Vec<_> = map
            .components
            .iter()
            .map(|c| (c.id.as_str(), c.summary.as_str(), c.files))
            .collect();
        assert_eq!(seen, [("app", "Runs it.", 2), ("store", "Now SQL.", 1)]);
        assert_eq!(map.overview, "An app.");
        assert_eq!(map.components[0].guide, "Start at main.");

        // A kept component whose files are all gone leaves the map, and so
        // do the links to it.
        let map = built(Some(map), r#"{"components": []}"#, &["app/main.rs"]).unwrap();
        assert_eq!(map.components.len(), 1);
        assert!(map.components[0].depends_on.is_empty());
    }

    #[test]
    fn paths_match_whole_names_only() {
        assert!(covers("app", "app/main.rs"));
        assert!(covers("app/main.rs", "app/main.rs"));
        assert!(!covers("app", "apple/main.rs"));
        assert!(covers("", "anything"));
        assert_eq!(clean_path(" ./a/b/ "), "a/b");
        assert_eq!(clean_path("."), "");
    }

    #[test]
    fn ids_are_safe_file_names() {
        assert_eq!(slug("../Worker Pool (core)"), "worker-pool-core");
        assert_eq!(slug("///"), "");
        assert!(slug(&"a-".repeat(80)).len() <= ID_CHARS);
    }

    #[test]
    fn saving_writes_the_guides_and_drops_stale_ones() {
        let root = tempfile::tempdir().unwrap();
        let dir = dir(root.path(), "demo");
        assert!(ProjectMap::load(&dir).unwrap().is_none());
        let map = sample();
        map.save(&dir).unwrap();
        assert_eq!(ProjectMap::load(&dir).unwrap().unwrap(), map);

        let app = std::fs::read_to_string(guide_dir(&dir).join("app.md")).unwrap();
        assert!(app.starts_with("# App\n\nRuns it.\n\n- Files: `app`\n"));
        assert!(app.contains("- Depends on:\n  - Store (`store.md`): saves\n"));
        assert!(app.ends_with("\nStart at main.\n"));
        let store = std::fs::read_to_string(guide_dir(&dir).join("store.md")).unwrap();
        assert!(store.contains("- Used by:\n  - App (`app.md`): saves\n"));

        let smaller = built(
            Some(map),
            r#"{"components": [], "removed": ["store"]}"#,
            &TREE,
        )
        .unwrap();
        // An agent's sandbox can leave empty directories among the guides.
        std::fs::create_dir(guide_dir(&dir).join(".git")).unwrap();
        smaller.save(&dir).unwrap();
        assert!(!guide_dir(&dir).join("store.md").exists());
        assert!(guide_dir(&dir).join("ui.md").exists());
    }

    #[test]
    fn a_pull_request_is_placed_on_the_components_it_changes() {
        let pull = Pull {
            number: 7,
            title: "fix: it".into(),
            url: "https://github.com/up/repo/pull/7".into(),
            state: PullState::Open,
            author: "someone".into(),
            branch: "ai/fix-it".into(),
            files: files(&["app/ui/page.rs", "app/ui/new.rs", "store/db.rs", "LICENSE"]),
        };
        let placed = sample().place(pull.clone());
        assert_eq!(placed.components, ["ui", "store"]);
        assert_eq!(placed.unmapped, 1);
        assert!(placed.from_worker);
        let theirs = Pull {
            branch: "main".into(),
            ..pull
        };
        assert!(!sample().place(theirs).from_worker);
    }
}
