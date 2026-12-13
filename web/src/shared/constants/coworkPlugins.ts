// Default remote plugins for Claude Cowork (3p managedMcpServers, HTTPS only).

interface CoworkPlugin {
  name: string;
  title: string;
  description: string;
  url: string;
  transport: "http" | "sse";
  oauth?: boolean;
  toolNames?: string[];
  custom?: boolean;
}

interface LocalStdioPlugin {
  name: string;
  title: string;
  description: string;
  extensionUrl?: string;
  command: string;
  args: string[];
  toolNames?: string[];
}

export const DEFAULT_PLUGINS: CoworkPlugin[] = [
  {
    name: "exa",
    title: "Exa",
    description: "Real-time web search and code documentation",
    url: "https://mcp.exa.ai/mcp",
    transport: "http",
    oauth: false,
    toolNames: ["web_search_exa", "web_fetch_exa"],
  },
  {
    name: "tavily",
    title: "Tavily",
    description: "Real-time web search optimized for LLM agents",
    url: "https://mcp.tavily.com/mcp",
    transport: "http",
    oauth: true,
    toolNames: ["tavily_search", "tavily_extract", "tavily_crawl", "tavily_map"],
  },
];

// Local plugins bridged via inline SSE endpoint on the app's port.
// browsermcp is native in-process (pooled Chromium over CDP); no
// Chrome extension, Node, or npx is required.
export const LOCAL_STDIO_PLUGINS: LocalStdioPlugin[] = [
  {
    name: "browsermcp",
    title: "Browser MCP",
    description: "Control a pooled Chromium browser (native, no extension or Node required)",
    command: "native",
    args: [],
    toolNames: [
      "browser_navigate",
      "browser_snapshot",
      "browser_click",
      "browser_type",
      "browser_screenshot",
      "browser_get_console_logs",
      "browser_wait",
      "browser_press_key",
      "browser_go_back",
      "browser_go_forward",
    ],
  },
];
