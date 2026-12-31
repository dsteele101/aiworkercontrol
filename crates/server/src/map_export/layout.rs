//! Deterministic layered layout for a project's component dependency graph.
//!
//! Mirrors the client-side layout in `assets/map.js`: components that nothing
//! depends on sit near the top and arrows point down to what they use, with
//! cycles broken cleanly, rows ordered by neighbor barycenters, wide rows
//! wrapped, and long edges routed through the gaps between boxes.

use std::collections::{HashMap, HashSet};

use worker_pool::{MappedPull, ProjectMap};

use super::open_pulls_on;

/// Box and spacing dimensions shared by SVG and PDF graph renderers.
pub(super) const BOX_W: f64 = 188.0;
pub(super) const BOX_H: f64 = 52.0;
const DX: f64 = 22.0;
const DY: f64 = 56.0;
const PAD: f64 = 28.0;
const TOP_CLEARANCE: f64 = 26.0;

/// A laid-out dependency graph ready to draw as SVG or PDF vector graphics.
#[derive(Debug, Clone)]
pub(super) struct GraphLayout {
    pub(super) width: f64,
    pub(super) height: f64,
    pub(super) nodes: Vec<GraphNode>,
    pub(super) edges: Vec<GraphEdge>,
}

/// One positioned component box in the graph.
#[derive(Debug, Clone)]
pub(super) struct GraphNode {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) summary: String,
    pub(super) files: u32,
    pub(super) open_pulls: usize,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) w: f64,
    pub(super) h: f64,
}

/// One vector path segment of a routed edge.
#[derive(Debug, Clone, Copy)]
pub(super) enum PathSegment {
    Move(f64, f64),
    Curve(f64, f64, f64, f64, f64, f64),
    Line(f64, f64),
}

/// One routed dependency arrow between two components.
#[derive(Debug, Clone)]
pub(super) struct GraphEdge {
    pub(super) from_name: String,
    pub(super) to_name: String,
    pub(super) why: String,
    pub(super) segments: Vec<PathSegment>,
    /// The point where the tip of the arrowhead meets the target box.
    pub(super) arrow_tip: (f64, f64),
    /// Unit direction vector of the arrowhead (`(0.0, 1.0)` down or `(0.0, -1.0)` up).
    pub(super) arrow_dir: (f64, f64),
}

/// Computes box positions and routed edges for `map`, wrapping rows to fit
/// `target_width` where possible.
pub(super) fn compute(map: &ProjectMap, pulls: &[MappedPull], target_width: f64) -> GraphLayout {
    if map.components.is_empty() {
        return GraphLayout {
            width: 0.0,
            height: 0.0,
            nodes: Vec::new(),
            edges: Vec::new(),
        };
    }

    let comps = &map.components;
    let by_id: HashMap<&str, usize> = comps
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id.as_str(), i))
        .collect();

    let laid = build_rows(map, &by_id, target_width);
    let widest = laid.iter().map(Vec::len).max().unwrap_or(1);
    let natural_w = widest as f64 * (BOX_W + DX) - DX + 2.0 * PAD;
    let width = target_width.max(natural_w);
    let height = laid.len() as f64 * (BOX_H + DY) - DY + 2.0 * PAD + TOP_CLEARANCE;

    let mut pos: HashMap<usize, (f64, f64)> = HashMap::with_capacity(comps.len());
    let mut row_of: HashMap<usize, usize> = HashMap::with_capacity(comps.len());
    let mut nodes = Vec::with_capacity(comps.len());

    for (r, row) in laid.iter().enumerate() {
        let row_w = row.len() as f64 * (BOX_W + DX) - DX;
        let left = (width - row_w) / 2.0;
        let y = PAD + TOP_CLEARANCE + r as f64 * (BOX_H + DY);
        for (i, &idx) in row.iter().enumerate() {
            let x = left + i as f64 * (BOX_W + DX);
            pos.insert(idx, (x, y));
            row_of.insert(idx, r);
            let c = &comps[idx];
            nodes.push(GraphNode {
                id: c.id.clone(),
                name: c.name.clone(),
                summary: c.summary.clone(),
                files: c.files,
                open_pulls: open_pulls_on(pulls, &c.id),
                x,
                y,
                w: BOX_W,
                h: BOX_H,
            });
        }
    }

    let edges = route_edges(map, &by_id, &laid, &pos, &row_of);
    GraphLayout {
        width,
        height,
        nodes,
        edges,
    }
}

/// Ranks components into layers, reduces edge crossings, and wraps wide rows.
fn build_rows(
    map: &ProjectMap,
    by_id: &HashMap<&str, usize>,
    target_width: f64,
) -> Vec<Vec<usize>> {
    let n = map.components.len();
    let mut fed = vec![false; n];
    for c in &map.components {
        for d in &c.depends_on {
            if let Some(&to) = by_id.get(d.on.as_str()) {
                fed[to] = true;
            }
        }
    }

    // Cycle-breaking DFS starting from components nothing depends on.
    let mut state = vec![0u8; n]; // 0 = unvisited, 1 = visiting, 2 = done
    let mut down: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut order = Vec::with_capacity(n);

    let mut roots: Vec<usize> = (0..n).collect();
    roots.sort_by_key(|&i| fed[i]);

    for start in roots {
        if state[start] == 0 {
            dfs_order(start, map, by_id, &mut state, &mut down, &mut order);
        }
    }
    order.reverse();

    let mut rank = vec![0usize; n];
    for &u in &order {
        for &v in &down[u] {
            if rank[v] <= rank[u] {
                rank[v] = rank[u] + 1;
            }
        }
    }

    let is_linked = |i: usize| -> bool {
        fed[i]
            || map.components[i]
                .depends_on
                .iter()
                .any(|d| by_id.contains_key(d.on.as_str()))
    };

    let mut layers: Vec<Vec<usize>> = Vec::new();
    for (i, &r) in rank.iter().enumerate() {
        if !is_linked(i) {
            continue;
        }
        if layers.len() <= r {
            layers.resize_with(r + 1, Vec::new);
        }
        layers[r].push(i);
    }
    layers.retain(|l| !l.is_empty());

    // Barycenter crossing minimization across 6 alternating passes.
    let mut near: Vec<HashSet<usize>> = vec![HashSet::new(); n];
    for (i, c) in map.components.iter().enumerate() {
        for d in &c.depends_on {
            if let Some(&to) = by_id.get(d.on.as_str()) {
                near[i].insert(to);
                near[to].insert(i);
            }
        }
    }

    let mut place = vec![0.5f64; n];
    let settle = |layers: &[Vec<usize>], place: &mut [f64]| {
        for layer in layers {
            let len = layer.len() as f64;
            for (pos_idx, &id) in layer.iter().enumerate() {
                place[id] = (pos_idx as f64 + 0.5) / len;
            }
        }
    };
    settle(&layers, &mut place);

    for pass in 0..6 {
        let layer_indices: Vec<usize> = if pass % 2 == 1 {
            (0..layers.len()).rev().collect()
        } else {
            (0..layers.len()).collect()
        };
        for li in layer_indices {
            let in_layer: HashSet<usize> = layers[li].iter().copied().collect();
            let means: HashMap<usize, f64> = layers[li]
                .iter()
                .map(|&id| {
                    let mut sum = 0.0;
                    let mut count = 0usize;
                    for &nb in &near[id] {
                        if !in_layer.contains(&nb) {
                            sum += place[nb];
                            count += 1;
                        }
                    }
                    let mean = if count > 0 {
                        sum / count as f64
                    } else {
                        place[id]
                    };
                    (id, mean)
                })
                .collect();
            layers[li].sort_by(|a, b| {
                let ma = means.get(a).copied().unwrap_or(0.5);
                let mb = means.get(b).copied().unwrap_or(0.5);
                ma.total_cmp(&mb)
            });
            settle(&layers, &mut place);
        }
    }

    let loose: Vec<usize> = (0..n).filter(|&i| !is_linked(i)).collect();
    if !loose.is_empty() {
        layers.push(loose);
    }

    // Wrap wide rows to fit target_width.
    let most = ((target_width - 2.0 * PAD + DX) / (BOX_W + DX))
        .floor()
        .max(2.0) as usize;
    let mut rows = Vec::new();
    for layer in layers {
        let count = layer.len().div_ceil(most).max(1);
        let per = layer.len().div_ceil(count).max(1);
        for chunk in layer.chunks(per) {
            rows.push(chunk.to_vec());
        }
    }
    rows
}

fn dfs_order(
    u: usize,
    map: &ProjectMap,
    by_id: &HashMap<&str, usize>,
    state: &mut [u8],
    down: &mut [Vec<usize>],
    order: &mut Vec<usize>,
) {
    state[u] = 1;
    for d in &map.components[u].depends_on {
        if let Some(&v) = by_id.get(d.on.as_str()) {
            if state[v] == 1 {
                continue;
            }
            down[u].push(v);
            if state[v] == 0 {
                dfs_order(v, map, by_id, state, down, order);
            }
        }
    }
    state[u] = 2;
    order.push(u);
}

#[derive(Debug, Clone)]
struct Gap {
    x: f64,
    used: usize,
    room: f64,
}

fn route_edges(
    map: &ProjectMap,
    by_id: &HashMap<&str, usize>,
    laid: &[Vec<usize>],
    pos: &HashMap<usize, (f64, f64)>,
    row_of: &HashMap<usize, usize>,
) -> Vec<GraphEdge> {
    let mut gaps: Vec<Vec<Gap>> = laid
        .iter()
        .map(|row| {
            let xs: Vec<f64> = row
                .iter()
                .filter_map(|id| pos.get(id).map(|(x, _)| *x))
                .collect();
            let first = xs.first().copied().unwrap_or(PAD);
            let last = xs.last().copied().unwrap_or(PAD);
            let mut row_gaps = Vec::with_capacity(xs.len() + 1);
            row_gaps.push(Gap {
                x: first - 16.0,
                used: 0,
                room: 12.0,
            });
            for x in xs.iter().skip(1) {
                row_gaps.push(Gap {
                    x: x - DX / 2.0,
                    used: 0,
                    room: 7.0,
                });
            }
            row_gaps.push(Gap {
                x: last + BOX_W + 16.0,
                used: 0,
                room: 12.0,
            });
            row_gaps
        })
        .collect();

    let mut pick_lane = |r: usize, target_x: f64| -> f64 {
        let Some(row_gaps) = gaps.get_mut(r) else {
            return target_x;
        };
        let mut best_idx = 0usize;
        let mut best_cost = f64::INFINITY;
        for (i, g) in row_gaps.iter().enumerate() {
            let cost = (g.x - target_x).abs() + g.used as f64 * 14.0;
            if cost < best_cost {
                best_cost = cost;
                best_idx = i;
            }
        }
        let g = &mut row_gaps[best_idx];
        let step_mag = g.used.div_ceil(2) as f64 * 4.0;
        let sign = if g.used % 2 == 1 { 1.0 } else { -1.0 };
        let offset = (step_mag * sign).clamp(-g.room, g.room);
        g.used += 1;
        g.x + offset
    };

    let mut edges = Vec::new();
    for (from_idx, c) in map.components.iter().enumerate() {
        for d in &c.depends_on {
            let Some(&to_idx) = by_id.get(d.on.as_str()) else {
                continue;
            };
            let (Some(&(ax, ay)), Some(&(bx, by)), Some(&ra), Some(&rb)) = (
                pos.get(&from_idx),
                pos.get(&to_idx),
                row_of.get(&from_idx),
                row_of.get(&to_idx),
            ) else {
                continue;
            };

            let x1 = ax + BOX_W / 2.0;
            let x2 = bx + BOX_W / 2.0;
            let mut segments = Vec::new();

            let (arrow_tip, arrow_dir) = if ra == rb {
                // Arch cleanly over any boxes between them on the same row.
                segments.push(PathSegment::Move(x1, ay));
                segments.push(PathSegment::Curve(
                    x1,
                    ay - 32.0,
                    x2,
                    ay - 32.0,
                    x2,
                    ay - 5.0,
                ));
                ((x2, ay - 1.0), (0.0, 1.0))
            } else {
                let down = rb > ra;
                let end_y = if down { by - 5.0 } else { by + BOX_H + 5.0 };
                let mut cx = x1;
                let mut cy = if down { ay + BOX_H } else { ay };
                segments.push(PathSegment::Move(cx, cy));

                let bend =
                    |cx: &mut f64, cy: &mut f64, nx: f64, ny: f64, segs: &mut Vec<PathSegment>| {
                        let mid = (*cy + ny) / 2.0;
                        segs.push(PathSegment::Curve(*cx, mid, nx, mid, nx, ny));
                        *cx = nx;
                        *cy = ny;
                    };

                let step: isize = if down { 1 } else { -1 };
                let mut r_signed = ra as isize + step;
                let rb_signed = rb as isize;
                while r_signed != rb_signed {
                    let r = r_signed as usize;
                    if let Some(&first_in_row) = laid.get(r).and_then(|row| row.first())
                        && let Some(&(_, top)) = pos.get(&first_in_row)
                    {
                        let frac =
                            (r_signed - ra as isize) as f64 / (rb_signed - ra as isize) as f64;
                        let nx = pick_lane(r, x1 + (x2 - x1) * frac);
                        bend(
                            &mut cx,
                            &mut cy,
                            nx,
                            if down { top } else { top + BOX_H },
                            &mut segments,
                        );
                        cy = if down { top + BOX_H } else { top };
                        segments.push(PathSegment::Line(cx, cy));
                    }
                    r_signed += step;
                }
                bend(&mut cx, &mut cy, x2, end_y, &mut segments);
                let tip_y = if down { by - 1.0 } else { by + BOX_H + 1.0 };
                let dir_y = if down { 1.0 } else { -1.0 };
                ((x2, tip_y), (0.0, dir_y))
            };

            edges.push(GraphEdge {
                from_name: c.name.clone(),
                to_name: map.components[to_idx].name.clone(),
                why: d.why.clone(),
                segments,
                arrow_tip,
                arrow_dir,
            });
        }
    }
    edges
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use super::*;
    use worker_pool::{Component, Dependency};

    fn comp(id: &str, deps: &[&str]) -> Component {
        Component {
            id: id.to_string(),
            name: id.to_string(),
            paths: vec![id.to_string()],
            files: 1,
            summary: String::new(),
            guide: String::new(),
            depends_on: deps
                .iter()
                .map(|on| Dependency {
                    on: (*on).to_string(),
                    why: String::new(),
                })
                .collect(),
        }
    }

    fn map_of(components: Vec<Component>) -> ProjectMap {
        ProjectMap {
            commit: "abc".to_string(),
            mapped_at: 0,
            mapped_by: "test".to_string(),
            overview: String::new(),
            components,
            unmapped: 0,
        }
    }

    #[test]
    fn empty_map_produces_empty_layout() {
        let g = compute(&map_of(vec![]), &[], 800.0);
        assert!(g.nodes.is_empty());
        assert!(g.edges.is_empty());
    }

    #[test]
    fn dependent_sits_above_dependency() {
        let map = map_of(vec![
            comp("top", &["mid"]),
            comp("mid", &["base"]),
            comp("base", &[]),
        ]);
        let g = compute(&map, &[], 800.0);
        let y = |id: &str| g.nodes.iter().find(|n| n.id == id).unwrap().y;
        assert!(y("top") < y("mid"));
        assert!(y("mid") < y("base"));
        assert_eq!(g.edges.len(), 2);
    }

    #[test]
    fn cyclic_dependencies_terminate_and_produce_all_nodes_and_edges() {
        let map = map_of(vec![
            comp("a", &["b"]),
            comp("b", &["c"]),
            comp("c", &["a"]),
            comp("loose", &[]),
        ]);
        let g = compute(&map, &[], 800.0);
        assert_eq!(g.nodes.len(), 4);
        assert_eq!(g.edges.len(), 3);
        assert!(g.width > 0.0 && g.height > 0.0);
    }
}
