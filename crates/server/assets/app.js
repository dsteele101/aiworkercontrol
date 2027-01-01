// AI Worker Control: the sidebar, the theme, the live refresh, forms sent
// without a reload, settings saved as they change, notices and the dashboard's inspector and filters.
// Every page works without it; this only makes them nicer to use.
(() => {
  const root = document.documentElement;
  const store = {
    get(key) { try { return localStorage.getItem(key); } catch (_) { return null; } },
    set(key, value) {
      try { value == null ? localStorage.removeItem(key) : localStorage.setItem(key, value); } catch (_) { /* private mode */ }
    },
  };
  const session = {
    get(key) { try { return JSON.parse(sessionStorage.getItem(key)); } catch (_) { return null; } },
    set(key, value) { try { sessionStorage.setItem(key, JSON.stringify(value)); } catch (_) { /* private mode */ } },
  };

  // ---------- Sidebar and theme ----------
  function toggleTheme() {
    const dark = root.dataset.theme
      ? root.dataset.theme === "dark"
      : matchMedia("(prefers-color-scheme: dark)").matches;
    root.dataset.theme = dark ? "light" : "dark";
    store.set("theme", root.dataset.theme);
    // The history charts take their colors when drawn.
    if (window.Chart) location.reload();
  }

  document.addEventListener("click", (e) => {
    const button = e.target.closest("[data-action]");
    if (button) {
      const action = button.dataset.action;
      if (action === "nav") {
        // Narrow windows slide the sidebar over the page; wide ones shrink
        // it to an icon rail, and remember that.
        if (matchMedia("(max-width: 860px)").matches) {
          root.classList.toggle("nav-open");
        } else {
          store.set("nav", root.classList.toggle("nav-collapsed") ? "collapsed" : null);
        }
      } else if (action === "theme") {
        toggleTheme();
      } else if (action === "dismiss") {
        button.closest(".toast")?.remove();
      }
      return;
    }
    // A click outside the slide-over sidebar closes it.
    if (root.classList.contains("nav-open") && !e.target.closest(".side")) {
      root.classList.remove("nav-open");
    }
    // A click outside an open menu closes it, so only one is open.
    for (const menu of document.querySelectorAll("details.menu[open]")) {
      if (!menu.contains(e.target) || e.target.closest("a[download]")) menu.removeAttribute("open");
    }
  });

  // ---------- Dashboard: filters ----------
  const search = document.getElementById("q");
  const toggles = () => document.querySelectorAll(".qwrap input.t");

  function applySearch() {
    if (!search) return;
    const words = search.value.toLowerCase().split(/\s+/).filter(Boolean);
    for (const row of document.querySelectorAll(".qrow")) {
      const text = row.dataset.text || "";
      row.classList.toggle("nomatch", !words.every((w) => text.includes(w)));
    }
  }

  function projectLabel() {
    const label = document.getElementById("pf-label");
    if (!label) return;
    const chosen = [...document.querySelectorAll(".qwrap input.pf:checked")].map((i) => i.dataset.name);
    label.textContent = chosen.length === 0 ? "All" : chosen.length === 1 ? chosen[0] : `${chosen.length} projects`;
  }

  // The toggles live outside the refreshed section, but a form post redraws
  // the page; keep them for the tab's session so they survive it.
  function restoreToggles() {
    const saved = session.get("toggles") || {};
    for (const input of toggles()) {
      if (input.id in saved) input.checked = saved[input.id];
    }
  }
  restoreToggles();
  document.addEventListener("change", (e) => {
    if (!e.target.matches(".qwrap input.t")) return;
    const state = {};
    for (const input of toggles()) state[input.id] = input.checked;
    session.set("toggles", state);
    projectLabel();
  });
  projectLabel();

  // Flips a toggle as its label would, but without the label focusing the
  // hidden checkbox, which scrolls the page up to where it sits.
  function flip(input) {
    input.checked = !input.checked;
    input.dispatchEvent(new Event("change", { bubbles: true }));
  }

  // Flips a toggle that shows or hides part of `box`, easing the box's
  // height between the two. When it shrinks, what is leaving stays in view
  // until the box has closed over it; when it grows, the rows that `fresh`
  // matches fade in.
  function flipAnimated(input, box, fresh) {
    const from = box.getBoundingClientRect().height;
    flip(input);
    const to = box.getBoundingClientRect().height;
    if (from === to || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const shrinking = to < from;
    if (shrinking) input.checked = !input.checked;
    box.dataset.animating = "";
    if (!shrinking) for (const row of box.querySelectorAll(fresh)) row.classList.add("fresh");
    Object.assign(box.style, { height: `${from}px`, overflow: "hidden" });
    box.getBoundingClientRect();
    Object.assign(box.style, { transition: "height .26s cubic-bezier(.2, .8, .2, 1)", height: `${to}px` });
    let finished = false;
    const done = () => {
      if (finished) return;
      finished = true;
      if (shrinking) input.checked = !input.checked;
      box.removeAttribute("style");
      for (const row of box.querySelectorAll(".fresh")) row.classList.remove("fresh");
      delete box.dataset.animating;
    };
    box.addEventListener("transitionend", done, { once: true });
    setTimeout(done, 400);
  }

  document.addEventListener("click", (e) => {
    const label = e.target.closest("label[for]");
    const input = label && document.getElementById(label.htmlFor);
    if (!input || !input.matches(".qwrap input.t")) return;
    e.preventDefault();
    // "More" and "Show fewer" (m-), and a group's header (g-), resize
    // their group's rows.
    const group = /^[mg]-(.+)$/.exec(input.id);
    const box = group && document.querySelector(`#grp-${group[1]} .rows`);
    if (box) flipAnimated(input, box, group[0].startsWith("m-") ? ".extra" : ".qrow"); else flip(input);
  });

  if (search) {
    search.value = sessionStorage.getItem("search") || "";
    search.addEventListener("input", () => {
      try { sessionStorage.setItem("search", search.value); } catch (_) { /* private mode */ }
      applySearch();
    });
    applySearch();
  }

  // ---------- Dashboard: the inspector ----------
  function markSelected() {
    const item = new URLSearchParams(location.search).get("item");
    for (const row of document.querySelectorAll(".qrow")) {
      const link = row.querySelector("a.open");
      const rowItem = link && new URL(link.href).searchParams.get("item");
      row.classList.toggle("sel", item != null && rowItem === item);
    }
  }

  // Slides the drawer out, then empties it.
  function close(inspector) {
    if (!inspector.classList.contains("open")) return;
    const done = () => {
      inspector.classList.remove("open", "closing", "swap");
      inspector.replaceChildren();
    };
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return done();
    inspector.classList.add("closing");
    inspector.addEventListener("animationend", done, { once: true });
    // In case the animation never runs, such as in a hidden tab.
    setTimeout(done, 400);
  }

  async function inspect(href, push) {
    const inspector = document.getElementById("inspector");
    if (!inspector) return false;
    const url = new URL(href, location.href);
    if (!url.searchParams.get("item")) {
      close(inspector);
    } else {
      let doc;
      try {
        const res = await fetch(url, { cache: "no-store" });
        if (!res.ok) return false;
        doc = new DOMParser().parseFromString(await res.text(), "text/html");
      } catch (_) {
        return false;
      }
      const next = doc.getElementById("inspector");
      if (!next) return false;
      if (inspector.matches(".open:not(.closing)")) next.classList.add("swap");
      inspector.replaceWith(next);
    }
    if (push) history.pushState(null, "", url.pathname + url.search);
    markSelected();
    return true;
  }

  document.addEventListener("click", async (e) => {
    const link = e.target.closest("a[data-inspect]");
    if (!link || e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
    if (!document.getElementById("inspector")) return;
    e.preventDefault();
    // Clicking the item already open closes it.
    const item = new URL(link.href).searchParams.get("item");
    const open = document.querySelector(".inspector.open:not(.closing)");
    if (item && open && item === new URLSearchParams(location.search).get("item")) {
      inspect("/", true);
      return;
    }
    if (!(await inspect(link.href, true))) location.href = link.href;
  });
  document.addEventListener("keydown", (e) => {
    const open = document.querySelector(".inspector.open");
    const typing = e.target instanceof Element && e.target.matches("input, select, textarea");
    if (e.key === "Escape" && open && !typing) inspect("/", true);
  });
  window.addEventListener("popstate", () => {
    if (document.getElementById("inspector")) inspect(location.href, false);
  });

  // ---------- Live refresh ----------
  // Every two seconds while the tab is visible, fetches the page again and
  // swaps in each data-live section whose content changed. A section is left
  // alone while a field in it has focus or a menu in it is open, so nothing
  // is replaced under the user's hands.
  // Counts pages drawn by a form sent in place, so a refresh that started
  // before one does not put older content back.
  let redraws = 0;
  if (document.body.hasAttribute("data-refresh")) {
    async function refresh() {
      if (document.hidden) return;
      const url = new URL(location.href);
      url.searchParams.set("live", "1");
      const started = redraws;
      let doc;
      try {
        const res = await fetch(url, { cache: "no-store" });
        if (!res.ok) return;
        doc = new DOMParser().parseFromString(await res.text(), "text/html");
      } catch (_) {
        return;
      }
      if (redraws !== started) return;
      for (const section of document.querySelectorAll("[data-live]")) {
        const next = doc.getElementById(section.id);
        const busy = section.querySelector("details[open], [data-animating]") ||
          (section.contains(document.activeElement) &&
            document.activeElement.matches("input, select, textarea"));
        // Compared with what the server last sent, since the filters mark
        // rows here.
        if (next && !busy && next.innerHTML !== (section.served ?? section.innerHTML)) {
          section.innerHTML = next.innerHTML;
          section.served = next.innerHTML;
        }
      }
      applySearch();
      markSelected();
    }
    setInterval(refresh, 2000);
    document.addEventListener("visibilitychange", refresh);
  }

  // ---------- Notices ----------
  // Each closes itself when its animation ends (see .toast in app.css).
  document.addEventListener("animationend", (e) => {
    if (e.animationName === "toast" && e.target.matches(".toast")) e.target.remove();
  });

  function showToasts(nodes) {
    const box = document.getElementById("toasts");
    if (!box) return;
    for (const node of nodes) box.append(document.importNode(node, true));
  }

  function errorToast(text) {
    const toast = document.createElement("div");
    toast.className = "toast error";
    toast.setAttribute("role", "alert");
    const body = document.createElement("div");
    body.textContent = text;
    toast.append(body);
    showToasts([toast]);
  }

  // Notices carried over from a form whose answer was another page.
  const carried = session.get("toasts");
  if (carried) {
    session.set("toasts", null);
    const box = document.createElement("div");
    box.innerHTML = carried.join("");
    showToasts(box.children);
  }

  // ---------- Forms sent in place ----------
  // A form posts in the background and its page is redrawn where it stands,
  // keeping the scroll position, the filters and the open item. When the
  // answer is an error nothing is redrawn, so what was typed stays to be
  // fixed. Without scripts, forms post and the page reloads as usual.
  function redraw(doc) {
    const main = document.querySelector("main.content");
    const next = doc.querySelector("main.content");
    if (!main || !next) return;
    const open = document.querySelector(".inspector.open:not(.closing)");
    const inspector = next.querySelector(".inspector.open");
    if (open && inspector) inspector.classList.add("swap");
    main.replaceChildren(...[...next.childNodes].map((n) => document.importNode(n, true)));
    redraws++;
    // Scripts put in by replaceChildren do not run; these must, to wire up
    // what they drive.
    const loaded = [];
    for (const old of main.querySelectorAll("script")) {
      const script = document.createElement("script");
      for (const { name, value } of old.attributes) script.setAttribute(name, value);
      script.textContent = old.textContent;
      script.async = false;
      if (script.src) loaded.push(new Promise((done) => { script.onload = script.onerror = done; }));
      old.replaceWith(script);
    }
    restoreToggles();
    projectLabel();
    applySearch();
    markSelected();
    return Promise.all(loaded);
  }

  async function page(url) {
    const res = await fetch(url, { cache: "no-store" });
    if (!res.ok) throw new Error(res.statusText);
    return new DOMParser().parseFromString(await res.text(), "text/html");
  }

  // `saving` is the body of an auto-saved form, redrawn around what the user
  // has done since sending it.
  async function send(action, body, saving) {
    const res = await fetch(action, {
      method: "POST",
      body,
      cache: "no-store",
      // A save must outlast a click on a link to another page.
      keepalive: Boolean(saving),
    });
    if (!res.ok) {
      errorToast((await res.text()).trim() || `${res.status} ${res.statusText}`);
      return;
    }
    const doc = new DOMParser().parseFromString(await res.text(), "text/html");
    const toasts = [...(doc.getElementById("toasts")?.children ?? [])];
    const to = new URL(res.url);
    if (to.pathname !== location.pathname) {
      // Another page: go there, taking its notices along.
      session.set("toasts", toasts.map((t) => t.outerHTML));
      location.assign(res.url);
      return;
    }
    if (!toasts.some((t) => t.classList.contains("error"))) {
      // The answer is this page without its query, such as the open item;
      // fetch it as it is shown.
      const next = to.search === location.search ? doc : await page(location.href);
      if (saving) await redrawKeeping(next, action, saving);
      else redraw(next);
    }
    showToasts(toasts);
  }

  // ---------- Settings saved as they change ----------
  // A change to a field of a data-autosave form saves that form.
  document.addEventListener("change", (e) => {
    const form = e.target.closest("form[data-autosave]");
    if (!form) return;
    delete e.target.dataset.carried;
    form.requestSubmit();
  });
  // A field redrawn while being edited gets no change event of its own.
  document.addEventListener("focusout", (e) => {
    if (!e.target.dataset?.carried) return;
    delete e.target.dataset.carried;
    e.target.form?.requestSubmit();
  });

  // Redrawing under a held button would lose the click.
  let released = Promise.resolve();
  let release = () => {};
  document.addEventListener("pointerdown", () => {
    release();
    released = new Promise((done) => { release = done; });
  }, true);
  for (const type of ["pointerup", "pointercancel", "dragend"]) {
    // After the click that follows it.
    document.addEventListener(type, () => setTimeout(release), true);
  }

  // Names a form, and a control in it, the same way before and after a redraw.
  const formKey = (action, provider) => `${new URL(action, location.href).pathname} ${provider ?? ""}`;
  const keyOfForm = (form) => formKey(form.action, form.querySelector('input[type="hidden"][name="provider"]')?.value);
  const controlKey = (el) => [
    el.form && keyOfForm(el.form),
    el.name || el.getAttribute("aria-label") || el.textContent,
    el.closest(".range")?.dataset.warn,
  ].join(" ");
  const edited = (el) => {
    if (el.type === "checkbox") return el.checked !== el.defaultChecked;
    if (el.tagName === "SELECT") {
      const first = [...el.options].find((o) => o.defaultSelected) ?? el.options[0];
      return el.value !== first?.value;
    }
    return el.value !== el.defaultValue;
  };

  // Redraws, keeping the open sections, the focus and any edit not in `sent`.
  async function redrawKeeping(doc, action, sent) {
    await released;
    const main = document.querySelector("main.content");
    const open = [...main.querySelectorAll("details")].map((d) => d.open);
    const saved = formKey(action, sent.get("provider"));
    const kept = new Map();
    for (const el of main.querySelectorAll("form[data-autosave] :is(input, select, textarea)")) {
      if (el.type === "hidden" || el.name.startsWith("fallback") || !edited(el)) continue;
      const wasSent = el.type === "checkbox" ? el.checked === sent.has(el.name) : el.value === sent.get(el.name)?.replaceAll("\r\n", "\n");
      if (keyOfForm(el.form) === saved && wasSent) continue;
      kept.set(controlKey(el), { value: el.value, checked: el.checked });
    }
    const active = main.contains(document.activeElement) ? document.activeElement : null;
    const focus = active && { key: controlKey(active), start: active.selectionStart, end: active.selectionEnd };

    await redraw(doc);
    main.querySelectorAll("details").forEach((d, i) => { d.open = open[i] ?? d.open; });
    for (const el of main.querySelectorAll("input, select, textarea, button")) {
      const key = controlKey(el);
      const edit = el.type !== "hidden" && kept.get(key);
      if (edit) {
        if (el.type === "checkbox") el.checked = edit.checked;
        else el.value = edit.value;
        el.dataset.carried = "true";
        el.dispatchEvent(new Event("input", { bubbles: true }));
      }
      if (focus && key === focus.key) {
        el.focus({ preventScroll: true });
        if (focus.start != null) el.setSelectionRange(focus.start, focus.end);
      }
    }
  }

  // Saves go one at a time, in the order the changes were made.
  let saves = Promise.resolve();
  let queued = null;
  function autosave(form) {
    const action = form.action;
    const body = new URLSearchParams(new FormData(form));
    const key = `${action}?${body}`;
    // Enter in a field both changes it and submits the form.
    if (key === queued) return;
    queued = key;
    saves = saves.then(async () => {
      try {
        await send(action, body, body);
      } catch (err) {
        errorToast(`Could not reach AI Worker Control: ${err.message}`);
      } finally {
        if (queued === key) queued = null;
      }
    });
  }

  document.addEventListener("submit", async (e) => {
    const form = e.target;
    if (e.defaultPrevented || form.method !== "post") return;
    e.preventDefault();
    if (form.hasAttribute("data-autosave")) return autosave(form);
    if (form.getAttribute("aria-busy")) return;
    form.setAttribute("aria-busy", "true");
    const submitter = e.submitter;
    const action = submitter?.hasAttribute("formaction") ? submitter.formAction : form.action;
    try {
      await send(action, new URLSearchParams(new FormData(form, submitter)));
    } catch (err) {
      // Not posted again: the change may already have been made.
      errorToast(`Could not reach AI Worker Control: ${err.message}`);
    } finally {
      form.removeAttribute("aria-busy");
    }
  });
})();
