// The commands page: fetches /commands.json, every tool call agents made, and
// draws where the time goes, how one command's time varies across runs, a
// timeline of one run, and the calls themselves. Everything that came from an
// agent (commands, results, item names) is put on the page as text, never as
// markup.
(() => {
  "use strict";

  const PALETTE = ["#4c78a8", "#f58518", "#54a24b", "#e45756", "#72b7b2",
    "#b279a2", "#eeca3b", "#9d755d", "#bab0ac"];
  const PROVIDERS = { anthropic: "Anthropic", gemini: "Gemini", open_ai: "OpenAI",
    deepseek: "Deepseek", open_router: "OpenRouter", open_ai_compatible: "OpenAI-compatible",
    mistral: "Mistral", cloudflare: "Cloudflare", freebuff: "Freebuff", kilo: "Kilo" };
  const FILTER_KEYS = ["q", "project", "provider", "model", "tool", "from", "to"];
  // The most commands the bar charts show, and the most calls the table lists.
  const TOP = 15;
  const MAX_ROWS = 300;
  const OK = PALETTE[2], FAILED = PALETTE[3], UNKNOWN = PALETTE[8];

  let data = { generated_at: 0, commands: [] };
  let lastText = "";
  let filters = Object.fromEntries(FILTER_KEYS.map((k) => [k, ""]));
  let chosenKey = "";
  let chosenRun = "";
  let keySort = { key: "total", desc: true };
  let callSort = { key: "started", desc: true };
  const open = new Set();
  const charts = {};

  const $ = (id) => document.getElementById(id);
  const providerName = (p) => PROVIDERS[p] || p;
  const css = (name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  const runId = (c) => c.project + "/" + c.item + "@" + c.turn_started_at;
  const timed = (c) => c.duration_ms != null;

  function el(tag, attrs, ...children) {
    const node = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      if (v === false || v == null) continue;
      if (k === "class") node.className = v;
      else if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
      else node.setAttribute(k, v === true ? "" : v);
    }
    for (const c of children.flat()) {
      if (c == null || c === false) continue;
      node.append(c instanceof Node ? c : document.createTextNode(String(c)));
    }
    return node;
  }

  // ---------- formatting ----------
  const nf = new Intl.NumberFormat();
  const fmtNum = (n) => n == null ? "–" : nf.format(Math.round(n));
  function fmtMs(ms) {
    if (ms == null) return "–";
    if (ms < 1000) return Math.round(ms) + "ms";
    const secs = ms / 1000;
    if (secs < 60) return secs.toFixed(secs < 10 ? 1 : 0) + "s";
    const m = Math.floor(secs / 60);
    if (m < 60) return m + "m " + Math.round(secs % 60) + "s";
    return Math.floor(m / 60) + "h " + (m % 60) + "m";
  }
  const fmtDate = (ms) => new Date(ms).toLocaleDateString([], { year: "numeric", month: "short", day: "numeric" });
  const fmtClock = (ms) => ms == null ? "–" : new Date(ms).toLocaleTimeString([], {
    hour: "2-digit", minute: "2-digit", second: "2-digit" });
  const fmtWhen = (ms) => new Date(ms).toLocaleString([], {
    month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  const clip = (s, n) => s.length > n ? s.slice(0, n - 1) + "…" : s;
  const sum = (xs) => xs.reduce((a, b) => a + b, 0);
  const pct = (a, b) => b ? Math.round(100 * a / b) + "%" : "–";
  function median(xs) {
    if (!xs.length) return null;
    const s = [...xs].sort((a, b) => a - b);
    const mid = s.length >> 1;
    return s.length % 2 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
  }
  // The nearest-rank percentile: the smallest value at least p% of xs are at or below.
  function percentile(xs, p) {
    if (!xs.length) return null;
    const s = [...xs].sort((a, b) => a - b);
    return s[Math.max(0, Math.ceil(p / 100 * s.length) - 1)];
  }
  // How much of the time the intervals cover, counting overlaps once.
  function covered(intervals) {
    const s = [...intervals].sort((a, b) => a[0] - b[0]);
    let total = 0, end = -Infinity;
    for (const [a, b] of s) {
      if (b <= end) continue;
      total += b - Math.max(a, end);
      end = b;
    }
    return total;
  }

  // ---------- filtering ----------
  function matches(c) {
    const from = filters.from ? new Date(filters.from + "T00:00:00").getTime() : -Infinity;
    const to = filters.to ? new Date(filters.to + "T23:59:59").getTime() : Infinity;
    const q = filters.q.trim().toLowerCase();
    return (!filters.project || c.project === filters.project)
      && (!filters.provider || c.provider === filters.provider)
      && (!filters.model || (c.model || "unreported") === filters.model)
      && (!filters.tool || c.tool === filters.tool)
      && c.started_at_ms >= from && c.started_at_ms <= to
      && (!q || [c.command, c.key, c.tool, c.project, c.item, c.issue, c.result, c.model]
        .filter(Boolean).join("\n").toLowerCase().includes(q));
  }

  function fillSelect(id, values, label, current) {
    $(id).replaceChildren(el("option", { value: "" }, label),
      ...values.map(([v, text]) => el("option", { value: v, selected: v === current }, text)));
  }

  function renderFilterOptions() {
    const uniq = (xs) => [...new Set(xs.filter(Boolean))].sort();
    const all = data.commands;
    fillSelect("f-project", uniq(all.map((c) => c.project)).map((v) => [v, v]), "All projects", filters.project);
    fillSelect("f-provider", uniq(all.map((c) => c.provider)).map((v) => [v, providerName(v)]), "All providers", filters.provider);
    fillSelect("f-model", uniq(all.map((c) => c.model || "unreported")).map((v) => [v, v]), "All models", filters.model);
    fillSelect("f-tool", uniq(all.map((c) => c.tool)).map((v) => [v, v]), "All tools", filters.tool);
  }

  function bindControls() {
    for (const key of FILTER_KEYS) {
      const input = $("f-" + key);
      input.value = filters[key];
      input.addEventListener("input", () => { filters[key] = input.value; saveHash(); render(); });
    }
    $("f-clear").addEventListener("click", () => {
      for (const key of FILTER_KEYS) { filters[key] = ""; $("f-" + key).value = ""; }
      saveHash();
      render();
    });
    $("key").addEventListener("input", (e) => { chosenKey = e.target.value; saveHash(); render(); });
    $("run").addEventListener("input", (e) => { chosenRun = e.target.value; saveHash(); render(); });
    matchMedia("(prefers-color-scheme: dark)").addEventListener("change", render);
  }

  function saveHash() {
    const params = new URLSearchParams();
    for (const key of FILTER_KEYS) if (filters[key]) params.set(key, filters[key]);
    if (chosenKey) params.set("key", chosenKey);
    if (chosenRun) params.set("run", chosenRun);
    history.replaceState(null, "", params.size ? "#" + params : location.pathname);
  }

  function loadHash() {
    const params = new URLSearchParams(location.hash.slice(1));
    for (const key of FILTER_KEYS) filters[key] = params.get(key) || "";
    chosenKey = params.get("key") || "";
    chosenRun = params.get("run") || "";
  }

  // ---------- grouping ----------
  // Each command key's figures, over the calls given.
  function byKey(calls) {
    const groups = new Map();
    for (const c of calls) {
      if (!groups.has(c.key)) groups.set(c.key, []);
      groups.get(c.key).push(c);
    }
    const all = sum(calls.filter(timed).map((c) => c.duration_ms));
    return [...groups.entries()].map(([key, cs]) => {
      const ds = cs.filter(timed).map((c) => c.duration_ms);
      const judged = cs.filter((c) => c.ok != null);
      return {
        key, calls: cs.length, runs: new Set(cs.map(runId)).size,
        failed: judged.length ? judged.filter((c) => !c.ok).length / judged.length : null,
        total: sum(ds), mean: ds.length ? sum(ds) / ds.length : null,
        median: median(ds), p95: percentile(ds, 95), max: ds.length ? Math.max(...ds) : null,
        share: all ? sum(ds) / all : null, timed: ds.length,
      };
    });
  }

  // ---------- summary ----------
  function renderStats(calls, groups) {
    const ds = calls.filter(timed).map((c) => c.duration_ms);
    const judged = calls.filter((c) => c.ok != null);
    const runs = new Set(calls.map(runId)).size;
    const top = [...groups].sort((a, b) => b.total - a.total)[0];
    const slowest = calls.filter(timed).sort((a, b) => b.duration_ms - a.duration_ms)[0];
    const stats = [
      ["Calls", fmtNum(calls.length), runs + " runs; " + fmtNum(calls.length - ds.length) + " without a duration"],
      ["Time in calls", fmtMs(sum(ds)), "summed; calls that overlap count twice"],
      ["Median call", fmtMs(median(ds)), "95th percentile " + fmtMs(percentile(ds, 95))],
      ["Failed calls", pct(judged.filter((c) => !c.ok).length, judged.length),
        "of the " + fmtNum(judged.length) + " whose result was reported"],
      ["Most time", top ? top.key : "–", top ? fmtMs(top.total) + " over " + top.calls + " calls" : ""],
      ["Slowest call", slowest ? fmtMs(slowest.duration_ms) : "–",
        slowest ? slowest.key + " in " + slowest.item : ""],
    ];
    $("stats").replaceChildren(...stats.map(([label, value, note]) =>
      el("div", { class: "stat" }, el("div", { class: "muted" }, label),
        el("strong", { title: value }, clip(String(value), 26)), el("div", { class: "muted small" }, note))));
  }

  // ---------- charts ----------
  function draw(id, type, chartData, options) {
    const canvas = $(id);
    const empty = !chartData.datasets.some((d) => d.data.length);
    canvas.closest(".chart").classList.toggle("empty", empty);
    if (charts[id]) charts[id].destroy();
    const text = css("--muted");
    const grid = css("--border");
    const axis = (extra = {}) => ({ beginAtZero: true, grid: { color: grid }, ...extra,
      ticks: { color: text, ...extra.ticks } });
    charts[id] = new Chart(canvas, {
      type,
      data: chartData,
      options: {
        responsive: true, maintainAspectRatio: false, animation: false,
        indexAxis: options.indexAxis,
        plugins: { legend: { display: !!options.legend, labels: { color: text } }, tooltip: options.tooltip },
        scales: { x: axis(options.x), y: axis(options.y) },
      },
    });
  }

  // The unit for an axis of durations up to maxMs, so its steps fall on round
  // numbers: its size in milliseconds, and the ticks that name it.
  function unitFor(maxMs) {
    const [size, suffix] = maxMs >= 2 * 3600e3 ? [3600e3, "h"] : maxMs >= 120e3 ? [60e3, "m"] : [1e3, "s"];
    return { size, ticks: { callback: (v) => +v.toFixed(2) + suffix } };
  }

  function renderCharts(calls, groups) {
    const top = [...groups].filter((g) => g.timed).sort((a, b) => b.total - a.total).slice(0, TOP);
    const labels = top.map((g) => clip(g.key, 32));
    const totalUnit = unitFor(Math.max(0, ...top.map((g) => g.total)));
    draw("c-total", "bar", { labels, datasets: [{ label: "Total time", backgroundColor: PALETTE[0],
      data: top.map((g) => g.total / totalUnit.size) }] }, { indexAxis: "y", x: { ticks: totalUnit.ticks },
      tooltip: { callbacks: { title: (c) => top[c[0].dataIndex].key,
        label: (c) => fmtMs(top[c.dataIndex].total) + " over " + top[c.dataIndex].timed + " calls" } } });
    const spreadUnit = unitFor(Math.max(0, ...top.map((g) => g.p95)));
    draw("c-spread", "bar", { labels, datasets: [
      { label: "Median", backgroundColor: PALETTE[0], data: top.map((g) => g.median / spreadUnit.size) },
      { label: "95th percentile", backgroundColor: PALETTE[1], data: top.map((g) => g.p95 / spreadUnit.size) },
    ] }, { indexAxis: "y", legend: true, x: { ticks: spreadUnit.ticks },
      tooltip: { callbacks: { title: (c) => top[c[0].dataIndex].key,
        label: (c) => c.dataset.label + ": " + fmtMs(c.parsed.x * spreadUnit.size) } } });

    // One command, call by call over time: does it get slower, and in which runs?
    const keys = [...groups].filter((g) => g.timed).sort((a, b) => b.total - a.total).map((g) => g.key);
    const key = keys.includes(chosenKey) ? chosenKey : keys[0] || "";
    fillSelect("key", keys.map((k) => [k, k]), keys.length ? "Choose a command" : "No timed commands", key);
    $("key").value = key;
    const points = calls.filter((c) => timed(c) && c.key === key).sort((a, b) => a.started_at_ms - b.started_at_ms);
    const pointUnit = unitFor(Math.max(0, ...points.map((c) => c.duration_ms)));
    const series = (label, color, pick) => ({ label, backgroundColor: color, borderColor: color, pointRadius: 4,
      data: points.filter(pick).map((c) => ({ x: c.started_at_ms, y: c.duration_ms / pointUnit.size, c })) });
    draw("c-over-time", "scatter", { datasets: [
      series("Succeeded", OK, (c) => c.ok === true),
      series("Failed", FAILED, (c) => c.ok === false),
      series("Result unknown", UNKNOWN, (c) => c.ok == null),
    ].filter((d) => d.data.length) }, { legend: true, y: { ticks: pointUnit.ticks },
      x: { beginAtZero: false, ticks: { callback: (v) => fmtWhen(v), maxRotation: 0, autoSkipPadding: 20 } },
      tooltip: { callbacks: { label: (ctx) => {
        const c = ctx.raw.c;
        return [fmtMs(c.duration_ms) + " · " + c.project + "/" + c.item + " run " + c.turn,
          fmtWhen(c.started_at_ms) + " · " + providerName(c.provider) + (c.model ? " · " + c.model : ""),
          clip(c.command, 90)];
      } } } });
  }

  function renderTimeline(calls) {
    const runs = new Map();
    for (const c of calls) {
      const id = runId(c);
      if (!runs.has(id)) runs.set(id, { id, first: c, calls: [] });
      runs.get(id).calls.push(c);
    }
    const list = [...runs.values()].sort((a, b) => b.first.turn_started_at - a.first.turn_started_at);
    const run = runs.get(chosenRun) || list[0];
    const missing = chosenRun && !runs.has(chosenRun)
      ? "No calls are recorded for the run asked for (runs before the command log began have none, "
        + "or the filters leave them out); showing the latest instead. " : "";
    fillSelect("run", list.map((r) => [r.id, r.first.project + "/" + r.first.item + " · run " + r.first.turn
      + " · " + fmtWhen(r.first.turn_started_at * 1000) + " · " + providerName(r.first.provider)
      + " · " + r.calls.length + " calls"]),
      list.length ? "Choose a run" : "No runs", run ? run.id : "");
    if (run) $("run").value = run.id;
    const box = $("timeline-box").firstElementChild;
    if (!run) {
      $("run-note").textContent = missing;
      box.style.height = "240px";
      draw("c-timeline", "bar", { labels: [], datasets: [{ data: [] }] }, {});
      return;
    }
    const start = run.first.turn_started_at * 1000;
    const cs = [...run.calls].sort((a, b) => a.started_at_ms - b.started_at_ms);
    const last = Math.max(...cs.map((c) => c.ended_at_ms || c.started_at_ms));
    const unit = unitFor(last - start);
    // A call without a duration is drawn as a sliver where it was seen.
    const sliver = (last - start) / unit.size / 400;
    const bars = cs.map((c) => {
      const a = (c.started_at_ms - start) / unit.size;
      return [a, timed(c) ? a + c.duration_ms / unit.size : a + sliver];
    });
    const intervals = cs.filter(timed).map((c) => [c.started_at_ms, c.started_at_ms + c.duration_ms]);
    const inCalls = covered(intervals);
    $("run-note").textContent = missing + cs.length + " calls; " + fmtMs(inCalls) + " in calls and "
      + fmtMs(Math.max(0, last - start - inCalls)) + " between them (the model thinking, or the app's own steps), "
      + "from the run's start to its last call's end"
      + (run.first.issue ? " · issue " + run.first.issue : "");
    box.style.height = Math.max(160, cs.length * 18 + 60) + "px";
    draw("c-timeline", "bar", { labels: cs.map((c, i) => (i + 1) + ". " + clip(c.key, 28)), datasets: [{
      label: "Call", data: bars, borderSkipped: false, minBarLength: 2,
      backgroundColor: cs.map((c) => c.ok === false ? FAILED : c.ok === true && timed(c) ? OK : UNKNOWN),
    }] }, { indexAxis: "y", x: { ticks: unit.ticks, title: { display: true, text: "time from the run's start", color: css("--muted") } },
      tooltip: { callbacks: { title: (ctx) => clip(cs[ctx[0].dataIndex].command, 120),
        label: (ctx) => {
          const c = cs[ctx.dataIndex];
          return [c.tool + " · " + (timed(c) ? fmtMs(c.duration_ms) : "no duration reported")
            + " · " + (c.ok === false ? "failed" : c.ok ? "succeeded" : "result unknown"),
          "at " + fmtMs(c.started_at_ms - start) + " into the run"]
            .concat(c.result ? [clip(c.result.replace(/\s+/g, " "), 120)] : []);
        } } } });
  }

  // ---------- tables ----------
  function sortable(columns, rows, sortState, onSort) {
    const col = columns.find((c) => c[0] === sortState.key) || columns[0];
    const sorted = [...rows].sort((a, b) => {
      const x = col[2](a), y = col[2](b);
      if (x == null || y == null) return x == null ? (y == null ? 0 : 1) : -1;
      const c = typeof x === "number" && typeof y === "number" ? x - y : String(x).localeCompare(String(y));
      return sortState.desc ? -c : c;
    });
    const head = el("tr", {}, columns.map(([key, label, , num]) => el("th", {
      class: "sortable" + (num ? " num" : ""),
      "aria-sort": sortState.key === key ? (sortState.desc ? "descending" : "ascending") : "none",
      onclick: () => onSort({ key, desc: sortState.key === key ? !sortState.desc : num }) },
      label + (sortState.key === key ? (sortState.desc ? " ▾" : " ▴") : ""))));
    return [head, sorted];
  }

  const KEY_COLUMNS = [
    ["key", "Command", (g) => g.key],
    ["calls", "Calls", (g) => g.calls, true],
    ["runs", "Runs", (g) => g.runs, true],
    ["failed", "Failed", (g) => g.failed, true],
    ["total", "Total", (g) => g.total, true],
    ["share", "Share", (g) => g.share, true],
    ["mean", "Average", (g) => g.mean, true],
    ["median", "Median", (g) => g.median, true],
    ["p95", "95th pct", (g) => g.p95, true],
    ["max", "Slowest", (g) => g.max, true],
  ];

  function renderByKey(groups) {
    const [head, sorted] = sortable(KEY_COLUMNS, groups, keySort, (s) => { keySort = s; renderByKey(groups); });
    const num = (v) => el("td", { class: "num" }, v);
    $("by-key").replaceChildren(el("table", { class: "items" }, head, sorted.map((g) => el("tr", {
      class: "row", tabindex: "0", title: "Compare this command across runs",
      onclick: () => { chosenKey = g.key; saveHash(); render(); $("c-over-time").scrollIntoView({ block: "center" }); },
      onkeydown: (e) => { if (e.key === "Enter") e.currentTarget.click(); } },
      el("td", {}, el("code", {}, g.key)),
      num(fmtNum(g.calls)), num(fmtNum(g.runs)),
      num(g.failed == null ? "–" : Math.round(g.failed * 100) + "%"),
      num(fmtMs(g.total)), num(g.share == null ? "–" : (g.share * 100).toFixed(1) + "%"),
      num(fmtMs(g.mean)), num(fmtMs(g.median)), num(fmtMs(g.p95)), num(fmtMs(g.max))))));
  }

  const CALL_COLUMNS = [
    ["started", "Date", (c) => c.started_at_ms],
    ["clock", "Started", (c) => c.started_at_ms % 86400000],
    ["ended", "Ended", (c) => c.ended_at_ms],
    ["duration", "Duration", (c) => c.duration_ms, true],
    ["tool", "Tool", (c) => c.tool],
    ["command", "Command", (c) => c.command],
    ["ok", "Result", (c) => c.ok == null ? null : c.ok ? 1 : 0],
    ["item", "Item", (c) => c.project + "/" + c.item],
    ["run", "Run", (c) => c.turn, true],
    ["provider", "Provider · model", (c) => providerName(c.provider) + (c.model || "")],
  ];

  function renderCalls(calls) {
    const [head, sorted] = sortable(CALL_COLUMNS, calls, callSort, (s) => { callSort = s; renderCalls(calls); });
    const shown = sorted.slice(0, MAX_ROWS);
    const body = [];
    for (const c of shown) {
      const id = runId(c) + "#" + c.started_at_ms + c.command;
      const isOpen = open.has(id);
      body.push(el("tr", { class: "row", tabindex: "0", "aria-expanded": String(isOpen),
        onclick: () => { isOpen ? open.delete(id) : open.add(id); renderCalls(calls); },
        onkeydown: (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); e.currentTarget.click(); } } },
        el("td", {}, (isOpen ? "▾ " : "▸ ") + fmtDate(c.started_at_ms)),
        el("td", {}, fmtClock(c.started_at_ms)),
        el("td", {}, fmtClock(c.ended_at_ms)),
        el("td", { class: "num" }, fmtMs(c.duration_ms)),
        el("td", {}, c.tool),
        el("td", { title: c.command }, el("code", {}, clip(c.command, 110))),
        el("td", {}, c.ok == null ? el("span", { class: "muted" }, "unknown")
          : el("span", { class: c.ok ? "ok" : "bad" }, c.ok ? "ok" : "failed")),
        el("td", {}, c.project + "/" + c.item, c.issue && c.issue.startsWith("https://")
          && el("a", { href: c.issue, target: "_blank", rel: "noopener", class: "pr",
            onclick: (e) => e.stopPropagation() }, "issue")),
        el("td", { class: "num" }, el("a", { href: "#", onclick: (e) => {
          e.preventDefault(); e.stopPropagation(); chosenRun = runId(c); saveHash(); render();
          $("c-timeline").scrollIntoView({ block: "start" });
        } }, c.turn)),
        el("td", { class: "small" }, providerName(c.provider) + (c.model ? " · " + c.model : ""))));
      if (isOpen) {
        body.push(el("tr", { class: "detail" }, el("td", { colspan: CALL_COLUMNS.length },
          el("div", { class: "muted small" }, "Command"),
          el("pre", { class: "out" }, c.command || "(none)"),
          el("div", { class: "muted small" }, "Result" + (c.result && c.result.startsWith("…") ? " (its end)" : "")),
          el("pre", { class: "out" }, c.result || "Not reported"))));
      }
    }
    $("calls").replaceChildren(el("table", { class: "items calls" }, head, body));
    $("count").textContent = (calls.length > MAX_ROWS ? "first " + MAX_ROWS + " of " : "")
      + fmtNum(calls.length) + " matching, of " + fmtNum(data.commands.length);
  }

  // ---------- main ----------
  function render() {
    const calls = data.commands.filter(matches);
    const groups = byKey(calls);
    renderStats(calls, groups);
    renderCharts(calls, groups);
    renderTimeline(calls);
    renderByKey(groups);
    renderCalls(calls);
  }

  async function load() {
    if (document.hidden && lastText) return;
    try {
      const res = await fetch("/commands.json", { cache: "no-store" });
      if (!res.ok) throw new Error(res.status + " " + await res.text());
      const text = await res.text();
      $("error").hidden = true;
      if (text === lastText) return;
      lastText = text;
      data = JSON.parse(text);
      renderFilterOptions();
      render();
    } catch (e) {
      $("error").hidden = false;
      $("error").textContent = "Could not load the commands: " + e.message;
    }
  }

  loadHash();
  bindControls();
  load();
  setInterval(load, 10000);
  document.addEventListener("visibilitychange", load);
})();
