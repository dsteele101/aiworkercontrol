//! The command log: every tool call an agent made, with when it started and
//! ended and what it returned, kept in `commands.jsonl` in the work
//! directory.
//!
//! It is a debugging aid, apart from the work history: a turn makes tens
//! or hundreds of calls, and the history is read whole for every summary.
//! Each [`CommandRecord`] names its turn by project, item and the turn's
//! start, which match the [`crate::TurnRecord`] it belongs to.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_backend::{AgentEvent, Provider};
use serde::{Deserialize, Serialize};
use work_queue::Queue;

use crate::PoolError;

/// The file's name, in the queue's root.
const COMMANDS_FILE: &str = "commands.jsonl";

/// The most characters of a call's output kept: its end, where a command's
/// verdict usually is.
pub const RESULT_LIMIT: usize = 1000;

/// The name a project's setup command is logged under.
pub const SETUP_TOOL: &str = "setup";

/// The turn a call was made in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRef {
    /// The item's project.
    pub project: String,
    /// The item's file name.
    pub item: String,
    /// The issue the item was imported from, if it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    /// The turn's number, as in its [`crate::TurnRecord`].
    pub turn: u32,
    /// When the turn started, in Unix seconds, as in its
    /// [`crate::TurnRecord`]; with the item, it tells turns apart when an
    /// item's count restarts.
    pub turn_started_at: u64,
    /// The provider that ran it.
    pub provider: Provider,
    /// The model: the one the CLI reported, else the one asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// One tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRecord {
    /// The turn it was made in.
    #[serde(flatten)]
    pub turn: TurnRef,
    /// The tool, e.g. `Bash`, `Read`, or [`SETUP_TOOL`].
    pub tool: String,
    /// Its salient argument: the command run, the file read.
    pub command: String,
    /// When the app saw the call start, in Unix milliseconds. For CLIs that
    /// report a call only once it is done (Kilo, Vibe), when it ended.
    pub started_at_ms: u64,
    /// When the app saw it end; `None` when the CLI does not report that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
    /// How long it took; `None` when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Whether it succeeded, when the CLI says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    /// The end of what it returned, cut to [`RESULT_LIMIT`] characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

impl CommandRecord {
    /// What the call is, for comparing like with like across runs; see
    /// [`command_key`].
    pub fn key(&self) -> String {
        command_key(&self.tool, &self.command)
    }
}

/// A short name for a kind of tool call, so similar calls can be compared:
/// a shell command's program and subcommand (`cargo test`, `git push`,
/// `npm run build`), with `cd`, environment settings and wrappers such as
/// `timeout` left out; any other tool's name.
///
/// ```
/// use worker_pool::command_key;
///
/// assert_eq!(command_key("Bash", "cd /wt && RUST_LOG=1 cargo test -p x 2>&1 | tail"), "cargo test");
/// assert_eq!(command_key("shell", "bash -lc 'git -C /wt status'"), "git status");
/// assert_eq!(command_key("Read", "/wt/src/lib.rs"), "Read");
/// ```
pub fn command_key(tool: &str, command: &str) -> String {
    if !is_shell(tool) {
        return tool.to_string();
    }
    let key = shell_key(command);
    if key.is_empty() {
        tool.to_string()
    } else {
        key
    }
}

fn is_shell(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "run_command" | "run_shell_command" | SETUP_TOOL
    )
}

/// Programs whose first argument says what they do.
const SUBCOMMANDS: [&str; 20] = [
    "cargo", "git", "just", "npm", "pnpm", "yarn", "bun", "npx", "go", "docker", "gh", "make",
    "uv", "kubectl", "rustup", "dotnet", "mvn", "gradle", "pip", "deno",
];

/// Words that run the command after them.
const WRAPPERS: [&str; 8] = [
    "time", "env", "nice", "nohup", "sudo", "command", "exec", "timeout",
];

fn shell_key(command: &str) -> String {
    let command = unwrap_shell(command.trim());
    let Some(segment) = command
        .split("&&")
        .flat_map(|s| s.split("||"))
        .flat_map(|s| s.split([';', '\n']))
        .map(|s| s.split('|').next().unwrap_or_default().trim())
        .find(|s| {
            let first = s.split_whitespace().next().unwrap_or_default();
            !s.is_empty() && !matches!(first, "cd" | "export" | "set" | "source" | "." | "#")
        })
    else {
        return String::new();
    };
    let mut words = segment
        .split_whitespace()
        .map(|w| w.trim_matches(|c| matches!(c, '"' | '\'' | '(' | ')')));
    let mut program = "";
    while let Some(word) = words.next() {
        if word.contains('=') && !word.starts_with('-') {
            continue;
        }
        if WRAPPERS.contains(&word) {
            if word == "timeout" {
                // Its duration.
                words.next();
            }
            continue;
        }
        program = word.rsplit('/').next().unwrap_or(word);
        break;
    }
    if !SUBCOMMANDS.contains(&program) {
        return program.to_string();
    }
    let mut key = program.to_string();
    let mut skip_value = false;
    for word in words {
        if skip_value {
            skip_value = false;
            continue;
        }
        if word.starts_with('-') || word.starts_with('+') {
            // `git -C <dir>`, `git -c <setting>`.
            skip_value = program == "git" && matches!(word, "-C" | "-c");
            continue;
        }
        key.push(' ');
        key.push_str(word);
        // `npm run build`: the script says what it does, not `run`.
        if !(word == "run" && matches!(program, "npm" | "pnpm" | "yarn" | "bun" | "deno")) {
            break;
        }
    }
    key
}

/// The script of `bash -lc '<script>'`, as Codex runs commands; `command`
/// itself otherwise.
fn unwrap_shell(command: &str) -> &str {
    let mut parts = command.splitn(3, char::is_whitespace);
    let (Some(shell), Some(flag), Some(script)) = (parts.next(), parts.next(), parts.next()) else {
        return command;
    };
    let shell = shell.rsplit('/').next().unwrap_or(shell);
    let flag_runs_script = flag.starts_with('-') && flag.ends_with('c');
    if !matches!(shell, "bash" | "sh" | "zsh") || !flag_runs_script {
        return command;
    }
    let script = script.trim();
    for quote in ['\'', '"'] {
        if let Some(inner) = script
            .strip_prefix(quote)
            .and_then(|s| s.strip_suffix(quote))
        {
            return inner;
        }
    }
    script
}

/// Now, in Unix milliseconds.
pub(crate) fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Pairs a turn's tool calls with their results as the agent's events come
/// in, handing back each call once it is done.
#[derive(Debug)]
pub(crate) struct Tracker {
    turn: TurnRef,
    /// Calls waiting for their result, by the CLI's id.
    open: HashMap<String, CommandRecord>,
    /// A call without an id, which a result without an id may still answer.
    unpaired: Option<CommandRecord>,
}

impl Tracker {
    pub(crate) fn new(turn: TurnRef) -> Self {
        Self {
            turn,
            open: HashMap::new(),
            unpaired: None,
        }
    }

    /// A call started at `at`, done or not.
    fn record(&self, tool: &str, command: &str, at: u64) -> CommandRecord {
        CommandRecord {
            turn: self.turn.clone(),
            tool: tool.to_string(),
            command: command.to_string(),
            started_at_ms: at,
            ended_at_ms: None,
            duration_ms: None,
            ok: None,
            result: None,
        }
    }

    /// Takes in `event`, seen at `at` (Unix milliseconds), and returns the
    /// calls it shows are done.
    pub(crate) fn observe(&mut self, event: &AgentEvent, at: u64) -> Vec<CommandRecord> {
        match event {
            AgentEvent::Model(model) => {
                self.turn.model = Some(model.clone());
                Vec::new()
            }
            AgentEvent::ToolUse { id, name, detail } => {
                let record = self.record(name, detail, at);
                let previous = self.unpaired.take();
                match id {
                    Some(id) => {
                        self.open.insert(id.clone(), record);
                    }
                    None => self.unpaired = Some(record),
                }
                previous.into_iter().collect()
            }
            AgentEvent::ToolResult { id, ok, output } => {
                let result = output.as_deref().map(|o| cut_tail(o, RESULT_LIMIT));
                match id {
                    Some(id) => {
                        let Some(mut record) = self.open.remove(id) else {
                            return Vec::new();
                        };
                        record.ended_at_ms = Some(at);
                        record.duration_ms = Some(at.saturating_sub(record.started_at_ms));
                        record.ok = Some(*ok);
                        record.result = result;
                        vec![record]
                    }
                    // The call came with its result: when it started is
                    // unknown, so it has no duration.
                    None => {
                        let Some(mut record) = self.unpaired.take() else {
                            return Vec::new();
                        };
                        record.ok = Some(*ok);
                        record.result = result;
                        vec![record]
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    /// A project's setup command, which ran from `started` to `ended`.
    pub(crate) fn setup(
        &self,
        script: &str,
        started: u64,
        ended: u64,
        error: Option<String>,
    ) -> CommandRecord {
        let mut record = self.record(SETUP_TOOL, script.trim(), started);
        record.ended_at_ms = Some(ended);
        record.duration_ms = Some(ended.saturating_sub(started));
        record.ok = Some(error.is_none());
        record.result = error.map(|e| cut_tail(&e, RESULT_LIMIT));
        record
    }

    /// The calls still open when the run ended, oldest first: their end is
    /// unknown.
    pub(crate) fn finish(self) -> Vec<CommandRecord> {
        let mut left: Vec<CommandRecord> = self.open.into_values().chain(self.unpaired).collect();
        left.sort_by_key(|r| r.started_at_ms);
        left
    }
}

/// `text` cut to its last `limit` characters, marked when anything was left
/// out.
fn cut_tail(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    let start = text.char_indices().nth(count - limit).map_or(0, |(i, _)| i);
    format!("…{}", &text[start..])
}

/// The command log file.
#[derive(Debug, Clone)]
pub(crate) struct CommandLog {
    path: PathBuf,
}

impl CommandLog {
    pub(crate) fn new(queue: &Queue) -> Self {
        Self {
            path: queue.root().join(COMMANDS_FILE),
        }
    }

    /// Adds `records` at the end, one line each, in one write to a file
    /// opened for appending, so concurrent workers' lines do not mix.
    pub(crate) fn append(&self, records: &[CommandRecord]) -> Result<(), PoolError> {
        if records.is_empty() {
            return Ok(());
        }
        let mut lines = String::new();
        for record in records {
            // Serializing these plain structs cannot fail.
            lines.push_str(&serde_json::to_string(record).unwrap_or_default());
            lines.push('\n');
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| file.write_all(lines.as_bytes()))
            .map_err(PoolError::io("write", self.path.clone()))
    }

    /// Every record, oldest first. A missing file is an empty log; a line
    /// that does not parse, such as one cut short by a crash, is skipped.
    pub(crate) fn load(&self) -> Result<Vec<CommandRecord>, PoolError> {
        read(&self.path)
    }
}

fn read(path: &Path) -> Result<Vec<CommandRecord>, PoolError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(PoolError::io("read", path.to_path_buf())(e)),
    }
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;

    fn turn() -> TurnRef {
        TurnRef {
            project: "p".into(),
            item: "a.txt".into(),
            issue: None,
            turn: 1,
            turn_started_at: 100,
            provider: Provider::Anthropic,
            model: None,
        }
    }

    fn tool(id: Option<&str>, name: &str, detail: &str) -> AgentEvent {
        AgentEvent::ToolUse {
            id: id.map(str::to_string),
            name: name.into(),
            detail: detail.into(),
        }
    }

    fn result(id: Option<&str>, ok: bool, output: &str) -> AgentEvent {
        AgentEvent::ToolResult {
            id: id.map(str::to_string),
            ok,
            output: Some(output.into()),
        }
    }

    #[test]
    fn keys_group_like_commands() {
        let key = |c| command_key("Bash", c);
        assert_eq!(key("cargo test -p worker-pool"), "cargo test");
        assert_eq!(key("cargo +nightly fmt --all"), "cargo fmt");
        assert_eq!(key("timeout 600 cargo nextest run"), "cargo nextest");
        assert_eq!(key("cd /wt; export X=1; just ci"), "just ci");
        assert_eq!(key("git -C /wt -c core.pager=cat log -5"), "git log");
        assert_eq!(key("npm run build -- --watch"), "npm run build");
        assert_eq!(key("/usr/bin/rg -n foo src"), "rg");
        assert_eq!(key("ls -la | head"), "ls");
        assert_eq!(key("cargo"), "cargo");
        assert_eq!(key("cd /wt"), "Bash");
        assert_eq!(
            command_key("shell", "/bin/bash -lc \"cargo build\""),
            "cargo build"
        );
        assert_eq!(command_key("setup", "npm ci"), "npm ci");
        assert_eq!(command_key("Grep", "fn main"), "Grep");
    }

    #[test]
    fn calls_with_ids_are_timed_from_start_to_result() {
        let mut tracker = Tracker::new(turn());
        assert!(
            tracker
                .observe(&AgentEvent::Model("m".into()), 0)
                .is_empty()
        );
        assert!(
            tracker
                .observe(&tool(Some("1"), "Bash", "cargo test"), 1_000)
                .is_empty()
        );
        assert!(
            tracker
                .observe(&tool(Some("2"), "Read", "a.rs"), 1_200)
                .is_empty()
        );
        let done = tracker.observe(&result(Some("2"), true, "text"), 1_300);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].command, "a.rs");
        assert_eq!(done[0].duration_ms, Some(100));
        assert_eq!(done[0].turn.model.as_deref(), Some("m"));
        let done = tracker.observe(&result(Some("1"), false, "FAILED"), 5_000);
        assert_eq!(done[0].duration_ms, Some(4_000));
        assert_eq!(done[0].ok, Some(false));
        assert_eq!(done[0].result.as_deref(), Some("FAILED"));
        // A result for a call never seen is ignored.
        assert!(
            tracker
                .observe(&result(Some("9"), true, ""), 6_000)
                .is_empty()
        );
        assert!(tracker.finish().is_empty());
    }

    #[test]
    fn calls_without_ids_have_no_duration() {
        let mut tracker = Tracker::new(turn());
        assert!(tracker.observe(&tool(None, "bash", "ls"), 10).is_empty());
        let done = tracker.observe(&result(None, true, "a b"), 20);
        assert_eq!(done[0].ok, Some(true));
        assert_eq!(done[0].duration_ms, None);
        // One that no result follows is handed back with the next call.
        assert!(tracker.observe(&tool(None, "edit", "a.rs"), 30).is_empty());
        let done = tracker.observe(&tool(Some("1"), "Bash", "make"), 40);
        assert_eq!(done[0].command, "a.rs");
        assert_eq!(done[0].ok, None);
        // Still open at the end: handed back, unfinished.
        let left = tracker.finish();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].ended_at_ms, None);
    }

    #[test]
    fn results_keep_their_end() {
        let long = format!("{}end", "x".repeat(RESULT_LIMIT));
        let cut = cut_tail(&long, RESULT_LIMIT);
        assert!(cut.starts_with('…') && cut.ends_with("end"));
        assert_eq!(cut.chars().count(), RESULT_LIMIT + 1);
        assert_eq!(cut_tail("日本語", 2), "…本語");
        assert_eq!(cut_tail("short", 10), "short");
    }

    #[test]
    fn the_log_round_trips_and_skips_broken_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log = CommandLog {
            path: dir.path().join(COMMANDS_FILE),
        };
        assert!(log.load().unwrap().is_empty());
        let tracker = Tracker::new(turn());
        let record = tracker.setup("npm ci", 1, 3, Some("exit 1".into()));
        log.append(std::slice::from_ref(&record)).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log.path)
            .unwrap()
            .write_all(b"{\"project\":\n")
            .unwrap();
        log.append(std::slice::from_ref(&record)).unwrap();
        assert_eq!(log.load().unwrap(), vec![record.clone(), record]);
    }
}
