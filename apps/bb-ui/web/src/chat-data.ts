import type { ThreadMessageLike } from "@assistant-ui/react";

export type Conversation = {
  id: string;
  title: string;
  running: boolean;
  canFork: boolean;
};

export type QueuedMessage = { id: string; text: string };

export type ChatMessage = {
  id?: string;
  role: "user" | "assistant" | "tool";
  text: string;
  type?: string;
  status?: string;
  details?: string;
};

export type Session = {
  id: string;
  running: boolean;
  stopping?: boolean;
  error?: string | null;
  messages: ChatMessage[];
  queued: QueuedMessage[];
};

export type Activity = {
  conversations: Conversation[];
  session: Session | null;
};

export type ModelCatalog = {
  model?: string | null;
  effort?: string | null;
  models: {
    slug: string;
    display_name: string;
    default_effort: string;
    supported_reasoning_levels: { effort: string; description: string }[];
  }[];
};

const toolNames: Record<string, string> = {
  commandExecution: "Command",
  fileChange: "File changes",
  mcpToolCall: "MCP tool",
  dynamicToolCall: "Tool",
  webSearch: "Web search",
  imageView: "View image",
  imageGeneration: "Generate image",
  collabAgentToolCall: "Subagent",
  subAgentActivity: "Subagent",
  plan: "Plan",
  reasoning: "Reasoning summary",
};

export function convertMessage(message: ChatMessage, index: number): ThreadMessageLike {
  const id = message.id || `legacy-${index}`;
  if (message.role === "tool") {
    const running = message.status === "inProgress";
    const failed = message.status === "failed" || message.status === "declined";
    return {
      id,
      role: "assistant",
      status: running ? { type: "running" } : { type: "complete", reason: "stop" },
      content: [
        {
          type: "tool-call",
          toolCallId: id,
          toolName: toolNames[message.type || ""] || "Tool",
          args: { label: message.text, details: message.details || "", status: message.status || "" },
          ...(running ? {} : { result: null, isError: failed }),
        },
      ],
    };
  }
  return {
    id,
    role: message.role,
    content: message.text,
    ...(message.role === "assistant"
      ? {
          status: message.status === "inProgress" ? { type: "running" } : { type: "complete", reason: "stop" },
        }
      : {}),
  };
}

export const effortName = (value: string) =>
  value === "xhigh" ? "Extra high" : value.charAt(0).toUpperCase() + value.slice(1);

export function resolveModel(catalog: ModelCatalog | null, savedModel: string, savedEffort: string) {
  const model = catalog?.models.find((option) => option.slug === savedModel);
  const chosen = model || catalog?.models.find((option) => option.slug === catalog.model);
  const levels = chosen?.supported_reasoning_levels ?? [];
  const supports = (effort: string) => levels.some((level) => level.effort === effort);
  const configuredEffort = catalog?.effort || "";
  const defaultEffort = !chosen || supports(configuredEffort) ? configuredEffort : chosen.default_effort;
  const effort = (model || !savedModel) && supports(savedEffort) ? savedEffort : "";
  return { model: model?.slug || "", effort, defaultEffort, levels };
}
