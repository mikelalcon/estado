import { useEffect, useState } from "react";
import { Check, Copy, QrCode, RefreshCw, X } from "lucide-react";
import type { EstadoTransport } from "../transport/types";
import type { CreatePairResponse } from "../types/estado";

interface PairDeviceModalProps {
  transport: EstadoTransport;
  onClose: () => void;
}

export function PairDeviceModal({ transport, onClose }: PairDeviceModalProps) {
  const [pair, setPair] = useState<CreatePairResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [remainingSecs, setRemainingSecs] = useState(300);

  const generate = async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await transport.createPairingCode("Estado Mobile");
      setPair(res);
      setRemainingSecs(
        Math.max(0, Math.floor((res.expires_at_ms - Date.now()) / 1000)),
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to create pairing code",
      );
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void generate();
  }, []);

  useEffect(() => {
    if (!pair) return;
    const id = setInterval(() => {
      setRemainingSecs(
        Math.max(0, Math.floor((pair.expires_at_ms - Date.now()) / 1000)),
      );
    }, 1000);
    return () => clearInterval(id);
  }, [pair]);

  const copyUrl = async () => {
    if (!pair) return;
    try {
      await navigator.clipboard.writeText(pair.pair_url);
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    } catch {
      // ignore
    }
  };

  const mins = Math.floor(remainingSecs / 60);
  const secs = remainingSecs % 60;

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs">
      <div className="w-full max-w-sm rounded-xl border border-zinc-800 bg-zinc-950 p-5 shadow-2xl">
        <div className="mb-4 flex items-center justify-between">
          <div className="flex items-center gap-2 text-sm font-medium text-zinc-100">
            <QrCode className="h-4 w-4 text-emerald-400" />
            Pair Mobile Device
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded-md p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <p className="mb-4 text-xs text-zinc-400">
          Scan with the Estado Mobile shell. Codes are single-use, expire in 5
          minutes, and never embed bearer tokens in the QR payload.
        </p>

        {error && (
          <div className="mb-3 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
            {error}
          </div>
        )}

        {loading ? (
          <div className="flex h-48 items-center justify-center rounded-lg border border-zinc-800 bg-zinc-900/50 text-xs text-zinc-500">
            Generating 5-minute pairing code...
          </div>
        ) : pair ? (
          <div className="space-y-3">
            <div
              className="mx-auto flex h-48 w-48 items-center justify-center overflow-hidden rounded-lg border border-zinc-800 bg-white p-2"
              dangerouslySetInnerHTML={{ __html: pair.qr_svg }}
            />
            <div className="flex items-center justify-between rounded-lg border border-zinc-800 bg-zinc-900/60 px-3 py-2">
              <div className="min-w-0">
                <div className="text-[10px] uppercase tracking-wider text-zinc-500">
                  Single-use code
                </div>
                <div className="truncate font-mono text-xs text-zinc-100">
                  {pair.code}
                </div>
              </div>
              <button
                type="button"
                onClick={copyUrl}
                className="ml-2 inline-flex shrink-0 items-center gap-1 rounded-md border border-zinc-700 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-200 hover:bg-zinc-800"
              >
                {copied ? (
                  <>
                    <Check className="h-3 w-3 text-emerald-400" />
                    Copied
                  </>
                ) : (
                  <>
                    <Copy className="h-3 w-3" />
                    Copy URL
                  </>
                )}
              </button>
            </div>
            <div className="flex items-center justify-between text-[11px] text-zinc-400">
              <span className="tabular-nums">
                {remainingSecs > 0
                  ? `Expires in ${mins}:${String(secs).padStart(2, "0")}`
                  : "Expired"}
              </span>
              <button
                type="button"
                onClick={() => void generate()}
                className="inline-flex items-center gap-1 text-zinc-300 hover:text-white"
              >
                <RefreshCw className="h-3 w-3" />
                Regenerate
              </button>
            </div>
          </div>
        ) : null}
      </div>
    </div>
  );
}
