import { useEffect, useRef, useState } from "react";
import { Search, X } from "lucide-react";
import { useBackHandler } from "../lib/backStack";
import type { EstadoTransport } from "../transport/types";
import type { SearchHit } from "../types/estado";

interface SearchModalProps {
  transport: EstadoTransport;
  projectId: string;
  onClose: () => void;
  onSelectHit: (hit: SearchHit) => void;
}

export function SearchModal({
  transport,
  projectId,
  onClose,
  onSelectHit,
}: SearchModalProps) {
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [loading, setLoading] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  useBackHandler(true, onClose);

  useEffect(() => {
    inputRef.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  useEffect(() => {
    const trimmed = query.trim();
    if (!trimmed) {
      setHits([]);
      return;
    }
    const timer = setTimeout(() => {
      setLoading(true);
      transport
        .searchProject(projectId, trimmed)
        .then(setHits)
        .catch(() => setHits([]))
        .finally(() => setLoading(false));
    }, 160);
    return () => clearTimeout(timer);
  }, [query, projectId, transport]);

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/70 px-4 pt-20 backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        className="w-full max-w-xl overflow-hidden rounded-xl border border-zinc-800 bg-zinc-950 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center gap-2.5 border-b border-zinc-800 px-3.5 py-2.5">
          <Search className="h-4 w-4 text-zinc-500" />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search tasks, epics, Q#, decisions, capsules, messages (FTS5)..."
            className="w-full bg-transparent text-xs text-zinc-100 placeholder-zinc-500 focus:outline-none"
          />
          <button
            type="button"
            onClick={onClose}
            className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>

        <div className="max-h-80 overflow-y-auto divide-y divide-zinc-900">
          {loading && (
            <div className="px-4 py-6 text-center text-xs text-zinc-500">
              Searching FTS5 index...
            </div>
          )}
          {!loading && query.trim() && hits.length === 0 && (
            <div className="px-4 py-6 text-center text-xs text-zinc-500">
              No matches for &ldquo;{query}&rdquo;.
            </div>
          )}
          {!loading && !query.trim() && (
            <div className="px-4 py-6 text-center text-xs text-zinc-500">
              Type to search across Epics, Tasks, Questions, Decisions, Capsules &amp; Messages.
            </div>
          )}
          {hits.map((hit) => (
            <button
              key={`${hit.entity_kind}:${hit.entity_id}`}
              type="button"
              onClick={() => {
                onSelectHit(hit);
                onClose();
              }}
              className="flex w-full items-start gap-3 px-4 py-2.5 text-left transition hover:bg-zinc-900/80"
            >
              <span className="mt-0.5 shrink-0 rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                {hit.code || hit.entity_kind}
              </span>
              <div className="min-w-0 flex-1">
                <div className="truncate text-xs font-medium text-zinc-100">
                  {hit.title}
                </div>
                {hit.snippet && (
                  <div className="mt-0.5 line-clamp-1 text-[11px] text-zinc-500">
                    {hit.snippet}
                  </div>
                )}
              </div>
              <span className="shrink-0 text-[10px] uppercase text-zinc-600">
                {hit.entity_kind}
              </span>
            </button>
          ))}
        </div>
      </div>
    </div>
  );
}
