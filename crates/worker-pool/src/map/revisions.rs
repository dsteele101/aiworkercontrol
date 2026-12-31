//! The versions a project's map has gone through, so that it can be seen
//! changing. Each is kept whole in `history/<number>.json` in the map's
//! directory, the highest number being the latest.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Component, ProjectMap, read_json, write_json};
use crate::PoolError;

/// The most versions kept of a map; the oldest go first.
const KEPT: usize = 100;

/// The versions of a project's map, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MapHistory {
    /// The project.
    pub project: String,
    /// The versions, oldest first; the last one is the map as it is now.
    /// Empty until the project has a map.
    pub revisions: Vec<MapRevision>,
    /// Every distinct state of a component in them. Most components stay the
    /// same from one version to the next, so each state is listed once.
    pub components: Vec<Component>,
}

/// One version of a project's map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MapRevision {
    /// The commit it describes.
    pub commit: String,
    /// When it was drawn, in Unix seconds.
    pub mapped_at: u64,
    /// The provider whose agent drew it, as its label.
    pub mapped_by: String,
    /// How the project was put together as a whole.
    pub overview: String,
    /// How many files belonged to no component.
    pub unmapped: u32,
    /// Its components, as places in [`MapHistory::components`].
    pub components: Vec<usize>,
}

impl MapHistory {
    /// The versions of `project`'s map kept in `dir`. One that cannot be
    /// parsed is left out, so that it does not hide the others.
    pub(crate) fn load(project: &str, dir: &Path) -> Result<Self, PoolError> {
        let mut history = Self {
            project: project.to_string(),
            revisions: Vec::new(),
            components: Vec::new(),
        };
        let Some(current) = ProjectMap::load(dir)? else {
            return Ok(history);
        };
        let mut maps = Vec::new();
        for number in numbers(dir)? {
            match read_json::<ProjectMap>(&file(dir, number)) {
                Ok(map) => maps.extend(map),
                Err(PoolError::BadMeta { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        // A map from before versions were kept has none yet.
        if maps.last().is_none_or(|last| !same(last, &current)) {
            maps.push(current);
        }
        let mut places: HashMap<String, Vec<usize>> = HashMap::new();
        for map in maps {
            let components = map
                .components
                .into_iter()
                .map(|c| history.place(&mut places, c))
                .collect();
            history.revisions.push(MapRevision {
                commit: map.commit,
                mapped_at: map.mapped_at,
                mapped_by: map.mapped_by,
                overview: map.overview,
                unmapped: map.unmapped,
                components,
            });
        }
        Ok(history)
    }

    /// Where `component` is listed, adding it if this state of it is new.
    /// `places` has the listed states of each component by its id.
    fn place(&mut self, places: &mut HashMap<String, Vec<usize>>, component: Component) -> usize {
        let listed = places.entry(component.id.clone()).or_default();
        let known = listed
            .iter()
            .copied()
            .find(|&i| self.components.get(i) == Some(&component));
        known.unwrap_or_else(|| {
            let place = self.components.len();
            listed.push(place);
            self.components.push(component);
            place
        })
    }
}

/// Keeps `map` as the latest version in `dir`, unless it says the same as
/// the one before. Called before `map` replaces the one saved there, which is
/// kept first if no version has been yet.
pub(super) fn record(dir: &Path, map: &ProjectMap) -> Result<(), PoolError> {
    let history = history_dir(dir);
    std::fs::create_dir_all(&history).map_err(PoolError::io("create", &history))?;
    let mut kept = numbers(dir)?;
    // A map that cannot be read is about to be replaced; it is no version.
    if kept.is_empty()
        && let Some(old) = ProjectMap::load(dir).ok().flatten()
    {
        write_json(&file(dir, 1), &old)?;
        kept.push(1);
    }
    let latest: Option<ProjectMap> = kept
        .last()
        .and_then(|&number| read_json(&file(dir, number)).ok().flatten());
    if latest.is_some_and(|latest| same(&latest, map)) {
        return Ok(());
    }
    let next = kept.last().map_or(1, |n| n + 1);
    write_json(&file(dir, next), map)?;
    kept.push(next);
    let excess = kept.len().saturating_sub(KEPT);
    for number in kept.into_iter().take(excess) {
        let path = file(dir, number);
        std::fs::remove_file(&path).map_err(PoolError::io("remove", &path))?;
    }
    Ok(())
}

/// Whether two versions say the same of the project, whatever commit they
/// were drawn from.
fn same(a: &ProjectMap, b: &ProjectMap) -> bool {
    a.components == b.components && a.overview == b.overview && a.unmapped == b.unmapped
}

fn history_dir(dir: &Path) -> PathBuf {
    dir.join("history")
}

fn file(dir: &Path, number: u64) -> PathBuf {
    history_dir(dir).join(format!("{number}.json"))
}

/// The numbers of the versions kept in `dir`, in order.
fn numbers(dir: &Path) -> Result<Vec<u64>, PoolError> {
    let history = history_dir(dir);
    let entries = match std::fs::read_dir(&history) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(PoolError::io("list", &history)(e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let name = entry.map_err(PoolError::io("list", &history))?.file_name();
        found.extend(
            name.to_str()
                .and_then(|n| n.strip_suffix(".json")?.parse::<u64>().ok()),
        );
    }
    found.sort_unstable();
    Ok(found)
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    fn component(id: &str, summary: &str) -> Component {
        Component {
            id: id.into(),
            name: id.to_uppercase(),
            paths: vec![id.into()],
            files: 1,
            summary: summary.into(),
            guide: String::new(),
            depends_on: Vec::new(),
        }
    }

    fn map(at: u64, components: Vec<Component>) -> ProjectMap {
        ProjectMap {
            commit: format!("c{at}"),
            mapped_at: at,
            mapped_by: "Claude".into(),
            overview: "All.".into(),
            components,
            unmapped: 0,
        }
    }

    fn times(dir: &Path) -> Vec<u64> {
        let history = MapHistory::load("demo", dir).unwrap();
        history.revisions.iter().map(|r| r.mapped_at).collect()
    }

    #[test]
    fn each_change_to_a_map_is_kept_once() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        assert!(times(dir).is_empty());

        map(1, vec![component("a", "x"), component("b", "x")])
            .save(dir)
            .unwrap();
        // The same map as of a later commit is no new version.
        map(2, vec![component("a", "x"), component("b", "x")])
            .save(dir)
            .unwrap();
        map(3, vec![component("a", "y"), component("b", "x")])
            .save(dir)
            .unwrap();
        map(4, vec![component("a", "x")]).save(dir).unwrap();

        let history = MapHistory::load("demo", dir).unwrap();
        assert_eq!(times(dir), [1, 3, 4]);
        // A state seen before is not listed again.
        assert_eq!(history.components.len(), 3);
        let places: Vec<_> = history
            .revisions
            .iter()
            .map(|r| &r.components[..])
            .collect();
        assert_eq!(places, [&[0, 1][..], &[2, 1], &[0]]);
    }

    #[test]
    fn a_map_from_before_versions_were_kept_is_the_first() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        write_json(&dir.join("map.json"), &map(1, vec![component("a", "x")])).unwrap();
        assert_eq!(times(dir), [1]);

        map(2, vec![component("a", "y")]).save(dir).unwrap();
        assert_eq!(times(dir), [1, 2]);
    }

    #[test]
    fn a_version_that_cannot_be_read_does_not_hide_the_others() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        for at in 1..=3 {
            map(at, vec![component("a", &at.to_string())])
                .save(dir)
                .unwrap();
        }
        std::fs::write(file(dir, 2), "{").unwrap();
        assert_eq!(times(dir), [1, 3]);
    }

    #[test]
    fn only_the_latest_versions_are_kept() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let last = KEPT as u64 + 5;
        for at in 1..=last {
            map(at, vec![component("a", &at.to_string())])
                .save(dir)
                .unwrap();
        }
        let times = times(dir);
        assert_eq!(times.len(), KEPT);
        assert_eq!((times[0], times[KEPT - 1]), (6, last));
    }
}
