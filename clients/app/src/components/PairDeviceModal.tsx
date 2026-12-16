import { useEffect, useState } from "react";
import {
  AlertTriangle,
  Check,
  Copy,
  Globe,
  QrCode,
  RefreshCw,
  ShieldCheck,
  X,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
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
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [remainingSecs, setRemainingSecs] = useState(300);

  useBackHandler(true, onClose);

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
      setCopiedUrl(true);
      setTimeout(() => setCopiedUrl(false), 1800);
    } catch {
      // ignore
    }
  };

  const mins = Math.floor(remainingSecs / 60);
  const secs = remainingSecs % 60;
  const qrDataUri =
    pair?.qr_svg && pair.qr_svg.trim().length > 0
      ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(pair.qr_svg)}`
      : null;

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs">
      <div className="w-full max-w-sm rounded-xl border border-zinc-800 bg-zinc-950 p-5 shadow-2xl">
        <div className="mb-3 flex items-center justify-between">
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

        <p className="mb-3.5 text-xs text-zinc-400">
          Scan once with the Estado Android app to connect and sign in. Codes
          are single-use, expire in 5 minutes, and never embed bearer tokens.
        </p>

        {error && (
          <div className="mb-3 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
            {error}
          </div>
        )}

        {loading ? (
          <div className="flex h-56 items-center justify-center rounded-xl border border-zinc-800 bg-zinc-900/50 text-xs text-zinc-500">
            Generating 5-minute pairing code...
          </div>
        ) : pair ? (
          <div className="space-y-3">
            {/* Transport Security Mode Pill */}
            {(pair.lan_tls_enabled || pair.public_https_enabled) && (
              <div className="flex flex-wrap items-center justify-center gap-1.5">
                {pair.lan_tls_enabled && (
                  <span className="inline-flex items-center gap-1 rounded-full border border-emerald-500/35 bg-emerald-500/10 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                    <ShieldCheck className="h-3 w-3" />
                    Pinned LAN TLS
                  </span>
                )}
                {pair.public_https_enabled && (
                  <span className="inline-flex items-center gap-1 rounded-full border border-sky-500/35 bg-sky-500/10 px-2 py-0.5 text-[10px] font-medium text-sky-300">
                    <Globe className="h-3 w-3" />
                    Public HTTPS
                  </span>
                )}
              </div>
            )}

            {/* Safe Zero-HTML QR Code Container */}
            {qrDataUri && (
              <div className="mx-auto flex h-56 w-56 items-center justify-center overflow-hidden rounded-xl border border-zinc-800 bg-white p-3">
                <img
                  src={qrDataUri}
                  alt="Pairing QR code"
                  className="h-full w-full object-contain"
                />
              </div>
            )}

            {/* Localhost-only / Pairing Hint Callout */}
            {pair.pairing_hint && pair.pairing_hint.trim().length > 0 && (
              <div className="flex items-start gap-2 rounded-lg border border-amber-500/35 bg-amber-500/10 px-3 py-2 text-[11px] leading-relaxed text-amber-200">
                <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
                <span>{pair.pairing_hint}</span>
              </div>
            )}

            {/* Copyable Pair URL + Single-Use Code */}
            <div className="space-y-1.5 rounded-lg border border-zinc-800 bg-zinc-900/60 px-3 py-2.5">
              <div className="flex items-center justify-between gap-2">
                <div className="min-w-0">
                  <div className="text-[10px] uppercase tracking-wider text-zinc-500">
                    Pairing URL · Code{" "}
                    <span className="font-mono text-zinc-300">{pair.code}</span>
                  </div>
                  <div
                    title={pair.pair_url}
                    className="mt-0.5 truncate font-mono text-[11px] text-zinc-200"
                  >
                    {pair.pair_url}
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => void copyUrl()}
                  className="inline-flex shrink-0 items-center gap-1 rounded-md border border-zinc-700 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-200 transition hover:bg-zinc-800"
                >
                  {copiedUrl ? (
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
