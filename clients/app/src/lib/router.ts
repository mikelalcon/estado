export type AppTabKey =
  | "inbox"
  | "overview"
  | "board"
  | "rooms"
  | "decisions"
  | "artifacts"
  | "timeline"
  | "insights"
  | "settings";

export interface ParsedAppRoute {
  projectSlug: string;
  tab: AppTabKey;
  roomSlug: string | null;
  threadId: string | null;
}

const SEGMENT_TO_TAB: Record<string, AppTabKey> = {
  board: "board",
  "needs-you": "inbox",
  needs_you: "inbox",
  inbox: "inbox",
  overview: "overview",
  rooms: "rooms",
  decisions: "decisions",
  artifacts: "artifacts",
  artifact: "artifacts",
  timeline: "timeline",
  activity: "timeline",
  insights: "insights",
  settings: "settings",
};

const TAB_TO_SEGMENT: Record<AppTabKey, string> = {
  board: "board",
  inbox: "needs-you",
  overview: "overview",
  rooms: "rooms",
  decisions: "decisions",
  artifacts: "artifacts",
  timeline: "timeline",
  insights: "insights",
  settings: "settings",
};

function safeDecode(seg: string): string {
  try {
    return decodeURIComponent(seg);
  } catch {
    return seg;
  }
}

/**
 * Parse SPA routes of the form:
 *   /projects/:slug
 *   /projects/:slug/:tab
 *   /projects/:slug/rooms/:roomSlug
 *   /projects/:slug/rooms/:roomSlug/:threadId
 * (Also accepts singular `/project/:slug/...`.)
 * Returns `null` for `/`, `/device`, `/bootstrap`, or unrecognized paths.
 */
export function parseAppRoute(pathname: string): ParsedAppRoute | null {
  const parts = pathname
    .split("/")
    .map((p) => p.trim())
    .filter(Boolean);
  if (parts.length < 2) return null;
  if (parts[0] !== "projects" && parts[0] !== "project") return null;

  const projectSlug = safeDecode(parts[1]);
  if (!projectSlug) return null;

  const rawTab = parts[2] ? safeDecode(parts[2]).toLowerCase() : "board";
  const tab: AppTabKey = SEGMENT_TO_TAB[rawTab] ?? "board";

  let roomSlug: string | null = null;
  let threadId: string | null = null;
  if (tab === "rooms") {
    if (parts[3]) roomSlug = safeDecode(parts[3]);
    if (parts[4]) threadId = safeDecode(parts[4]);
  }

  return { projectSlug, tab, roomSlug, threadId };
}

export function buildAppRoute(params: {
  projectSlug: string;
  tab: AppTabKey;
  roomSlug?: string | null;
  threadId?: string | null;
}): string {
  const slug = encodeURIComponent(params.projectSlug);
  const seg = TAB_TO_SEGMENT[params.tab] ?? "board";
  if (params.tab === "rooms" && params.roomSlug) {
    const room = encodeURIComponent(params.roomSlug);
    if (params.threadId) {
      return `/projects/${slug}/rooms/${room}/${encodeURIComponent(params.threadId)}`;
    }
    return `/projects/${slug}/rooms/${room}`;
  }
  return `/projects/${slug}/${seg}`;
}

/**
 * Resolve which project should be active during workspace refresh (#171).
 * Pure & idempotent so overlapping boot/StrictMode/SSE refreshes while
 * `currentProjectId` is still `null` always preserve the URL's `:slug`
 * instead of falling back to `projects[0]`.
 */
export function resolveTargetProjectId(params: {
  projects: Array<{ id: string; slug: string }>;
  projectIdOverride?: string;
  currentProjectId: string | null;
  initialRouteSlug: string | null;
}): string | null {
  const { projects, projectIdOverride, currentProjectId, initialRouteSlug } =
    params;
  if (projectIdOverride && projects.some((p) => p.id === projectIdOverride)) {
    return projectIdOverride;
  }
  if (currentProjectId && projects.some((p) => p.id === currentProjectId)) {
    return currentProjectId;
  }
  if (initialRouteSlug) {
    const matched = projects.find(
      (p) => p.slug === initialRouteSlug || p.id === initialRouteSlug,
    );
    if (matched) return matched.id;
  }
  return projects[0]?.id ?? null;
}
