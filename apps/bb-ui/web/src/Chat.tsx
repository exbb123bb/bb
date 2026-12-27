import {
  ActionBarPrimitive,
  AssistantRuntimeProvider,
  QueueItemPrimitive,
  type AppendMessage,
  ComposerPrimitive,
  MessageNotSentError,
  MessagePrimitive,
  ThreadPrimitive,
  useAuiState,
  useExternalStoreRuntime,
  type ToolCallMessagePartProps,
} from "@assistant-ui/react";
import { StreamdownTextPrimitive } from "@assistant-ui/react-streamdown";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  ArrowDown,
  ArrowUp,
  Brain,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Cpu,
  GitBranch,
  GitFork,
  ListEnd,
  MessageSquare,
  Plus,
  ShieldCheck,
  Square,
  Terminal,
  Users,
  X,
} from "lucide-react";
import { useEffect, useEffectEvent, useLayoutEffect, useRef, useState } from "react";
import { convertMessage, effortName, resolveModel, type Activity, type ModelCatalog, type Session } from "./chat-data";
import "./chat.css";

type ChatProps = {
  path: string;
  branch: string;
  hidden: boolean;
  modelRevision: number;
  requestedConversation?: { id: string; revision: number };
  onError: (message: string) => void;
  onActivityChange: () => void;
};

const defaultConversation = "default";
const noMessages: NonNullable<Session["messages"]> = [];

function useActivity(path: string, conversation: string, onError: ChatProps["onError"]) {
  const [snapshot, setSnapshot] = useState<{ conversation: string; value: Activity }>();
  const request = useRef<() => void>(() => {});
  const reportError = useEffectEvent((error: unknown) => onError(String(error)));

  useEffect(() => {
    let disposed = false;
    let fetching = false;
    let dirty = false;
    let failed = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let fallback: ReturnType<typeof setInterval> | undefined;
    let unlisten: (() => void) | undefined;

    function refresh() {
      if (disposed) return;
      dirty = true;
      if (!fetching && !timer) timer = setTimeout(read, 40);
    }

    async function read() {
      timer = undefined;
      fetching = true;
      dirty = false;
      try {
        const value = await invoke<Activity>("activity", { selected: path, conversation });
        if (!disposed) setSnapshot({ conversation, value });
        failed = false;
      } catch (error) {
        if (!disposed && !failed) reportError(error);
        failed = true;
      } finally {
        fetching = false;
        if (dirty) refresh();
      }
    }

    request.current = refresh;
    refresh();
    void listen<string>("chat-update", ({ payload }) => {
      if (payload === path) refresh();
    }).then(
      (dispose) => {
        if (disposed) dispose();
        else {
          unlisten = dispose;
          refresh();
        }
      },
      () => {
        if (!disposed) fallback = setInterval(refresh, 800);
      },
    );
    return () => {
      disposed = true;
      clearTimeout(timer);
      clearInterval(fallback);
      unlisten?.();
    };
  }, [path, conversation]);

  return {
    conversations: snapshot?.value.conversations ?? [],
    session: snapshot?.conversation === conversation ? snapshot.value.session : null,
    loading: snapshot?.conversation !== conversation,
    refresh: () => request.current(),
  };
}

function ToolPart({ args, toolName, isError }: ToolCallMessagePartProps) {
  const status = String(args.status ?? "");
  const statusLabel = status === "inProgress" ? "Running…" : status.replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase();
  const label = String(args.label ?? "");
  const details = String(args.details ?? "");
  const Icon = toolName === "Subagent" ? Users : toolName === "Reasoning summary" ? Brain : Terminal;
  const contents = (
    <>
      <Icon aria-hidden />
      <span>{toolName}</span>
      <span className="cut text-foreground" title={label}>
        {label}
      </span>
      {status === "completed" ? (
        <Check className="text-(--green)" aria-label="Completed" />
      ) : (
        <span className={isError ? "chat-error" : ""}>{statusLabel}</span>
      )}
      {details && <ChevronRight className="transition-transform group-open:rotate-90" aria-hidden />}
    </>
  );
  return details ? (
    <details className="chat-tool group">
      <summary>{contents}</summary>
      <pre>{details}</pre>
    </details>
  ) : (
    <div className="chat-tool">
      <div>{contents}</div>
    </div>
  );
}

function MarkdownPart() {
  return (
    <StreamdownTextPrimitive
      className="chat-markdown"
      smooth={false}
      defer
      remarkRehypeOptions={{ allowDangerousHtml: false }}
      security={{ allowedProtocols: ["https", "http"], allowDataImages: false }}
      controls={{ code: true, table: true }}
    />
  );
}

const assistantParts = { Text: MarkdownPart, tools: { Fallback: ToolPart } };

function Message() {
  const user = useAuiState((s) => s.message.role === "user");
  const toolsOnly = useAuiState(({ message }) => message.parts.every((part) => part.type === "tool-call"));
  const copied = useAuiState((s) => s.message.isCopied);
  return (
    <MessagePrimitive.Root className={`chat-message ${user ? "chat-user" : toolsOnly ? "chat-tool-message" : ""}`}>
      <MessagePrimitive.Parts components={user ? undefined : assistantParts} />
      {!toolsOnly && (
        <ActionBarPrimitive.Root className="chat-copy" autohide="not-last">
          <ActionBarPrimitive.Copy aria-label="Copy message" title="Copy message">
            {copied ? <Check /> : <Copy />}
          </ActionBarPrimitive.Copy>
        </ActionBarPrimitive.Root>
      )}
    </MessagePrimitive.Root>
  );
}

function useModelOptions({
  path,
  hidden,
  modelRevision,
  onError,
}: Pick<ChatProps, "path" | "hidden" | "modelRevision" | "onError">) {
  const [savedModel, setModel] = useState(() => localStorage.getItem("model:" + path) || "");
  const [savedEffort, setEffort] = useState(() => localStorage.getItem("effort:" + path) || "");
  const [loaded, setLoaded] = useState<{ revision: number; catalog: ModelCatalog | null }>();
  const reportError = useEffectEvent((error: unknown) => onError(String(error)));
  useEffect(() => {
    if (hidden || loaded?.revision === modelRevision) return;
    let disposed = false;
    void invoke<ModelCatalog>("models", { path }).then(
      (catalog) => {
        if (!disposed) setLoaded({ revision: modelRevision, catalog });
      },
      (error) => {
        if (disposed) return;
        setLoaded({ revision: modelRevision, catalog: null });
        reportError(error);
      },
    );
    return () => {
      disposed = true;
    };
  }, [path, hidden, modelRevision, loaded?.revision]);
  const catalog = loaded?.revision === modelRevision ? loaded.catalog : null;
  const pending = loaded?.revision !== modelRevision;
  const selection = resolveModel(catalog, savedModel, savedEffort);
  const modelName = catalog?.models.find((option) => option.slug === catalog.model)?.display_name || catalog?.model;
  const controls = (
    <>
      <label className="chat-choice">
        <Cpu aria-hidden />
        <span className="truncate">
          {pending
            ? "Loading…"
            : catalog?.models.find((m) => m.slug === selection.model)?.display_name || modelName || "Default model"}
        </span>
        <ChevronDown aria-hidden />
        <select
          aria-label="Codex model"
          value={selection.model}
          disabled={!catalog}
          onChange={(event) => {
            const value = event.target.value;
            const { effort } = resolveModel(catalog, value, savedEffort);
            setModel(value);
            setEffort(effort);
            localStorage.setItem("model:" + path, value);
            localStorage.setItem("effort:" + path, effort);
          }}
        >
          <option value="">
            {pending ? "Loading models…" : modelName ? `${modelName} (default)` : "Codex decides model"}
          </option>
          {catalog?.models.map((model) => (
            <option key={model.slug} value={model.slug}>
              {model.display_name}
            </option>
          ))}
        </select>
      </label>
      <label className="chat-choice">
        <span>{effortName(selection.effort || selection.defaultEffort || "default")}</span>
        <ChevronDown aria-hidden />
        <select
          aria-label="Reasoning effort"
          value={selection.effort}
          disabled={!selection.levels.length}
          onChange={(event) => {
            setEffort(event.target.value);
            localStorage.setItem("effort:" + path, event.target.value);
          }}
        >
          <option value="">
            {pending
              ? "Loading effort…"
              : selection.defaultEffort
                ? `${effortName(selection.defaultEffort)} (default)`
                : "Codex decides effort"}
          </option>
          {selection.levels.map((level) => (
            <option key={level.effort} value={level.effort} title={level.description}>
              {effortName(level.effort)}
            </option>
          ))}
        </select>
      </label>
    </>
  );
  return {
    pending,
    model: selection.model || catalog?.model || "",
    effort: selection.effort || selection.defaultEffort,
    controls,
  };
}

type ThreadProps = Pick<ChatProps, "path" | "branch" | "onError"> & {
  conversation: string;
  session: Session | null;
  loading: boolean;
  settings: ReturnType<typeof useModelOptions>;
  drafts: Map<string, string>;
  refresh: () => void;
  setSending: (sending: boolean) => void;
};

function ChatThread({
  path,
  branch,
  onError,
  conversation,
  session,
  loading,
  settings,
  drafts,
  refresh,
  setSending,
}: ThreadProps) {
  const [mode, setMode] = useState<"queue" | "steer">("queue");
  const [stopPending, setStopPending] = useState(false);
  const stopping = stopPending || !!session?.stopping;
  const running = !!session?.running;
  const showWelcome = !loading && !session?.messages.length && !running;

  async function command(name: string, args: Record<string, unknown> = {}) {
    try {
      await invoke(name, { path, conversation, ...args });
    } catch (error) {
      onError(String(error));
    } finally {
      refresh();
    }
  }

  async function send({ content, steer }: AppendMessage) {
    const prompt = content.map((part) => (part.type === "text" ? part.text : "")).join("");
    if (!prompt.trim()) throw new MessageNotSentError();
    setSending(true);
    try {
      await invoke("send", {
        path,
        conversation,
        prompt,
        model: settings.model,
        effort: settings.effort,
        mode: running && (steer || mode === "steer") ? "steer" : "queue",
      });
    } catch (error) {
      onError(String(error));
      throw new MessageNotSentError(String(error));
    } finally {
      setSending(false);
      refresh();
    }
  }

  // Queue callbacks are synchronous. Preserve a rejected prompt even if typing has resumed.
  function dispatch(message: AppendMessage) {
    void send(message).catch(() => {
      const composer = runtime.thread.composer;
      const text = message.content.find((part) => part.type === "text")?.text;
      composer.setText([text, composer.getState().text].filter(Boolean).join("\n"));
    });
  }

  const runtime = useExternalStoreRuntime({
    messages: session?.messages ?? noMessages,
    convertMessage,
    isLoading: loading,
    isRunning: running,
    isSendDisabled: settings.pending || loading || stopping,
    onNew: send,
    queue:
      running || session?.queued.length
        ? {
            items: (session?.queued ?? []).map(({ id, text }) => ({
              id,
              prompt: text,
              parts: [{ type: "text", text }],
            })),
            steerItems: [],
            enqueue: dispatch,
            steer: dispatch,
            remove: (id) => void command("remove_queued", { id }),
            move: () => onError("Codex keeps pending messages in send order."),
            edit: () => onError("Remove the pending message and send a replacement."),
          }
        : undefined,
    onCancel: async () => {
      setStopPending(true);
      try {
        await command("stop");
      } finally {
        setStopPending(false);
      }
    },
  });

  useLayoutEffect(() => {
    const composer = runtime.thread.composer;
    composer.setText(drafts.get(conversation) || "");
    return composer.subscribe(() => drafts.set(conversation, composer.getState().text));
  }, [runtime, drafts, conversation]);

  return (
    <AssistantRuntimeProvider runtime={runtime}>
      <ThreadPrimitive.Root className="flex min-h-0 min-w-0 flex-1 flex-col">
        <ThreadPrimitive.Viewport className="chat-viewport">
          <div className="mx-auto flex min-h-full max-w-[760px] flex-col gap-4">
            {showWelcome && (
              <div className="empty flex-1">
                <GitBranch aria-hidden />
                <h1>{branch}</h1>
                <p>Start a conversation here. Codex can read and edit files in this worktree.</p>
              </div>
            )}
            {loading && <p role="status">Loading conversation…</p>}
            <ThreadPrimitive.Messages components={{ Message }} />
            {session?.error && (
              <p className="chat-error" role="status">
                {session.error}
              </p>
            )}
            {running && (
              <p className="busy" role="status">
                Codex is working…
              </p>
            )}
          </div>
        </ThreadPrimitive.Viewport>
        <ComposerPrimitive.Root className="chat-composer">
          <ThreadPrimitive.ScrollToBottom
            className="chat-latest absolute bottom-full left-1/2 -translate-x-1/2 shadow-sm disabled:hidden!"
            title="Jump to latest"
            aria-label="Jump to latest"
          >
            <ArrowDown />
          </ThreadPrimitive.ScrollToBottom>
          <ul className="m-0 mb-2 max-h-40 list-none overflow-auto p-0 empty:hidden" aria-label="Queued messages">
            <ComposerPrimitive.Queue>
              {() => (
                <li className="flex items-center justify-between border-b border-border text-muted-foreground">
                  <QueueItemPrimitive.Text className="cut" />
                  <QueueItemPrimitive.Remove aria-label="Remove queued message">
                    <X aria-hidden />
                  </QueueItemPrimitive.Remove>
                </li>
              )}
            </ComposerPrimitive.Queue>
          </ul>
          <ComposerPrimitive.Input
            aria-label="Message Codex"
            placeholder="Ask Codex anything…"
            minRows={1}
            maxRows={10}
            submitMode="ctrlEnter"
            addAttachmentOnPaste={false}
            cancelOnEscape={false}
          />
          <footer>
            {settings.controls}
            <ShieldCheck className="text-muted-foreground" aria-label="Workspace write">
              <title>Workspace write</title>
            </ShieldCheck>
            <div className="ml-auto flex flex-wrap items-center gap-2">
              {running && (
                <>
                  <ComposerPrimitive.Cancel
                    className="chat-stop"
                    type="button"
                    disabled={stopping}
                    aria-label="Stop Codex"
                    title="Stop Codex"
                  >
                    <Square fill="currentColor" />
                  </ComposerPrimitive.Cancel>
                  <label className="chat-choice">
                    {mode === "queue" ? "Queue" : "Steer"}
                    <ChevronDown aria-hidden />
                    <select
                      aria-label="When Codex is running"
                      value={mode}
                      onChange={(event) => setMode(event.target.value === "steer" ? "steer" : "queue")}
                    >
                      <option value="queue">Queue next</option>
                      <option value="steer">Steer now</option>
                    </select>
                  </label>
                </>
              )}
              <ComposerPrimitive.Send
                className="chat-send primary"
                aria-label={running ? (mode === "steer" ? "Steer" : "Queue") : "Send"}
                title={running ? "Send (⌘Enter) · Steer (⇧⌘Enter)" : "Send (⌘Enter)"}
              >
                {running && mode === "queue" ? <ListEnd /> : <ArrowUp />}
              </ComposerPrimitive.Send>
            </div>
          </footer>
        </ComposerPrimitive.Root>
      </ThreadPrimitive.Root>
    </AssistantRuntimeProvider>
  );
}

export default function Chat({
  path,
  branch,
  hidden,
  modelRevision,
  requestedConversation,
  onError,
  onActivityChange,
}: ChatProps) {
  const [conversation, setConversation] = useState(
    () => localStorage.getItem("conversation:" + path) || defaultConversation,
  );
  const [changing, setChanging] = useState(false);
  const [sending, setSending] = useState(false);
  const drafts = useRef(new Map<string, string>());
  const activity = useActivity(path, conversation, onError);
  const { conversations, loading, refresh, session } = activity;
  const settings = useModelOptions({ path, hidden, modelRevision, onError });
  const runningIds = JSON.stringify(
    conversations
      .filter((entry) => entry.running)
      .map((entry) => entry.id)
      .sort(),
  );
  const notifyActivity = useEffectEvent(() => onActivityChange());

  useEffect(() => {
    notifyActivity();
  }, [runningIds]);

  useEffect(() => {
    if (!requestedConversation) return;
    setConversation(requestedConversation.id);
  }, [requestedConversation?.id, requestedConversation?.revision]);

  useEffect(() => {
    if (
      !loading &&
      !session &&
      conversation !== defaultConversation &&
      !conversations.some((entry) => entry.id === conversation)
    ) {
      setConversation(defaultConversation);
    }
  }, [loading, session, conversations, conversation]);

  useEffect(() => {
    localStorage.setItem("conversation:" + path, conversation);
  }, [conversation, path]);

  async function addConversation(fork: boolean) {
    setChanging(true);
    try {
      const id = await invoke<string>(fork ? "fork_conversation" : "new_conversation", { path, conversation });
      setConversation(id);
      refresh();
    } catch (error) {
      onError(String(error));
    } finally {
      setChanging(false);
    }
  }

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col" hidden={hidden}>
      <div className="chat-conversations">
        <label className="chat-choice">
          <MessageSquare aria-hidden />
          <span className="truncate">
            {conversations.find((entry) => entry.id === conversation)?.title || "New conversation"}
          </span>
          <ChevronDown aria-hidden />
          <select
            aria-label="Conversation"
            value={conversation}
            disabled={changing || sending}
            onChange={(event) => setConversation(event.target.value)}
          >
            {!conversations.some((entry) => entry.id === conversation) && (
              <option value={conversation}>Conversation</option>
            )}
            {conversation !== defaultConversation &&
              drafts.current.get(defaultConversation) &&
              !conversations.some((entry) => entry.id === defaultConversation) && (
                <option value={defaultConversation}>Draft conversation</option>
              )}
            {conversations.map((entry) => (
              <option key={entry.id} value={entry.id}>
                {entry.running ? "● " : ""}
                {entry.title || "Conversation"}
              </option>
            ))}
          </select>
        </label>
        <button
          type="button"
          aria-label="New conversation"
          title="New conversation"
          disabled={changing || sending}
          onClick={() => void addConversation(false)}
        >
          <Plus aria-hidden />
          New chat
        </button>
        <button
          type="button"
          aria-label="Fork conversation"
          title="Fork conversation"
          disabled={changing || sending || !conversations.find((entry) => entry.id === conversation)?.canFork}
          onClick={() => void addConversation(true)}
        >
          <GitFork aria-hidden />
        </button>
      </div>
      <ChatThread
        key={conversation}
        {...{ path, branch, onError, conversation, loading, session, settings, refresh }}
        drafts={drafts.current}
        setSending={setSending}
      />
    </div>
  );
}
