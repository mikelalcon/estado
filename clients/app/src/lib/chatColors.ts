export interface ChatColorTheme {
  card: string;
  handle: string;
  body: string;
  chip: string;
}

/** Current human user: crisp cool blue (no near-blue hues exist in the peer palette). */
export const SELF_CHAT_THEME: ChatColorTheme = {
  card: "border-blue-500/40 border-l-4 border-l-blue-400 bg-blue-950/45 hover:border-blue-400/60",
  handle: "text-blue-300",
  body: "text-blue-50",
  chip: "border-blue-500/40 bg-blue-500/15 text-blue-200",
};

/**
 * Maximally separated hues around the color wheel for agents & teammates —
 * strictly excluding blue/sky/cyan/indigo so peers always contrast sharply with self.
 */
export const PEER_CHAT_THEMES: ChatColorTheme[] = [
  // 1. Warm Gold / Amber (opposite blue on color wheel)
  {
    card: "border-amber-500/40 border-l-4 border-l-amber-400 bg-amber-950/35 hover:border-amber-400/55",
    handle: "text-amber-300",
    body: "text-amber-50",
    chip: "border-amber-500/40 bg-amber-500/15 text-amber-200",
  },
  // 2. Vivid Emerald Green
  {
    card: "border-emerald-500/40 border-l-4 border-l-emerald-400 bg-emerald-950/35 hover:border-emerald-400/55",
    handle: "text-emerald-300",
    body: "text-emerald-50",
    chip: "border-emerald-500/40 bg-emerald-500/15 text-emerald-200",
  },
  // 3. Vivid Rose / Coral Pink
  {
    card: "border-rose-500/40 border-l-4 border-l-rose-400 bg-rose-950/35 hover:border-rose-400/55",
    handle: "text-rose-300",
    body: "text-rose-50",
    chip: "border-rose-500/40 bg-rose-500/15 text-rose-200",
  },
  // 4. Vivid Purple / Fuchsia
  {
    card: "border-fuchsia-500/40 border-l-4 border-l-fuchsia-400 bg-fuchsia-950/35 hover:border-fuchsia-400/55",
    handle: "text-fuchsia-300",
    body: "text-fuchsia-50",
    chip: "border-fuchsia-500/40 bg-fuchsia-500/15 text-fuchsia-200",
  },
  // 5. Warm Tangerine Orange
  {
    card: "border-orange-500/40 border-l-4 border-l-orange-400 bg-orange-950/35 hover:border-orange-400/55",
    handle: "text-orange-300",
    body: "text-orange-50",
    chip: "border-orange-500/40 bg-orange-500/15 text-orange-200",
  },
  // 6. Bright Lime
  {
    card: "border-lime-500/40 border-l-4 border-l-lime-400 bg-lime-950/35 hover:border-lime-400/55",
    handle: "text-lime-300",
    body: "text-lime-50",
    chip: "border-lime-500/40 bg-lime-500/15 text-lime-200",
  },
];

export const SYSTEM_CHAT_THEME: ChatColorTheme = {
  card: "border-zinc-800/80 border-l-4 border-l-zinc-600 bg-zinc-900/40 hover:border-zinc-700/80",
  handle: "text-zinc-400",
  body: "text-zinc-300",
  chip: "border-zinc-700 bg-zinc-900 text-zinc-400",
};

/**
 * Deterministically assign distinct, collision-free themes to all known peer IDs
 * in a project/thread (sorted stably by ID) before wrapping around the 6-hue palette.
 */
export function buildParticipantThemeMap(
  participantIds: ReadonlyArray<string | null | undefined>,
  selfId: string,
): Map<string, ChatColorTheme> {
  const uniquePeers = Array.from(
    new Set(
      participantIds.filter(
        (id): id is string => Boolean(id) && id !== selfId,
      ),
    ),
  ).sort();
  const map = new Map<string, ChatColorTheme>();
  map.set(selfId, SELF_CHAT_THEME);
  uniquePeers.forEach((pid, idx) => {
    map.set(pid, PEER_CHAT_THEMES[idx % PEER_CHAT_THEMES.length]);
  });
  return map;
}

export function participantTheme(
  principalId: string | null,
  selfId: string,
  themeMap?: ReadonlyMap<string, ChatColorTheme>,
): ChatColorTheme {
  if (!principalId) return SYSTEM_CHAT_THEME;
  if (principalId === selfId) return SELF_CHAT_THEME;
  const mapped = themeMap?.get(principalId);
  if (mapped) return mapped;
  let hash = 0;
  for (let i = 0; i < principalId.length; i += 1) {
    hash = (hash * 31 + principalId.charCodeAt(i)) >>> 0;
  }
  return PEER_CHAT_THEMES[hash % PEER_CHAT_THEMES.length];
}
