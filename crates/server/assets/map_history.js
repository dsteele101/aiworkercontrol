// How a project's map changed over time: draws one version of the map with
// what was added, removed and edited since another, in one of three D3 views,
// and plays the versions one after the other. The Map page and the HTML
// export both use it, with the data of /map/history.json. Everything an agent
// wrote is put on the page as text, never as markup.
(() => {
  "use strict";

  const KINDS = {
    added: { sign: "+", label: "added" },
    removed: { sign: "−", label: "removed" },
    edited: { sign: "~", label: "edited" },
    same: { sign: "", label: "unchanged" },
  };
  // How long a step takes to move, and rests before the next, in ms.
  const MOVE = 900;
  const REST = 1300;

  // ---------- what changed ----------
  // What turns the list `a` into `b`, as runs of { op: " ", "-" or "+", items }.
  function compare(a, b) {
    const w = b.length + 1;
    const len = new Uint32Array((a.length + 1) * w);
    for (let i = a.length - 1; i >= 0; i--) {
      for (let j = b.length - 1; j >= 0; j--) {
        len[i * w + j] = a[i] === b[j] ? len[(i + 1) * w + j + 1] + 1
          : Math.max(len[(i + 1) * w + j], len[i * w + j + 1]);
      }
    }
    const runs = [];
    const add = (op, item) => {
      if (runs.at(-1)?.op === op) runs.at(-1).items.push(item);
      else runs.push({ op, items: [item] });
    };
    let [i, j] = [0, 0];
    while (i < a.length || j < b.length) {
      if (i < a.length && j < b.length && a[i] === b[j]) { add(" ", a[i]); i++; j++; }
      else if (j === b.length || (i < a.length && len[(i + 1) * w + j] >= len[i * w + j + 1])) add("-", a[i++]);
      else add("+", b[j++]);
    }
    return runs;
  }

  // The entries of two lists, by `key`, each with how it changed.
  function entries(was, now, key, same) {
    const before = new Map(was.map((x) => [key(x), x]));
    const after = new Map(now.map((x) => [key(x), x]));
    return [...new Set([...before.keys(), ...after.keys()])].map((id) => {
      const [a, b] = [before.get(id), after.get(id)];
      return { id, was: a, now: b, kind: !a ? "added" : !b ? "removed" : same(a, b) ? "same" : "edited" };
    });
  }

  const pathsOf = (was, now) => entries(was, now, (p) => p, () => true);
  const linksOf = (was, now) => entries(was, now, (d) => d.on, (a, b) => a.why === b.why);
  const changed = (list) => list.some((x) => x.kind !== "same");
  const signed = (n) => (n > 0 ? "+" : "−") + Math.abs(n);
  const count = (n, one) => n + " " + one + (Math.abs(n) === 1 ? "" : "s");

  // What was edited of a component, each in a word or two.
  function edits(was, now) {
    const tally = (list, one) => ["added", "removed", "edited"].flatMap((kind) => {
      const n = list.filter((x) => x.kind === kind).length;
      return n ? [KINDS[kind].sign + count(n, one)] : [];
    });
    const files = now.files - was.files;
    return [
      ...(was.name !== now.name ? ["renamed"] : []),
      ...(files ? [signed(files) + (Math.abs(files) === 1 ? " file" : " files")] : []),
      ...tally(pathsOf(was.paths, now.paths), "path"),
      ...tally(linksOf(was.depends_on, now.depends_on), "link"),
      ...(was.summary !== now.summary ? ["summary"] : []),
      ...(was.guide !== now.guide ? ["guide"] : []),
    ];
  }

  // The components and links of the versions `was` and `now`, each with how
  // it changed. Without a `was`, nothing did.
  function diff(was, now) {
    const nodes = entries((was || now).components, now.components, (c) => c.id, (a, b) => !edits(a, b).length)
      .map((n) => ({ ...n, shown: n.now || n.was, edits: n.kind === "edited" ? edits(n.was, n.now) : [] }));
    const links = nodes.flatMap((n) => linksOf(n.was?.depends_on || [], n.now?.depends_on || [])
      .map((d) => ({ from: n.id, to: d.id, kind: d.kind, why: (d.now || d.was).why })));
    return { nodes, links, overview: !!was && was.overview !== now.overview };
  }

  // ---------- folders ----------
  // The folder a component is shown in: the one most of its paths are in, two
  // levels deep at most.
  function home(c) {
    const seen = new Map();
    for (const p of c.paths) {
      const dir = p.split("/").slice(0, -1).slice(0, 2).join("/");
      seen.set(dir, (seen.get(dir) || 0) + 1);
    }
    return [...seen].sort((a, b) => b[1] - a[1] || b[0].length - a[0].length)[0]?.[0] || "";
  }

  // Every component there ever was, in its folder. The same tree serves all
  // versions, so what did not change stays where it is.
  function folders(project, revisions) {
    const latest = new Map(revisions.flatMap((r) => r.components.map((c) => [c.id, c])));
    const root = { path: "", dirs: new Map(), leaves: [] };
    for (const c of latest.values()) {
      let at = root;
      for (const part of home(c).split("/").filter(Boolean)) {
        const path = at.path ? at.path + "/" + part : part;
        if (!at.dirs.has(part)) at.dirs.set(part, { path, dirs: new Map(), leaves: [] });
        at = at.dirs.get(part);
      }
      at.leaves.push({ id: c.id, sort: c.name.toLowerCase() });
    }
    // A folder with one thing in it is left out.
    const settle = (dir, above) => {
      const only = dir.dirs.size + dir.leaves.length === 1;
      const inside = only && dir !== root ? above : dir.path;
      const children = [...[...dir.dirs.values()].map((d) => settle(d, inside)), ...dir.leaves]
        .sort((a, b) => (a.sort < b.sort ? -1 : a.sort > b.sort ? 1 : 0));
      if (only && dir !== root) return children[0];
      const name = dir === root ? project : above ? dir.path.slice(above.length + 1) : dir.path;
      return { id: "folder:" + dir.path, name, path: dir.path, sort: dir.path.toLowerCase(), children };
    };
    return settle(root, "");
  }

  // The part of `tree` that holds the components in `nodes`.
  function filled(tree, nodes) {
    if (!tree.children) return nodes.has(tree.id) ? { id: tree.id, node: nodes.get(tree.id) } : null;
    const children = tree.children.map((t) => filled(t, nodes)).filter(Boolean);
    return children.length ? { ...tree, children } : null;
  }

  // ---------- views ----------
  const clip = (text, chars) => text.length > chars ? text.slice(0, Math.max(0, chars - 1)).trimEnd() + "…" : text;
  const files = (n) => count(n, "file");
  const filesOf = (n) => n.kind === "edited" && n.was.files !== n.now.files
    ? n.was.files + " → " + files(n.now.files) : files(n.shown.files);
  const words = (n) => n.shown.name + ", " + KINDS[n.kind].label + (n.edits.length ? ": " + n.edits.join(", ") : "");
  const nodeClass = (d) => "mh-node " + (d.data.node ? "mh-" + d.data.node.kind : "mh-folder");

  // Makes the marks of components in `sel` answer to the pointer and keys.
  function wire(sel, view) {
    sel.filter((d) => d.data.node)
      .attr("tabindex", 0).attr("role", "button")
      .on("click", (e, d) => view.choose(d.data.id))
      .on("keydown", (e, d) => {
        if (e.key !== "Enter" && e.key !== " ") return;
        e.preventDefault();
        view.choose(d.data.id);
      })
      .on("mouseenter focus", (e, d) => view.light(d.data.id))
      .on("mouseleave blur", () => view.light(null));
    sel.append("title");
  }

  function describe(sel) {
    sel.attr("class", nodeClass).attr("data-id", (d) => d.data.node ? d.data.id : null)
      .attr("aria-label", (d) => d.data.node ? words(d.data.node) : null);
    sel.select("title").text((d) => d.data.node
      ? words(d.data.node) + "\n" + filesOf(d.data.node) + "\n" + d.data.node.shown.summary : d.data.path || d.data.name);
  }

  // The dot of a component or folder, with the sign of its change on it.
  function dot(sel) {
    sel.append("circle").attr("r", 0);
    sel.append("text").attr("class", "mh-sign").attr("dy", "0.32em").attr("text-anchor", "middle");
  }

  function redot(sel, t) {
    const kind = (d) => d.data.node?.kind || "same";
    sel.select("circle").transition(t).attr("r", (d) => !d.data.node ? 3 : kind(d) === "same" ? 4.5 : 8);
    sel.select(".mh-sign").text((d) => KINDS[kind(d)].sign);
  }

  // `tree` with every component as deep as the deepest, below stand-ins that
  // are not drawn, so that no two components share a row.
  function level(tree, depth) {
    if (tree.children) return { ...tree, children: tree.children.map((c) => level(c, depth - 1)) };
    return depth > 0 ? { id: tree.id + ":" + depth, standIn: true, children: [level(tree, depth - 1)] } : tree;
  }

  // Folders on the left, components on the right, after D3's tidy tree.
  function tidyTree(view, frame, t) {
    const PAD = 16;
    const { svg, width } = view;
    const above = (d) => d.parent?.data.standIn ? above(d.parent) : d.parent;
    const root = d3.tree().nodeSize([24, 1]).separation((a, b) => above(a) === above(b) ? 1 : 1.5)(
      d3.hierarchy(level(frame.tree, d3.hierarchy(frame.tree).height)));
    const drawn = root.descendants().filter((d) => !d.data.standIn);
    const [first, last] = d3.extent(drawn, (d) => d.x);
    const label = (d) => clip(d.data.node.shown.name, 40);
    const note = (d) => clip(d.data.node.edits.join(", "), 48);
    // Never narrower than before, so the columns stay put while playing.
    const wide = view.wide = Math.max(view.wide,
      d3.max(root.leaves(), (d) => 6.8 * label(d).length + 6 * note(d).length) + 30);
    const left = PAD + 7.5 * clip(root.data.name, 18).length;
    const column = Math.max(84, Math.min(210, (width - left - wide) / root.height));
    const full = Math.max(width, left + root.height * column + wide);
    view.size(full, last - first + 2 * PAD + 10, t);
    root.each((d) => { d.at = [left + d.depth * column, d.x - first + PAD + 5]; });

    const was = view.places;
    view.places = new Map(drawn.map((d) => [d.data.id, d.at]));
    const line = d3.link(d3.curveBumpX);
    const joins = (a, b) => line({ source: a, target: b });
    const move = (at) => `translate(${at[0]},${at[1]})`;
    // What comes and goes does so from and to its folder.
    const start = (d) => was.get(d.data.id) || was.get(above(d)?.data.id) || (above(d) || d).at;
    const end = (d) => view.places.get(above(d)?.data.id) || d.at;

    svg.selectAll("path.mh-branch").data(drawn.slice(1), (d) => d.data.id).join(
      (enter) => enter.insert("path", ".mh-node").attr("opacity", 0).attr("d", (d) => joins(start(d), start(d))),
      (update) => update,
      (exit) => exit.transition(t).attr("opacity", 0).attr("d", (d) => joins(end(d), end(d))).remove(),
    ).attr("class", (d) => "mh-branch " + (d.data.node ? "mh-" + d.data.node.kind : ""))
      .transition(t).attr("opacity", 1).attr("d", (d) => joins(above(d).at, d.at));

    const node = svg.selectAll("g.mh-node").data(drawn, (d) => d.data.id).join((enter) => {
      const g = enter.append("g").attr("opacity", 0).attr("transform", (d) => move(start(d))).call(wire, view).call(dot);
      const text = g.append("text").attr("class", "mh-name").attr("dy", "0.32em")
        .attr("x", (d) => d.data.node ? 13 : -7).attr("text-anchor", (d) => d.data.node ? "start" : "end");
      text.append("tspan");
      text.append("tspan").attr("class", "mh-note").attr("dx", 8);
      return g;
    }, (update) => update, (exit) => exit.transition(t).attr("opacity", 0).attr("transform", (d) => move(end(d))).remove());
    node.call(describe).call(redot, t);
    node.select("tspan").text((d) => d.data.node ? label(d) : clip(d.data.name, 18));
    node.select(".mh-note").text((d) => d.data.node ? note(d) : "");
    node.transition(t).attr("opacity", 1).attr("transform", (d) => move(d.at));
  }

  // Components on a ring with their links bundled along the folders between
  // them, after D3's hierarchical edge bundling.
  function edgeBundling(view, frame, t) {
    const { svg } = view;
    const side = Math.max(520, Math.min(view.width, 820));
    const ring = side / 2 - 165;
    const root = d3.cluster().size([2 * Math.PI, ring])(d3.hierarchy(frame.tree));
    const leaves = new Map(root.leaves().map((d) => [d.data.id, d]));
    view.size(side, side, t);
    const g = svg.selectAll("g.mh-ring").data([0]).join("g").attr("class", "mh-ring")
      .attr("transform", `translate(${side / 2},${side / 2})`);

    const line = d3.lineRadial().curve(d3.curveBundle.beta(0.8)).radius((d) => d.y).angle((d) => d.x);
    const shape = (l) => line(leaves.get(l.from).path(leaves.get(l.to)));
    const names = (l) => leaves.get(l.from).data.node.shown.name + " uses " + leaves.get(l.to).data.node.shown.name;
    const link = g.selectAll("path.mh-link").data(frame.links, (l) => l.from + " " + l.to).join((enter) => {
      const path = enter.insert("path", ".mh-node").attr("opacity", 0).attr("d", shape);
      path.append("title");
      return path;
    }, (update) => update, (exit) => exit.transition(t).attr("opacity", 0).remove());
    link.attr("class", (l) => "mh-link mh-" + l.kind).attr("data-from", (l) => l.from).attr("data-to", (l) => l.to)
      .transition(t).attr("opacity", 1).attr("d", shape);
    link.select("title").text((l) => names(l) + (l.why ? ": " + l.why : "") + (l.kind === "same" ? "" : " (" + KINDS[l.kind].label + ")"));
    // Changed links over the others.
    link.filter((l) => l.kind !== "same").raise();

    const node = g.selectAll("g.mh-node").data(root.leaves(), (d) => d.data.id).join((enter) => {
      const mark = enter.append("g").attr("opacity", 0).call(wire, view).call(dot);
      mark.append("text").attr("class", "mh-name").attr("dy", "0.32em");
      return mark;
    }, (update) => update, (exit) => exit.transition(t).attr("opacity", 0).remove());
    node.call(describe).call(redot, t).raise();
    const flipped = (d) => d.x >= Math.PI;
    node.select(".mh-name").text((d) => clip(d.data.node.shown.name, 24))
      .attr("x", (d) => flipped(d) ? -12 : 12).attr("text-anchor", (d) => flipped(d) ? "end" : "start")
      .attr("transform", (d) => flipped(d) ? "rotate(180)" : null);
    node.transition(t).attr("opacity", 1).attrTween("transform", function (d) {
      const angle = d3.interpolateNumber(this.mhAngle ?? d.x, d.x);
      return (k) => {
        this.mhAngle = angle(k);
        return `rotate(${this.mhAngle * 180 / Math.PI - 90}) translate(${ring},0)`;
      };
    });
    // Signs stay upright whichever way their component points.
    node.select(".mh-sign").attr("transform", (d) => `rotate(${90 - d.x * 180 / Math.PI})`);
  }

  // Components as tiles as large as their number of files, after D3's
  // animated treemap.
  function treemap(view, frame, t) {
    const { svg, width } = view;
    const height = Math.max(420, Math.min(640, width * 0.62));
    view.size(width, height, t);
    const root = d3.treemap().size([width, height]).tile(d3.treemapBinary).round(true)
      .paddingInner(3).paddingOuter(4).paddingTop((d) => d.depth ? 20 : 4)(
        d3.hierarchy(frame.tree).sum((d) => d.node ? Math.max(0.5, d.node.shown.files) : 0));
    const tile = svg.selectAll("g.mh-node").data(root.descendants().slice(1), (d) => d.data.id).join((enter) => {
      const g = enter.append("g").attr("opacity", 0).call(wire, view)
        .attr("transform", (d) => `translate(${(d.x0 + d.x1) / 2},${(d.y0 + d.y1) / 2})`);
      g.insert("rect").attr("rx", 4).attr("width", 0).attr("height", 0);
      g.append("text").attr("class", "mh-name").attr("x", 7).attr("y", 15);
      g.append("text").attr("class", "mh-note").attr("x", 7).attr("y", 30);
      return g;
    }, (update) => update, (exit) => exit.transition(t).attr("opacity", 0).remove());
    tile.call(describe).order();
    const [w, h] = [(d) => Math.max(0, d.x1 - d.x0), (d) => Math.max(0, d.y1 - d.y0)];
    const fit = (d, text, tall) => {
      const chars = Math.floor((w(d) - 12) / 7);
      return h(d) < tall || chars < Math.min(3, text.length) ? "" : clip(text, chars);
    };
    const title = (d) => d.data.node
      ? (KINDS[d.data.node.kind].sign + " " + d.data.node.shown.name).trim() : d.data.name;
    tile.select(".mh-name").text((d) => fit(d, title(d), 19));
    tile.select(".mh-note").text((d) => d.data.node ? fit(d, filesOf(d.data.node), 36) : "");
    tile.transition(t).attr("opacity", 1).attr("transform", (d) => `translate(${d.x0},${d.y0})`);
    tile.select("rect").transition(t).attr("width", w).attr("height", h);
  }

  const VIEWS = {
    tree: { name: "Tidy tree", draw: tidyTree, says: "Each component in the folder most of its files are in." },
    bundle: { name: "Edge bundling", draw: edgeBundling, says: "A line joins a component to each one it uses. Point at a component to see only its links." },
    treemap: { name: "Treemap", draw: treemap, says: "The larger a tile, the more files the component has." },
  };

  // ---------- the panel ----------
  function el(tag, attrs, ...children) {
    const node = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      if (v === false || v == null) continue;
      if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
      else node.setAttribute(k, v === true ? "" : v);
    }
    node.append(...children.flat().filter((c) => c != null && c !== false));
    return node;
  }
  const day = (r) => new Date(r.mapped_at * 1000).toISOString().slice(0, 16).replace("T", " ");
  const sign = (kind) => el("span", { class: "mh-badge mh-" + kind, "aria-hidden": "true" }, KINDS[kind].sign);

  // The view last chosen, if the browser remembers it.
  function saved(name) {
    try {
      if (name) localStorage.setItem("map-history-view", name);
      return localStorage.getItem("map-history-view");
    } catch {
      return null;
    }
  }

  // The words of `b` with what changed from `a` marked.
  function inline(a, b) {
    return el("p", { class: "mh-words" }, compare(a.split(/(\s+)/), b.split(/(\s+)/)).map(({ op, items }) =>
      op === " " ? items.join("") : el(op === "-" ? "del" : "ins", {}, items.join(""))));
  }

  // The lines of `b` with what changed from `a` marked, and long runs of
  // unchanged ones folded.
  function lines(a, b) {
    const runs = compare(a.split("\n"), b.split("\n"));
    return el("pre", { class: "mh-lines" }, runs.flatMap(({ op, items }, i) => {
      if (op !== " ") return items.map((l) => el(op === "-" ? "del" : "ins", {}, (op === "-" ? "− " : "+ ") + l));
      const [head, tail] = [i ? 1 : 0, i < runs.length - 1 ? 1 : 0];
      const folded = items.length - head - tail;
      const plain = (l) => el("span", {}, "  " + l);
      if (folded < 2) return items.map(plain);
      return [...items.slice(0, head).map(plain),
        el("span", { class: "mh-fold" }, "⋯ " + count(folded, "line") + " unchanged"),
        ...items.slice(items.length - tail).map(plain)];
    }));
  }

  // Draws the versions in `history` (see MapHistory in the worker-pool crate)
  // in `box`, starting with the latest and what changed since the one before.
  function mount(box, history) {
    const revisions = history.revisions.map((r) => ({ ...r, components: r.components.map((i) => history.components[i]) }));
    const last = revisions.length - 1;
    if (last < 0) return;
    const tree = folders(history.project, revisions);
    const steps = revisions.map((r, i) => diff(revisions[i - 1], r));
    // The version shown, the one it is compared with ("" for the one before
    // it), the view, the component looked into, and the timer while playing.
    let [at, since, chosen, timer] = [last, "", null, 0];
    let kind = VIEWS[saved()] ? saved() : "tree";
    let frame;

    const views = el("div", { class: "mh-views", role: "group", "aria-label": "View" }, Object.entries(VIEWS).map(([id, v]) =>
      el("button", { type: "button", "data-view": id, onclick: () => { kind = id; saved(id); begin(); } }, v.name)));
    const says = el("p", { class: "mh-muted mh-says" });
    const legend = el("div", { class: "mh-legend" }, ["added", "removed", "edited"].map((k) =>
      el("span", {}, sign(k), " " + KINDS[k].label)));
    const playing = el("button", { type: "button", class: "mh-play", onclick: () => (timer ? pause() : play()) });
    const slider = el("input", { type: "range", min: 0, max: last, step: 1, "aria-label": "Version of the map",
      oninput: () => { pause(); go(+slider.value); } });
    const base = el("select", { "aria-label": "Compare with", onchange: () => { pause(); since = base.value; go(at); } },
      el("option", { value: "" }, "the version before it"),
      revisions.slice(0, -1).map((r, i) => el("option", { value: i }, `${i + 1} · ${day(r)}`)));
    const when = el("p", { class: "mh-when" });
    const stage = el("div", { class: "mh-stage" });
    const side = el("aside", { class: "mh-side", "aria-label": "What changed" });
    box.replaceChildren(el("div", { class: "mh" },
      el("div", { class: "mh-bar" }, views, legend),
      last > 0 && el("div", { class: "mh-bar mh-time" }, playing, slider, el("label", {}, "Compare with ", base)),
      when, says, el("div", { class: "mh-body" }, stage, side)));

    const view = {
      choose: (id) => { chosen = chosen === id ? null : id; describeChange(); view.light(null); },
      // Lights up the component `id`, or the chosen one, with its links.
      light(id) {
        const focus = id || (frame.nodes.some((n) => n.id === chosen) ? chosen : null);
        const near = new Set([focus, ...frame.links.flatMap((l) =>
          l.from === focus ? [l.to] : l.to === focus ? [l.from] : [])]);
        stage.classList.toggle("mh-dim", focus != null && kind === "bundle");
        d3.select(stage).selectAll(".mh-node").classed("mh-lit", (d) => near.has(d.data.id))
          .classed("mh-chosen", (d) => d.data.id === chosen);
        d3.select(stage).selectAll(".mh-link").classed("mh-lit", (l) => l.from === focus || l.to === focus);
      },
      size(width, height, t) {
        const drawn = view.svg.attr("width");
        view.svg.attr("width", width);
        (drawn ? view.svg.transition(t) : view.svg).attr("height", height);
      },
    };

    // Starts the chosen view anew.
    function begin() {
      view.width = stage.clientWidth;
      view.places = new Map();
      view.wide = 0;
      view.svg = d3.create("svg").attr("role", "group")
        .attr("aria-label", `${VIEWS[kind].name} of the components of ${history.project}`);
      stage.replaceChildren(view.svg.node());
      says.textContent = VIEWS[kind].says;
      for (const b of views.children) b.setAttribute("aria-pressed", b.dataset.view === kind);
      go(at, 0);
    }

    // Shows version `i`, moving there in `ms`.
    function go(i, ms = matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : MOVE) {
      at = i;
      const from = since === "" ? at - 1 : +since;
      frame = from === at - 1 ? steps[at] : diff(from < at ? revisions[from] : null, revisions[at]);
      frame = { ...frame, from: from < at ? from : -1 };
      frame.tree = filled(tree, new Map(frame.nodes.map((n) => [n.id, n])));
      const r = revisions[at];
      slider.value = at;
      slider.setAttribute("aria-valuetext", `${at + 1} of ${last + 1}, ${day(r)}`);
      when.replaceChildren(el("strong", {}, `Version ${at + 1} of ${last + 1}`),
        ` · ${day(r)} UTC · `, el("code", {}, r.commit.slice(0, 10)), ` · by ${r.mapped_by}`);
      describeChange();
      if (view.width) {
        VIEWS[kind].draw(view, frame, d3.transition().duration(ms).ease(d3.easeCubicInOut));
        view.light(null);
      }
    }

    // ---------- playing ----------
    function play() {
      if (at === last) go(since === "" ? 0 : +since);
      label(timer = setTimeout(next, MOVE + REST));
    }
    function next() {
      if (!stage.isConnected) return;
      go(at + 1);
      label(timer = at < last ? setTimeout(next, MOVE + REST) : 0);
    }
    function pause() {
      clearTimeout(timer);
      label(timer = 0);
    }
    function label(on) {
      playing.textContent = on ? "❚❚ Pause" : "▶ Play";
    }

    // ---------- what changed, in words ----------
    const pick = (id, name) => el("button", { type: "button", class: "mh-pick", onclick: () => { chosen = id; describeChange(); view.light(null); },
      onmouseenter: () => view.light(id), onmouseleave: () => view.light(null) }, name);
    const part = (title, ...body) => [el("h4", {}, title), ...body];
    // A line of a list, with the sign of its change if it has one.
    const row = (kind, ...body) => el("li", {}, kind && kind !== "same" && sign(kind), el("span", {}, ...body));

    function describeChange() {
      side.replaceChildren(...(chosen ? component(chosen) : all()).flat().filter(Boolean));
    }

    function all() {
      if (frame.from < 0) {
        return [el("h3", {}, count(frame.nodes.length, "component")),
          el("p", { class: "mh-muted" }, last === 0
            ? "This is the only version of the map so far. What changes shows here once the project is mapped again."
            : since === "" ? "This is the first version; there is none before it to compare with."
              : "Pick a version later than the one it is compared with to see what changed.")];
      }
      const found = ["added", "removed", "edited"].map((k) => [k, frame.nodes.filter((n) => n.kind === k)]);
      const lines = found.filter(([, nodes]) => nodes.length).flatMap(([k, nodes]) => part(
        `${nodes.length} ${KINDS[k].label}`,
        el("ul", {}, nodes.map((n) => row(k, pick(n.id, n.shown.name),
          n.edits.length > 0 && el("span", { class: "mh-muted" }, " " + n.edits.join(", ")))))));
      return [el("h3", {}, `Changed since version ${frame.from + 1}`),
        !lines.length && el("p", { class: "mh-muted" }, "No component changed."),
        ...lines,
        ...(frame.overview ? part("Overview", inline(revisions[frame.from].overview, revisions[at].overview)) : [])];
    }

    function component(id) {
      const n = frame.nodes.find((x) => x.id === id);
      const nameOf = (other) => frame.nodes.find((x) => x.id === other)?.shown.name || other;
      const back = el("p", {}, el("button", { type: "button", class: "mh-pick", onclick: () => view.choose(id) }, "← All changes"));
      // The steps it changed in, to go to.
      const past = steps.flatMap((s, i) => {
        const then = i > 0 && s.nodes.find((x) => x.id === id);
        return !then || then.kind === "same" ? [] : [row(then.kind,
          el("button", { type: "button", class: "mh-pick", "aria-current": i === at && "true",
            onclick: () => { pause(); since = base.value = ""; go(i); } }, day(revisions[i])),
          el("span", { class: "mh-muted" }, " " + (then.edits.join(", ") || KINDS[then.kind].label)))];
      });
      const history = past.length ? part("Over time", el("ul", {}, past.reverse())) : [];
      if (!n) {
        const known = revisions.flatMap((r) => r.components).findLast((c) => c.id === id);
        return [back, el("h3", {}, known.name),
          el("p", { class: "mh-muted" }, "Not on the map in this version."), ...history];
      }
      const c = n.shown;
      const was = n.was || c;
      const now = n.now || c;
      // Something wholly new or gone says so once, not at every line.
      const kindOf = (x) => n.kind === "edited" ? x.kind : "same";
      const paths = pathsOf(was.paths, now.paths);
      const links = linksOf(was.depends_on, now.depends_on);
      return [back,
        el("h3", {}, c.name, " ", n.kind !== "same" && el("span", { class: "mh-tag mh-" + n.kind }, KINDS[n.kind].label)),
        frame.from >= 0 && n.kind === "same" && el("p", { class: "mh-muted" }, "Nothing changed in this component."),
        ...(was.name !== now.name ? part("Name", inline(was.name, now.name)) : []),
        inline(was.summary, now.summary),
        ...part("Files", el("p", {}, filesOf(n))),
        ...part("Paths", el("ul", {}, paths.map((p) => row(kindOf(p), el("code", {}, p.id || "."))))),
        ...(links.length ? part("Depends on", el("ul", {}, links.map((d) => row(kindOf(d), pick(d.id, nameOf(d.id)), " ",
          d.kind === "edited" ? inline(d.was.why, d.now.why) : el("span", { class: "mh-muted" }, (d.now || d.was).why))))) : []),
        ...(was.guide !== now.guide ? part("Guide", lines(was.guide, now.guide)) : []),
        ...history];
    }

    label(0);
    begin();
    new ResizeObserver(() => {
      if (stage.clientWidth && stage.clientWidth !== view.width) begin();
    }).observe(stage);
  }

  globalThis.MapHistory = { compare, diff, mount };
})();
