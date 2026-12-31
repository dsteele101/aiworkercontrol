// The map page: fetches /map.json and draws the components of a project as a
// graph, with the guide to the chosen one beside it, and lists them and the
// pull requests that change them. map_history.js draws how they changed over
// time from /map/history.json. Everything an agent or GitHub wrote is put
// on the page as text, never as markup.
(() => {
  "use strict";

  const root = document.getElementById("map");
  if (!root) return;
  const $ = (id) => document.getElementById(id);
  const project = root.dataset.project;
  const STATES = { open: "open", merged: "merged", closed: "closed" };

  // Sizes of the graph's boxes and the space between them.
  const BOX = { w: 172, h: 50, dx: 22, dy: 58, pad: 32 };

  let data = null;
  let lastText = "";
  // The map whose history is drawn.
  let drawnHistory = "";
  let byId = new Map();
  // The chosen component, kept in the address; and what is lit up while the
  // pointer or the focus is on something: component ids, or null.
  let chosen = decodeURIComponent(location.hash.slice(1));

  function make(ns, tag, attrs, children) {
    const node = ns ? document.createElementNS("http://www.w3.org/2000/svg", tag) : document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      if (v === false || v == null) continue;
      if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
      else node.setAttribute(k, v === true ? "" : v);
    }
    for (const c of children.flat()) {
      if (c == null || c === false) continue;
      node.append(c instanceof Node ? c : document.createTextNode(String(c)));
    }
    return node;
  }
  const el = (tag, attrs, ...children) => make(false, tag, attrs, children);
  const svg = (tag, attrs, ...children) => make(true, tag, attrs, children);
  const files = (n) => n + (n === 1 ? " file" : " files");
  const usedBy = (id) => data.map.components.flatMap((c) =>
    c.depends_on.filter((d) => d.on === id).map((d) => ({ on: c.id, why: d.why })));
  const pullsOn = (id) => data.pulls.filter((p) => p.components.includes(id));
  const openOn = (id) => pullsOn(id).filter((p) => p.state === "open").length;

  // ---------- layout ----------
  // Rows from what nothing uses at the top down to what everything uses, so
  // arrows point down. Links that close a cycle are left out of the ranking.
  function rows(width) {
    const comps = data.map.components;
    const rank = new Map();
    const state = new Map();
    const down = new Map(comps.map((c) => [c.id, []]));
    const order = [];
    const visit = (id) => {
      state.set(id, 1);
      for (const d of byId.get(id).depends_on) {
        if (state.get(d.on) === 1) continue;
        down.get(id).push(d.on);
        if (!state.has(d.on)) visit(d.on);
      }
      state.set(id, 2);
      order.push(id);
    };
    const fed = new Set(comps.flatMap((c) => c.depends_on.map((d) => d.on)));
    // Start from the top ones; the rest are only reached this way in cycles.
    for (const c of [...comps].sort((a, b) => fed.has(a.id) - fed.has(b.id))) {
      if (!state.has(c.id)) visit(c.id);
    }
    for (const id of order.reverse()) {
      if (!rank.has(id)) rank.set(id, 0);
      for (const to of down.get(id)) rank.set(to, Math.max(rank.get(to) || 0, rank.get(id) + 1));
    }
    const linked = (c) => c.depends_on.length > 0 || fed.has(c.id);
    const layers = [];
    for (const c of comps.filter(linked)) (layers[rank.get(c.id)] ||= []).push(c.id);

    // Order each row by where its neighbors in the row above sit, then below.
    const near = new Map(comps.map((c) => [c.id, new Set(c.depends_on.map((d) => d.on))]));
    for (const c of comps) for (const d of c.depends_on) near.get(d.on).add(c.id);
    const place = new Map();
    const settle = () => layers.forEach((l) => l.forEach((id, i) => place.set(id, (i + 0.5) / l.length)));
    settle();
    for (let pass = 0; pass < 6; pass++) {
      for (const layer of pass % 2 ? [...layers].reverse() : layers) {
        const mean = new Map(layer.map((id) => {
          const at = [...near.get(id)].filter((n) => !layer.includes(n)).map((n) => place.get(n));
          return [id, at.length ? at.reduce((a, b) => a + b, 0) / at.length : place.get(id)];
        }));
        layer.sort((a, b) => mean.get(a) - mean.get(b));
        settle();
      }
    }
    const loose = comps.filter((c) => !linked(c)).map((c) => c.id);
    if (loose.length) layers.push(loose);
    // A row too long for the page goes on in the next one.
    const most = Math.max(2, Math.floor((width - 2 * BOX.pad + BOX.dx) / (BOX.w + BOX.dx)));
    return layers.flatMap((layer) => {
      const count = Math.ceil(layer.length / most);
      const per = Math.ceil(layer.length / count);
      return Array.from({ length: count }, (_, i) => layer.slice(i * per, (i + 1) * per));
    });
  }

  // ---------- graph ----------
  function clip(text, chars) {
    return text.length > chars ? text.slice(0, chars - 1).trimEnd() + "…" : text;
  }

  // Draws links between boxes laid out in `laid` rows at the places `at`.
  // One that passes rows on its way goes through the gaps between their boxes
  // (or around the ends), sharing them out so links do not pile up.
  function router(laid, at) {
    const rowOf = new Map(laid.flatMap((row, r) => row.map((id) => [id, r])));
    const gaps = laid.map((row) => {
      const xs = row.map((id) => at.get(id).x);
      const inner = xs.slice(1).map((x) => ({ x: x - BOX.dx / 2, used: 0, room: 7 }));
      return [{ x: xs[0] - 16, used: 0, room: 12 }, ...inner, { x: xs[xs.length - 1] + BOX.w + 16, used: 0, room: 12 }];
    });
    const lane = (r, x) => {
      const cost = (g) => Math.abs(g.x - x) + g.used * 14;
      const gap = gaps[r].reduce((best, g) => (cost(g) < cost(best) ? g : best));
      const step = Math.ceil(gap.used / 2) * 4 * (gap.used % 2 ? 1 : -1);
      gap.used++;
      return gap.x + Math.max(-gap.room, Math.min(gap.room, step));
    };
    return (from, to) => {
      const [a, b, ra, rb] = [at.get(from), at.get(to), rowOf.get(from), rowOf.get(to)];
      if (ra === rb) {
        // Along the row: over the tops of the boxes between.
        const [x1, x2, y] = [a.x + BOX.w / 2, b.x + BOX.w / 2, a.y];
        return `M${x1} ${y}C${x1} ${y - 32} ${x2} ${y - 32} ${x2} ${y - 5}`;
      }
      const down = rb > ra;
      const [x1, x2] = [a.x + BOX.w / 2, b.x + BOX.w / 2];
      const end = down ? b.y - 5 : b.y + BOX.h + 5;
      let [x, y] = [x1, down ? a.y + BOX.h : a.y];
      let d = `M${x} ${y}`;
      const bend = (nx, ny) => {
        const mid = (y + ny) / 2;
        d += `C${x} ${mid} ${nx} ${mid} ${nx} ${ny}`;
        [x, y] = [nx, ny];
      };
      for (let r = ra + (down ? 1 : -1); r !== rb; r += down ? 1 : -1) {
        const top = at.get(laid[r][0]).y;
        const nx = lane(r, x1 + (x2 - x1) * (r - ra) / (rb - ra));
        bend(nx, down ? top : top + BOX.h);
        y = down ? top + BOX.h : top;
        d += `V${y}`;
      }
      bend(x2, end);
      return d;
    };
  }

  function drawGraph() {
    const box = $("graph");
    const laid = rows(box.clientWidth || 800);
    const widest = Math.max(...laid.map((r) => r.length));
    const width = Math.max(box.clientWidth, widest * (BOX.w + BOX.dx) - BOX.dx + 2 * BOX.pad);
    const height = laid.length * (BOX.h + BOX.dy) - BOX.dy + 2 * BOX.pad + 26;
    const at = new Map();
    laid.forEach((row, r) => {
      const left = (width - (row.length * (BOX.w + BOX.dx) - BOX.dx)) / 2;
      row.forEach((id, i) => at.set(id, { x: left + i * (BOX.w + BOX.dx), y: BOX.pad + 26 + r * (BOX.h + BOX.dy) }));
    });
    const route = router(laid, at);
    const links = data.map.components.flatMap((c) => c.depends_on.map((d) => {
      const shape = route(c.id, d.on);
      const words = c.name + " uses " + byId.get(d.on).name + (d.why ? ": " + d.why : "");
      return svg("g", { class: "link", "data-from": c.id, "data-to": d.on },
        svg("title", {}, words),
        svg("path", { class: "reach", d: shape }),
        svg("path", { class: "line", d: shape, "marker-end": "url(#arrow)" }));
    }));
    const boxes = laid.flat().map((id) => {
      const c = byId.get(id);
      const { x, y } = at.get(id);
      const open = openOn(id);
      return svg("g", { class: "node", "data-id": id, transform: `translate(${x} ${y})`, tabindex: "0", role: "button",
        "aria-label": `${c.name}, ${files(c.files)}` + (open ? `, ${open} open pull requests` : ""),
        onclick: () => choose(id),
        onkeydown: (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); choose(id); } },
        onmouseenter: () => light(id), onmouseleave: () => light(null),
        onfocus: () => light(id), onblur: () => light(null) },
      svg("title", {}, c.name + "\n" + c.summary),
      svg("rect", { width: BOX.w, height: BOX.h, rx: 8 }),
      svg("text", { class: "name", x: 12, y: 21 }, clip(c.name, 21)),
      svg("text", { class: "size", x: 12, y: 38 }, files(c.files) + (open ? ` · ${open} open PR${open > 1 ? "s" : ""}` : "")));
    });
    box.replaceChildren(svg("svg", { width, height, viewBox: `0 0 ${width} ${height}`, role: "group",
      "aria-label": "The components of " + project + " and what they depend on" },
    svg("defs", {}, svg("marker", { id: "arrow", viewBox: "0 0 8 8", refX: 5, refY: 4, markerWidth: 7, markerHeight: 7, orient: "auto" },
      svg("path", { d: "M0 0.5 7 4 0 7.5z" }))),
    links, boxes));
    light(null);
  }

  // Lights up a component with its links and neighbors, or the given set of
  // components, and dims the rest. With neither, the chosen one stays lit.
  function light(id, set) {
    const graph = $("graph");
    const focus = set ? null : (id || (byId.has(chosen) ? chosen : null));
    const lit = new Set(set || []);
    if (focus) {
      lit.add(focus);
      for (const d of byId.get(focus).depends_on) lit.add(d.on);
      for (const d of usedBy(focus)) lit.add(d.on);
    }
    graph.classList.toggle("dimmed", lit.size > 0);
    for (const n of graph.querySelectorAll(".node")) {
      n.classList.toggle("lit", lit.has(n.dataset.id));
      n.classList.toggle("chosen", n.dataset.id === chosen);
    }
    for (const l of graph.querySelectorAll(".link")) {
      l.classList.toggle("lit", focus != null && (l.dataset.from === focus || l.dataset.to === focus));
    }
  }

  // ---------- the chosen component ----------
  function choose(id) {
    chosen = chosen === id ? "" : id;
    history.replaceState(null, "", location.pathname + location.search + (chosen ? "#" + encodeURIComponent(chosen) : ""));
    drawComponent();
    light(null);
  }

  const chip = (id) => el("button", { type: "button", class: "sm", onclick: () => { chosen = ""; choose(id); },
    onmouseenter: () => light(id), onmouseleave: () => light(null) }, byId.get(id).name);
  const relation = (d) => el("li", {}, chip(d.on), d.why && el("span", { class: "muted small" }, " " + d.why));
  const pullLink = (p) => p.url.startsWith("https://")
    ? el("a", { href: p.url, target: "_blank", rel: "noopener" }, "#" + p.number + " " + p.title)
    : "#" + p.number + " " + p.title;

  function drawComponent() {
    const c = byId.get(chosen);
    if (!c) {
      $("component").replaceChildren(el("p", { class: "muted" },
        "Choose a component to see what it does, what it depends on and the guide workers get for it."));
      return;
    }
    const users = usedBy(c.id);
    const pulls = pullsOn(c.id);
    const part = (title, ...body) => [el("h4", {}, title), ...body];
    $("component").replaceChildren(
      el("h3", {}, c.name, el("span", { class: "muted small" }, " " + files(c.files))),
      el("p", {}, c.summary),
      el("p", { class: "paths" }, c.paths.map((p) => [el("code", {}, p || "."), " "]).flat()),
      ...(c.depends_on.length ? part("Depends on", el("ul", {}, c.depends_on.map(relation))) : []),
      ...(users.length ? part("Used by", el("ul", {}, users.map(relation))) : []),
      ...(pulls.length ? part("Pull requests", el("ul", {}, pulls.slice(0, 8).map((p) =>
        el("li", {}, pullLink(p), el("span", { class: "muted small" }, " " + STATES[p.state])))),
      pulls.length > 8 && el("p", { class: "muted small" }, "and " + (pulls.length - 8) + " more below")) : [])
        .filter(Boolean),
      ...(c.guide ? part("Guide for workers", el("pre", { class: "guide" }, c.guide)) : []));
  }

  // ---------- tables ----------
  function drawTables() {
    const names = (ids) => ids.length ? ids.map((id) => [chip(id), " "]).flat() : "–";
    $("components").replaceChildren(el("table", {},
      el("tr", {}, ["Component", "What it does", "Depends on", "Used by", "Files", "Open PRs"]
        .map((h, i) => el("th", { class: i > 3 && "num" }, h))),
      data.map.components.map((c) => el("tr", {},
        el("td", {}, chip(c.id)),
        el("td", {}, c.summary),
        el("td", {}, c.depends_on.map((d) => byId.get(d.on).name).join(", ") || "–"),
        el("td", {}, usedBy(c.id).map((d) => byId.get(d.on).name).join(", ") || "–"),
        el("td", { class: "num" }, c.files),
        el("td", { class: "num" }, openOn(c.id) || "–")))));
    $("pull-count").textContent = data.pulls.length || "";
    $("pulls").replaceChildren(data.pulls.length
      ? el("table", {},
        el("tr", {}, ["Pull request", "By", "State", "Components it changes"].map((h) => el("th", {}, h))),
        data.pulls.map((p) => el("tr", { onmouseenter: () => light(null, p.components), onmouseleave: () => light(null) },
          el("td", {}, pullLink(p)),
          el("td", {}, p.from_worker ? "a worker" : p.author || "–", p.from_worker && el("span", { class: "tag" }, "worker")),
          el("td", {}, STATES[p.state]),
          el("td", {}, names(p.components),
            p.unmapped ? el("span", { class: "muted small" }, files(p.unmapped) + " in no component") : null))))
      : el("p", { class: "muted" }, "None read from GitHub yet."));
  }

  // ---------- main ----------
  function render() {
    root.hidden = !data.map;
    if (!data.map) return;
    byId = new Map(data.map.components.map((c) => [c.id, c]));
    $("overview").textContent = data.map.overview;
    drawGraph();
    drawComponent();
    drawTables();
  }

  // Draws how the map changed over time, once for each map there is.
  async function loadHistory() {
    const key = data?.map ? data.map.mapped_at + data.map.commit : "";
    if (key === drawnHistory) return;
    drawnHistory = key;
    if (!key) return;
    try {
      const res = await fetch("/map/history.json?project=" + encodeURIComponent(project), { cache: "no-store" });
      if (!res.ok) throw new Error((await res.text()) || res.statusText);
      MapHistory.mount($("history"), await res.json());
    } catch (e) {
      drawnHistory = "";
      $("history").replaceChildren(el("p", { class: "bad" }, "Could not load how the map changed: " + e.message));
    }
  }

  async function load() {
    if (document.hidden && lastText) return;
    try {
      const res = await fetch("/map.json?project=" + encodeURIComponent(project), { cache: "no-store" });
      const text = await res.text();
      if (!res.ok) throw new Error(text || res.statusText);
      $("error").hidden = true;
      if (text !== lastText) {
        lastText = text;
        data = JSON.parse(text);
        render();
      }
      await loadHistory();
    } catch (e) {
      $("error").hidden = false;
      $("error").textContent = "Could not load the map: " + e.message;
    }
  }

  // A form sent in place redraws the page and runs this again; what the run
  // before set going goes with it.
  window.mapPage?.abort();
  const page = window.mapPage = new AbortController();
  const timer = setInterval(load, 5000);
  page.signal.addEventListener("abort", () => clearInterval(timer));
  let resized = 0;
  window.addEventListener("resize", () => {
    clearTimeout(resized);
    resized = setTimeout(() => { if (data?.map) drawGraph(); }, 150);
  }, { signal: page.signal });
  load();
})();
