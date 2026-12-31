//! Exporting a finished project map as standalone HTML, PDF or Markdown.
//!
//! Exports work completely offline with no external runtime dependencies. Both
//! the HTML and PDF outputs share the same layered dependency-graph layout and
//! Markdown guide parser so they present the same structure as the Map page.

mod html;
mod layout;
mod markdown;
mod pdf;

use worker_pool::{Component, MapHistory, MappedPull, ProjectMap, PullState};

/// The file format of an exported project map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportFormat {
    /// A self-contained HTML document with an inline SVG dependency graph and
    /// an animated view of how the map changed over time.
    Html,
    /// A print-ready multi-page PDF document with a vector dependency graph.
    Pdf,
    /// A Markdown document with a Mermaid dependency graph and all guides.
    Markdown,
}

impl ExportFormat {
    /// Parses a query-parameter format name (case-insensitive).
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "html" | "htm" => Some(Self::Html),
            "pdf" => Some(Self::Pdf),
            "md" | "markdown" => Some(Self::Markdown),
            _ => None,
        }
    }

    /// The HTTP `Content-Type` header value for this format.
    pub(crate) const fn content_type(self) -> &'static str {
        match self {
            Self::Html => "text/html; charset=utf-8",
            Self::Pdf => "application/pdf",
            Self::Markdown => "text/markdown; charset=utf-8",
        }
    }

    /// The file extension (without a leading dot) for downloads.
    pub(crate) const fn extension(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Pdf => "pdf",
            Self::Markdown => "md",
        }
    }
}

/// A rendered map ready to send as an HTTP download.
#[derive(Debug, Clone)]
pub(crate) struct ExportedMap {
    pub(crate) content_type: &'static str,
    pub(crate) filename: String,
    pub(crate) body: Vec<u8>,
}

/// Exports `map` (and its associated `pulls`) in `format`. `history` has the
/// project and the versions the map went through, which the HTML shows.
pub(crate) fn export(
    map: &ProjectMap,
    pulls: &[MappedPull],
    history: &MapHistory,
    format: ExportFormat,
) -> ExportedMap {
    let project = history.project.as_str();
    let body = match format {
        ExportFormat::Html => html::render(map, pulls, history),
        ExportFormat::Pdf => pdf::render(project, map, pulls),
        ExportFormat::Markdown => markdown::render(project, map, pulls),
    };
    ExportedMap {
        content_type: format.content_type(),
        filename: safe_filename(project, format.extension()),
        body,
    }
}

/// Turns `project` into an ASCII-safe download file name (`<slug>-map.<ext>`).
fn safe_filename(project: &str, ext: &str) -> String {
    let mut slug = String::new();
    for c in project.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let base = if slug.is_empty() { "project" } else { slug };
    format!("{base}-map.{ext}")
}

/// Up to 10 characters of a commit hash, always on a UTF-8 character boundary.
pub(super) fn short_commit(commit: &str) -> &str {
    commit
        .char_indices()
        .nth(10)
        .map_or(commit, |(idx, _)| &commit[..idx])
}

/// The components that depend on `id`, along with each dependency's reason.
pub(super) fn used_by<'a>(map: &'a ProjectMap, id: &str) -> Vec<(&'a Component, &'a str)> {
    map.components
        .iter()
        .flat_map(|c| {
            c.depends_on
                .iter()
                .filter(move |d| d.on == id)
                .map(move |d| (c, d.why.as_str()))
        })
        .collect()
}

/// The pull requests that touch component `id`.
pub(super) fn pulls_on<'a>(pulls: &'a [MappedPull], id: &str) -> Vec<&'a MappedPull> {
    pulls
        .iter()
        .filter(|p| p.components.iter().any(|c| c == id))
        .collect()
}

/// How many open pull requests touch component `id`.
pub(super) fn open_pulls_on(pulls: &[MappedPull], id: &str) -> usize {
    pulls
        .iter()
        .filter(|p| p.state == PullState::Open && p.components.iter().any(|c| c == id))
        .count()
}

/// Total number of mapped files across all components.
pub(super) fn total_mapped_files(map: &ProjectMap) -> u32 {
    map.components
        .iter()
        .fold(0u32, |acc, c| acc.saturating_add(c.files))
}

/// Total number of dependency edges in `map`.
pub(super) fn total_dependencies(map: &ProjectMap) -> usize {
    map.components.iter().map(|c| c.depends_on.len()).sum()
}

/// Human-readable label for a pull request's state.
pub(super) const fn pull_state_label(state: PullState) -> &'static str {
    match state {
        PullState::Open => "open",
        PullState::Merged => "merged",
        PullState::Closed => "closed",
    }
}

/// Whether `url` is a safe `http://` or `https://` link.
pub(super) fn is_http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Truncates `text` to at most `max_chars` characters, ending with `…` if cut.
pub(super) fn clip_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let cut: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

/// Formats a file count as `1 file` or `N files`.
pub(super) fn files_label(n: u32) -> String {
    if n == 1 {
        "1 file".to_string()
    } else {
        format!("{n} files")
    }
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;
    use worker_pool::Dependency;

    pub(super) fn sample_map() -> (ProjectMap, Vec<MappedPull>) {
        let map = ProjectMap {
            commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
            mapped_at: 1_700_000_000,
            mapped_by: "Anthropic (Claude)".to_string(),
            overview: "First paragraph of the overview.\n\nSecond paragraph with details."
                .to_string(),
            components: vec![
                Component {
                    id: "api".to_string(),
                    name: "HTTP API".to_string(),
                    paths: vec!["crates/api/src".to_string()],
                    files: 5,
                    summary: "Serves HTTP routes and renders HTML.".to_string(),
                    guide: "## Responsibility\nHandles incoming requests.\n\n## Key items\n- `routes.rs`: defines `/map` and `/map/export`.\n- **Security**: checks the `Host` header.\n\n```rust\nlet ok = true;\n```".to_string(),
                    depends_on: vec![Dependency {
                        on: "core".to_string(),
                        why: "Reads state from the core engine".to_string(),
                    }],
                },
                Component {
                    id: "core".to_string(),
                    name: "Core Engine".to_string(),
                    paths: vec!["crates/core/src".to_string(), "crates/core/Cargo.toml".to_string()],
                    files: 12,
                    summary: "Runs background jobs and stores maps.".to_string(),
                    guide: "## Responsibility\nCoordinates workers.\n\n## Testing\nRun `cargo test -p core`.".to_string(),
                    depends_on: vec![],
                },
            ],
            unmapped: 2,
        };
        let pulls = vec![MappedPull {
            number: 42,
            title: "feat: export project maps".to_string(),
            url: "https://github.com/example/repo/pull/42".to_string(),
            state: PullState::Open,
            author: "alice".to_string(),
            from_worker: true,
            components: vec!["api".to_string()],
            unmapped: 1,
        }];
        (map, pulls)
    }

    #[test]
    fn format_parsing_is_case_insensitive_and_rejects_unknown() {
        assert_eq!(ExportFormat::parse("html"), Some(ExportFormat::Html));
        assert_eq!(ExportFormat::parse("HTML"), Some(ExportFormat::Html));
        assert_eq!(ExportFormat::parse("htm"), Some(ExportFormat::Html));
        assert_eq!(ExportFormat::parse("pdf"), Some(ExportFormat::Pdf));
        assert_eq!(ExportFormat::parse("PDF"), Some(ExportFormat::Pdf));
        assert_eq!(ExportFormat::parse("md"), Some(ExportFormat::Markdown));
        assert_eq!(
            ExportFormat::parse("Markdown"),
            Some(ExportFormat::Markdown)
        );
        assert_eq!(ExportFormat::parse("csv"), None);
        assert_eq!(ExportFormat::parse(""), None);
    }

    #[test]
    fn safe_filename_strips_unsafe_characters() {
        assert_eq!(safe_filename("My App / v2", "pdf"), "my-app-v2-map.pdf");
        assert_eq!(
            safe_filename("../evil\"\r\nname", "html"),
            "evil-name-map.html"
        );
        assert_eq!(safe_filename("!!!", "md"), "project-map.md");
    }

    #[test]
    fn helpers_compute_reverse_dependencies_and_counts() {
        let (map, pulls) = sample_map();
        let users = used_by(&map, "core");
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].0.id, "api");
        assert_eq!(users[0].1, "Reads state from the core engine");
        assert_eq!(open_pulls_on(&pulls, "api"), 1);
        assert_eq!(open_pulls_on(&pulls, "core"), 0);
        assert_eq!(total_mapped_files(&map), 17);
        assert_eq!(total_dependencies(&map), 1);
        assert_eq!(short_commit(&map.commit), "0123456789");
        assert!(is_http_url("https://example.com/pr/1"));
        assert!(!is_http_url("javascript:alert(1)"));
    }
}
