import { useEffect, useState } from "react";
import {
  Camera,
  Check,
  ChevronDown,
  Layers,
  Plus,
  QrCode,
  Server,
  Trash2,
  X,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
import type { EstadoTransport, ServerProfile } from "../transport/types";

interface ServerSwitcherProps {
  transport: EstadoTransport;
  onServerChanged: () => void;
}

/**
 * Multi-Server Switcher (78.4).
 * Strictly rendered ONLY when `transport.capabilities.multiServer === true`.
 */
export function ServerSwitcher({
  transport,
  onServerChanged,
}: ServerSwitcherProps) {
  const [open, setOpen] = useState(false);
  const [pairModal, setPairModal] = useState(false);
  const [pairInput, setPairInput] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [nickname, setNickname] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [qrScanAvailable, setQrScanAvailable] = useState(false);
  const [scanningQr, setScanningQr] = useState(false);

  useBackHandler(open, () => setOpen(false));
  useBackHandler(pairModal, () => setPairModal(false));

  useEffect(() => {
    let alive = true;
    if (transport.capabilities.multiServer && transport.canScanQr) {
      transport
        .canScanQr()
        .then((ok) => {
          if (alive) setQrScanAvailable(ok);
        })
        .catch(() => {
          if (alive) setQrScanAvailable(false);
        });
    } else {
      setQrScanAvailable(false);
    }
    return () => {
      alive = false;
    };
  }, [transport]);

  if (!transport.capabilities.multiServer || !transport.listServers) {
    return null;
  }

  const servers: ServerProfile[] = transport.listServers();
  const activeId = transport.getActiveServerId?.() ?? null;
  const active = servers.find((s) => s.id === activeId) ?? null;

  const selectServer = (id: string | null) => {
    transport.setActiveServer?.(id);
    setOpen(false);
    onServerChanged();
  };

  const completePair = async (
    rawCode: string,
    opts?: { baseUrl?: string; name?: string },
  ) => {
    setBusy(true);
    setError(null);
    try {
      if (transport.exchangePairingCode) {
        await transport.exchangePairingCode(rawCode, {
          baseUrl: opts?.baseUrl,
          name: opts?.name,
        });
      } else if (transport.pairRemoteServer) {
        await transport.pairRemoteServer({
          baseUrl: opts?.baseUrl ?? "",
          code: rawCode,
          name: opts?.name,
        });
      } else {
        return;
      }
      setPairModal(false);
      setPairInput("");
      setBaseUrl("");
      setNickname("");
      onServerChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Pairing failed");
    } finally {
      setBusy(false);
    }
  };

  const handlePair = async (e: React.FormEvent) => {
    e.preventDefault();
    await completePair(pairInput, {
      baseUrl,
      name: nickname || undefined,
    });
  };

  const handleScanQr = async () => {
    if (!transport.scanQrCode || busy || scanningQr) return;
    setScanningQr(true);
    setError(null);
    try {
      const scanned = await transport.scanQrCode();
      if (!scanned) return;
      setPairInput(scanned);
      await completePair(scanned, { name: nickname || undefined });
    } catch (err) {
      setError(err instanceof Error ? err.message : "QR scan failed");
    } finally {
      setScanningQr(false);
    }
  };

  return (
    <div className="relative">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        title={active ? `Server: ${active.name}` : `All Servers (${servers.length})`}
        className="inline-flex min-h-[44px] min-w-[44px] items-center justify-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-900/80 px-2.5 py-1.5 text-xs text-zinc-200 transition hover:border-zinc-700 hover:bg-zinc-900 md:min-h-0 md:min-w-0 md:rounded-md md:py-1"
      >
        {active ? (
          <>
            <Server className="h-4 w-4 shrink-0 text-emerald-400 md:h-3.5 md:w-3.5" />
            <span className="hidden max-w-[120px] truncate sm:inline">
              {active.name}
            </span>
          </>
        ) : (
          <>
            <Layers className="h-4 w-4 shrink-0 text-indigo-400 md:h-3.5 md:w-3.5" />
            <span className="hidden sm:inline">
              All Servers ({servers.length})
            </span>
          </>
        )}
        <ChevronDown className="hidden h-3 w-3 text-zinc-500 sm:inline" />
      </button>

      {open && (
        <div className="absolute left-0 top-12 z-40 w-64 rounded-lg border border-zinc-800 bg-zinc-950 p-1.5 shadow-2xl md:top-9">
          <div className="px-2 py-1 text-[10px] font-medium uppercase tracking-wider text-zinc-500">
            Paired Estado Servers
          </div>

          {servers.length > 1 && (
            <button
              type="button"
              onClick={() => selectServer(null)}
              className="flex w-full items-center justify-between rounded-md px-2 py-1.5 text-left text-xs text-zinc-200 hover:bg-zinc-900"
            >
              <span className="flex items-center gap-2">
                <Layers className="h-3.5 w-3.5 text-indigo-400" />
                All Servers (Aggregated Inbox)
              </span>
              {activeId === null && (
                <Check className="h-3.5 w-3.5 text-emerald-400" />
              )}
            </button>
          )}

          <div className="my-1 border-t border-zinc-800/80" />

          {servers.map((srv) => (
            <div
              key={srv.id}
              className="group flex items-center justify-between rounded-md px-2 py-1.5 hover:bg-zinc-900"
            >
              <button
                type="button"
                onClick={() => selectServer(srv.id)}
                className="min-w-0 flex-1 text-left"
              >
                <div className="flex items-center gap-1.5 text-xs font-medium text-zinc-200">
                  <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" />
                  <span className="truncate">{srv.name}</span>
                </div>
                <div className="truncate font-mono text-[10px] text-zinc-500">
                  @{srv.principalHandle} · {srv.baseUrl}
                </div>
              </button>
              <div className="ml-1 flex items-center gap-1">
                {activeId === srv.id && (
                  <Check className="h-3.5 w-3.5 text-emerald-400" />
                )}
                <button
                  type="button"
                  title="Remove server"
                  onClick={() => {
                    transport.removeServer?.(srv.id);
                    onServerChanged();
                  }}
                  className="rounded p-1 text-zinc-600 opacity-0 hover:bg-zinc-800 hover:text-rose-400 group-hover:opacity-100"
                >
                  <Trash2 className="h-3 w-3" />
                </button>
              </div>
            </div>
          ))}

          <div className="mt-1 border-t border-zinc-800/80 pt-1">
            <button
              type="button"
              onClick={() => {
                setOpen(false);
                setPairModal(true);
              }}
              className="flex w-full items-center gap-1.5 rounded-md px-2 py-1.5 text-xs text-emerald-300 hover:bg-zinc-900"
            >
              <Plus className="h-3.5 w-3.5" />
              Pair another server...
            </button>
          </div>
        </div>
      )}

      {pairModal && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs">
          <div className="w-full max-w-sm rounded-xl border border-zinc-800 bg-zinc-950 p-5 shadow-2xl">
            <div className="mb-3 flex items-center justify-between">
              <span className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                <QrCode className="h-4 w-4 text-emerald-400" />
                Pair Remote Server
              </span>
              <button
                type="button"
                onClick={() => setPairModal(false)}
                className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            {error && (
              <div className="mb-3 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
                {error}
              </div>
            )}
            {qrScanAvailable && (
              <div className="mb-3 space-y-2.5">
                <button
                  type="button"
                  disabled={busy || scanningQr}
                  onClick={() => void handleScanQr()}
                  className="flex w-full items-center justify-center gap-2 rounded-lg bg-emerald-500 px-3 py-2.5 text-xs font-semibold text-zinc-950 transition hover:bg-emerald-400 disabled:opacity-50"
                >
                  <Camera className="h-4 w-4" />
                  {scanningQr
                    ? "Opening camera..."
                    : busy
                      ? "Pairing..."
                      : "Scan QR Code"}
                </button>
                <div className="flex items-center gap-2 text-[10px] uppercase tracking-wider text-zinc-500">
                  <span className="h-px flex-1 bg-zinc-800" />
                  <span>or paste link</span>
                  <span className="h-px flex-1 bg-zinc-800" />
                </div>
              </div>
            )}
            <form onSubmit={handlePair} className="space-y-3">
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  QR Pair URL or 5-min Code
                </label>
                <input
                  type="text"
                  required
                  value={pairInput}
                  onChange={(e) => setPairInput(e.target.value)}
                  placeholder="estado://pair?... or https://host/pair?code=..."
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                />
              </div>
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Base URL (only if pasting raw code)
                </label>
                <input
                  type="text"
                  value={baseUrl}
                  onChange={(e) => setBaseUrl(e.target.value)}
                  placeholder="https://estado.example.com"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                />
              </div>
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Display Name
                </label>
                <input
                  type="text"
                  value={nickname}
                  onChange={(e) => setNickname(e.target.value)}
                  placeholder="Workstation / Team Server"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                />
              </div>
              <div className="flex justify-end gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => setPairModal(false)}
                  className="rounded-lg border border-zinc-800 px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-200"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={busy}
                  className="rounded-lg bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-50"
                >
                  {busy ? "Pairing..." : "Pair Server"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}
