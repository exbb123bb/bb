// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import App from "./App";

const path = "/repo";
let running = false;
const invoke = vi.fn((command: string, args: Record<string, unknown>) => {
  switch (command) {
    case "catalog":
      return [
        {
          name: "repo",
          repo: path,
          trees: [
            { path, branch: "main" },
            { path: "/other", branch: "feature" },
          ],
        },
      ];
    case "inspect":
      return { files: [{ path: "hello.ts", status: "M" }], findings: [], decisions: [], scope: "test" };
    case "diff":
      return "+hello world";
    case "models":
      return {
        model: "test-model",
        effort: "low",
        models: [
          {
            slug: "test-model",
            display_name: "Test",
            default_effort: "low",
            supported_reasoning_levels: [{ effort: "low", description: "Low" }],
          },
        ],
      };
    case "activity": {
      const id = args.conversation || "default";
      const conversations = [
        { id: "default", title: "First", running, canFork: !running },
        { id: "side", title: "Side", running: false },
      ];
      return {
        running: [],
        inbox: [{ path, conversation: "side", preview: "Side answer" }],
        conversations,
        session: {
          id,
          title: id === "side" ? "Side" : "First",
          running,
          queued: running ? [{ id: "pending", text: "Later" }] : [],
          messages: [
            { role: "user", text: "Question" },
            {
              role: "tool",
              type: "reasoning",
              id: "summary",
              text: "",
              status: "completed",
              details: "Compared available models.",
            },
            {
              role: "tool",
              type: "collabAgentToolCall",
              id: "tool",
              text: "Explore",
              details: "Worker log",
              status: "completed",
            },
            {
              role: "assistant",
              text: id === "side" ? "**Side** response" : "**First** response\n\n```sh\nnpm test\n```",
            },
          ],
        },
      };
    }
    case "fork_conversation":
      return "side";
    case "reviews":
      return [];
    case "stop":
    case "remove_queued":
    case "send":
      return;
    default:
      throw new Error("Unexpected command " + command);
  }
});

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  mockIPC((command, args) => invoke(command, args as Record<string, unknown>), { shouldMockEvents: true });
});
afterEach(() => {
  running = false;
  cleanup();
  clearMocks();
  localStorage.clear();
  vi.unstubAllGlobals();
  Reflect.deleteProperty(navigator, "clipboard");
  invoke.mockClear();
});

test("inbox opens the corresponding conversation and sends with worktree defaults", async () => {
  render(<App />);
  await screen.findByText("First", { selector: '[data-streamdown="strong"]' });
  fireEvent.click(screen.getByRole("button", { name: /Inbox/ }));
  fireEvent.click(await screen.findByText("Side answer"));
  await screen.findByText("Side", { selector: '[data-streamdown="strong"]' });
  const input = screen.getByRole("textbox");
  fireEvent.change(input, { target: { value: "continue" } });
  fireEvent.click(screen.getByRole("button", { name: /Send/ }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "send",
      expect.objectContaining({ path, conversation: "side", model: "test-model", effort: "low", prompt: "continue" }),
    ),
  );
});

test("draft survives a patch inspection and stays scoped to the checkout", async () => {
  render(<App />);
  const input = await screen.findByRole("textbox");
  fireEvent.change(input, { target: { value: "main draft" } });
  fireEvent.click(await screen.findByText("hello.ts"));
  await screen.findByText("+hello world");
  fireEvent.click(screen.getByText("feature"));
  await waitFor(() => expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(""));
  fireEvent.click(screen.getByText("main"));
  await screen.findByDisplayValue("main draft");
});

test.each(["queue", "steer"])("can %s during a turn and remove pending messages", async (mode) => {
  running = true;
  render(<App />);
  await screen.findByText("Subagent");
  fireEvent.click(screen.getByRole("button", { name: "Remove queued message" }));
  expect(invoke).toHaveBeenCalledWith("remove_queued", { path, conversation: "default", id: "pending" });
  fireEvent.change(screen.getByLabelText("When Codex is running"), { target: { value: mode } });
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "follow up" } });
  fireEvent.click(screen.getByRole("button", { name: mode === "queue" ? /^Queue$/ : /^Steer$/ }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "send",
      expect.objectContaining({ path, conversation: "default", mode, prompt: "follow up" }),
    ),
  );
});

test("fork changes the active conversation without copying its draft", async () => {
  render(<App />);
  await screen.findByText("First", { selector: '[data-streamdown="strong"]' });
  const input = screen.getByRole("textbox");
  fireEvent.change(input, { target: { value: "parent only" } });
  fireEvent.click(screen.getByRole("button", { name: "Fork conversation" }));
  await screen.findByText("Side", { selector: '[data-streamdown="strong"]' });
  expect(invoke).toHaveBeenCalledWith("fork_conversation", { path, conversation: "default" });
  expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("");
  fireEvent.change(screen.getByLabelText("Conversation"), { target: { value: "default" } });
  await screen.findByText("First", { selector: '[data-streamdown="strong"]' });
  expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("parent only");
});

test("live updates change the composer and stop targets only the active conversation", async () => {
  render(<App />);
  await screen.findByText("First", { selector: '[data-streamdown="strong"]' });
  running = true;
  await emit("chat-update", path);
  fireEvent.click(await screen.findByRole("button", { name: /^Stop/ }));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith("stop", { path, conversation: "default" }));
});

test.each([false, true])("composer handles command-enter with shift=%s during a turn", async (shiftKey) => {
  running = true;
  render(<App />);
  await screen.findByText("Later");
  const input = screen.getByRole("textbox");
  fireEvent.change(input, { target: { value: "continue" } });
  fireEvent.keyDown(input, { key: "Enter", metaKey: true, shiftKey });
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "send",
      expect.objectContaining({ mode: shiftKey ? "steer" : "queue", prompt: "continue" }),
    ),
  );
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "send")).toHaveLength(1);
});

test("rejected steering restores the unsent draft", async () => {
  running = true;
  render(<App />);
  await screen.findByText("Later");
  const input = screen.getByRole("textbox");
  fireEvent.change(input, { target: { value: "try again" } });
  invoke.mockImplementationOnce(() => {
    throw new Error("Turn ended");
  });
  fireEvent.keyDown(input, { key: "Enter", metaKey: true, shiftKey: true });
  await screen.findByText(/Turn ended/);
  await screen.findByDisplayValue("try again");
});

test("assistant-ui copies the full reply or just a code block", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Copy message" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith(expect.stringContaining("**First** response")));
  fireEvent.click(screen.getByRole("button", { name: "Copy Code" }));
  await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("npm test\n"));
});

test("the transcript keeps summaries collapsed and omits repeated speaker headings", async () => {
  render(<App />);
  const summary = await screen.findByText("Reasoning summary");
  expect(screen.queryByText("Codex")).toBeNull();
  expect(screen.queryByText("You")).toBeNull();
  const details = screen.getByText("Compared available models.").closest("details");
  expect(details?.open).toBe(false);
  fireEvent.click(summary);
  expect(details?.open).toBe(true);
});
