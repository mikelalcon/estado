import { useEffect, useState } from "react";
import {
  ArrowRight,
  Camera,
  Fingerprint,
  Github,
  KeyRound,
  QrCode,
  ShieldCheck,
  Sparkles,
  Terminal,
} from "lucide-react";
import type { EstadoTransport } from "../transport/types";
import type {
  AuthMeResponse,
  AuthProvidersResponse,
  InvitePreviewResponse,
} from "../types/estado";

interface AuthScreenProps {
  transport: EstadoTransport;
  connectionError?: string | null;
  initialBootstrapSecret?: string | null;
  onAuthenticated: (me: AuthMeResponse) => void;
  onEnterDemo: () => void;
}

export function AuthScreen({
  transport,
  connectionError,
  initialBootstrapSecret,
  onAuthenticated,
  onEnterDemo,
}: AuthScreenProps) {
  const [providers, setProviders] = useState<AuthProvidersResponse | null>(null);
  const [loadingProviders, setLoadingProviders] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(connectionError ?? null);

  // First-time admin bootstrap state
  const [handle, setHandle] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [bootstrapSecret, setBootstrapSecret] = useState(
    initialBootstrapSecret ?? "",
  );

  useEffect(() => {
    if (connectionError !== undefined) {
      setError(connectionError);
    }
  }, [connectionError]);

  useEffect(() => {
    if (initialBootstrapSecret) {
      setBootstrapSecret(initialBootstrapSecret);
    }
  }, [initialBootstrapSecret]);

  // Invite token state
  const [showInvite, setShowInvite] = useState(false);
  const [inviteToken, setInviteToken] = useState("");
  const [invitePreview, setInvitePreview] =
    useState<InvitePreviewResponse | null>(null);
  const [inviteHandle, setInviteHandle] = useState("");

  // Mobile QR pair state
  const [pairUrlOrCode, setPairUrlOrCode] = useState("");
  const [serverBaseUrl, setServerBaseUrl] = useState("");
  const [serverName, setServerName] = useState("");
  const [qrScanAvailable, setQrScanAvailable] = useState(false);
  const [scanningQr, setScanningQr] = useState(false);

  const isMobile = transport.capabilities.multiServer;

  useEffect(() => {
    let alive = true;
    if (isMobile && transport.canScanQr) {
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
  }, [isMobile, transport]);

  useEffect(() => {
    let alive = true;
    // Check URL for ?invite=token
    const params = new URLSearchParams(window.location.search);
    const urlInvite = params.get("token") || params.get("invite");
    if (urlInvite) {
      setShowInvite(true);
      setInviteToken(urlInvite);
    }

    transport
      .getAuthProviders()
      .then((res) => {
        if (alive) setProviders(res);
      })
      .catch(() => {
        if (alive) setProviders(null);
      })
      .finally(() => {
        if (alive) setLoadingProviders(false);
      });
    return () => {
      alive = false;
    };
  }, [transport]);

  const handleLocalBootstrap = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmedHandle = handle.trim().replace(/^@+/, "");
    if (!trimmedHandle) {
      setError("Choose an admin handle (e.g. alex) to continue.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const me = await transport.localBootstrap({
        handle: trimmedHandle,
        display_name: displayName.trim() || undefined,
        secret: bootstrapSecret.trim() || undefined,
      });
      onAuthenticated(me);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "First-time admin setup failed",
      );
    } finally {
      setBusy(false);
    }
  };

  const handlePasskey = async () => {
    setBusy(true);
    setError(null);
    try {
      const me = await transport.loginWithPasskey(handle.trim() || undefined);
      onAuthenticated(me);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Passkey sign-in failed");
    } finally {
      setBusy(false);
    }
  };

  const handlePreviewInvite = async () => {
    if (!inviteToken.trim()) return;
    setBusy(true);
    setError(null);
    try {
      const prev = await transport.previewInvite(inviteToken.trim());
      setInvitePreview(prev);
      if (prev.suggested_handle) setInviteHandle(prev.suggested_handle);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Invalid invite token");
    } finally {
      setBusy(false);
    }
  };

  const handleAcceptInvite = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const me = await transport.acceptInvite({
        token: inviteToken.trim(),
        handle: inviteHandle.trim() || undefined,
      });
      onAuthenticated(me);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not accept invite");
    } finally {
      setBusy(false);
    }
  };

  const completePairingExchange = async (
    rawInput: string,
    opts?: { baseUrl?: string; name?: string },
  ) => {
    setBusy(true);
    setError(null);
    try {
      if (transport.exchangePairingCode) {
        await transport.exchangePairingCode(rawInput, {
          baseUrl: opts?.baseUrl,
          name: opts?.name,
        });
      } else if (transport.pairRemoteServer) {
        await transport.pairRemoteServer({
          baseUrl: opts?.baseUrl ?? "",
          code: rawInput,
          name: opts?.name,
        });
      } else {
        return;
      }
      const me = await transport.getAuthMe();
      if (!me) throw new Error("Paired server did not return principal profile");
      onAuthenticated(me);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "QR pairing exchange failed",
      );
    } finally {
      setBusy(false);
    }
  };

  const handleMobilePair = async (e: React.FormEvent) => {
    e.preventDefault();
    await completePairingExchange(pairUrlOrCode, {
      baseUrl: serverBaseUrl,
      name: serverName || undefined,
    });
  };

  const handleScanQr = async () => {
    if (!transport.scanQrCode || busy || scanningQr) return;
    setScanningQr(true);
    setError(null);
    try {
      const scanned = await transport.scanQrCode();
      if (!scanned) return;
      setPairUrlOrCode(scanned);
      await completePairingExchange(scanned, {
        name: serverName || undefined,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "QR scan failed");
    } finally {
      setScanningQr(false);
    }
  };

  const oauthRedirectTo =
    typeof window !== "undefined" && window.location.pathname === "/device"
      ? `${window.location.pathname}${window.location.search}`
      : "/";

  return (
    <div className="flex h-full w-full items-center justify-center overflow-y-auto bg-zinc-950 px-4 py-10">
      <div className="w-full max-w-md space-y-6">
        {/* Brand header */}
        <div className="space-y-2 text-center">
          <div className="mx-auto flex h-11 w-11 items-center justify-center rounded-xl border border-zinc-800 bg-zinc-900">
            <Terminal className="h-5 w-5 text-emerald-400" />
          </div>
          <h1 className="text-lg font-semibold tracking-tight text-zinc-100">
            Estado
          </h1>
          <p className="text-xs text-zinc-400">
            {isMobile
              ? "Thin multi-server mobile shell · Pair with any Estado v2 server"
              : "Passwordless coordination for your AI coding agents"}
          </p>
        </div>

        <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/50 p-5 shadow-2xl shadow-black/40">
          {error && (
            <div className="mb-4 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
              {error}
            </div>
          )}

          {isMobile ? (
            /* Mobile Multi-Server QR Pairing Form */
            <form onSubmit={handleMobilePair} className="space-y-3.5">
              <div className="flex items-center gap-2 text-xs font-medium text-zinc-200">
                <QrCode className="h-4 w-4 text-emerald-400" />
                Pair an Estado Server (5-min single-use code)
              </div>

              {qrScanAvailable && (
                <>
                  <button
                    type="button"
                    disabled={busy || scanningQr}
                    onClick={() => void handleScanQr()}
                    className="flex w-full items-center justify-center gap-2 rounded-lg bg-emerald-500 px-3.5 py-2.5 text-xs font-semibold text-zinc-950 shadow-md shadow-emerald-500/15 transition hover:bg-emerald-400 disabled:opacity-50"
                  >
                    <Camera className="h-4 w-4" />
                    {scanningQr
                      ? "Opening camera..."
                      : busy
                        ? "Connecting..."
                        : "Scan QR Code"}
                  </button>
                  <div className="flex items-center gap-2 text-[10px] uppercase tracking-wider text-zinc-500">
                    <span className="h-px flex-1 bg-zinc-800" />
                    <span>or paste pairing link</span>
                    <span className="h-px flex-1 bg-zinc-800" />
                  </div>
                </>
              )}

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  QR Pair URL or 5-min Code
                </label>
                <input
                  type="text"
                  required
                  value={pairUrlOrCode}
                  onChange={(e) => setPairUrlOrCode(e.target.value)}
                  placeholder="estado://pair?... or https://server/pair?code=..."
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>
              <div className="grid grid-cols-2 gap-2.5">
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Server URL (if raw code)
                  </label>
                  <input
                    type="text"
                    value={serverBaseUrl}
                    onChange={(e) => setServerBaseUrl(e.target.value)}
                    placeholder="https://estado.local"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                  />
                </div>
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Nickname (optional)
                  </label>
                  <input
                    type="text"
                    value={serverName}
                    onChange={(e) => setServerName(e.target.value)}
                    placeholder="MacBook Pro"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                  />
                </div>
              </div>
              <button
                type="submit"
                disabled={busy}
                className="flex w-full items-center justify-center gap-2 rounded-lg bg-zinc-100 px-3 py-2 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
              >
                {busy ? "Exchanging code..." : "Pair & Connect"}
                <ArrowRight className="h-3.5 w-3.5" />
              </button>
            </form>
          ) : (
            /* Single-Server Web PWA Passwordless Auth */
            <div className="space-y-4">
              {loadingProviders ? (
                <div className="py-4 text-center text-xs text-zinc-500">
                  Detecting server auth providers...
                </div>
              ) : (
                <>
                  {/* First-Time Admin Setup (both Local Solo and Team modes when 0 humans exist) */}
                  {(providers?.bootstrap_required ||
                    Boolean(initialBootstrapSecret)) && (
                    <form onSubmit={handleLocalBootstrap} className="space-y-2.5">
                      <div className="flex items-center justify-between">
                        <span className="flex items-center gap-1.5 text-xs font-medium text-zinc-200">
                          <ShieldCheck className="h-3.5 w-3.5 text-emerald-400" />
                          First-Time Admin Setup
                        </span>
                        <span className="rounded bg-emerald-500/10 px-1.5 py-0.5 text-[10px] font-medium text-emerald-300">
                          {providers?.mode === "team" ? "team admin" : "local"}
                        </span>
                      </div>
                      <p className="text-[11px] text-zinc-400">
                        Choose the handle and display name for the first admin
                        account on this server.
                      </p>
                      <div className="space-y-2">
                        <div>
                          <label className="mb-1 block text-[11px] text-zinc-400">
                            Admin Handle <span className="text-rose-400">*</span>
                          </label>
                          <div className="flex items-center rounded-lg border border-zinc-800 bg-zinc-950 focus-within:border-zinc-600">
                            <span className="pl-2.5 text-xs text-zinc-500">@</span>
                            <input
                              type="text"
                              value={handle}
                              onChange={(e) => setHandle(e.target.value)}
                              placeholder="your-handle"
                              autoFocus
                              required
                              className="w-full bg-transparent px-1.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:outline-none"
                            />
                          </div>
                        </div>
                        <div>
                          <label className="mb-1 block text-[11px] text-zinc-400">
                            Display Name{" "}
                            <span className="text-zinc-600">(optional)</span>
                          </label>
                          <input
                            type="text"
                            value={displayName}
                            onChange={(e) => setDisplayName(e.target.value)}
                            placeholder="Your Name"
                            className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                          />
                        </div>
                        {initialBootstrapSecret ? (
                          <div className="flex items-center justify-between rounded-lg border border-emerald-500/25 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-200">
                            <span>One-time setup token loaded from URL</span>
                            <ShieldCheck className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                          </div>
                        ) : (
                          <div>
                            <label className="mb-1 block text-[11px] text-zinc-400">
                              One-Time Setup Secret{" "}
                              <span className="text-rose-400">*</span>
                            </label>
                            <input
                              type="password"
                              value={bootstrapSecret}
                              onChange={(e) => setBootstrapSecret(e.target.value)}
                              placeholder="Paste secret from server startup log"
                              required
                              className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                            />
                          </div>
                        )}
                      </div>
                      <button
                        type="submit"
                        disabled={busy || !handle.trim()}
                        className="flex w-full items-center justify-center gap-2 rounded-lg bg-zinc-100 px-3.5 py-2 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
                      >
                        {busy ? "Creating admin account..." : "Create Admin Account"}
                        <ArrowRight className="h-3.5 w-3.5" />
                      </button>
                    </form>
                  )}

                  {/* OAuth & Passkey buttons */}
                  <div className="space-y-2 border-t border-zinc-800/80 pt-3.5">
                    {providers?.providers.github && (
                      <a
                        href={transport.getOAuthStartUrl("github", oauthRedirectTo)}
                        className="flex w-full items-center justify-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs font-medium text-zinc-200 transition hover:border-zinc-700 hover:bg-zinc-900"
                      >
                        <Github className="h-3.5 w-3.5" />
                        Continue with GitHub
                      </a>
                    )}
                    {providers?.providers.google && (
                      <a
                        href={transport.getOAuthStartUrl("google", oauthRedirectTo)}
                        className="flex w-full items-center justify-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs font-medium text-zinc-200 transition hover:border-zinc-700 hover:bg-zinc-900"
                      >
                        Continue with Google
                      </a>
                    )}
                    <button
                      type="button"
                      onClick={handlePasskey}
                      disabled={busy}
                      className="flex w-full items-center justify-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs font-medium text-zinc-200 transition hover:border-zinc-700 hover:bg-zinc-900 disabled:opacity-50"
                    >
                      <Fingerprint className="h-3.5 w-3.5 text-indigo-400" />
                      Sign in with Passkey
                    </button>
                  </div>

                  {/* Team Invite Acceptance */}
                  <div className="border-t border-zinc-800/80 pt-3">
                    {!showInvite ? (
                      <button
                        type="button"
                        onClick={() => setShowInvite(true)}
                        className="flex w-full items-center justify-center gap-1.5 text-[11px] text-zinc-400 transition hover:text-zinc-200"
                      >
                        <KeyRound className="h-3 w-3" />
                        Have a team invite token?
                      </button>
                    ) : (
                      <form onSubmit={handleAcceptInvite} className="space-y-2.5">
                        <div className="flex gap-2">
                          <input
                            type="text"
                            value={inviteToken}
                            onChange={(e) => setInviteToken(e.target.value)}
                            placeholder="Paste invite token"
                            className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                          />
                          <button
                            type="button"
                            onClick={handlePreviewInvite}
                            disabled={busy}
                            className="shrink-0 rounded-lg border border-zinc-700 px-2.5 py-1.5 text-[11px] text-zinc-200 hover:bg-zinc-800"
                          >
                            Verify
                          </button>
                        </div>
                        {invitePreview && (
                          <div className="space-y-2 rounded-lg border border-zinc-800 bg-zinc-950/70 p-2.5">
                            <div className="text-[11px] text-zinc-400">
                              Valid invite · role{" "}
                              <span className="font-mono text-zinc-200">
                                {invitePreview.project_role ?? invitePreview.server_role}
                              </span>
                            </div>
                            <div className="flex gap-2">
                              <input
                                type="text"
                                value={inviteHandle}
                                onChange={(e) => setInviteHandle(e.target.value)}
                                placeholder="Choose @handle"
                                required
                                className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:outline-none"
                              />
                              <button
                                type="submit"
                                disabled={busy}
                                className="shrink-0 rounded-md bg-emerald-500 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-emerald-400"
                              >
                                Join
                              </button>
                            </div>
                          </div>
                        )}
                      </form>
                    )}
                  </div>
                </>
              )}
            </div>
          )}
        </div>

        {/* Graceful Offline / Demo Preview Fallback */}
        <div className="flex flex-col items-center gap-2 text-center">
          <button
            type="button"
            onClick={onEnterDemo}
            className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-900/70 px-3.5 py-1.5 text-xs font-medium text-zinc-300 transition hover:border-zinc-700 hover:bg-zinc-900 hover:text-zinc-100"
          >
            <Sparkles className="h-3.5 w-3.5 text-indigo-400" />
            Explore Interactive Demo Workspace
          </button>
          <p className="text-[11px] text-zinc-500">
            Inspect Inbox, Pace/Burnup, Workflow Board, Rooms &amp; Party without a live server.
          </p>
        </div>
      </div>
    </div>
  );
}
