import { invoke } from "@tauri-apps/api/core";
import { ArrowUpRight, ChevronLeft, Folder, GitBranch, Inbox, Minus, PanelRight, Plus, RefreshCw } from "lucide-react";
import { Fragment, useCallback, useEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import Chat from "./Chat";
import { Inspector, type Inspection, type InspectorTab } from "./Inspector";
import { Button } from "./components/ui/button";

type Tree = { path: string; branch?: string; dirty: boolean };
type Repository = { name: string; repo: string; trees: Tree[]; error?: string };
type InboxEntry = { path: string; preview: string; review?: boolean; failed?: boolean; conversation?: string };
type Activity = { running: string[]; inbox: InboxEntry[] };

function branchName(tree: Tree) {
  return tree.branch || "Detached HEAD";
}

function Empty({
  icon,
  title,
  text,
  children,
}: {
  icon: ReactNode;
  title: string;
  text: string;
  children?: ReactNode;
}) {
  return (
    <div className="empty">
      {icon}
      <h1>{title}</h1>
      <p>{text}</p>
      {children}
    </div>
  );
}

export default function App() {
  const [groups, setGroups] = useState<Repository[]>([]);
  const [selected, setSelected] = useState(() => localStorage.getItem("selected") || "");
  const [visited, setVisited] = useState<string[]>([]);
  const [inboxOpen, setInboxOpen] = useState(false);
  const [file, setFile] = useState("");
  const [patch, setPatch] = useState<string | null>(null);
  const [tab, setTab] = useState<InspectorTab>("Changes");
  const [data, setData] = useState<{ path: string; value: Inspection } | null>(null);
  const [hidden, setHidden] = useState(() => localStorage.getItem("hide") === "true");
  const [error, setError] = useState("");
  const [activity, setActivity] = useState<Activity>({ running: [], inbox: [] });
  const [reviews, setReviews] = useState<InboxEntry[]>([]);
  const [revision, setRevision] = useState(0);
  const [inspectionRevision, setInspectionRevision] = useState(0);
  const [modelRevision, setModelRevision] = useState(0);
  const [requestedConversation, setRequestedConversation] = useState<{ path: string; id: string; revision: number }>();
  const [repo, setRepo] = useState("");
  const [branch, setBranch] = useState("");
  const [changingRepo, setChangingRepo] = useState(false);
  const [openingRex, setOpeningRex] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const branchInput = useRef<HTMLInputElement>(null);
  const catalogQueue = useRef<Promise<void>>(Promise.resolve());
  const activityRequest = useRef(0);
  const running = useRef<string[]>([]);

  const trees = groups.flatMap((group) => group.trees);
  const current = trees.find((tree) => tree.path === selected);
  const path = current?.path || "";
  const active = Boolean(current) && !inboxOpen;
  const entries = [...reviews, ...activity.inbox];

  function title(path: string) {
    const group = groups.find((group) => group.trees.some((tree) => tree.path === path));
    const tree = group?.trees.find((tree) => tree.path === path);
    return tree && group ? `${group.name}  /  ${branchName(tree)}` : path;
  }

  const updateActivity = useCallback(async () => {
    const request = ++activityRequest.current;
    try {
      const result = await invoke<Activity>("activity", { selected: "" });
      if (request !== activityRequest.current) return;
      if (running.current.some((path) => !result.running.includes(path))) {
        setInspectionRevision((previous) => previous + 1);
      }
      running.current = result.running;
      setActivity(result);
    } catch (error) {
      if (request === activityRequest.current) setError(String(error));
    }
  }, []);

  const refresh = useCallback(
    (reloadModels = false) => {
      const request = catalogQueue.current.then(async () => {
        const catalog = await invoke<Repository[]>("catalog");
        const trees = catalog.flatMap((group) => group.trees);
        setGroups(catalog);
        setSelected((previous) => (trees.some((tree) => tree.path === previous) ? previous : trees[0]?.path || ""));
        setRevision((previous) => previous + 1);
        if (reloadModels) setModelRevision((previous) => previous + 1);
        void updateActivity();
      });
      catalogQueue.current = request.catch((error) => setError(String(error)));
      return catalogQueue.current;
    },
    [updateActivity],
  );

  useEffect(() => {
    void refresh();
    const focus = () => void refresh();
    window.addEventListener("focus", focus);
    const timer = window.setInterval(updateActivity, 1200);
    return () => {
      window.removeEventListener("focus", focus);
      window.clearInterval(timer);
      activityRequest.current += 1;
    };
  }, [refresh, updateActivity]);

  useEffect(() => {
    localStorage.setItem("selected", selected);
    if (selected) setVisited((paths) => (paths.includes(selected) ? paths : [...paths, selected]));
    setFile("");
  }, [selected]);

  useEffect(() => {
    if (!path) return;
    let live = true;
    invoke<Inspection>("inspect", { path })
      .catch((error): Inspection => ({ error: String(error), scope: "", files: [], findings: [], decisions: [] }))
      .then((value) => {
        if (live) setData({ path, value });
      });
    return () => {
      live = false;
    };
  }, [path, revision, inspectionRevision]);

  useEffect(() => {
    if (!path || !file) return;
    let live = true;
    setPatch(null);
    invoke<string>("diff", { path, file })
      .catch(String)
      .then((patch) => {
        if (live) setPatch(patch);
      });
    return () => {
      live = false;
    };
  }, [path, file, revision]);

  useEffect(() => {
    if (!inboxOpen) return;
    let live = true;
    invoke<InboxEntry[]>("reviews")
      .then((reviews) => {
        if (live) setReviews(reviews);
      })
      .catch((error) => {
        if (live) setError(String(error));
      });
    return () => {
      live = false;
    };
  }, [inboxOpen, revision]);

  async function changeRepository(action: () => Promise<void>) {
    if (changingRepo) return;
    setChangingRepo(true);
    try {
      await action();
    } catch (error) {
      setError(String(error));
    } finally {
      setChangingRepo(false);
    }
  }

  function add() {
    void changeRepository(async () => {
      await invoke("register");
      await refresh();
    });
  }

  function select(path: string) {
    setSelected(path);
    setInboxOpen(false);
    setFile("");
  }

  function openEntry(entry: InboxEntry) {
    if (entry.review) {
      setTab("Review");
      localStorage.setItem("hide", "false");
      setHidden(false);
    }
    const id = entry.conversation;
    if (id) {
      setRequestedConversation((previous) => ({ path: entry.path, id, revision: (previous?.revision || 0) + 1 }));
    }
    select(entry.path);
  }

  const newTree = useCallback(
    (repository?: string) => {
      if (!groups.length || changingRepo) return;
      setRepo(
        repository ||
          groups.find((group) => group.trees.some((tree) => tree.path === selected))?.repo ||
          groups[0].repo,
      );
      setBranch("");
      dialog.current?.showModal();
      branchInput.current?.focus();
    },
    [groups, selected, changingRepo],
  );

  function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    dialog.current?.close();
    void changeRepository(async () => {
      const created = await invoke<string>("create", { repo, branch });
      await refresh();
      select(created);
    });
  }

  async function openRex() {
    setOpeningRex(true);
    try {
      await invoke("rex", { path });
    } catch (error) {
      setError(String(error));
    } finally {
      setOpeningRex(false);
    }
  }

  const toggleInspector = useCallback(() => {
    const next = localStorage.getItem("hide") !== "true";
    localStorage.setItem("hide", String(next));
    setHidden(next);
  }, []);

  useEffect(() => {
    const shortcut = (event: KeyboardEvent) => {
      if (dialog.current?.open) return;
      if (event.key === "Escape" && file) setFile("");
      if (!event.metaKey) return;
      switch (event.key.toLowerCase()) {
        case "n":
          event.preventDefault();
          newTree();
          break;
        case "r":
          event.preventDefault();
          void refresh(true);
          break;
        case "i":
          event.preventDefault();
          if (active) toggleInspector();
          break;
      }
    };
    document.addEventListener("keydown", shortcut);
    return () => document.removeEventListener("keydown", shortcut);
  }, [active, file, newTree, refresh, toggleInspector]);

  const refreshInspector = useCallback(() => setInspectionRevision((previous) => previous + 1), []);
  const onActivityChange = useCallback(() => {
    void updateActivity();
    refreshInspector();
  }, [updateActivity, refreshInspector]);

  return (
    <>
      <aside>
        <header data-tauri-drag-region>
          <Button
            id="new"
            title="New worktree (⌘N)"
            aria-label="New worktree"
            disabled={!groups.length || changingRepo}
            onClick={() => newTree()}
          >
            <Plus />
          </Button>
        </header>
        <Button
          id="inbox"
          className={inboxOpen ? "active" : ""}
          onClick={() => {
            setInboxOpen(true);
            setFile("");
          }}
        >
          <Inbox />
          <span className="cut">Inbox</span>
          {entries.length > 0 && <small>{entries.length}</small>}
        </Button>
        <section id="repos" aria-label="Repositories">
          {groups.map((group) => (
            <Fragment key={group.repo}>
              <div className="row" title={group.repo}>
                <Folder />
                <span className="cut">{group.name}</span>
                <Button
                  title="Remove from sidebar · Keep files"
                  aria-label={`Remove ${group.name} from sidebar`}
                  disabled={changingRepo}
                  onClick={() =>
                    void changeRepository(async () => {
                      await invoke("forget", { repo: group.repo });
                      await refresh();
                    })
                  }
                >
                  <Minus />
                </Button>
                <Button
                  title="New worktree"
                  aria-label={`Create worktree in ${group.name}`}
                  disabled={changingRepo}
                  onClick={() => newTree(group.repo)}
                >
                  <Plus />
                </Button>
              </div>
              {group.error && <p>{group.error}</p>}
              {group.trees.map((tree) => (
                <Button
                  key={tree.path}
                  title={tree.path}
                  className={tree.path === path && !inboxOpen ? "tree active" : "tree"}
                  onClick={() => select(tree.path)}
                >
                  <GitBranch />
                  <span className="cut">{branchName(tree)}</span>
                  {activity.running.includes(tree.path) ? (
                    <span className="busy" title="Codex is working">
                      ●
                    </span>
                  ) : (
                    tree.dirty && <small title="Local changes">●</small>
                  )}
                </Button>
              ))}
            </Fragment>
          ))}
        </section>
        <footer>
          <Button disabled={changingRepo} onClick={add}>
            <Plus /> Add repository
          </Button>
          <Button id="refresh" title="Refresh (⌘R)" aria-label="Refresh" onClick={() => void refresh(true)}>
            <RefreshCw />
          </Button>
        </footer>
      </aside>

      <main>
        <header data-tauri-drag-region>
          {active && file && (
            <Button id="back" onClick={() => setFile("")}>
              <ChevronLeft /> Conversation
            </Button>
          )}
          <div id="heading">{active ? file || title(path) : inboxOpen ? "Inbox" : "bbui"}</div>
          {active && (
            <>
              <Button id="rex" disabled={openingRex} onClick={() => void openRex()}>
                Open in Rex <ArrowUpRight />
              </Button>
              <Button
                id="toggle"
                title="Inspector (⌘I)"
                aria-label="Inspector"
                aria-pressed={!hidden}
                onClick={toggleInspector}
              >
                <PanelRight />
              </Button>
            </>
          )}
        </header>

        {inboxOpen && (
          <section className="canvas">
            {entries.length ? (
              <>
                <h1>Inbox</h1>
                {entries.map((item) => (
                  <Button
                    key={`${item.path}:${item.review ? "review" : item.conversation || "chat"}`}
                    className="entry"
                    onClick={() => openEntry(item)}
                  >
                    <b>{title(item.path)}</b>
                    <p className={item.failed ? "minus" : ""}>{item.preview}</p>
                  </Button>
                ))}
              </>
            ) : (
              <Empty icon={<Inbox />} title="Inbox is empty" text="Open findings and agent replies will appear here." />
            )}
          </section>
        )}

        {!inboxOpen && !current && (
          <section className="canvas">
            <Empty
              icon={<Folder />}
              title="Open a repository"
              text="Choose a trusted local Git repository to see its worktrees, changes and reviews."
            >
              <Button className="primary" disabled={changingRepo} onClick={add}>
                Add repository…
              </Button>
            </Empty>
          </section>
        )}

        {active && file && (
          <section className="canvas patch" key={`${path}:${file}`}>
            {patch === null ? (
              <p>Loading…</p>
            ) : (
              <pre>
                {patch.split("\n").map((line, index) => (
                  <div
                    key={index}
                    className={
                      line.startsWith("+")
                        ? "plus"
                        : line.startsWith("-")
                          ? "minus"
                          : line.startsWith("@@")
                            ? "hunk"
                            : ""
                    }
                  >
                    {line}
                  </div>
                ))}
              </pre>
            )}
          </section>
        )}

        {trees
          .filter((tree) => tree.path === path || visited.includes(tree.path))
          .map((tree) => (
            <Chat
              key={tree.path}
              path={tree.path}
              branch={branchName(tree)}
              hidden={!active || Boolean(file) || tree.path !== path}
              modelRevision={modelRevision}
              onError={setError}
              onActivityChange={onActivityChange}
              requestedConversation={requestedConversation?.path === tree.path ? requestedConversation : undefined}
            />
          ))}
      </main>

      {active && !hidden && (
        <Inspector
          key={path}
          path={path}
          file={file}
          tab={tab}
          data={data?.path === path ? data.value : null}
          onTab={setTab}
          onFile={(next) => {
            if (next !== file) setPatch(null);
            setFile(next);
          }}
          onDecide={refreshInspector}
          onError={setError}
        />
      )}

      <dialog ref={dialog}>
        <form id="create" onSubmit={create}>
          <h2>New worktree</h2>
          <label>
            Repository
            <select required value={repo} onChange={(event) => setRepo(event.target.value)}>
              {groups.map((group) => (
                <option key={group.repo} value={group.repo}>
                  {group.name}
                </option>
              ))}
            </select>
          </label>
          <label>
            Branch
            <input
              ref={branchInput}
              required
              value={branch}
              onChange={(event) => setBranch(event.target.value)}
              placeholder="feature/name"
              autoComplete="off"
            />
          </label>
          <p>bb creates a checkout from main’s current HEAD and runs configured hooks.</p>
          <footer>
            <Button type="button" onClick={() => dialog.current?.close()}>
              Cancel
            </Button>
            <Button type="submit" className="primary">
              Create worktree
            </Button>
          </footer>
        </form>
      </dialog>

      {error && (
        <Button id="error" onClick={() => setError("")}>
          {error}
        </Button>
      )}
    </>
  );
}
