import { useState } from "react";
import { Link2, ShieldCheck, X } from "lucide-react";

interface ConnectServerModalProps {
  open: boolean;
  onClose: () => void;
  onConnect: (pairUrl: string, customName?: string) => Promise<void>;
}

export function ConnectServerModal({
  open,
  onClose,
  onConnect,
}: ConnectServerModalProps) {
  const [pairUrl, setPairUrl] = useState("");
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!open) return null;

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!pairUrl.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await onConnect(pairUrl.trim(), name.trim() || undefined);
      setPairUrl("");
      setName("");
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        className="w-full max-w-lg rounded-xl border border-zinc-800 bg-zinc-900 p-5 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2">
            <Link2 className="h-4 w-4 text-sky-400" />
            <h2 className="text-sm font-semibold text-zinc-100">
              Connect Remote Server
            </h2>
          </div>
          <button
            onClick={onClose}
            className="rounded-md p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <p className="mt-2 text-xs leading-relaxed text-zinc-400">
          On the remote machine (LAN or Tailscale), run{" "}
          <code className="rounded bg-zinc-800 px-1.5 py-0.5 text-[11px] text-zinc-200">
            estado serve pair desktop
          </code>{" "}
          and paste the{" "}
          <code className="rounded bg-zinc-800 px-1 py-0.5 text-[11px] text-zinc-200">
            estado://pair?…
          </code>{" "}
          URL below.
        </p>

        <form onSubmit={submit} className="mt-4 space-y-3">
          <div>
            <label className="mb-1 block text-xs font-medium text-zinc-300">
              Pair URL
            </label>
            <textarea
              rows={3}
              value={pairUrl}
              onChange={(e) => setPairUrl(e.target.value)}
              placeholder="estado://pair?addr=100.64.0.2:37823&token=...&fp=...&name=mac-studio"
              className="w-full resize-none rounded-lg border border-zinc-700/80 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 outline-none focus:border-sky-500"
              autoFocus
            />
          </div>

          <div>
            <label className="mb-1 block text-xs font-medium text-zinc-300">
              Display name{" "}
              <span className="font-normal text-zinc-500">
                (optional — defaults to server hostname)
              </span>
            </label>
            <input
              type="text"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="mac-studio"
              className="w-full rounded-lg border border-zinc-700/80 bg-zinc-950 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 outline-none focus:border-sky-500"
            />
          </div>

          {error && (
            <div className="rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-300">
              {error}
            </div>
          )}

          <div className="flex items-center justify-between pt-1">
            <div className="flex items-center gap-1.5 text-[11px] text-zinc-500">
              <ShieldCheck className="h-3.5 w-3.5 text-emerald-400" />
              <span>Pinned SHA-256 TLS · saved to ~/.estado/servers</span>
            </div>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={onClose}
                className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
              >
                Cancel
              </button>
              <button
                type="submit"
                disabled={busy || !pairUrl.trim()}
                className="rounded-lg bg-sky-500 px-3.5 py-1.5 text-xs font-semibold text-zinc-950 transition hover:bg-sky-400 disabled:cursor-not-allowed disabled:opacity-50"
              >
                {busy ? "Connecting..." : "Connect"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
}
