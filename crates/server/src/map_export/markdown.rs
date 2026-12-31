//! Lightweight Markdown block/inline parser for component guides, plus the
//! Markdown map export renderer.

use std::fmt::Write as _;

use worker_pool::{MappedPull, ProjectMap};

use super::{
    files_label, is_http_url, open_pulls_on, pull_state_label, pulls_on, short_commit,
    total_dependencies, total_mapped_files, used_by,
};
use crate::pages::utc;

/// A block-level element parsed from a component's Markdown guide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Block {
    Heading { level: u8, text: String },
    Paragraph(String),
    List(Vec<String>),
    Code(String),
}

/// An inline span parsed from a paragraph, heading or list item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Inline {
    Text(String),
    Code(String),
    Strong(String),
}

/// Parses a component's Markdown guide into blocks.
pub(super) fn parse_blocks(input: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = input.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block.
        if let Some(fence) = fence_prefix(trimmed) {
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if lines[i].trim().starts_with(fence) {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(Block::Code(code_lines.join("\n")));
            continue;
        }

        // ATX heading (# .. ######).
        if let Some((level, text)) = parse_heading(trimmed) {
            blocks.push(Block::Heading {
                level,
                text: text.to_string(),
            });
            i += 1;
            continue;
        }

        // Unordered list.
        if let Some(first_item) = parse_list_item(line) {
            let mut items = vec![first_item.to_string()];
            i += 1;
            while i < lines.len() {
                let next = lines[i];
                if let Some(item) = parse_list_item(next) {
                    items.push(item.to_string());
                    i += 1;
                } else if (next.starts_with("  ") || next.starts_with('\t'))
                    && !next.trim().is_empty()
                {
                    if let Some(last) = items.last_mut() {
                        last.push(' ');
                        last.push_str(next.trim());
                    }
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(Block::List(items));
            continue;
        }

        // Paragraph: consecutive text lines until blank line or another block start.
        let mut para = vec![trimmed];
        i += 1;
        while i < lines.len() {
            let next = lines[i];
            let next_trimmed = next.trim();
            if next_trimmed.is_empty()
                || fence_prefix(next_trimmed).is_some()
                || parse_heading(next_trimmed).is_some()
                || parse_list_item(next).is_some()
            {
                break;
            }
            para.push(next_trimmed);
            i += 1;
        }
        blocks.push(Block::Paragraph(para.join(" ")));
    }

    blocks
}

fn fence_prefix(trimmed: &str) -> Option<&'static str> {
    if trimmed.starts_with("```") {
        Some("```")
    } else if trimmed.starts_with("~~~") {
        Some("~~~")
    } else {
        None
    }
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed[hashes..].strip_prefix(' ')?;
    let text = rest.trim().trim_end_matches('#').trim();
    if text.is_empty() {
        return None;
    }
    Some((hashes as u8, text))
}

fn parse_list_item(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    Some(rest.trim())
}

/// Parses inline `` `code` `` and `**bold**` spans from `text`.
pub(super) fn parse_inlines(text: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut rest = text;

    let flush = |buf: &mut String, out: &mut Vec<Inline>| {
        if !buf.is_empty() {
            out.push(Inline::Text(std::mem::take(buf)));
        }
    };

    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('`')
            && let Some(end) = after.find('`')
            && end > 0
        {
            flush(&mut buf, &mut out);
            out.push(Inline::Code(after[..end].to_string()));
            rest = &after[end + 1..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("**")
            && let Some(end) = after.find("**")
            && end > 0
        {
            flush(&mut buf, &mut out);
            out.push(Inline::Strong(after[..end].to_string()));
            rest = &after[end + 2..];
            continue;
        }
        if let Some(ch) = rest.chars().next() {
            buf.push(ch);
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }
    flush(&mut buf, &mut out);
    out
}

/// Renders a complete standalone Markdown export of `map` and `pulls`.
pub(super) fn render(project: &str, map: &ProjectMap, pulls: &[MappedPull]) -> Vec<u8> {
    let mut md = String::new();
    let _ = writeln!(md, "# {project} — Project Map\n");
    let _ = write!(
        md,
        "- **Commit:** `{}`\n- **Mapped:** {} UTC by {}\n- **Components:** {} ({} mapped",
        short_commit(&map.commit),
        utc(map.mapped_at),
        map.mapped_by,
        map.components.len(),
        files_label(total_mapped_files(map)),
    );
    if map.unmapped > 0 {
        let _ = write!(md, ", {} unmapped", files_label(map.unmapped));
    }
    let _ = writeln!(md, ")");
    let _ = writeln!(md, "- **Dependencies:** {}\n", total_dependencies(map));

    if !map.overview.trim().is_empty() {
        let _ = writeln!(md, "## Overview\n\n{}\n", map.overview.trim());
    }

    if !map.components.is_empty() {
        // Mermaid dependency graph.
        let _ = writeln!(md, "## Dependency Graph\n\n```mermaid\ngraph TD");
        for c in &map.components {
            let nid = mermaid_id(&c.id);
            let label = mermaid_label(&c.name);
            let _ = writeln!(md, "    {nid}[\"{label}\"]");
        }
        for c in &map.components {
            let from = mermaid_id(&c.id);
            for d in &c.depends_on {
                let to = mermaid_id(&d.on);
                let _ = writeln!(md, "    {from} --> {to}");
            }
        }
        let _ = writeln!(md, "```\n");

        // Components summary table.
        let _ = writeln!(md, "## Components\n");
        let _ = writeln!(
            md,
            "| Component | What it does | Depends on | Used by | Files | Open PRs |"
        );
        let _ = writeln!(md, "| --- | --- | --- | --- | ---: | ---: |");
        for c in &map.components {
            let deps: Vec<&str> = c
                .depends_on
                .iter()
                .map(|d| component_name(map, &d.on))
                .collect();
            let users: Vec<&str> = used_by(map, &c.id)
                .into_iter()
                .map(|(u, _)| u.name.as_str())
                .collect();
            let open = open_pulls_on(pulls, &c.id);
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} | {} |",
                md_cell(&c.name),
                md_cell(&c.summary),
                md_cell(&join_or_dash(&deps)),
                md_cell(&join_or_dash(&users)),
                c.files,
                if open == 0 {
                    "—".to_string()
                } else {
                    open.to_string()
                },
            );
        }
        md.push('\n');
    }

    if !pulls.is_empty() {
        let _ = writeln!(md, "## Pull Requests ({})\n", pulls.len());
        let _ = writeln!(md, "| Pull request | By | State | Components |");
        let _ = writeln!(md, "| --- | --- | --- | --- |");
        for p in pulls {
            let pr_label = if is_http_url(&p.url) {
                format!("[#{} {}]({})", p.number, md_cell(&p.title), p.url)
            } else {
                format!("#{} {}", p.number, md_cell(&p.title))
            };
            let by = if p.from_worker {
                "a worker"
            } else if p.author.is_empty() {
                "—"
            } else {
                &p.author
            };
            let touched: Vec<&str> = p
                .components
                .iter()
                .map(|id| component_name(map, id))
                .collect();
            let mut comps_text = join_or_dash(&touched);
            if p.unmapped > 0 {
                let _ = write!(comps_text, " (+{} unmapped)", files_label(p.unmapped));
            }
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} |",
                pr_label,
                md_cell(by),
                pull_state_label(p.state),
                md_cell(&comps_text),
            );
        }
        md.push('\n');
    }

    if !map.components.is_empty() {
        let _ = writeln!(md, "## Component Guides\n");
        for c in &map.components {
            let _ = writeln!(md, "### {} ({})\n", c.name, files_label(c.files));
            if !c.summary.is_empty() {
                let _ = writeln!(md, "{}\n", c.summary);
            }
            if !c.paths.is_empty() {
                let paths: Vec<String> = c
                    .paths
                    .iter()
                    .map(|p| format!("`{}`", if p.is_empty() { "." } else { p }))
                    .collect();
                let _ = writeln!(md, "- **Files:** {}", paths.join(", "));
            }
            if !c.depends_on.is_empty() {
                let _ = writeln!(md, "- **Depends on:**");
                for d in &c.depends_on {
                    let name = component_name(map, &d.on);
                    if d.why.is_empty() {
                        let _ = writeln!(md, "  - {name}");
                    } else {
                        let _ = writeln!(md, "  - {name}: {}", d.why);
                    }
                }
            }
            let users = used_by(map, &c.id);
            if !users.is_empty() {
                let _ = writeln!(md, "- **Used by:**");
                for (u, why) in users {
                    if why.is_empty() {
                        let _ = writeln!(md, "  - {}", u.name);
                    } else {
                        let _ = writeln!(md, "  - {}: {why}", u.name);
                    }
                }
            }
            let comp_pulls = pulls_on(pulls, &c.id);
            if !comp_pulls.is_empty() {
                let _ = writeln!(md, "- **Pull requests:**");
                for p in comp_pulls {
                    let state = pull_state_label(p.state);
                    if is_http_url(&p.url) {
                        let _ =
                            writeln!(md, "  - [#{} {}]({}) ({state})", p.number, p.title, p.url);
                    } else {
                        let _ = writeln!(md, "  - #{} {} ({state})", p.number, p.title);
                    }
                }
            }
            if !c.guide.trim().is_empty() {
                md.push('\n');
                for line in c.guide.trim().lines() {
                    if let Some((lvl, text)) = parse_heading(line.trim()) {
                        let shifted = (lvl + 2).min(6) as usize;
                        let _ = writeln!(md, "{} {text}", "#".repeat(shifted));
                    } else {
                        let _ = writeln!(md, "{line}");
                    }
                }
            }
            md.push('\n');
        }
    }

    md.into_bytes()
}

fn component_name<'a>(map: &'a ProjectMap, id: &'a str) -> &'a str {
    map.components
        .iter()
        .find(|c| c.id == id)
        .map_or(id, |c| c.name.as_str())
}

fn join_or_dash(items: &[&str]) -> String {
    if items.is_empty() {
        "—".to_string()
    } else {
        items.join(", ")
    }
}

fn md_cell(text: &str) -> String {
    text.replace('|', "\\|").replace(['\r', '\n'], " ")
}

fn mermaid_id(id: &str) -> String {
    let mut out = String::from("c_");
    for c in id.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    out
}

fn mermaid_label(text: &str) -> String {
    text.replace('"', "'").replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;
    use crate::map_export::tests::sample_map;

    #[test]
    fn parses_headings_lists_code_and_paragraphs() {
        let blocks = parse_blocks(
            "## Heading\nIntro line\nsecond line.\n\n- item one\n  continued\n- item two\n\n```rust\nfn x() {}\n```",
        );
        assert_eq!(
            blocks,
            vec![
                Block::Heading {
                    level: 2,
                    text: "Heading".to_string()
                },
                Block::Paragraph("Intro line second line.".to_string()),
                Block::List(vec![
                    "item one continued".to_string(),
                    "item two".to_string(),
                ]),
                Block::Code("fn x() {}".to_string()),
            ]
        );
    }

    #[test]
    fn parses_inline_code_and_strong() {
        let spans = parse_inlines("Uses `routes.rs` with **Host** check and `unclosed");
        assert_eq!(
            spans,
            vec![
                Inline::Text("Uses ".to_string()),
                Inline::Code("routes.rs".to_string()),
                Inline::Text(" with ".to_string()),
                Inline::Strong("Host".to_string()),
                Inline::Text(" check and `unclosed".to_string()),
            ]
        );
    }

    #[test]
    fn renders_complete_markdown_export() {
        let (map, pulls) = sample_map();
        let md = String::from_utf8(render("demo", &map, &pulls)).unwrap();
        assert!(md.contains("# demo — Project Map"));
        assert!(md.contains("```mermaid"));
        assert!(md.contains("c_api --> c_core"));
        assert!(md.contains("| HTTP API |"));
        assert!(md.contains("#### Responsibility"));
        assert!(md.contains("#42 feat: export project maps"));
    }
}
