//! Pure-Rust PDF 1.4 export of a project map.
//!
//! Produces a self-contained, print-ready multi-page PDF using the standard
//! Type 1 PDF fonts (Helvetica and Courier with `WinAnsiEncoding`), vector
//! drawing for the dependency graph, paginated summary tables, Markdown-styled
//! component guides, running headers/footers and clickable document bookmarks.

use std::fmt::Write as _;

use worker_pool::{Component, MappedPull, ProjectMap};

use super::layout::{self, GraphLayout, PathSegment};
use super::markdown::{self, Block, Inline};
use super::{
    files_label, open_pulls_on, pull_state_label, pulls_on, short_commit, total_dependencies,
    total_mapped_files, used_by,
};
use crate::pages::utc;

// US Letter geometry (points: 72 pt = 1 inch).
const PAGE_W: f64 = 612.0;
const PAGE_H: f64 = 792.0;
const MARGIN_X: f64 = 46.0;
const MARGIN_TOP: f64 = 52.0;
const MARGIN_BOTTOM: f64 = 50.0;
const CONTENT_W: f64 = PAGE_W - 2.0 * MARGIN_X;
const MAX_Y: f64 = PAGE_H - MARGIN_BOTTOM;

// Palette (RGB in 0.0..=1.0).
const INK: (f64, f64, f64) = (0.06, 0.09, 0.16);
const MUTED: (f64, f64, f64) = (0.32, 0.38, 0.48);
const FAINT: (f64, f64, f64) = (0.58, 0.64, 0.72);
const ACCENT: (f64, f64, f64) = (0.15, 0.39, 0.92);
const SURFACE: (f64, f64, f64) = (0.96, 0.97, 0.99);
const CODE_BG: (f64, f64, f64) = (0.95, 0.96, 0.98);
const BORDER: (f64, f64, f64) = (0.82, 0.85, 0.90);
const STRIPE: (f64, f64, f64) = (0.98, 0.985, 0.995);
const WHITE: (f64, f64, f64) = (1.0, 1.0, 1.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Font {
    Regular,
    Bold,
    Oblique,
    Mono,
}

impl Font {
    const fn pdf_name(self) -> &'static str {
        match self {
            Self::Regular => "F1",
            Self::Bold => "F2",
            Self::Oblique => "F3",
            Self::Mono => "F4",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Debug, Clone, Copy)]
struct TextStyle {
    font: Font,
    size: f64,
    line_h: f64,
    color: (f64, f64, f64),
}

/// Standard Adobe AFM glyph widths (in 1/1000 em) for Helvetica ASCII 0x20..=0x7E.
const HELVETICA_WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

/// Standard Adobe AFM glyph widths (in 1/1000 em) for Helvetica-Bold ASCII 0x20..=0x7E.
const HELVETICA_BOLD_WIDTHS: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, 975, 722, 722, 722, 722, 667,
    611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 333, 278, 333, 584, 556, 333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556,
    278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
];

/// Renders a complete PDF 1.4 document of `map` and `pulls`.
pub(super) fn render(project: &str, map: &ProjectMap, pulls: &[MappedPull]) -> Vec<u8> {
    let mut doc = PdfBuilder::new(project, map);
    doc.draw_title_block(project, map, pulls);

    if !map.overview.trim().is_empty() {
        doc.add_bookmark("Overview", None);
        doc.draw_section_heading("Overview");
        for para in map.overview.trim().split("\n\n") {
            let para = para.trim();
            if !para.is_empty() {
                let single_line = para.lines().map(str::trim).collect::<Vec<_>>().join(" ");
                doc.draw_inlines(
                    &single_line,
                    TextStyle {
                        font: Font::Regular,
                        size: 10.0,
                        line_h: 14.5,
                        color: INK,
                    },
                    MARGIN_X,
                    CONTENT_W,
                );
                doc.advance(6.0);
            }
        }
    }

    let graph = layout::compute(map, pulls, 780.0);
    if !graph.nodes.is_empty() {
        doc.draw_dependency_graph(&graph);
        doc.draw_components_table(map, pulls);
    }

    if !pulls.is_empty() {
        doc.draw_pulls_table(map, pulls);
    }

    if !map.components.is_empty() {
        doc.draw_component_guides(map, pulls);
    }

    doc.finish(project, map)
}

#[derive(Debug, Clone)]
struct Bookmark {
    title: String,
    page_idx: usize,
    pdf_y: f64,
    children: Vec<Bookmark>,
}

#[derive(Debug, Clone)]
struct StyledWord {
    text: String,
    font: Font,
    size: f64,
    color: (f64, f64, f64),
}

struct PdfBuilder {
    pages: Vec<String>,
    page_idx: usize,
    y: f64,
    bookmarks: Vec<Bookmark>,
    project: String,
    short_commit: String,
    mapped_meta: String,
}

impl PdfBuilder {
    fn new(project: &str, map: &ProjectMap) -> Self {
        Self {
            pages: vec![String::new()],
            page_idx: 0,
            y: MARGIN_TOP,
            bookmarks: Vec::new(),
            project: project.to_string(),
            short_commit: short_commit(&map.commit).to_string(),
            mapped_meta: format!("Mapped {} UTC by {}", utc(map.mapped_at), map.mapped_by),
        }
    }

    fn stream(&mut self) -> &mut String {
        &mut self.pages[self.page_idx]
    }

    fn pdf_y(top_y: f64) -> f64 {
        PAGE_H - top_y
    }

    fn new_page(&mut self) {
        self.pages.push(String::new());
        self.page_idx = self.pages.len() - 1;
        self.y = MARGIN_TOP + 12.0;
    }

    fn ensure_space(&mut self, height: f64) {
        if self.y + height > MAX_Y && self.y > MARGIN_TOP + 24.0 {
            self.new_page();
        }
    }

    fn advance(&mut self, dy: f64) {
        self.y += dy;
    }

    fn add_bookmark(&mut self, title: &str, parent_idx: Option<usize>) -> usize {
        let bm = Bookmark {
            title: title.to_string(),
            page_idx: self.page_idx,
            pdf_y: Self::pdf_y((self.y - 8.0).max(MARGIN_TOP)),
            children: Vec::new(),
        };
        if let Some(pidx) = parent_idx
            && let Some(parent) = self.bookmarks.get_mut(pidx)
        {
            parent.children.push(bm);
            return parent.children.len() - 1;
        }
        self.bookmarks.push(bm);
        self.bookmarks.len() - 1
    }

    // ---------- Vector primitives ----------

    fn fill_rect(&mut self, x: f64, y: f64, w: f64, h: f64, color: (f64, f64, f64)) {
        let py = Self::pdf_y(y + h);
        let _ = writeln!(
            self.stream(),
            "q {:.3} {:.3} {:.3} rg {:.2} {:.2} {:.2} {:.2} re f Q",
            color.0,
            color.1,
            color.2,
            x,
            py,
            w,
            h
        );
    }

    fn draw_line(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        width: f64,
        color: (f64, f64, f64),
    ) {
        let _ = writeln!(
            self.stream(),
            "q {:.3} {:.3} {:.3} RG {:.2} w {:.2} {:.2} m {:.2} {:.2} l S Q",
            color.0,
            color.1,
            color.2,
            width,
            x1,
            Self::pdf_y(y1),
            x2,
            Self::pdf_y(y2)
        );
    }

    fn draw_rounded_rect(
        &mut self,
        rect: Rect,
        radius: f64,
        fill: Option<(f64, f64, f64)>,
        stroke: Option<((f64, f64, f64), f64)>,
    ) {
        let r = radius.min(rect.w / 2.0).min(rect.h / 2.0).max(0.0);
        let k = 0.552_284_75 * r;
        let x0 = rect.x;
        let x1 = rect.x + rect.w;
        let y0 = rect.y;
        let y1 = rect.y + rect.h;

        let mut cmd = String::from("q ");
        if let Some((cr, cg, cb)) = fill {
            let _ = write!(cmd, "{cr:.3} {cg:.3} {cb:.3} rg ");
        }
        if let Some(((sr, sg, sb), sw)) = stroke {
            let _ = write!(cmd, "{sr:.3} {sg:.3} {sb:.3} RG {sw:.2} w ");
        }

        // Top-left corner clockwise in top-down coordinates, converted via pdf_y.
        let p = |px: f64, py: f64| (px, Self::pdf_y(py));
        let (sx, sy) = p(x0 + r, y0);
        let _ = write!(cmd, "{sx:.2} {sy:.2} m ");
        let (ax, ay) = p(x1 - r, y0);
        let _ = write!(cmd, "{ax:.2} {ay:.2} l ");
        let (c1x, c1y) = p(x1 - r + k, y0);
        let (c2x, c2y) = p(x1, y0 + r - k);
        let (ex, ey) = p(x1, y0 + r);
        let _ = write!(
            cmd,
            "{c1x:.2} {c1y:.2} {c2x:.2} {c2y:.2} {ex:.2} {ey:.2} c "
        );

        let (bx, by) = p(x1, y1 - r);
        let _ = write!(cmd, "{bx:.2} {by:.2} l ");
        let (c1x, c1y) = p(x1, y1 - r + k);
        let (c2x, c2y) = p(x1 - r + k, y1);
        let (ex, ey) = p(x1 - r, y1);
        let _ = write!(
            cmd,
            "{c1x:.2} {c1y:.2} {c2x:.2} {c2y:.2} {ex:.2} {ey:.2} c "
        );

        let (cx, cy) = p(x0 + r, y1);
        let _ = write!(cmd, "{cx:.2} {cy:.2} l ");
        let (c1x, c1y) = p(x0 + r - k, y1);
        let (c2x, c2y) = p(x0, y1 - r + k);
        let (ex, ey) = p(x0, y1 - r);
        let _ = write!(
            cmd,
            "{c1x:.2} {c1y:.2} {c2x:.2} {c2y:.2} {ex:.2} {ey:.2} c "
        );

        let (dx, dy) = p(x0, y0 + r);
        let _ = write!(cmd, "{dx:.2} {dy:.2} l ");
        let (c1x, c1y) = p(x0, y0 + r - k);
        let (c2x, c2y) = p(x0 + r - k, y0);
        let (ex, ey) = p(x0 + r, y0);
        let _ = write!(
            cmd,
            "{c1x:.2} {c1y:.2} {c2x:.2} {c2y:.2} {ex:.2} {ey:.2} c "
        );

        let op = match (fill.is_some(), stroke.is_some()) {
            (true, true) => "B",
            (true, false) => "f",
            (false, true) => "S",
            (false, false) => "n",
        };
        let _ = writeln!(cmd, "{op} Q");
        self.stream().push_str(&cmd);
    }

    fn draw_text(
        &mut self,
        text: &str,
        font: Font,
        size: f64,
        color: (f64, f64, f64),
        x: f64,
        baseline_y: f64,
    ) {
        if text.is_empty() {
            return;
        }
        let lit = pdf_string(text);
        let _ = writeln!(
            self.stream(),
            "BT /{} {:.2} Tf {:.3} {:.3} {:.3} rg 1 0 0 1 {:.2} {:.2} Tm {} Tj ET",
            font.pdf_name(),
            size,
            color.0,
            color.1,
            color.2,
            x,
            Self::pdf_y(baseline_y),
            lit
        );
    }

    fn draw_text_right(
        &mut self,
        text: &str,
        font: Font,
        size: f64,
        color: (f64, f64, f64),
        right_x: f64,
        baseline_y: f64,
    ) {
        let w = text_width(text, font, size);
        self.draw_text(text, font, size, color, right_x - w, baseline_y);
    }

    fn draw_wrapped_text(&mut self, text: &str, style: TextStyle, x: f64, max_w: f64) {
        for line in wrap_text(text, style.font, style.size, max_w) {
            self.ensure_space(style.line_h);
            self.draw_text(
                &line,
                style.font,
                style.size,
                style.color,
                x,
                self.y + style.size,
            );
            self.advance(style.line_h);
        }
    }

    fn draw_inlines(&mut self, text: &str, style: TextStyle, x: f64, max_w: f64) {
        let spans = markdown::parse_inlines(text);
        let mut words: Vec<StyledWord> = Vec::new();
        for span in spans {
            let (raw, font, span_size, span_color) = match span {
                Inline::Text(t) => (t, style.font, style.size, style.color),
                Inline::Strong(s) => (s, Font::Bold, style.size, INK),
                Inline::Code(c) => (c, Font::Mono, (style.size - 0.8).max(7.5), INK),
            };
            for piece in split_preserving_words(&raw) {
                for chunk in split_overlong(&piece, font, span_size, max_w) {
                    words.push(StyledWord {
                        text: chunk,
                        font,
                        size: span_size,
                        color: span_color,
                    });
                }
            }
        }

        let mut lines: Vec<Vec<StyledWord>> = Vec::new();
        let mut current: Vec<StyledWord> = Vec::new();
        let mut cur_w = 0.0;

        for word in words {
            let is_space = word.text.chars().all(char::is_whitespace);
            if current.is_empty() && is_space {
                continue;
            }
            let w = text_width(&word.text, word.font, word.size);
            if !current.is_empty() && !is_space && cur_w + w > max_w {
                trim_trailing_space(&mut current);
                lines.push(current);
                current = vec![word];
                cur_w = w;
            } else {
                cur_w += w;
                current.push(word);
            }
        }
        trim_trailing_space(&mut current);
        if !current.is_empty() {
            lines.push(current);
        }

        for line in lines {
            self.ensure_space(style.line_h);
            let baseline = self.y + style.size;
            let mut cx = x;
            for word in line {
                let w = text_width(&word.text, word.font, word.size);
                self.draw_text(&word.text, word.font, word.size, word.color, cx, baseline);
                cx += w;
            }
            self.advance(style.line_h);
        }
    }

    // ---------- Document sections ----------

    fn draw_title_block(&mut self, project: &str, map: &ProjectMap, pulls: &[MappedPull]) {
        let title_lines = wrap_text(project, Font::Bold, 22.0, CONTENT_W - 24.0);
        let title_h = title_lines.len() as f64 * 26.0;
        let box_h = 26.0 + title_h + 38.0;

        self.draw_rounded_rect(
            Rect {
                x: MARGIN_X,
                y: self.y,
                w: CONTENT_W,
                h: box_h,
            },
            6.0,
            Some(SURFACE),
            Some((BORDER, 0.8)),
        );
        // Top accent stripe.
        self.fill_rect(MARGIN_X, self.y, CONTENT_W, 4.0, ACCENT);

        let mut cy = self.y + 18.0;
        self.draw_text(
            "AI WORKER CONTROL  ·  PROJECT MAP",
            Font::Bold,
            8.0,
            ACCENT,
            MARGIN_X + 14.0,
            cy,
        );
        cy += 24.0;
        for line in &title_lines {
            self.draw_text(line, Font::Bold, 21.0, INK, MARGIN_X + 14.0, cy);
            cy += 26.0;
        }
        cy -= 4.0;

        let mut meta = format!(
            "Commit {}  ·  Mapped {} UTC  ·  By {}",
            short_commit(&map.commit),
            utc(map.mapped_at),
            map.mapped_by
        );
        meta = clip_to_width(&meta, Font::Regular, 9.0, CONTENT_W - 28.0);
        self.draw_text(&meta, Font::Regular, 9.0, MUTED, MARGIN_X + 14.0, cy);
        cy += 15.0;

        let mut stats = format!(
            "{} components  ·  {} mapped",
            map.components.len(),
            files_label(total_mapped_files(map))
        );
        if map.unmapped > 0 {
            let _ = write!(stats, "  ·  {} unmapped", files_label(map.unmapped));
        }
        let _ = write!(stats, "  ·  {} dependencies", total_dependencies(map));
        if !pulls.is_empty() {
            let _ = write!(stats, "  ·  {} pull requests", pulls.len());
        }
        stats = clip_to_width(&stats, Font::Bold, 9.0, CONTENT_W - 28.0);
        self.draw_text(&stats, Font::Bold, 9.0, INK, MARGIN_X + 14.0, cy);

        self.y += box_h + 18.0;
    }

    fn draw_section_heading(&mut self, title: &str) {
        self.ensure_space(36.0);
        self.advance(6.0);
        self.draw_text(title, Font::Bold, 14.0, INK, MARGIN_X, self.y + 13.0);
        self.advance(18.0);
        self.draw_line(MARGIN_X, self.y, MARGIN_X + CONTENT_W, self.y, 0.8, BORDER);
        self.advance(10.0);
    }

    fn draw_dependency_graph(&mut self, graph: &GraphLayout) {
        let max_graph_h = 520.0;
        let pad = 10.0;
        let inner_w = CONTENT_W - 2.0 * pad;
        let scale = (inner_w / graph.width)
            .min(max_graph_h / graph.height)
            .min(1.0);
        let draw_w = graph.width * scale;
        let draw_h = graph.height * scale;
        let frame_h = draw_h + 2.0 * pad;

        // Keep heading + caption + diagram together on one page whenever possible.
        let total_needed = 48.0 + frame_h;
        if self.y + total_needed > MAX_Y && self.y > MARGIN_TOP + 24.0 {
            self.new_page();
        }

        self.add_bookmark("Dependency Graph", None);
        self.draw_section_heading("Dependency Graph");
        self.draw_text(
            "Arrows point from a component to what it uses.",
            Font::Oblique,
            8.5,
            MUTED,
            MARGIN_X,
            self.y + 8.0,
        );
        self.advance(14.0);

        let frame_y = self.y;
        self.draw_rounded_rect(
            Rect {
                x: MARGIN_X,
                y: frame_y,
                w: CONTENT_W,
                h: frame_h,
            },
            6.0,
            Some(SURFACE),
            Some((BORDER, 0.6)),
        );

        let ox = MARGIN_X + (CONTENT_W - draw_w) / 2.0;
        let oy = frame_y + pad;
        let gx = |x: f64| ox + x * scale;
        let gy = |y: f64| oy + y * scale;

        // Draw edges first so boxes sit crisply on top.
        let stroke_w = (1.15 * scale).max(0.55);
        for edge in &graph.edges {
            let mut path = format!(
                "q {:.3} {:.3} {:.3} RG {:.2} w ",
                FAINT.0, FAINT.1, FAINT.2, stroke_w
            );
            for seg in &edge.segments {
                match *seg {
                    PathSegment::Move(x, y) => {
                        let _ = write!(path, "{:.2} {:.2} m ", gx(x), Self::pdf_y(gy(y)));
                    }
                    PathSegment::Line(x, y) => {
                        let _ = write!(path, "{:.2} {:.2} l ", gx(x), Self::pdf_y(gy(y)));
                    }
                    PathSegment::Curve(x1, y1, x2, y2, x3, y3) => {
                        let _ = write!(
                            path,
                            "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c ",
                            gx(x1),
                            Self::pdf_y(gy(y1)),
                            gx(x2),
                            Self::pdf_y(gy(y2)),
                            gx(x3),
                            Self::pdf_y(gy(y3))
                        );
                    }
                }
            }
            path.push_str("S Q\n");
            self.stream().push_str(&path);

            // Filled triangle arrowhead.
            let (tx, ty) = edge.arrow_tip;
            let (dx, dy) = edge.arrow_dir;
            let alen = 6.5;
            let ahalf = 3.2;
            let bx = tx - dx * alen;
            let by = ty - dy * alen;
            // Perpendicular vector to (dx, dy) is (-dy, dx).
            let p1x = bx - dy * ahalf;
            let p1y = by + dx * ahalf;
            let p2x = bx + dy * ahalf;
            let p2y = by - dx * ahalf;
            let _ = writeln!(
                self.stream(),
                "q {:.3} {:.3} {:.3} rg {:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l f Q",
                FAINT.0,
                FAINT.1,
                FAINT.2,
                gx(tx),
                Self::pdf_y(gy(ty)),
                gx(p1x),
                Self::pdf_y(gy(p1y)),
                gx(p2x),
                Self::pdf_y(gy(p2y)),
            );
        }

        // Draw component boxes and labels.
        let name_size = (11.5 * scale).clamp(6.2, 10.5);
        let sub_size = (9.5 * scale).clamp(5.4, 8.5);
        let box_stroke = (1.0 * scale).max(0.5);
        for node in &graph.nodes {
            let bx = gx(node.x);
            let by = gy(node.y);
            let bw = node.w * scale;
            let bh = node.h * scale;
            self.draw_rounded_rect(
                Rect {
                    x: bx,
                    y: by,
                    w: bw,
                    h: bh,
                },
                (7.0 * scale).max(2.5),
                Some(WHITE),
                Some((BORDER, box_stroke)),
            );
            let inner = (bw - 12.0 * scale).max(16.0);
            let pad_x = 6.0 * scale;
            let name = clip_to_width(&node.name, Font::Bold, name_size, inner);
            let sub_raw = if node.open_pulls > 0 {
                format!(
                    "{} · {} open PR{}",
                    files_label(node.files),
                    node.open_pulls,
                    if node.open_pulls == 1 { "" } else { "s" }
                )
            } else {
                files_label(node.files)
            };
            let sub = clip_to_width(&sub_raw, Font::Regular, sub_size, inner);
            self.draw_text(
                &name,
                Font::Bold,
                name_size,
                INK,
                bx + pad_x,
                by + bh * 0.44,
            );
            self.draw_text(
                &sub,
                Font::Regular,
                sub_size,
                MUTED,
                bx + pad_x,
                by + bh * 0.78,
            );
        }

        self.y = frame_y + frame_h + 14.0;
    }

    fn draw_components_table(&mut self, map: &ProjectMap, pulls: &[MappedPull]) {
        self.ensure_space(110.0);
        self.add_bookmark("Components", None);
        self.draw_section_heading("Components");

        let cols = [
            TableCol::left("Component", 132.0),
            TableCol::left("What it does", 206.0),
            TableCol::left("Depends on", 112.0),
            TableCol::right("Files", 34.0),
            TableCol::right("PRs", 32.0),
        ];
        let rows: Vec<Vec<String>> = map
            .components
            .iter()
            .map(|c| {
                let deps: Vec<&str> = c
                    .depends_on
                    .iter()
                    .map(|d| component_name(map, &d.on))
                    .collect();
                let open = open_pulls_on(pulls, &c.id);
                vec![
                    c.name.clone(),
                    c.summary.clone(),
                    if deps.is_empty() {
                        "—".to_string()
                    } else {
                        deps.join(", ")
                    },
                    c.files.to_string(),
                    if open == 0 {
                        "—".to_string()
                    } else {
                        open.to_string()
                    },
                ]
            })
            .collect();
        self.draw_table(&cols, &rows);
        self.advance(8.0);
    }

    fn draw_pulls_table(&mut self, map: &ProjectMap, pulls: &[MappedPull]) {
        self.ensure_space(110.0);
        self.add_bookmark("Pull Requests", None);
        self.draw_section_heading(&format!("Pull Requests ({})", pulls.len()));

        let cols = [
            TableCol::left("Pull request", 220.0),
            TableCol::left("By", 78.0),
            TableCol::left("State", 52.0),
            TableCol::left("Components", 166.0),
        ];
        let rows: Vec<Vec<String>> = pulls
            .iter()
            .map(|p| {
                let by = if p.from_worker {
                    "worker".to_string()
                } else if p.author.is_empty() {
                    "—".to_string()
                } else {
                    p.author.clone()
                };
                let touched: Vec<&str> = p
                    .components
                    .iter()
                    .map(|id| component_name(map, id))
                    .collect();
                let mut comps = if touched.is_empty() {
                    "—".to_string()
                } else {
                    touched.join(", ")
                };
                if p.unmapped > 0 {
                    let _ = write!(comps, " (+{} unmapped)", files_label(p.unmapped));
                }
                vec![
                    format!("#{} {}", p.number, p.title),
                    by,
                    pull_state_label(p.state).to_string(),
                    comps,
                ]
            })
            .collect();
        self.draw_table(&cols, &rows);
        self.advance(8.0);
    }

    fn draw_table(&mut self, cols: &[TableCol<'_>], rows: &[Vec<String>]) {
        let header_h = 20.0;
        let font_size = 8.5;
        let line_h = 11.5;
        let cell_pad_x = 5.0;
        let cell_pad_y = 5.0;

        let draw_header = |this: &mut Self| {
            this.fill_rect(MARGIN_X, this.y, CONTENT_W, header_h, SURFACE);
            let mut x = MARGIN_X;
            for col in cols {
                if col.right {
                    this.draw_text_right(
                        col.title,
                        Font::Bold,
                        8.0,
                        MUTED,
                        x + col.width - cell_pad_x,
                        this.y + 13.0,
                    );
                } else {
                    this.draw_text(
                        col.title,
                        Font::Bold,
                        8.0,
                        MUTED,
                        x + cell_pad_x,
                        this.y + 13.0,
                    );
                }
                x += col.width;
            }
            this.draw_line(
                MARGIN_X,
                this.y + header_h,
                MARGIN_X + CONTENT_W,
                this.y + header_h,
                0.7,
                BORDER,
            );
            this.y += header_h;
        };

        self.ensure_space(header_h + 24.0);
        draw_header(self);

        for (row_idx, row) in rows.iter().enumerate() {
            let wrapped: Vec<Vec<String>> = cols
                .iter()
                .enumerate()
                .map(|(ci, col)| {
                    let text = row.get(ci).map_or("", String::as_str);
                    let font = if ci == 0 { Font::Bold } else { Font::Regular };
                    wrap_text(
                        text,
                        font,
                        font_size,
                        (col.width - 2.0 * cell_pad_x).max(16.0),
                    )
                })
                .collect();
            let max_lines = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
            let row_h = max_lines as f64 * line_h + 2.0 * cell_pad_y;

            if self.y + row_h > MAX_Y && self.y > MARGIN_TOP + header_h + 12.0 {
                self.new_page();
                draw_header(self);
            }

            if row_idx % 2 == 1 {
                self.fill_rect(MARGIN_X, self.y, CONTENT_W, row_h, STRIPE);
            }
            let mut x = MARGIN_X;
            for (ci, col) in cols.iter().enumerate() {
                let font = if ci == 0 { Font::Bold } else { Font::Regular };
                let color = if ci == 0 { INK } else { MUTED };
                if let Some(lines) = wrapped.get(ci) {
                    for (li, line) in lines.iter().enumerate() {
                        let baseline = self.y + cell_pad_y + font_size + li as f64 * line_h;
                        if col.right {
                            self.draw_text_right(
                                line,
                                font,
                                font_size,
                                color,
                                x + col.width - cell_pad_x,
                                baseline,
                            );
                        } else {
                            self.draw_text(line, font, font_size, color, x + cell_pad_x, baseline);
                        }
                    }
                }
                x += col.width;
            }
            self.draw_line(
                MARGIN_X,
                self.y + row_h,
                MARGIN_X + CONTENT_W,
                self.y + row_h,
                0.4,
                BORDER,
            );
            self.y += row_h;
        }
    }

    fn draw_component_guides(&mut self, map: &ProjectMap, pulls: &[MappedPull]) {
        self.ensure_space(96.0);
        let guides_bm = self.add_bookmark("Component Guides", None);
        self.draw_section_heading("Component Guides");

        for c in &map.components {
            self.draw_component_section(map, pulls, c, guides_bm);
        }
    }

    fn draw_component_section(
        &mut self,
        map: &ProjectMap,
        pulls: &[MappedPull],
        c: &Component,
        guides_bm: usize,
    ) {
        let name_lines = wrap_text(&c.name, Font::Bold, 11.5, CONTENT_W - 88.0);
        let header_h = (name_lines.len() as f64 * 14.5 + 12.0).max(26.0);
        self.ensure_space(header_h + 56.0);
        self.add_bookmark(&c.name, Some(guides_bm));

        // Shaded component header with accent bar on the left.
        let hy = self.y;
        self.draw_rounded_rect(
            Rect {
                x: MARGIN_X,
                y: hy,
                w: CONTENT_W,
                h: header_h,
            },
            4.0,
            Some(SURFACE),
            Some((BORDER, 0.5)),
        );
        self.fill_rect(MARGIN_X, hy, 3.5, header_h, ACCENT);
        for (i, line) in name_lines.iter().enumerate() {
            self.draw_text(
                line,
                Font::Bold,
                11.5,
                INK,
                MARGIN_X + 10.0,
                hy + 16.5 + i as f64 * 14.5,
            );
        }
        self.draw_text_right(
            &files_label(c.files),
            Font::Bold,
            8.5,
            MUTED,
            MARGIN_X + CONTENT_W - 10.0,
            hy + 16.0,
        );
        self.y = hy + header_h + 8.0;

        if !c.summary.is_empty() {
            self.draw_inlines(
                &c.summary,
                TextStyle {
                    font: Font::Regular,
                    size: 9.5,
                    line_h: 13.5,
                    color: INK,
                },
                MARGIN_X,
                CONTENT_W,
            );
            self.advance(4.0);
        }

        if !c.paths.is_empty() {
            let paths = c
                .paths
                .iter()
                .map(|p| if p.is_empty() { "." } else { p.as_str() })
                .collect::<Vec<_>>()
                .join(", ");
            self.draw_labeled_line("Files: ", &paths, Font::Mono, 8.2, 12.0);
            self.advance(3.0);
        }

        if !c.depends_on.is_empty() {
            self.ensure_space(22.0);
            self.draw_text("Depends on", Font::Bold, 8.5, MUTED, MARGIN_X, self.y + 8.5);
            self.advance(12.0);
            for d in &c.depends_on {
                let target = component_name(map, &d.on);
                let line = if d.why.is_empty() {
                    format!("**{target}**")
                } else {
                    format!("**{target}**: {}", d.why)
                };
                self.draw_bullet(&line, 9.0, 12.5);
            }
            self.advance(3.0);
        }

        let users = used_by(map, &c.id);
        if !users.is_empty() {
            self.ensure_space(22.0);
            self.draw_text("Used by", Font::Bold, 8.5, MUTED, MARGIN_X, self.y + 8.5);
            self.advance(12.0);
            for (u, why) in users {
                let line = if why.is_empty() {
                    format!("**{}**", u.name)
                } else {
                    format!("**{}**: {why}", u.name)
                };
                self.draw_bullet(&line, 9.0, 12.5);
            }
            self.advance(3.0);
        }

        let comp_pulls = pulls_on(pulls, &c.id);
        if !comp_pulls.is_empty() {
            self.ensure_space(22.0);
            self.draw_text(
                "Pull requests",
                Font::Bold,
                8.5,
                MUTED,
                MARGIN_X,
                self.y + 8.5,
            );
            self.advance(12.0);
            for p in comp_pulls.iter().take(8) {
                let line = format!(
                    "**#{}** {} ({})",
                    p.number,
                    p.title,
                    pull_state_label(p.state)
                );
                self.draw_bullet(&line, 9.0, 12.5);
            }
            if comp_pulls.len() > 8 {
                let extra = format!("and {} more in Pull Requests", comp_pulls.len() - 8);
                self.draw_wrapped_text(
                    &extra,
                    TextStyle {
                        font: Font::Oblique,
                        size: 8.5,
                        line_h: 12.0,
                        color: MUTED,
                    },
                    MARGIN_X + 14.0,
                    CONTENT_W - 14.0,
                );
            }
            self.advance(3.0);
        }

        let blocks = markdown::parse_blocks(&c.guide);
        if !blocks.is_empty() {
            self.advance(2.0);
            for block in blocks {
                match block {
                    Block::Heading { level, text } => {
                        let size = if level <= 2 { 10.0 } else { 9.2 };
                        self.ensure_space(32.0);
                        self.advance(4.0);
                        self.draw_inlines(
                            &text,
                            TextStyle {
                                font: Font::Bold,
                                size,
                                line_h: size + 3.5,
                                color: INK,
                            },
                            MARGIN_X,
                            CONTENT_W,
                        );
                        self.advance(2.0);
                    }
                    Block::Paragraph(text) => {
                        self.draw_inlines(
                            &text,
                            TextStyle {
                                font: Font::Regular,
                                size: 9.2,
                                line_h: 13.0,
                                color: INK,
                            },
                            MARGIN_X,
                            CONTENT_W,
                        );
                        self.advance(4.0);
                    }
                    Block::List(items) => {
                        for item in items {
                            self.draw_bullet(&item, 9.0, 12.8);
                        }
                        self.advance(4.0);
                    }
                    Block::Code(code) => {
                        self.draw_code_block(&code);
                        self.advance(5.0);
                    }
                }
            }
        }

        self.advance(12.0);
    }

    fn draw_labeled_line(
        &mut self,
        label: &str,
        value: &str,
        value_font: Font,
        size: f64,
        line_h: f64,
    ) {
        let label_w = text_width(label, Font::Bold, 8.5);
        let lines = wrap_text(value, value_font, size, (CONTENT_W - label_w).max(60.0));
        for (i, line) in lines.iter().enumerate() {
            self.ensure_space(line_h);
            let baseline = self.y + size;
            if i == 0 {
                self.draw_text(label, Font::Bold, 8.5, MUTED, MARGIN_X, baseline);
            }
            self.draw_text(line, value_font, size, INK, MARGIN_X + label_w, baseline);
            self.advance(line_h);
        }
    }

    fn draw_bullet(&mut self, text: &str, size: f64, line_h: f64) {
        self.ensure_space(line_h);
        self.draw_text("•", Font::Bold, size, ACCENT, MARGIN_X + 4.0, self.y + size);
        self.draw_inlines(
            text,
            TextStyle {
                font: Font::Regular,
                size,
                line_h,
                color: INK,
            },
            MARGIN_X + 14.0,
            CONTENT_W - 14.0,
        );
        self.advance(1.5);
    }

    fn draw_code_block(&mut self, code: &str) {
        let size = 7.8;
        let line_h = 10.5;
        let pad = 7.0;
        let inner_w = CONTENT_W - 2.0 * pad;
        let mut lines = Vec::new();
        for raw in code.lines() {
            if raw.is_empty() {
                lines.push(String::new());
            } else {
                lines.extend(wrap_code_line(raw, size, inner_w));
            }
        }
        if lines.is_empty() {
            return;
        }

        // Split very long code blocks across pages cleanly.
        let mut start = 0;
        while start < lines.len() {
            let avail = MAX_Y - self.y - 2.0 * pad;
            let fit = (avail / line_h).floor() as usize;
            if fit < 2 && self.y > MARGIN_TOP + 24.0 {
                self.new_page();
                continue;
            }
            let take = fit.max(1).min(lines.len() - start);
            let chunk = &lines[start..start + take];
            let box_h = chunk.len() as f64 * line_h + 2.0 * pad;
            self.draw_rounded_rect(
                Rect {
                    x: MARGIN_X,
                    y: self.y,
                    w: CONTENT_W,
                    h: box_h,
                },
                4.0,
                Some(CODE_BG),
                Some((BORDER, 0.5)),
            );
            for (i, line) in chunk.iter().enumerate() {
                self.draw_text(
                    line,
                    Font::Mono,
                    size,
                    INK,
                    MARGIN_X + pad,
                    self.y + pad + size + i as f64 * line_h,
                );
            }
            self.y += box_h;
            start += take;
            if start < lines.len() {
                self.new_page();
            }
        }
    }

    // ---------- Final PDF 1.4 assembly ----------

    fn finish(mut self, project: &str, map: &ProjectMap) -> Vec<u8> {
        let total = self.pages.len();
        let header_left = clip_to_width(
            &format!("{} — Project Map", self.project),
            Font::Bold,
            8.0,
            CONTENT_W - 80.0,
        );
        let header_right = format!("Commit {}", self.short_commit);
        let footer_left = clip_to_width(&self.mapped_meta, Font::Regular, 7.8, CONTENT_W - 90.0);

        for idx in 0..total {
            self.page_idx = idx;
            // Running header on pages 2..=total.
            if idx > 0 {
                self.draw_text(&header_left, Font::Bold, 8.0, MUTED, MARGIN_X, 32.0);
                self.draw_text_right(
                    &header_right,
                    Font::Mono,
                    7.8,
                    MUTED,
                    MARGIN_X + CONTENT_W,
                    32.0,
                );
                self.draw_line(MARGIN_X, 38.0, MARGIN_X + CONTENT_W, 38.0, 0.5, BORDER);
            }
            // Running footer on every page.
            let foot_line_y = PAGE_H - 36.0;
            let foot_text_y = PAGE_H - 24.0;
            self.draw_line(
                MARGIN_X,
                foot_line_y,
                MARGIN_X + CONTENT_W,
                foot_line_y,
                0.5,
                BORDER,
            );
            self.draw_text(
                &footer_left,
                Font::Regular,
                7.8,
                MUTED,
                MARGIN_X,
                foot_text_y,
            );
            self.draw_text_right(
                &format!("Page {} of {total}", idx + 1),
                Font::Regular,
                7.8,
                MUTED,
                MARGIN_X + CONTENT_W,
                foot_text_y,
            );
        }

        // Fixed object IDs:
        // 1: Catalog
        // 2: Pages
        // 3..=6: Fonts (F1..F4)
        // 7: Info
        // 8..: Content + Page pairs (2 per page), then Outlines.
        let mut objects: Vec<Vec<u8>> = vec![Vec::new(); 7];

        objects[2] =
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec();
        objects[3] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".to_vec();
        objects[4] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Oblique /Encoding /WinAnsiEncoding >>".to_vec();
        objects[5] =
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>"
                .to_vec();

        let title_str = pdf_unicode_string(&format!("{project} — Project Map"));
        let subject_str = pdf_unicode_string(&format!(
            "Project map at commit {} ({} components)",
            short_commit(&map.commit),
            map.components.len()
        ));
        objects[6] = format!(
            "<< /Title {title_str} /Subject {subject_str} /Creator (AI Worker Control) /Producer (AI Worker Control) >>"
        )
        .into_bytes();

        let mut page_obj_ids = Vec::with_capacity(self.pages.len());
        for stream in &self.pages {
            let content_id = objects.len() + 1;
            let bytes = stream.as_bytes();
            let mut content_obj = format!("<< /Length {} >>\nstream\n", bytes.len()).into_bytes();
            content_obj.extend_from_slice(bytes);
            content_obj.extend_from_slice(b"\nendstream");
            objects.push(content_obj);

            let page_id = objects.len() + 1;
            let page_obj = format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W:.0} {PAGE_H:.0}] \
                 /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R >> >> \
                 /Contents {content_id} 0 R >>"
            );
            objects.push(page_obj.into_bytes());
            page_obj_ids.push(page_id);
        }

        // Build /Pages object (#2).
        let kids: Vec<String> = page_obj_ids.iter().map(|id| format!("{id} 0 R")).collect();
        objects[1] = format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_obj_ids.len()
        )
        .into_bytes();

        // Build /Outlines tree if there are bookmarks.
        let outlines_id = if self.bookmarks.is_empty() {
            None
        } else {
            Some(build_outlines(&self.bookmarks, &page_obj_ids, &mut objects))
        };

        // Build /Catalog object (#1).
        let catalog = match outlines_id {
            Some(oid) => format!(
                "<< /Type /Catalog /Pages 2 0 R /Outlines {oid} 0 R /PageMode /UseOutlines >>"
            ),
            None => "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        };
        objects[0] = catalog.into_bytes();

        serialize_pdf(&objects, 1, 7)
    }
}

fn build_outlines(
    bookmarks: &[Bookmark],
    page_obj_ids: &[usize],
    objects: &mut Vec<Vec<u8>>,
) -> usize {
    let root_id = objects.len() + 1;
    objects.push(Vec::new()); // placeholder for root

    // Pre-allocate IDs for top-level items and their children.
    let mut top_ids = Vec::with_capacity(bookmarks.len());
    let mut child_id_groups: Vec<Vec<usize>> = Vec::with_capacity(bookmarks.len());
    for bm in bookmarks {
        let tid = objects.len() + 1;
        objects.push(Vec::new());
        top_ids.push(tid);
        let mut cids = Vec::with_capacity(bm.children.len());
        for _ in &bm.children {
            cids.push(objects.len() + 1);
            objects.push(Vec::new());
        }
        child_id_groups.push(cids);
    }

    let mut visible_total = bookmarks.len();
    for (i, bm) in bookmarks.iter().enumerate() {
        let tid = top_ids[i];
        let cids = &child_id_groups[i];
        visible_total += cids.len();

        let page_id = page_obj_ids
            .get(bm.page_idx)
            .copied()
            .unwrap_or_else(|| page_obj_ids.first().copied().unwrap_or(1));
        let mut dict = format!(
            "<< /Title {} /Parent {root_id} 0 R /Dest [{page_id} 0 R /XYZ 0 {:.2} null]",
            pdf_unicode_string(&bm.title),
            bm.pdf_y
        );
        if i > 0 {
            let _ = write!(dict, " /Prev {} 0 R", top_ids[i - 1]);
        }
        if i + 1 < top_ids.len() {
            let _ = write!(dict, " /Next {} 0 R", top_ids[i + 1]);
        }
        if let (Some(&first), Some(&last)) = (cids.first(), cids.last()) {
            let _ = write!(
                dict,
                " /First {first} 0 R /Last {last} 0 R /Count {}",
                cids.len()
            );
        }
        dict.push_str(" >>");
        objects[tid - 1] = dict.into_bytes();

        for (ci, child) in bm.children.iter().enumerate() {
            let cid = cids[ci];
            let cpage_id = page_obj_ids.get(child.page_idx).copied().unwrap_or(page_id);
            let mut cdict = format!(
                "<< /Title {} /Parent {tid} 0 R /Dest [{cpage_id} 0 R /XYZ 0 {:.2} null]",
                pdf_unicode_string(&child.title),
                child.pdf_y
            );
            if ci > 0 {
                let _ = write!(cdict, " /Prev {} 0 R", cids[ci - 1]);
            }
            if ci + 1 < cids.len() {
                let _ = write!(cdict, " /Next {} 0 R", cids[ci + 1]);
            }
            cdict.push_str(" >>");
            objects[cid - 1] = cdict.into_bytes();
        }
    }

    if let (Some(&first), Some(&last)) = (top_ids.first(), top_ids.last()) {
        objects[root_id - 1] = format!(
            "<< /Type /Outlines /First {first} 0 R /Last {last} 0 R /Count {visible_total} >>"
        )
        .into_bytes();
    } else {
        objects[root_id - 1] = b"<< /Type /Outlines /Count 0 >>".to_vec();
    }
    root_id
}

fn serialize_pdf(objects: &[Vec<u8>], root_id: usize, info_id: usize) -> Vec<u8> {
    use std::io::Write as _;
    let mut out = Vec::with_capacity(16_384);
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets = Vec::with_capacity(objects.len());
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        let _ = writeln!(out, "{} 0 obj", idx + 1);
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }

    let xref_offset = out.len();
    let _ = writeln!(out, "xref\n0 {}", objects.len() + 1);
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets {
        let _ = writeln!(out, "{off:010} 00000 n ");
    }
    let _ = write!(
        out,
        "trailer\n<< /Size {} /Root {root_id} 0 R /Info {info_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        objects.len() + 1
    );
    out
}

#[derive(Debug, Clone, Copy)]
struct TableCol<'a> {
    title: &'a str,
    width: f64,
    right: bool,
}

impl<'a> TableCol<'a> {
    const fn left(title: &'a str, width: f64) -> Self {
        Self {
            title,
            width,
            right: false,
        }
    }

    const fn right(title: &'a str, width: f64) -> Self {
        Self {
            title,
            width,
            right: true,
        }
    }
}

fn component_name<'a>(map: &'a ProjectMap, id: &'a str) -> &'a str {
    map.components
        .iter()
        .find(|c| c.id == id)
        .map_or(id, |c| c.name.as_str())
}

// ---------- Encoding, metrics and wrapping ----------

/// Encodes `text` into WinAnsi bytes, transliterating common Unicode symbols.
fn encode_winansi(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\t' => out.extend_from_slice(b"    "),
            '\r' | '\n' => out.push(b' '),
            ' '..='~' => out.push(ch as u8),
            '\u{00A0}' => out.push(b' '),
            '\u{00A1}'..='\u{00FF}' => out.push(ch as u8),
            '€' => out.push(0x80),
            '…' => out.push(0x85),
            '‘' => out.push(0x91),
            '’' => out.push(0x92),
            '“' => out.push(0x93),
            '”' => out.push(0x94),
            '•' => out.push(0x95),
            '–' => out.push(0x96),
            '—' => out.push(0x97),
            '™' => out.push(0x99),
            '→' => out.extend_from_slice(b"->"),
            '←' => out.extend_from_slice(b"<-"),
            '↔' => out.extend_from_slice(b"<->"),
            '≤' => out.extend_from_slice(b"<="),
            '≥' => out.extend_from_slice(b">="),
            '≠' => out.extend_from_slice(b"!="),
            _ if ch.is_control() => {}
            _ => out.push(b'?'),
        }
    }
    out
}

/// Formats `text` as a PDF UTF-16BE hex string `<FEFF...>` for `/Info` and
/// `/Outlines`, where PDF readers decode Unicode titles rather than WinAnsi.
fn pdf_unicode_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 4 + 6);
    out.push_str("<FEFF");
    for unit in text.encode_utf16() {
        let _ = write!(out, "{unit:04X}");
    }
    out.push('>');
    out
}

/// Formats `text` as a PDF literal string `(...)` with WinAnsi bytes escaped.
fn pdf_string(text: &str) -> String {
    let bytes = encode_winansi(text);
    let mut out = String::with_capacity(bytes.len() + 4);
    out.push('(');
    for b in bytes {
        match b {
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7E => out.push(b as char),
            _ => {
                let _ = write!(out, "\\{b:03o}");
            }
        }
    }
    out.push(')');
    out
}

fn byte_width(b: u8, font: Font) -> u16 {
    if font == Font::Mono {
        return 600;
    }
    if (0x20..=0x7E).contains(&b) {
        let idx = (b - 0x20) as usize;
        return match font {
            Font::Bold => HELVETICA_BOLD_WIDTHS[idx],
            _ => HELVETICA_WIDTHS[idx],
        };
    }
    match b {
        0x85 | 0x97 => 1000, // …, —
        0x91 | 0x92 => 222,  // ‘, ’
        0x93 | 0x94 => 333,  // “, ”
        0x95 => 350,         // •
        0x96 => 556,         // –
        0xB7 => 278,         // ·
        _ => 556,
    }
}

fn text_width(text: &str, font: Font, size: f64) -> f64 {
    let sum: u32 = encode_winansi(text)
        .into_iter()
        .map(|b| u32::from(byte_width(b, font)))
        .sum();
    (sum as f64) * size / 1000.0
}

fn clip_to_width(text: &str, font: Font, size: f64, max_w: f64) -> String {
    if text_width(text, font, size) <= max_w {
        return text.to_string();
    }
    let ell = "…";
    let ell_w = text_width(ell, font, size);
    let mut out = String::new();
    for ch in text.chars() {
        let mut trial = out.clone();
        trial.push(ch);
        if text_width(&trial, font, size) + ell_w > max_w {
            break;
        }
        out.push(ch);
    }
    format!("{}{ell}", out.trim_end())
}

fn wrap_text(text: &str, font: Font, size: f64, max_w: f64) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let space_w = text_width(" ", font, size);
    let mut cur_w = 0.0;

    for word in text.split_whitespace() {
        for chunk in split_overlong(word, font, size, max_w) {
            let w = text_width(&chunk, font, size);
            if current.is_empty() {
                current = chunk;
                cur_w = w;
            } else if cur_w + space_w + w <= max_w {
                current.push(' ');
                current.push_str(&chunk);
                cur_w += space_w + w;
            } else {
                lines.push(current);
                current = chunk;
                cur_w = w;
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn wrap_code_line(line: &str, size: f64, max_w: f64) -> Vec<String> {
    let char_w = 0.6 * size;
    let max_chars = (max_w / char_w).floor().max(8.0) as usize;
    let expanded = line.replace('\t', "    ");
    if expanded.chars().count() <= max_chars {
        return vec![expanded];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut n = 0;
    for ch in expanded.chars() {
        if n >= max_chars {
            out.push(std::mem::take(&mut cur));
            n = 0;
        }
        cur.push(ch);
        n += 1;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn split_preserving_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_ws: Option<bool> = None;
    for ch in text.chars() {
        let ws = ch.is_whitespace();
        if cur_ws == Some(ws) {
            if !ws {
                cur.push(ch);
            }
        } else {
            if !cur.is_empty() {
                out.push(cur);
            }
            cur = if ws { " ".to_string() } else { ch.to_string() };
            cur_ws = Some(ws);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn split_overlong(token: &str, font: Font, size: f64, max_w: f64) -> Vec<String> {
    if text_width(token, font, size) <= max_w || token.chars().all(char::is_whitespace) {
        return vec![token.to_string()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in token.chars() {
        let mut trial = cur.clone();
        trial.push(ch);
        if !cur.is_empty() && text_width(&trial, font, size) > max_w {
            out.push(cur);
            cur = ch.to_string();
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn trim_trailing_space(words: &mut Vec<StyledWord>) {
    while words
        .last()
        .is_some_and(|w| w.text.chars().all(char::is_whitespace))
    {
        words.pop();
    }
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;
    use crate::map_export::tests::sample_map;

    #[test]
    fn renders_valid_pdf_1_4_structure_and_content() {
        let (map, pulls) = sample_map();
        let bytes = render("demo", &map, &pulls);
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("xref\n0 "));
        assert!(text.contains("trailer\n"));
        assert!(text.contains("startxref\n"));
        assert!(text.ends_with("%%EOF\n"));
        assert!(text.contains("/Type /Catalog"));
        assert!(text.contains("/Type /Outlines"));
        assert!(text.contains("(HTTP API)"));
        assert!(text.contains("(Core Engine)"));
        assert!(text.contains("(Page 1 of "));
    }

    #[test]
    fn escapes_pdf_special_chars_and_unicode_safely() {
        let (mut map, pulls) = sample_map();
        map.overview = "Parens (a) \\ slash — em-dash → arrow 😀 emoji".to_string();
        let bytes = render("demo (v1)", &map, &pulls);
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("\\(a\\)"));
        assert!(text.contains("\\\\"));
        assert!(text.contains("\\227")); // WinAnsi em-dash
        assert!(text.contains("->")); // arrow transliteration
    }

    #[test]
    fn empty_component_map_still_produces_valid_pdf() {
        let map = ProjectMap {
            commit: "deadbeef".to_string(),
            mapped_at: 1_700_000_000,
            mapped_by: "test".to_string(),
            overview: String::new(),
            components: vec![],
            unmapped: 0,
        };
        let bytes = render("empty", &map, &[]);
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        assert!(bytes.ends_with(b"%%EOF\n"));
    }
}
