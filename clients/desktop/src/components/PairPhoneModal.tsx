import { useEffect, useState } from "react";
import {
  Check,
  Copy,
  QrCode,
  ShieldAlert,
  Smartphone,
  Trash2,
  X,
} from "lucide-react";
import {
  listLocalPairedClients,
  pairLocalDevice,
  revokeLocalClient,
  type PairDeviceResponse,
  type PairedClientInfo,
} from "../api";
import { formatClock } from "../utils";

interface PairPhoneModalProps {
  open: boolean;
  onClose: () => void;
  onToast: (msg: string, tone?: "ok" | "err") => void;
}

export function PairPhoneModal({
  open,
  onClose,
  onToast,
}: PairPhoneModalProps) {
  const [deviceName, setDeviceName] = useState("pixel");
  const [customAddr, setCustomAddr] = useState("");
  const [payload, setPayload] = useState<PairDeviceResponse | null>(null);
  const [clients, setClients] = useState<PairedClientInfo[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    if (!open) return;
    setError(null);
    setCopied(false);
    listLocalPairedClients()
      .then(setClients)
      .catch(() => {});
  }, [open]);

  if (!open) return null;

  const handleGenerate = async (e: React.FormEvent) => {
    e.preventDefault();
    const name = deviceName.trim();
    if (!name) return;
    setBusy(true);
    setError(null);
    try {
      const res = await pairLocalDevice(name, customAddr);
      setPayload(res);
      const list = await listLocalPairedClients();
      setClients(list);
      onToast(
        res.is_new
          ? `Paired new device "${res.name}"`
          : `Loaded existing code for "${res.name}"`
      );
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRevoke = async (name: string) => {
    try {
      const next = await revokeLocalClient(name);
      setClients(next);
      if (payload?.name === name) setPayload(null);
      onToast(`Revoked "${name}"`);
    } catch (err) {
      onToast(String(err), "err");
    }
  };

  const handleCopyUrl = () => {
    if (!payload) return;
    navigator.clipboard
      .writeText(payload.url)
      .then(() => {
        setCopied(true);
        onToast("Copied pair URL");
        setTimeout(() => setCopied(false), 2000);
      })
      .catch(() => onToast("Failed to copy URL", "err"));
  };

  const qrDataUri = payload
    ? `data:image/svg+xml;utf8,${encodeURIComponent(payload.qr_svg)}`
    : null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/65 p-4 backdrop-blur-[1px]"
      onClick={onClose}
    >
      <div
        className="flex max-h-[90vh] w-full max-w-lg flex-col overflow-hidden rounded-2xl border border-zinc-800 bg-zinc-900 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
          <div className="flex items-center gap-2">
            <QrCode className="h-4 w-4 text-sky-400" />
            <h2 className="text-sm font-semibold text-zinc-100">
              Pair a phone or remote client
            </h2>
          </div>
          <button
            onClick={onClose}
            className="rounded-md p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex-1 space-y-4 overflow-y-auto p-5">
          <form onSubmit={handleGenerate} className="space-y-3">
            <div className="grid grid-cols-2 gap-2.5">
              <div>
                <label className="mb-1 block text-[11px] font-medium text-zinc-400">
                  Device name
                </label>
                <input
                  type="text"
                  value={deviceName}
                  onChange={(e) => setDeviceName(e.target.value)}
                  placeholder="pixel, ipad, laptop"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 outline-none focus:border-sky-500/70"
                />
              </div>
              <div>
                <label className="mb-1 block text-[11px] font-medium text-zinc-400">
                  Address override <span className="text-zinc-600">(opt.)</span>
                </label>
                <input
                  type="text"
                  value={customAddr}
                  onChange={(e) => setCustomAddr(e.target.value)}
                  placeholder="auto (LAN / Tailscale)"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 outline-none focus:border-sky-500/70"
                />
              </div>
            </div>

            {error && (
              <div className="rounded-lg border border-rose-500/35 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
                {error}
              </div>
            )}

            <button
              type="submit"
              disabled={busy || !deviceName.trim()}
              className="inline-flex w-full items-center justify-center gap-1.5 rounded-lg bg-sky-500 px-3 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-sky-400 disabled:opacity-50"
            >
              <QrCode className="h-3.5 w-3.5" />
              <span>{busy ? "Generating..." : "Generate QR & pair URL"}</span>
            </button>
          </form>

          {payload && qrDataUri && (
            <div className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-950/70 p-4">
              <div className="flex flex-col items-center gap-3 sm:flex-row sm:items-start">
                <div className="shrink-0 overflow-hidden rounded-xl bg-white p-2 shadow-lg">
                  <img
                    src={qrDataUri}
                    alt={`Pair QR code for ${payload.name}`}
                    className="h-40 w-40"
                  />
                </div>
                <div className="min-w-0 flex-1 space-y-2">
                  <div className="flex items-center gap-1.5 text-xs font-semibold text-zinc-100">
                    <Smartphone className="h-3.5 w-3.5 text-emerald-400" />
                    <span>{payload.name}</span>
                    <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] font-normal text-zinc-400">
                      {payload.is_new ? "new token" : "existing token"}
                    </span>
                  </div>
                  <p className="text-[11px] leading-relaxed text-zinc-400">
                    Scan with the estado mobile app, or paste the URL below into
                    another desktop client or{" "}
                    <code className="font-mono text-zinc-300">
                      estado connect
                    </code>
                    .
                  </p>
                  <div className="flex flex-wrap gap-1">
                    {payload.addrs.map((a) => (
                      <span
                        key={a}
                        className="rounded bg-zinc-800/90 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300"
                      >
                        {a}
                      </span>
                    ))}
                  </div>
                  <button
                    type="button"
                    onClick={handleCopyUrl}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800 px-2.5 py-1.5 text-[11px] font-medium text-zinc-100 transition hover:bg-zinc-700"
                  >
                    {copied ? (
                      <Check className="h-3.5 w-3.5 text-emerald-400" />
                    ) : (
                      <Copy className="h-3.5 w-3.5 text-zinc-400" />
                    )}
                    <span>{copied ? "Copied!" : "Copy pair URL"}</span>
                  </button>
                </div>
              </div>

              <div className="flex items-start gap-2 rounded-lg border border-amber-500/20 bg-amber-500/5 px-2.5 py-2 text-[10px] leading-relaxed text-amber-200/85">
                <ShieldAlert className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
                <span>
                  Anyone with this code can read your projects and steer agents
                  on this machine. Share only with your own devices.
                </span>
              </div>
            </div>
          )}

          {/* Currently paired devices */}
          {clients.length > 0 && (
            <div>
              <div className="mb-1.5 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                Paired devices ({clients.length})
              </div>
              <div className="divide-y divide-zinc-800/60 overflow-hidden rounded-xl border border-zinc-800 bg-zinc-950/60">
                {clients.map((c) => (
                  <div
                    key={c.name}
                    className="flex items-center justify-between gap-2 px-3 py-2 text-xs"
                  >
                    <div className="min-w-0">
                      <span className="font-mono font-medium text-zinc-200">
                        {c.name}
                      </span>
                      <span className="ml-2 text-[10px] text-zinc-500">
                        paired {formatClock(c.created)}
                      </span>
                    </div>
                    <button
                      onClick={() => void handleRevoke(c.name)}
                      title={`Revoke ${c.name}`}
                      className="inline-flex items-center gap-1 rounded px-2 py-1 text-[11px] text-zinc-400 transition hover:bg-rose-500/15 hover:text-rose-300"
                    >
                      <Trash2 className="h-3 w-3" />
                      <span>Revoke</span>
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
