import {
  AlarmClock,
  BookOpen,
  Code,
  FileText,
  Gauge,
  Globe,
  History,
  Layers,
  ListChecks,
  ListTodo,
  MessageCircle,
  MessageCircleQuestion,
  Network,
  NotebookPen,
  Plug,
  ScrollText,
  SquareTerminal,
  Terminal,
  Trophy,
  Wrench,
  type LucideIcon,
} from "lucide-react";
import type { ToolsetInfo } from "./bindings/ToolsetInfo";
import { MCP_PREFIX } from "./shell-state";

/** Icon sizes in px: inline with text, in menus and lists, and on the bars. Every lucide icon takes one. */
export const ICON_SIZE = { inline: 14, menu: 16, bar: 22 } as const;

/** Each built-in toolset's icon, by the id the server gives it (tools.rs). */
const TOOLSET_ICONS: Partial<Record<string, LucideIcon>> = {
  history: History,
  wiki: BookOpen,
  notes: NotebookPen,
  files: FileText,
  shell: SquareTerminal,
  agents: Network,
  models: Trophy,
  wake: AlarmClock,
  context: Gauge,
  web: Globe,
  llm: Layers,
  python: Code,
  terminal: Terminal,
  tasks: ListChecks,
  rules: ScrollText,
  user: MessageCircle,
  hirer: MessageCircleQuestion,
  tickets: ListTodo,
};

/** A toolset's icon: Plug for an MCP server, and the wrench for an id the table above doesn't know yet. */
export function toolsetIcon(id: string): LucideIcon {
  if (id.startsWith(MCP_PREFIX)) return Plug;
  return TOOLSET_ICONS[id] ?? Wrench;
}

/** A tool's icon, its toolset's: an MCP tool's name starts with its server's toolset id. */
export function toolIcon(name: string, toolsets: readonly ToolsetInfo[]): LucideIcon {
  if (name.startsWith(MCP_PREFIX)) return Plug;
  const toolset = toolsets.find((set) => set.tools.some((tool) => tool.name === name));
  return toolset === undefined ? Wrench : toolsetIcon(toolset.id);
}
