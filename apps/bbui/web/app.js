const $ = (s) => document.querySelector(s);
const invoke = window.__TAURI__.core.invoke;
const canvas = $("#canvas"),
  editor = $("textarea"),
  dialog = $("dialog");
const paths = {
  branch: "M6 3v12m12-6c0 6-12 1-12 8 M9 19a3 3 0 1 1-6 0 3 3 0 1 1 6 0 M21 6a3 3 0 1 1-6 0 3 3 0 1 1 6 0",
  inbox: "M3 13l4-9h10l4 9v7H3z M3 13h5l2 3h4l2-3h5",
  panel: "M3 4h18v16H3z M15 4v16",
  folder: "M2 6h8l2 2h10v12H2z",
};
function icon(key) {
  const el = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  el.setAttribute("viewBox", "0 0 24 24");
  const line = document.createElementNS(el.namespaceURI, "path");
  for (const [k, v] of Object.entries({
    d: paths[key],
    stroke: "currentColor",
    "stroke-width": 1.7,
    fill: "none",
    "stroke-linejoin": "round",
    "stroke-linecap": "round",
  }))
    line.setAttribute(k, v);
  el.append(line);
  return el;
}
function node(tag, text = "", cls = "") {
  const e = document.createElement(tag);
  e.className = cls;
  e.textContent = text;
  return e;
}
function fail(e) {
  $("#error").textContent = String(e);
  $("#error").hidden = false;
}
function click(el, fn) {
  el.onclick = async () => {
    el.disabled = true;
    try {
      await fn();
    } catch (e) {
      fail(e);
    } finally {
      el.disabled = false;
    }
  };
  return el;
}
function button(label, fn, cls = "") {
  return click(node("button", label, cls), fn);
}
let groups = [],
  selected = localStorage.selected || "",
  view = "chat",
  tab = "Changes",
  file = "",
  data = null,
  session = null,
  running = [],
  inbox = [],
  reviews = [],
  refreshing = false,
  revision = 0;
const drafts = new Map();
const model = $("#model"),
  effort = $("#effort");
let defaults = null;
const effortName = (value) => (value === "xhigh" ? "Extra high" : value[0].toUpperCase() + value.slice(1));
function updateEfforts(value) {
  const chosen = defaults.models.find((m) => m.slug === (model.value || defaults.model));
  const levels = chosen?.supported_reasoning_levels || [];
  const configured = defaults.effort;
  const fallback = !chosen || levels.some((level) => level.effort === configured) ? configured : chosen.default_effort;
  effort.dataset.default = fallback || "";
  effort.replaceChildren(new Option(fallback ? effortName(fallback) + " (default)" : "Codex decides effort", ""));
  for (const level of levels) {
    const option = new Option(effortName(level.effort), level.effort);
    option.title = level.description;
    effort.add(option);
  }
  if (levels.some((level) => level.effort === value)) effort.value = value;
  effort.disabled = !levels.length;
}
model.onchange = () => {
  updateEfforts(effort.value);
  localStorage.setItem("model:" + selected, model.value);
  localStorage.setItem("effort:" + selected, effort.value);
};
effort.onchange = () => localStorage.setItem("effort:" + selected, effort.value);
let modelRequest = 0;
async function loadModels(path) {
  const request = ++modelRequest;
  defaults = null;
  model.disabled = effort.disabled = $("#submit").disabled = true;
  model.replaceChildren(new Option("Loading models…", ""));
  effort.replaceChildren(new Option("Loading effort…", ""));
  effort.dataset.default = "";
  try {
    const result = await invoke("models", { path });
    if (request !== modelRequest) return;
    defaults = result;
    const name = result.models.find((m) => m.slug === result.model)?.display_name || result.model;
    model.replaceChildren(new Option(name ? name + " (default)" : "Codex decides model", ""));
    for (const m of result.models) model.add(new Option(m.display_name, m.slug));
    const saved = localStorage.getItem("model:" + path) || "";
    model.value = result.models.some((m) => m.slug === saved) ? saved : "";
    model.disabled = false;
    updateEfforts(saved === model.value ? localStorage.getItem("effort:" + path) : "");
  } catch (error) {
    if (request !== modelRequest) return;
    model.replaceChildren(new Option("Codex decides model", ""));
    effort.replaceChildren(new Option("Codex decides effort", ""));
    fail(error);
  } finally {
    if (request === modelRequest) $("#submit").disabled = false;
  }
}
const trees = () => groups.flatMap((g) => g.trees);
const current = () => trees().find((t) => t.path === selected);
const branch = (t) => t.branch || "Detached HEAD";
const title = (p) =>
  groups.find((g) => g.trees.some((t) => t.path === p))?.name +
  "  /  " +
  branch(trees().find((t) => t.path === p) || {});
function sidebar() {
  const list = $("#repos");
  list.replaceChildren();
  $("#inbox").replaceChildren(
    icon("inbox"),
    node("span", "Inbox", "cut"),
    node("small", inbox.length + reviews.length || ""),
  );
  $("#inbox").classList.toggle("active", view === "inbox");
  for (const group of groups) {
    const row = node("div", "", "row");
    const remove = button("−", async () => {
      await invoke("forget", { repo: group.repo });
      await refresh();
    });
    remove.title = "Remove from sidebar · Keep files";
    row.append(
      icon("folder"),
      node("span", group.name, "cut"),
      remove,
      button("＋", () => newTree(group.repo)),
    );
    row.title = group.repo;
    list.append(row);
    if (group.error) list.append(node("p", group.error));
    for (const t of group.trees) {
      const b = button("", () => select(t.path), "tree" + (t.path === selected && view !== "inbox" ? " active" : ""));
      b.title = t.path;
      b.append(icon("branch"), node("span", branch(t), "cut"));
      if (running.includes(t.path)) b.append(node("span", "●", "busy"));
      else if (t.dirty) b.append(node("small", "●"));
      list.append(b);
    }
  }
  $("#new").disabled = !groups.length;
}
function empty(symbol, label, text) {
  const box = node("div", "", "empty");
  box.append(icon(symbol), node("h1", label), node("p", text));
  canvas.replaceChildren(box);
  return box;
}
function layout() {
  const active = !!current() && view !== "inbox";
  $("#heading").textContent = active ? file || title(selected) : view === "inbox" ? "Inbox" : "bbui";
  $("#back").hidden = view !== "diff";
  $("#rex").hidden = $("#toggle").hidden = !active;
  $("article").hidden = !active || localStorage.hide === "true";
  $("#composer").hidden = !active || view !== "chat";
  canvas.classList.toggle("patch", view === "diff");
  sidebar();
}
function render() {
  if (view === "diff") return;
  if (view === "inbox") {
    canvas.replaceChildren(node("h1", "Inbox"), node("p", "Open findings, latest replies and errors across worktrees"));
    for (const item of [...reviews, ...inbox]) {
      const b = button(
        "",
        () => {
          if (item.review) {
            tab = "Review";
            localStorage.hide = "false";
          }
          return select(item.path);
        },
        "entry",
      );
      b.append(node("b", title(item.path)), node("p", item.preview, item.failed ? "minus" : ""));
      canvas.append(b);
    }
    if (!inbox.length && !reviews.length)
      empty("inbox", "Inbox is empty", "Open findings and agent replies will appear here.");
    return;
  }
  if (!current()) {
    empty(
      "folder",
      "Open a repository",
      "Choose a trusted local Git repository to see its worktrees, changes and reviews.",
    ).append(button("Add repository…", add, "primary"));
    return;
  }
  const follow = canvas.scrollHeight - canvas.scrollTop - canvas.clientHeight < 70;
  canvas.replaceChildren();
  if (!session?.messages.length)
    empty("branch", branch(current()), "Start a conversation here. Codex can read and edit files in this worktree.");
  for (const msg of session?.messages || []) {
    const m = node("div", msg.text, "message " + msg.role);
    m.prepend(node("b", msg.role === "user" ? "You" : "Codex"));
    canvas.append(m);
  }
  if (session?.error) canvas.append(node("p", session.error, "minus"));
  if (session?.running) canvas.append(node("p", "Codex is working…", "busy"));
  $("#submit").textContent = session?.running ? "Stop ■" : "Send ↑";
  editor.disabled = !!session?.running;
  editor.required = !session?.running;
  if (follow) canvas.scrollTop = canvas.scrollHeight;
}
async function poll() {
  const path = selected,
    seq = ++revision;
  const result = await invoke("activity", { selected: path });
  if (seq !== revision || selected !== path) return;
  const changed = JSON.stringify(session) !== JSON.stringify(result.session);
  const finished = session?.running && !result.session?.running;
  const update = JSON.stringify([running, inbox]) !== JSON.stringify([result.running, result.inbox]);
  ({ running, inbox, session } = result);
  if (update) sidebar();
  if (changed || (update && view === "inbox")) render();
  if (finished) await inspect();
}
async function showDiff(p) {
  const path = selected;
  file = p;
  view = "diff";
  layout();
  inspector();
  canvas.replaceChildren(node("p", "Loading…"));
  const patch = await invoke("diff", { path, file: p }).catch((e) => String(e));
  if (selected !== path || file !== p) return;
  const pre = node("pre");
  for (const line of patch.split("\n"))
    pre.append(
      node(
        "div",
        line,
        line.startsWith("+") ? "plus" : line.startsWith("-") ? "minus" : line.startsWith("@@") ? "hunk" : "",
      ),
    );
  canvas.replaceChildren(pre);
  canvas.scrollTop = 0;
}
function inspector() {
  const items = $("#items");
  $("nav").replaceChildren(
    ...["Changes", "Review", "ADRs"].map((t) =>
      button(
        t,
        () => {
          tab = t;
          inspector();
        },
        tab === t ? "active" : "",
      ),
    ),
  );
  items.replaceChildren();
  if (!data) {
    items.append(node("p", "Loading…"));
    return;
  }
  if (data.error) items.append(node("p", data.error));
  if (tab === "Changes")
    for (const f of data.files) {
      const b = button("", () => showDiff(f.path), "file" + (file === f.path ? " active" : ""));
      b.append(node("small", f.status), node("span", f.path, "cut"));
      b.title = f.path;
      items.append(b);
    }
  if (tab === "Review")
    for (const f of data.findings) {
      const card = node("div", "", "card");
      card.append(node("small", f.mark), node("strong", f.title), node("p", f.body));
      if (f.file) card.append(button(f.file + (f.line ? " · " + f.line : ""), () => showDiff(f.file)));
      const actions = node("footer");
      const path = selected,
        scope = data.scope;
      for (const [label, mark] of [
        ["Queue", "queued"],
        ["Dismiss", "dismissed"],
        ["Clear", "clear"],
      ]) {
        if (mark !== f.mark)
          actions.append(
            button(label, async () => {
              await invoke("decide", { path, scope, id: f.id, mark });
              await inspect();
            }),
          );
      }
      card.append(actions);
      items.append(card);
    }
  if (tab === "ADRs")
    for (const d of data.decisions) {
      const card = node("div", d.title, "card");
      card.prepend(node("small", d.status));
      items.append(card);
    }
  if (!items.children.length)
    items.append(
      node(
        "p",
        {
          Changes: "No changes in this comparison.",
          Review: "No findings for this comparison. Run a review in bb to see results here.",
          ADRs: "No matching decisions.",
        }[tab],
      ),
    );
}
let inspection = 0;
async function inspect() {
  const path = selected,
    id = ++inspection;
  if (!current()) return;
  const result = await invoke("inspect", { path }).catch((e) => ({
    error: String(e),
    files: [],
    findings: [],
    decisions: [],
  }));
  if (path !== selected || id !== inspection) return;
  data = result;
  inspector();
}
async function select(path) {
  drafts.set(selected, editor.value);
  localStorage.selected = selected = path;
  if (path) loadModels(path);
  editor.value = drafts.get(path) || "";
  view = "chat";
  file = "";
  session = null;
  data = null;
  layout();
  render();
  inspector();
  await Promise.all([poll(), inspect()]);
}
async function refresh(reloadModels = false) {
  if (refreshing) return refreshing.then(() => refresh(reloadModels));
  let done;
  refreshing = new Promise((resolve) => {
    done = resolve;
  });
  try {
    groups = await invoke("catalog");
    reviews = [];
    if (!current()) await select(trees()[0]?.path || "");
    else {
      if (!defaults || reloadModels) loadModels(selected);
      layout();
      await Promise.all([poll(), inspect()]);
      if (view === "inbox") await loadReviews();
      if (view === "diff") await showDiff(file);
    }
  } finally {
    done();
    refreshing = false;
  }
}
async function add() {
  await invoke("register");
  await refresh();
}
function newTree(repo) {
  if (!groups.length) return add();
  $("#create select").replaceChildren(...groups.map((g) => new Option(g.name, g.repo)));
  $("#create select").value =
    repo || groups.find((g) => g.trees.some((t) => t.path === selected))?.repo || groups[0].repo;
  $("input").value = "";
  dialog.showModal();
  $("input").focus();
}
$("#create").onsubmit = async (e) => {
  e.preventDefault();
  const branch = $("input").value,
    repo = $("#create select").value;
  dialog.close();
  try {
    const path = await invoke("create", { repo, branch });
    await refresh();
    await select(path);
  } catch (err) {
    fail(err);
  }
};
$("#composer").onsubmit = async (e) => {
  e.preventDefault();
  const path = selected,
    prompt = editor.value;
  $("#submit").disabled = true;
  try {
    if (session?.running) await invoke("stop", { path });
    else {
      await invoke("send", {
        path,
        prompt,
        model: model.value || defaults?.model || "",
        effort: effort.value || effort.dataset.default || "",
      });
      drafts.delete(path);
      if (path === selected && editor.value === prompt) editor.value = "";
    }
    await poll();
  } catch (err) {
    fail(err);
  } finally {
    if (path === selected) $("#submit").disabled = false;
  }
};
$("#toggle").append(icon("panel"));
click($("#toggle"), () => {
  localStorage.hide = String(!$("article").hidden);
  layout();
});
click($("#add"), add);
click($("#refresh"), () => refresh(true));
click($("#new"), () => newTree());
click($("#cancel"), () => dialog.close());
click($("#error"), () => {
  $("#error").hidden = true;
});
async function loadReviews() {
  const entries = await invoke("reviews");
  if (view !== "inbox") return;
  reviews = entries;
  sidebar();
  render();
}
click($("#inbox"), async () => {
  view = "inbox";
  file = "";
  layout();
  render();
  await loadReviews();
});
click($("#back"), () => {
  view = "chat";
  file = "";
  layout();
  render();
  inspector();
});
click($("#rex"), () => invoke("rex", { path: selected }));
document.addEventListener("keydown", (e) => {
  if (dialog.open) return;
  if (e.key === "Escape" && view === "diff") $("#back").click();
  if (!e.metaKey) return;
  const control = { n: "#new", r: "#refresh", i: "#toggle", Enter: "#submit" }[e.key];
  if (control) {
    e.preventDefault();
    if (!$(control).closest("[hidden]")) $(control).click();
  }
});
layout();
refresh().catch(fail);
setInterval(() => poll().catch(fail), 1200);
window.addEventListener("focus", () => refresh().catch(fail));
