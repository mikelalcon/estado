export interface ChatColorTheme {
  card: string;
  handle: string;
  body: string;
  chip: string;
}

export const SELF_CHAT_THEME: ChatColorTheme = {
  card: "border-sky-500/35 border-l-2 border-l-sky-400 bg-sky-950/30 hover:border-sky-400/50",
  handle: "text-sky-300",
  body: "text-sky-100",
  chip: "border-sky-500/35 bg-sky-500/10 text-sky-300",
};

export const PEER_CHAT_THEMES: ChatColorTheme[] = [
  {
    card: "border-emerald-500/30 border-l-2 border-l-emerald-400 bg-emerald-950/25 hover:border-emerald-400/45",
    handle: "text-emerald-300",
    body: "text-emerald-100/95",
    chip: "border-emerald-500/35 bg-emerald-500/10 text-emerald-300",
  },
  {
    card: "border-violet-500/30 border-l-2 border-l-violet-400 bg-violet-950/25 hover:border-violet-400/45",
    handle: "text-violet-300",
    body: "text-violet-100/95",
    chip: "border-violet-500/35 bg-violet-500/10 text-violet-300",
  },
  {
    card: "border-amber-500/30 border-l-2 border-l-amber-400 bg-amber-950/25 hover:border-amber-400/45",
    handle: "text-amber-300",
    body: "text-amber-100/95",
    chip: "border-amber-500/35 bg-amber-500/10 text-amber-300",
  },
  {
    card: "border-rose-500/30 border-l-2 border-l-rose-400 bg-rose-950/25 hover:border-rose-400/45",
    handle: "text-rose-300",
    body: "text-rose-100/95",
    chip: "border-rose-500/35 bg-rose-500/10 text-rose-300",
  },
  {
    card: "border-cyan-500/30 border-l-2 border-l-cyan-400 bg-cyan-950/25 hover:border-cyan-400/45",
    handle: "text-cyan-300",
    body: "text-cyan-100/95",
    chip: "border-cyan-500/35 bg-cyan-500/10 text-cyan-300",
  },
  {
    card: "border-fuchsia-500/30 border-l-2 border-l-fuchsia-400 bg-fuchsia-950/25 hover:border-fuchsia-400/45",
    handle: "text-fuchsia-300",
    body: "text-fuchsia-100/95",
    chip: "border-fuchsia-500/35 bg-fuchsia-500/10 text-fuchsia-300",
  },
  {
    card: "border-lime-500/30 border-l-2 border-l-lime-400 bg-lime-950/25 hover:border-lime-400/45",
    handle: "text-lime-300",
    body: "text-lime-100/95",
    chip: "border-lime-500/35 bg-lime-500/10 text-lime-300",
  },
];

export const SYSTEM_CHAT_THEME: ChatColorTheme = {
  card: "border-zinc-800/70 bg-zinc-900/30 hover:border-zinc-700/80",
  handle: "text-zinc-400",
  body: "text-zinc-300",
  chip: "border-zinc-700 bg-zinc-900 text-zinc-400",
};

export function participantTheme(
  principalId: string | null,
  selfId: string,
): ChatColorTheme {
  if (!principalId) return SYSTEM_CHAT_THEME;
  if (principalId === selfId) return SELF_CHAT_THEME;
  let hash = 0;
  for (let i = 0; i < principalId.length; i += 1) {
    hash = (hash * 31 + principalId.charCodeAt(i)) >>> 0;
  }
  return PEER_CHAT_THEMES[hash % PEER_CHAT_THEMES.length];
}
