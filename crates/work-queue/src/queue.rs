//! The queue itself: listing items and moving them between states.

use std::cmp::Reverse;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{QueueError, State, WorkItem};

/// Suffix of an item's result file, a report of its latest run.
pub const RESULT_SUFFIX: &str = ".result.md";
/// Suffix of an item's metadata file, kept by whoever runs the queue.
pub const META_SUFFIX: &str = ".meta.json";
/// Suffix of the empty file that marks an item as moved to the top of the
/// queue. Its modification time is when that was.
const TOP_SUFFIX: &str = ".top";
/// Files that sit beside an item and move with it.
const SIDECARS: [&str; 3] = [RESULT_SUFFIX, META_SUFFIX, TOP_SUFFIX];

/// The order in which open items are claimed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimOrder {
    /// By project, then file name.
    #[default]
    Alphanumeric,
    /// Oldest first, by the item file's modification time.
    Fifo,
    /// Newest first, by the item file's modification time.
    Lifo,
}

impl ClaimOrder {
    /// Every order, in display order.
    pub const ALL: [ClaimOrder; 3] = [ClaimOrder::Alphanumeric, ClaimOrder::Fifo, ClaimOrder::Lifo];

    /// A human-readable name.
    pub fn label(self) -> &'static str {
        match self {
            ClaimOrder::Alphanumeric => "Alphanumeric",
            ClaimOrder::Fifo => "Oldest first (FIFO)",
            ClaimOrder::Lifo => "Newest first (LIFO)",
        }
    }
}

/// A work queue rooted at a directory holding `open/`, `inprogress/` and `closed/`.
#[derive(Debug, Clone)]
pub struct Queue {
    root: PathBuf,
}

impl Queue {
    /// Creates a queue rooted at `root`. Nothing is touched on disk until an
    /// operation runs; missing state directories read as empty.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The queue's root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The path `item` has, or would have, in `state`.
    ///
    /// ```
    /// use work_queue::{Queue, State, WorkItem};
    ///
    /// let queue = Queue::new("/work");
    /// let item = WorkItem::new("phase", "fix.txt");
    /// assert_eq!(queue.path(State::Open, &item), std::path::Path::new("/work/open/phase/fix.txt"));
    /// ```
    pub fn path(&self, state: State, item: &WorkItem) -> PathBuf {
        self.root
            .join(state.dir_name())
            .join(&item.project)
            .join(&item.file)
    }

    /// The path of `item`'s sidecar file with `suffix` (such as
    /// [`RESULT_SUFFIX`]) while the item is in `state`.
    ///
    /// ```
    /// use work_queue::{Queue, State, WorkItem, META_SUFFIX};
    ///
    /// let queue = Queue::new("/work");
    /// let item = WorkItem::new("phase", "fix.txt");
    /// assert_eq!(
    ///     queue.sidecar_path(State::Hold, &item, META_SUFFIX),
    ///     std::path::Path::new("/work/hold/phase/fix.meta.json"),
    /// );
    /// ```
    pub fn sidecar_path(&self, state: State, item: &WorkItem, suffix: &str) -> PathBuf {
        self.path(state, item)
            .with_file_name(format!("{}{suffix}", item.stem()))
    }

    /// Lists the items in `state`, sorted by project then file name.
    ///
    /// Hidden files (such as `.gitkeep`) and sidecar files are not items.
    pub fn list(&self, state: State) -> Result<Vec<WorkItem>, QueueError> {
        let state_dir = self.root.join(state.dir_name());
        let mut items = Vec::new();
        for project in read_dir_names(&state_dir, true)? {
            for file in read_dir_names(&state_dir.join(&project), false)? {
                if !SIDECARS.iter().any(|s| file.ends_with(s)) {
                    items.push(WorkItem::new(project.clone(), file));
                }
            }
        }
        items.sort();
        Ok(items)
    }

    /// Reads the contents of `item` in `state`.
    pub fn read(&self, state: State, item: &WorkItem) -> Result<String, QueueError> {
        let path = self.path(state, item);
        fs::read_to_string(&path).map_err(QueueError::io("read", path))
    }

    /// Creates `item` in `state` with `body`. Fails if the item file already
    /// exists there, so an existing item is never overwritten.
    pub fn add(&self, state: State, item: &WorkItem, body: &str) -> Result<(), QueueError> {
        let path = self.path(state, item);
        ensure_parent(&path)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(QueueError::io("create", &path))?;
        file.write_all(body.as_bytes())
            .map_err(QueueError::io("write", path))
    }

    /// Creates `item` as open work with `body`, unless an item of the same
    /// project and name (ignoring the extension) is already in any state.
    pub fn create_open(&self, item: &WorkItem, body: &str) -> Result<(), QueueError> {
        for state in State::ALL {
            if let Some(found) = self
                .list(state)?
                .into_iter()
                .find(|i| i.project == item.project && i.stem() == item.stem())
            {
                return Err(QueueError::Exists {
                    item: found.to_string(),
                    state: state.dir_name(),
                });
            }
        }
        self.add(State::Open, item, body)
    }

    /// Moves an open `item` to the top of the queue: it is claimed before
    /// every other open item, whatever the [`ClaimOrder`], until another is
    /// moved above it. It keeps its place if a run fails and it returns to
    /// `open`, and loses it on reaching any later state. Returns false if
    /// `item` is not open.
    pub fn move_to_top(&self, item: &WorkItem) -> Result<bool, QueueError> {
        if !self.list(State::Open)?.contains(item) {
            return Ok(false);
        }
        let path = self.sidecar_path(State::Open, item, TOP_SUFFIX);
        fs::File::create(&path)
            .and_then(|f| f.set_modified(SystemTime::now()))
            .map_err(QueueError::io("write", path))?;
        Ok(true)
    }

    /// When the open `item` was [moved to the top](Self::move_to_top) of the
    /// queue, if it was. The latest is claimed first.
    pub fn moved_to_top_at(&self, item: &WorkItem) -> Option<SystemTime> {
        fs::metadata(self.sidecar_path(State::Open, item, TOP_SUFFIX))
            .and_then(|m| m.modified())
            .ok()
    }

    /// Claims the first open item for which `skip` returns false, moving it to
    /// `inprogress`. Returns `None` when there is nothing left to claim.
    ///
    /// An item another worker claims first is passed over, so concurrent
    /// callers never receive the same item.
    pub fn claim_next(
        &self,
        skip: impl Fn(&WorkItem) -> bool,
    ) -> Result<Option<WorkItem>, QueueError> {
        self.claim_next_by(ClaimOrder::Alphanumeric, skip)
    }

    /// [`claim_next`](Self::claim_next), taking open items in `order`, after
    /// any [moved to the top](Self::move_to_top) of the queue.
    /// Items with the same modification time fall back to name order.
    pub fn claim_next_by(
        &self,
        order: ClaimOrder,
        skip: impl Fn(&WorkItem) -> bool,
    ) -> Result<Option<WorkItem>, QueueError> {
        let mut items = self.list(State::Open)?;
        if order != ClaimOrder::Alphanumeric {
            // An item that vanishes mid-listing was claimed by another worker.
            let mut aged: Vec<_> = items
                .into_iter()
                .filter_map(|item| {
                    let modified = fs::metadata(self.path(State::Open, &item))
                        .and_then(|m| m.modified())
                        .ok()?;
                    Some((modified, item))
                })
                .collect();
            aged.sort_by(|a, b| match order {
                ClaimOrder::Lifo => b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)),
                _ => a.cmp(b),
            });
            items = aged.into_iter().map(|(_, item)| item).collect();
        }
        items.sort_by_cached_key(|item| Reverse(self.moved_to_top_at(item)));
        for item in items {
            if skip(&item) {
                continue;
            }
            match self.move_item(&item, State::Open, State::InProgress) {
                Ok(()) => return Ok(Some(item)),
                Err(QueueError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    /// Closes an in-progress item, writing `result` beside it as
    /// `<stem>.result.md`.
    pub fn complete(&self, item: &WorkItem, result: &str) -> Result<(), QueueError> {
        self.write_result(State::InProgress, item, result)?;
        self.transition(item, State::InProgress, State::Closed)
    }

    /// Writes `item`'s result file while it is in `state`.
    pub fn write_result(
        &self,
        state: State,
        item: &WorkItem,
        result: &str,
    ) -> Result<(), QueueError> {
        let path = self.sidecar_path(state, item, RESULT_SUFFIX);
        ensure_parent(&path)?;
        fs::write(&path, result).map_err(QueueError::io("write", path))
    }

    /// Moves `item` and its sidecar files from `from` to `to`.
    pub fn transition(&self, item: &WorkItem, from: State, to: State) -> Result<(), QueueError> {
        self.move_item(item, from, to)
    }

    /// Moves `item` from `from` to `inprogress` if it is still in `from`.
    /// Returns false if another worker took it first.
    pub fn take(&self, item: &WorkItem, from: State) -> Result<bool, QueueError> {
        match self.move_item(item, from, State::InProgress) {
            Ok(()) => Ok(true),
            Err(QueueError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Returns an in-progress item to `open` so it can be claimed again.
    pub fn release(&self, item: &WorkItem) -> Result<(), QueueError> {
        self.move_item(item, State::InProgress, State::Open)
    }

    /// Returns every in-progress item to `open`. Run at startup, when no
    /// worker can still own one.
    pub fn recover_orphans(&self) -> Result<Vec<WorkItem>, QueueError> {
        let orphans = self.list(State::InProgress)?;
        for item in &orphans {
            self.release(item)?;
        }
        Ok(orphans)
    }

    /// Moves the item file, then its sidecars. The item file goes first: its
    /// rename is what claims the item, so a lost race moves nothing.
    fn move_item(&self, item: &WorkItem, from: State, to: State) -> Result<(), QueueError> {
        let src = self.path(from, item);
        let dst = self.path(to, item);
        ensure_parent(&dst)?;
        fs::rename(&src, &dst).map_err(QueueError::io("move", src))?;
        for suffix in SIDECARS {
            let src = self.sidecar_path(from, item, suffix);
            let moved = if suffix == TOP_SUFFIX && !matches!(to, State::Open | State::InProgress) {
                fs::remove_file(&src)
            } else {
                fs::rename(&src, self.sidecar_path(to, item, suffix))
            };
            match moved {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    return Err(QueueError::io("move", src)(e));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn ensure_parent(path: &Path) -> Result<(), QueueError> {
    match path.parent() {
        Some(parent) => fs::create_dir_all(parent).map_err(QueueError::io("create", parent)),
        None => Ok(()),
    }
}

/// Names of the non-hidden entries in `dir` that are directories (`dirs`) or
/// files (`!dirs`). A missing `dir` has no entries.
fn read_dir_names(dir: &Path, dirs: bool) -> Result<Vec<String>, QueueError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(QueueError::io("list", dir)(e)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(QueueError::io("list", dir))?;
        let file_type = entry
            .file_type()
            .map_err(QueueError::io("stat", entry.path()))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.starts_with('.') && file_type.is_dir() == dirs {
            names.push(name);
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    fn queue_with(files: &[&str]) -> (tempfile::TempDir, Queue) {
        let dir = tempfile::tempdir().unwrap();
        for f in files {
            let path = dir.path().join(f);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "body").unwrap();
        }
        let queue = Queue::new(dir.path());
        (dir, queue)
    }

    #[test]
    fn create_open_refuses_a_name_used_in_any_state() {
        let (_dir, queue) = queue_with(&["closed/phase/done.txt", "hold/phase/held.md"]);
        let fresh = WorkItem::new("phase", "fresh.md");
        queue.create_open(&fresh, "do it").unwrap();
        assert_eq!(queue.read(State::Open, &fresh).unwrap(), "do it");
        for file in ["fresh.md", "done.md", "held.md"] {
            let err = queue
                .create_open(&WorkItem::new("phase", file), "x")
                .unwrap_err();
            assert!(matches!(err, QueueError::Exists { .. }), "{file}: {err}");
        }
        // The same name in another project is fine.
        queue
            .create_open(&WorkItem::new("other", "fresh.md"), "x")
            .unwrap();
    }

    #[test]
    fn list_skips_hidden_files_and_results() {
        let (_dir, queue) = queue_with(&[
            "closed/phase/.gitkeep",
            "closed/phase/a.txt",
            "closed/phase/a.result.md",
        ]);
        assert_eq!(
            queue.list(State::Closed).unwrap(),
            vec![WorkItem::new("phase", "a.txt")]
        );
    }

    #[test]
    fn add_creates_an_item_and_refuses_to_overwrite_one() {
        let (dir, queue) = queue_with(&[]);
        let item = WorkItem::new("p", "a.txt");
        queue.add(State::InReview, &item, "text").unwrap();
        let path = dir.path().join("inreview/p/a.txt");
        assert_eq!(fs::read_to_string(&path).unwrap(), "text");
        let err = queue.add(State::InReview, &item, "other").unwrap_err();
        assert!(matches!(err, QueueError::Io { op: "create", .. }));
        assert_eq!(fs::read_to_string(path).unwrap(), "text");
    }

    #[test]
    fn list_of_missing_state_is_empty() {
        let (_dir, queue) = queue_with(&[]);
        assert!(queue.list(State::Open).unwrap().is_empty());
    }

    #[test]
    fn claim_next_honors_skip() {
        let (_dir, queue) = queue_with(&["open/p/a.txt", "open/p/b.txt"]);
        let item = queue.claim_next(|i| i.file == "a.txt").unwrap();
        assert_eq!(item, Some(WorkItem::new("p", "b.txt")));
    }

    #[test]
    fn claim_next_by_orders_on_age() {
        let (dir, queue) = queue_with(&["open/p/a.txt", "open/p/b.txt", "open/p/c.txt"]);
        let epoch = std::time::SystemTime::UNIX_EPOCH;
        for (file, secs) in [("a.txt", 300), ("b.txt", 100), ("c.txt", 200)] {
            let f = fs::File::options()
                .write(true)
                .open(dir.path().join("open/p").join(file))
                .unwrap();
            f.set_modified(epoch + std::time::Duration::from_secs(secs))
                .unwrap();
        }
        let claim = |order| queue.claim_next_by(order, |_| false).unwrap().unwrap().file;
        assert_eq!(claim(ClaimOrder::Fifo), "b.txt");
        assert_eq!(claim(ClaimOrder::Lifo), "a.txt");
        assert_eq!(claim(ClaimOrder::Alphanumeric), "c.txt");
    }

    #[test]
    fn items_moved_to_the_top_are_claimed_first_in_any_order() {
        for order in ClaimOrder::ALL {
            let (_dir, queue) = queue_with(&[
                "open/p/a.txt",
                "open/p/b.txt",
                "open/p/c.txt",
                "open/p/d.txt",
            ]);
            for file in ["c.txt", "b.txt"] {
                assert!(queue.move_to_top(&WorkItem::new("p", file)).unwrap());
            }
            assert_eq!(queue.list(State::Open).unwrap().len(), 4);
            let claim = || queue.claim_next_by(order, |_| false).unwrap().unwrap().file;
            assert_eq!([claim(), claim()], ["b.txt", "c.txt"], "{order:?}");
        }
    }

    #[test]
    fn an_item_keeps_its_place_at_the_top_until_it_is_done() {
        let (dir, queue) = queue_with(&["open/p/a.txt", "open/p/b.txt"]);
        let item = WorkItem::new("p", "b.txt");
        queue.move_to_top(&item).unwrap();
        let claim = || queue.claim_next(|_| false).unwrap().unwrap();
        assert_eq!(claim(), item);
        queue.release(&item).unwrap();
        assert_eq!(claim(), item);

        queue
            .transition(&item, State::InProgress, State::Hold)
            .unwrap();
        assert!(!dir.path().join("inprogress/p/b.top").exists());
        queue.transition(&item, State::Hold, State::Open).unwrap();
        assert_eq!(queue.moved_to_top_at(&item), None);
        assert_eq!(claim().file, "a.txt");
    }

    #[test]
    fn only_an_open_item_moves_to_the_top() {
        let (dir, queue) = queue_with(&["inprogress/p/a.txt"]);
        assert!(!queue.move_to_top(&WorkItem::new("p", "a.txt")).unwrap());
        assert!(!dir.path().join("open").exists());
    }

    #[test]
    fn complete_writes_result_beside_item() {
        let (dir, queue) = queue_with(&["inprogress/p/a.txt"]);
        let item = WorkItem::new("p", "a.txt");
        queue.complete(&item, "summary").unwrap();
        let result = fs::read_to_string(dir.path().join("closed/p/a.result.md")).unwrap();
        assert_eq!(result, "summary");
        assert!(queue.list(State::InProgress).unwrap().is_empty());
    }

    #[test]
    fn release_of_unclaimed_item_fails() {
        let (_dir, queue) = queue_with(&[]);
        let err = queue.release(&WorkItem::new("p", "a.txt")).unwrap_err();
        assert!(matches!(err, QueueError::Io { op: "move", .. }));
    }
}
