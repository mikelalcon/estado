// Thin Multi-Server Mobile Shell Transport (Phase 3 / 78.4)
// - Multi-server registry (`ServerProfile[]`)
// - v2 5-minute single-use QR pair-code exchange (`POST /v1/auth/pair/exchange`)
// - Cross-server aggregated "Needs You" calm inbox
// - Offline snapshot read-cache + FIFO idempotent outbox flushing per server on reconnect
// - Compatible with Tauri 2 Mobile native bridge when running inside the mobile shell

import { normalizeHarnessPresets } from "../lib/harnessBuilder";
import {
  normalizeServerAddr,
  parsePairInput,
  type ParsedPairInput,
} from "../lib/pairUri";
import {
  createBrowserStorage,
  OfflineOutbox,
  SnapshotCache,
  type OutboxMutation,
} from "../lib/offlineOutbox";
import type {
  AgentRoleProfile,
  AgentRosterEntry,
  AgentTelemetry,
  Approval,
  ApprovalVerdict,
  ApproveArtifactInput,
  ApproveArtifactResponse,
  Artifact,
  ArtifactDetail,
  AuthMeResponse,
  AuthProvidersResponse,
  CalmInboxResponse,
  CodeMode,
  CreateArtifactInput,
  CreateInviteResponse,
  CreatePairResponse,
  CredentialRecord,
  Decision,
  DecisionStatus,
  DeliveryMode,
  DeviceCodeInfo,
  EntityKind,
  Epic,
  EventEnvelope,
  ExchangePairResponse,
  ExternalIdentitiesResponse,
  ExternalIdentity,
  FolderInspectResponse,
  HarnessPresetInfo,
  ImportV1Options,
  InboundTrustPolicy,
  InboxItem,
  InboxTier,
  InsightReport,
  InvitePreviewResponse,
  JoinAgentResponse,
  ListArtifactsOpts,
  Message,
  Milestone,
  MintAgentTokenResponse,
  PasskeySummary,
  PickHistoryEntry,
  PolicyLayer,
  PoolMode,
  Project,
  ProjectConnector,
  ProjectHarnessResponse,
  ProjectMembership,
  ProjectOverviewResponse,
  ProjectRole,
  PromoteInsightRecommendationResponse,
  PutHarnessLayerResponse,
  QuarantineItem,
  Question,
  RevokeCredentialResponse,
  Room,
  RunAnalystResponse,
  SearchHit,
  ServerRole,
  SpawnerPolicy,
  SyncProvider,
  Task,
  TaskSize,
  TaskStatus,
  Thread,
  ThreadSubscription,
  UpdateArtifactInput,
  V1ImportSummary,
} from "../types/estado";
import {
  ApiHttpError,
  normalizeInsightReports,
  type ClientCapabilities,
  type ConnectionState,
  type DiscoveredLanServer,
  type EstadoTransport,
  type ServerProfile,
  type StreamEvent,
} from "./types";

const SERVERS_STORAGE_KEY = "estado:v2:mobile_servers";
const ACTIVE_SERVER_KEY = "estado:v2:mobile_active_server";

export { parsePairInput, type ParsedPairInput };

interface TauriInternalsLike {
  invoke: <T = unknown>(
    cmd: string,
    args?: Record<string, unknown>,
  ) => Promise<T>;
}

interface TauriGlobalEventLike {
  listen?: <T = unknown>(
    event: string,
    handler: (ev: { payload: T }) => void,
  ) => Promise<() => void>;
}

interface V2BridgeResponse {
  status: number;
  body?: string | null;
  data?: unknown;
}

interface V2SseEventPayload {
  streamId?: string;
  stream_id?: string;
  event?: string;
  type?: string;
  data?: unknown;
}

/**
 * Safely detect the native Tauri v2 runtime via `window.__TAURI_INTERNALS__`
 * without any static native-bridge package imports so Web PWA bundles stay pure.
 */
export function getTauriInvoke(): TauriInternalsLike["invoke"] | null {
  if (typeof window === "undefined") return null;
  const internals = (
    window as unknown as { __TAURI_INTERNALS__?: TauriInternalsLike }
  ).__TAURI_INTERNALS__;
  return typeof internals?.invoke === "function"
    ? internals.invoke.bind(internals)
    : null;
}

function getTauriEventListen(): TauriGlobalEventLike["listen"] | null {
  if (typeof window === "undefined") return null;
  const globalTauri = (
    window as unknown as { __TAURI__?: { event?: TauriGlobalEventLike } }
  ).__TAURI__;
  return typeof globalTauri?.event?.listen === "function"
    ? globalTauri.event.listen.bind(globalTauri.event)
    : null;
}

/**
 * Check if native camera QR scanning is available in the current runtime (Android Tauri shell).
 */
export async function canScanQr(): Promise<boolean> {
  const invoke = getTauriInvoke();
  if (!invoke) return false;
  try {
    const res = await invoke<boolean | { available?: boolean }>("v2_can_scan_qr");
    if (typeof res === "boolean") return res;
    if (res && typeof res === "object") return Boolean(res.available);
    return false;
  } catch {
    return false;
  }
}

/**
 * Launch the native camera QR scanner and return the scanned string (or `null` if cancelled/unavailable).
 */
export async function scanQrCode(): Promise<string | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    const res = await invoke<
      string | { content?: string; raw?: string; payload?: string } | null
    >("v2_scan_qr");
    if (!res) return null;
    if (typeof res === "string") {
      const trimmed = res.trim();
      return trimmed.length > 0 ? trimmed : null;
    }
    if (typeof res === "object") {
      const val = res.content ?? res.raw ?? res.payload;
      if (typeof val === "string" && val.trim().length > 0) {
        return val.trim();
      }
    }
    return null;
  } catch {
    return null;
  }
}

export class MobileTransport implements EstadoTransport {
  readonly capabilities: ClientCapabilities = {
    multiServer: true,
    canConnectRemoteServer: true,
    canGeneratePairCode: false,
    nativeVoice: true,
    pushNotifications: true,
    offlineQueue: true,
    authMethods: ["qr_pair", "device_code", "passkey"],
  };

  private storage = createBrowserStorage();
  private outbox = new OfflineOutbox(this.storage, "estado:v2:mobile_outbox");
  private cache = new SnapshotCache(this.storage, "estado:v2:mobile_cache:");
  private servers: ServerProfile[] = [];
  private activeServerId: string | null = null;
  private connectionState: ConnectionState =
    typeof navigator !== "undefined" && !navigator.onLine
      ? "offline"
      : "connected";
  private statusListeners = new Set<() => void>();

  constructor() {
    this.loadServers();
    this.outbox.subscribe(() => this.emitStatus());
    if (typeof window !== "undefined") {
      window.addEventListener("online", () => {
        this.setConnectionState("connected");
        void this.flushOutbox();
      });
      window.addEventListener("offline", () => {
        this.setConnectionState("offline");
      });
    }
  }

  private loadServers(): void {
    try {
      const raw = this.storage.getItem(SERVERS_STORAGE_KEY);
      this.servers = raw ? (JSON.parse(raw) as ServerProfile[]) : [];
    } catch {
      this.servers = [];
    }
    const savedActive = this.storage.getItem(ACTIVE_SERVER_KEY);
    if (savedActive && this.servers.some((s) => s.id === savedActive)) {
      this.activeServerId = savedActive;
    } else {
      this.activeServerId = this.servers[0]?.id ?? null;
    }
  }

  private saveServers(): void {
    this.storage.setItem(SERVERS_STORAGE_KEY, JSON.stringify(this.servers));
    if (this.activeServerId) {
      this.storage.setItem(ACTIVE_SERVER_KEY, this.activeServerId);
    } else {
      this.storage.removeItem(ACTIVE_SERVER_KEY);
    }
    this.emitStatus();
  }

  private setConnectionState(next: ConnectionState): void {
    if (this.connectionState !== next) {
      this.connectionState = next;
      this.emitStatus();
    }
  }

  private emitStatus(): void {
    for (const fn of this.statusListeners) fn();
  }

  getConnectionState(): ConnectionState {
    return this.connectionState;
  }

  getPendingOutboxCount(): number {
    return this.outbox.pendingCount();
  }

  subscribeStatus(listener: () => void): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  // --- Multi-Server Registry ---

  listServers(): ServerProfile[] {
    return [...this.servers];
  }

  getActiveServerId(): string | null {
    return this.activeServerId;
  }

  setActiveServer(serverId: string | null): void {
    if (serverId === null) {
      this.activeServerId = null;
      this.saveServers();
      return;
    }
    if (this.servers.some((s) => s.id === serverId)) {
      this.activeServerId = serverId;
      this.saveServers();
    }
  }

  private requireServer(serverId?: string): ServerProfile {
    const id = serverId ?? this.activeServerId ?? this.servers[0]?.id;
    const found = this.servers.find((s) => s.id === id);
    if (!found) {
      throw new ApiHttpError(
        401,
        "No paired Estado server selected. Scan a QR code to pair.",
      );
    }
    return found;
  }

  async discoverLanServer(
    fingerprint: string,
  ): Promise<DiscoveredLanServer | null> {
    const invoke = getTauriInvoke();
    const fp = fingerprint.trim().toLowerCase();
    if (!invoke || !fp) return null;
    try {
      const res = await invoke<
        | string
        | {
            addr?: string;
            addrs?: string[];
            url?: string;
            baseUrl?: string;
            name?: string;
          }
        | null
      >("v2_discover_lan", { fingerprint: fp });
      if (!res) return null;
      if (typeof res === "string") {
        const baseUrl = normalizeServerAddr(res, true);
        return baseUrl ? { addr: res, baseUrl, addrs: [baseUrl] } : null;
      }
      const rawList = [
        ...(Array.isArray(res.addrs) ? res.addrs : []),
        ...(res.addr ? [res.addr] : []),
        ...(res.baseUrl ? [res.baseUrl] : []),
        ...(res.url ? [res.url] : []),
      ]
        .map((a) => normalizeServerAddr(a, true))
        .filter(Boolean);
      const uniqueAddrs = Array.from(new Set(rawList));
      const baseUrl = uniqueAddrs[0];
      if (!baseUrl) return null;
      return {
        addr: res.addr ?? baseUrl,
        baseUrl,
        addrs: uniqueAddrs,
        name: res.name,
      };
    } catch {
      return null;
    }
  }

  async setTrayBadge(count: number): Promise<void> {
    const invoke = getTauriInvoke();
    if (!invoke) return;
    const safeCount = Math.max(0, Math.floor(count));
    try {
      await invoke("set_tray_badge", { count: safeCount });
    } catch {
      // Ignore on platforms without a system tray (e.g. Android/iOS)
    }
  }

  canScanQr(): Promise<boolean> {
    return canScanQr();
  }

  scanQrCode(): Promise<string | null> {
    return scanQrCode();
  }

  exchangePairingCode(
    scannedOrCode: string,
    opts?: { baseUrl?: string; name?: string; deviceName?: string },
  ): Promise<ServerProfile> {
    return this.pairRemoteServer({
      baseUrl: opts?.baseUrl ?? "",
      code: scannedOrCode,
      name: opts?.name,
      deviceName: opts?.deviceName,
    });
  }

  private async invokePinnedRequest(params: {
    url: string;
    tlsSha256: string;
    method: string;
    path: string;
    token?: string | null;
    body?: unknown;
  }): Promise<{ status: number; ok: boolean; text: string; json: unknown }> {
    const invoke = getTauriInvoke();
    if (!invoke) {
      throw new Error("Native TLS bridge is not available in this runtime.");
    }
    const raw = await invoke<V2BridgeResponse | string>("v2_request", {
      url: params.url,
      tlsSha256: params.tlsSha256,
      method: params.method,
      path: params.path,
      token: params.token ?? null,
      body:
        params.body !== undefined
          ? typeof params.body === "string"
            ? params.body
            : JSON.stringify(params.body)
          : null,
    });
    if (typeof raw === "string") {
      let parsed: unknown = undefined;
      try {
        parsed = raw ? JSON.parse(raw) : undefined;
      } catch {
        parsed = raw;
      }
      return { status: 200, ok: true, text: raw, json: parsed };
    }
    const status = typeof raw?.status === "number" ? raw.status : 200;
    const ok = status >= 200 && status < 300;
    const text =
      typeof raw?.body === "string"
        ? raw.body
        : raw?.data !== undefined
          ? JSON.stringify(raw.data)
          : "";
    let json: unknown = raw?.data;
    if (json === undefined && text) {
      try {
        json = JSON.parse(text);
      } catch {
        json = undefined;
      }
    }
    return { status, ok, text, json };
  }

  private extractBridgeError(
    status: number,
    json: unknown,
    fallback: string,
  ): ApiHttpError {
    let msg = fallback;
    let code: string | undefined;
    if (json && typeof json === "object") {
      const errJson = json as {
        error?: string | { code?: string; message?: string };
        message?: string;
        code?: string;
      };
      if (typeof errJson.error === "string") {
        msg = errJson.error;
      } else if (errJson.error && typeof errJson.error === "object") {
        msg = errJson.error.message || msg;
        code = errJson.error.code || code;
      } else if (errJson.message) {
        msg = errJson.message;
      }
      code = code || errJson.code;
    }
    return new ApiHttpError(status, msg, code);
  }

  async pairRemoteServer(input: {
    baseUrl: string;
    code: string;
    name?: string;
    deviceName?: string;
    tlsSha256?: string;
    addrs?: string[];
  }): Promise<ServerProfile> {
    const parsed = parsePairInput(input.code, input.baseUrl);
    const tlsSha256 = input.tlsSha256?.trim().toLowerCase() || parsed.tlsSha256;
    const candidateAddrs = Array.from(
      new Set(
        [
          ...(input.addrs ?? []),
          ...(parsed.addrs ?? []),
          parsed.baseUrl,
        ]
          .map((a) => normalizeServerAddr(a, Boolean(tlsSha256)))
          .filter(Boolean),
      ),
    );
    const primaryBaseUrl = candidateAddrs[0] ?? parsed.baseUrl;
    const code = parsed.code;
    if (!primaryBaseUrl) {
      throw new Error("Server URL is required to pair.");
    }
    if (!code) {
      throw new Error("5-minute pairing code is required.");
    }

    const exchangePayload = {
      code,
      device_name: input.deviceName || "Estado Mobile",
    };
    const tauriInvoke = getTauriInvoke();
    let exchanged: ExchangePairResponse | null = null;
    let connectedBaseUrl = primaryBaseUrl;
    let lastErr: unknown = null;

    for (const candidateUrl of candidateAddrs.length > 0
      ? candidateAddrs
      : [primaryBaseUrl]) {
      try {
        if (tauriInvoke && tlsSha256) {
          const bridgeRes = await this.invokePinnedRequest({
            url: candidateUrl,
            tlsSha256,
            method: "POST",
            path: "/v1/auth/pair/exchange",
            token: null,
            body: exchangePayload,
          });
          if (!bridgeRes.ok) {
            throw this.extractBridgeError(
              bridgeRes.status,
              bridgeRes.json,
              `Pairing failed (${bridgeRes.status})`,
            );
          }
          exchanged = bridgeRes.json as ExchangePairResponse;
        } else {
          const res = await fetch(`${candidateUrl}/v1/auth/pair/exchange`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(exchangePayload),
          });
          if (!res.ok) {
            let errJson: unknown = null;
            try {
              errJson = await res.json();
            } catch {
              // ignore
            }
            throw this.extractBridgeError(
              res.status,
              errJson,
              `Pairing failed (${res.status})`,
            );
          }
          exchanged = (await res.json()) as ExchangePairResponse;
        }
        connectedBaseUrl = candidateUrl;
        break;
      } catch (err) {
        if (err instanceof ApiHttpError) throw err;
        lastErr = err;
      }
    }

    if (!exchanged) {
      throw lastErr instanceof Error
        ? lastErr
        : new Error("Could not reach Estado server to complete pairing.");
    }

    const hostLabel = (() => {
      try {
        return new URL(connectedBaseUrl).host;
      } catch {
        return connectedBaseUrl;
      }
    })();

    const orderedAddrs = Array.from(
      new Set([connectedBaseUrl, ...candidateAddrs]),
    );
    const profile: ServerProfile = {
      id: `srv_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`,
      name: input.name?.trim() || parsed.name || hostLabel,
      baseUrl: connectedBaseUrl,
      token: exchanged.token,
      principalHandle: exchanged.principal.handle,
      lastConnectedMs: Date.now(),
      ...(tlsSha256 ? { tlsSha256 } : {}),
      ...(orderedAddrs.length > 0 ? { addrs: orderedAddrs } : {}),
    };

    // Replace existing profile for same baseUrl/fingerprint + handle if re-pairing
    this.servers = this.servers.filter(
      (s) =>
        !(
          (s.baseUrl === profile.baseUrl ||
            (Boolean(profile.tlsSha256) && s.tlsSha256 === profile.tlsSha256)) &&
          s.principalHandle === profile.principalHandle
        ),
    );
    this.servers.push(profile);
    this.activeServerId = profile.id;
    this.saveServers();
    return profile;
  }

  removeServer(serverId: string): void {
    this.servers = this.servers.filter((s) => s.id !== serverId);
    if (this.activeServerId === serverId) {
      this.activeServerId = this.servers[0]?.id ?? null;
    }
    this.saveServers();
  }

  async flushOutbox(): Promise<number> {
    let total = 0;
    const tauriInvoke = getTauriInvoke();
    for (const srv of this.servers) {
      const report = await this.outbox.flush(async (mut: OutboxMutation) => {
        try {
          if (tauriInvoke && srv.tlsSha256) {
            const bridgeRes = await this.invokePinnedRequest({
              url: srv.baseUrl,
              tlsSha256: srv.tlsSha256,
              method: mut.method,
              path: mut.path,
              token: srv.token,
              body: mut.body,
            });
            if (bridgeRes.ok) return { ok: true };
            return {
              ok: false,
              retryable: bridgeRes.status >= 500 || bridgeRes.status === 429,
              status: bridgeRes.status,
              error: `HTTP ${bridgeRes.status}`,
            };
          }
          const res = await fetch(`${srv.baseUrl}${mut.path}`, {
            method: mut.method,
            headers: {
              Authorization: `Bearer ${srv.token}`,
              "Content-Type": "application/json",
              "X-Idempotency-Key": mut.idempotencyKey,
            },
            body: mut.body !== undefined ? JSON.stringify(mut.body) : undefined,
          });
          if (res.ok) return { ok: true };
          return {
            ok: false,
            retryable: res.status >= 500 || res.status === 429,
            status: res.status,
            error: `HTTP ${res.status}`,
          };
        } catch (err) {
          return {
            ok: false,
            retryable: true,
            error: err instanceof Error ? err.message : "Network error",
          };
        }
      }, srv.id);
      total += report.flushed;
    }
    return total;
  }

  private async requestServer<T>(
    server: ServerProfile,
    method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    body?: unknown,
    opts?: { cacheKey?: string; idempotencyKey?: string; queueOffline?: boolean },
  ): Promise<T> {
    const tauriInvoke = getTauriInvoke();
    const usePinnedBridge = Boolean(tauriInvoke && server.tlsSha256);
    const headers: Record<string, string> = {
      Authorization: `Bearer ${server.token}`,
    };
    if (body !== undefined) {
      headers["Content-Type"] = "application/json";
    }
    if (opts?.idempotencyKey) {
      headers["X-Idempotency-Key"] = opts.idempotencyKey;
    }

    const executeAgainst = async (targetBaseUrl: string): Promise<T> => {
      if (usePinnedBridge && server.tlsSha256) {
        const bridgeRes = await this.invokePinnedRequest({
          url: targetBaseUrl,
          tlsSha256: server.tlsSha256,
          method,
          path,
          token: server.token,
          body,
        });
        this.setConnectionState("connected");
        server.lastConnectedMs = Date.now();
        if (!bridgeRes.ok) {
          throw this.extractBridgeError(
            bridgeRes.status,
            bridgeRes.json,
            `Request failed (${bridgeRes.status})`,
          );
        }
        if (bridgeRes.status === 204) return undefined as T;
        const data = bridgeRes.json as T;
        if (method === "GET" && opts?.cacheKey) {
          this.cache.set(server.id, opts.cacheKey, data);
        }
        return data;
      }

      const res = await fetch(`${targetBaseUrl}${path}`, {
        method,
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
      });

      this.setConnectionState("connected");
      server.lastConnectedMs = Date.now();

      if (!res.ok) {
        let errJson: unknown = null;
        try {
          errJson = await res.json();
        } catch {
          // ignore
        }
        throw this.extractBridgeError(
          res.status,
          errJson,
          `Request failed (${res.status})`,
        );
      }

      if (res.status === 204) return undefined as T;
      const data = (await res.json()) as T;
      if (method === "GET" && opts?.cacheKey) {
        this.cache.set(server.id, opts.cacheKey, data);
      }
      return data;
    };

    try {
      const candidates = Array.from(
        new Set([server.baseUrl, ...(server.addrs ?? [])].filter(Boolean)),
      );
      let lastErr: unknown = null;
      for (const candidateUrl of candidates) {
        try {
          const out = await executeAgainst(candidateUrl);
          if (candidateUrl !== server.baseUrl) {
            server.baseUrl = candidateUrl;
            this.saveServers();
          }
          return out;
        } catch (err) {
          if (err instanceof ApiHttpError) throw err;
          lastErr = err;
        }
      }

      // If all saved addresses failed and we have a TLS fingerprint in Tauri, try LAN mDNS rediscovery once
      if (usePinnedBridge && server.tlsSha256) {
        const discovered = await this.discoverLanServer(server.tlsSha256);
        if (discovered && discovered.baseUrl && !candidates.includes(discovered.baseUrl)) {
          const out = await executeAgainst(discovered.baseUrl);
          server.baseUrl = discovered.baseUrl;
          server.addrs = Array.from(
            new Set([discovered.baseUrl, ...(discovered.addrs ?? []), ...(server.addrs ?? [])]),
          );
          this.saveServers();
          return out;
        }
      }

      throw lastErr instanceof Error ? lastErr : new Error("Network request failed");
    } catch (err) {
      if (err instanceof ApiHttpError) throw err;
      this.setConnectionState("offline");

      if (method === "GET" && opts?.cacheKey) {
        const cached = this.cache.get<T>(server.id, opts.cacheKey);
        if (cached) return cached.value;
      }

      if (method !== "GET" && opts?.queueOffline) {
        this.outbox.enqueue({
          serverId: server.id,
          idempotencyKey:
            opts.idempotencyKey ?? `${method}:${path}:${Date.now()}`,
          method,
          path,
          body,
        });
        return undefined as T;
      }
      throw err;
    }
  }

  private request<T>(
    method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    body?: unknown,
    opts?: {
      cacheKey?: string;
      idempotencyKey?: string;
      queueOffline?: boolean;
      serverId?: string;
    },
  ): Promise<T> {
    const srv = this.requireServer(opts?.serverId);
    return this.requestServer<T>(srv, method, path, body, opts);
  }

  // --- Aggregated Cross-Server "Needs You" Inbox ---

  async getAggregatedInbox(): Promise<CalmInboxResponse> {
    if (this.servers.length === 0) {
      return {
        blocking: [],
        ready_fyi: [],
        background: [],
        counts: { blocking: 0, ready_fyi: 0, background: 0, total: 0 },
      };
    }

    const results = await Promise.allSettled(
      this.servers.map(async (srv) => {
        const resp = await this.requestServer<CalmInboxResponse>(
          srv,
          "GET",
          "/v1/inbox",
          undefined,
          { cacheKey: "inbox:all" },
        );
        const tag = (item: InboxItem): InboxItem => ({
          ...item,
          server_id: srv.id,
          server_name: srv.name,
        });
        return {
          blocking: resp.blocking.map(tag),
          ready_fyi: resp.ready_fyi.map(tag),
          background: resp.background.map(tag),
        };
      }),
    );

    const blocking: InboxItem[] = [];
    const ready_fyi: InboxItem[] = [];
    const background: InboxItem[] = [];

    for (const r of results) {
      if (r.status === "fulfilled") {
        blocking.push(...r.value.blocking);
        ready_fyi.push(...r.value.ready_fyi);
        background.push(...r.value.background);
      }
    }

    const byNewest = (a: InboxItem, b: InboxItem) =>
      b.created_at_ms - a.created_at_ms;
    blocking.sort(byNewest);
    ready_fyi.sort(byNewest);
    background.sort(byNewest);

    return {
      blocking,
      ready_fyi,
      background,
      counts: {
        blocking: blocking.length,
        ready_fyi: ready_fyi.length,
        background: background.length,
        total: blocking.length + ready_fyi.length + background.length,
      },
    };
  }

  // --- Auth & Onboarding ---

  async getAuthProviders(): Promise<AuthProvidersResponse> {
    if (this.servers.length === 0) {
      return {
        mode: "mobile_multi_server",
        bootstrap_required: false,
        providers: {
          local_auto: false,
          qr_pairing: true,
          device_code: true,
          passkey: true,
          github: false,
          google: false,
        },
        enabled_providers: ["qr_pairing", "device_code"],
      };
    }
    return this.request("GET", "/v1/auth/providers");
  }

  async getAuthMe(): Promise<AuthMeResponse | null> {
    if (this.servers.length === 0) return null;
    try {
      return await this.request<AuthMeResponse>("GET", "/v1/auth/me", undefined, {
        cacheKey: "auth_me",
      });
    } catch (err) {
      if (err instanceof ApiHttpError && err.status === 401) return null;
      throw err;
    }
  }

  localBootstrap(): Promise<AuthMeResponse> {
    return Promise.reject(
      new Error("Mobile client connects via 5-minute QR pairing code."),
    );
  }

  async logout(): Promise<void> {
    if (!this.activeServerId) return;
    try {
      await this.request("POST", "/v1/auth/logout");
    } catch {
      // Clear local profile even if server unreachable
    }
    this.removeServer(this.activeServerId);
  }

  createPairingCode(): Promise<CreatePairResponse> {
    return Promise.reject(
      new Error("Pairing codes are generated from the Web PWA or desktop server."),
    );
  }

  previewInvite(token: string): Promise<InvitePreviewResponse> {
    return this.request(
      "GET",
      `/v1/auth/invites/preview?token=${encodeURIComponent(token)}`,
    );
  }

  async acceptInvite(input: {
    token: string;
    handle?: string;
    display_name?: string;
  }): Promise<AuthMeResponse> {
    await this.request("POST", "/v1/auth/invites/accept", input);
    const me = await this.getAuthMe();
    if (!me) throw new ApiHttpError(401, "Invite accepted but session unavailable");
    return me;
  }

  getOAuthStartUrl(provider: "github" | "google", redirectTo = "/"): string {
    const srv = this.requireServer();
    return `${srv.baseUrl}/v1/auth/oauth/${provider}/start?redirect_to=${encodeURIComponent(redirectTo)}`;
  }

  loginWithPasskey(): Promise<AuthMeResponse> {
    return Promise.reject(
      new Error("Use QR pairing code on mobile to link your Estado server."),
    );
  }

  getDeviceCodeInfo(userCode: string): Promise<DeviceCodeInfo> {
    return this.request(
      "GET",
      `/v1/auth/device/info?user_code=${encodeURIComponent(userCode)}`,
    );
  }

  approveDeviceCode(input: {
    user_code: string;
    approve: boolean;
    policy?: SpawnerPolicy;
  }): Promise<{ status: string; user_code: string }> {
    return this.request("POST", "/v1/auth/device/approve", input);
  }

  // --- Projects, Overview & Work ---

  listProjects(): Promise<Project[]> {
    return this.request("GET", "/v1/projects", undefined, {
      cacheKey: "projects",
    });
  }

  inspectFolder(path: string): Promise<FolderInspectResponse> {
    return this.request("POST", "/v1/projects/inspect-folder", { path });
  }

  createProject(input: {
    slug: string;
    name: string;
    description?: string;
    root_path?: string | null;
    code_mode?: CodeMode;
    inbound_trust_policy?: InboundTrustPolicy;
    import_v1_log?: boolean;
  }): Promise<Project> {
    return this.request("POST", "/v1/projects", input);
  }

  importV1Log(
    projectId: string,
    opts?: ImportV1Options,
  ): Promise<V1ImportSummary> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/import-v1`,
      opts ?? {},
    );
  }

  getProjectOverview(projectId: string): Promise<ProjectOverviewResponse> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/overview`,
      undefined,
      { cacheKey: `overview:${projectId}` },
    );
  }

  setProjectPaused(
    projectId: string,
    paused: boolean,
    reason?: string,
  ): Promise<Project> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/pause`,
      { paused, reason },
    );
  }

  async deleteProject(projectId: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}`,
    );
  }

  listEvents(
    projectId: string,
    opts?: { sinceSeq?: number; limit?: number; order?: "desc" | "asc" },
  ): Promise<EventEnvelope[]> {
    const qs = new URLSearchParams();
    if (opts?.sinceSeq !== undefined && opts.sinceSeq > 0) {
      qs.set("since_seq", String(opts.sinceSeq));
    }
    if (opts?.limit !== undefined) {
      qs.set("limit", String(opts.limit));
    }
    if (opts?.order) {
      qs.set("order", opts.order);
    }
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/events${suffix}`,
    );
  }

  searchProject(projectId: string, query: string): Promise<SearchHit[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/search?q=${encodeURIComponent(query)}`,
    );
  }

  createMilestone(
    projectId: string,
    input: {
      slug: string;
      title: string;
      description?: string;
      target_date?: string | null;
    },
  ): Promise<Milestone> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/milestones`,
      input,
    );
  }

  completeMilestone(
    projectId: string,
    milestoneId: string,
    force = false,
  ): Promise<Milestone> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/milestones/${encodeURIComponent(milestoneId)}/complete`,
      { force },
    );
  }

  createEpic(
    projectId: string,
    input: {
      milestone_id?: string | null;
      title: string;
      outcome?: string;
      priority?: number;
    },
  ): Promise<Epic> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/epics`,
      input,
    );
  }

  moveEpic(
    projectId: string,
    epicId: string,
    milestoneId: string | null,
  ): Promise<Epic> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/epics/${encodeURIComponent(epicId)}/move`,
      { milestone_id: milestoneId },
    );
  }

  completeEpic(
    projectId: string,
    epicId: string,
    force = false,
  ): Promise<Epic> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/epics/${encodeURIComponent(epicId)}/complete`,
      { force },
    );
  }

  createTask(
    projectId: string,
    input: {
      epic_id?: string | null;
      milestone_id?: string | null;
      title: string;
      priority?: number;
      size?: TaskSize;
      description?: string;
    },
  ): Promise<Task> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks`,
      input,
    );
  }

  updateTask(
    projectId: string,
    taskId: string,
    patch: Partial<
      Pick<
        Task,
        "title" | "description" | "epic_id" | "priority" | "size" | "pct" | "status_msg"
      >
    >,
  ): Promise<Task> {
    return this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks/${encodeURIComponent(taskId)}`,
      patch,
    );
  }

  createSubtask(
    projectId: string,
    parentTaskId: string,
    input: { title: string; size?: TaskSize; priority?: number },
  ): Promise<Task> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks/${encodeURIComponent(parentTaskId)}/subtasks`,
      input,
    );
  }

  transitionTask(
    projectId: string,
    taskId: string,
    status: TaskStatus,
    note?: string,
  ): Promise<Task> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks/${encodeURIComponent(taskId)}/transition`,
      { status, note },
    );
  }

  completeTask(
    projectId: string,
    taskId: string,
    force = false,
  ): Promise<Task> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks/${encodeURIComponent(taskId)}/complete`,
      { force },
    );
  }

  // --- Questions & Approvals ---

  listDecisions(projectId: string): Promise<Decision[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/decisions`,
      undefined,
      { cacheKey: `decisions:${projectId}` },
    );
  }

  createDecision(
    projectId: string,
    input: {
      title: string;
      body?: string;
      alternatives?: string[];
      status?: DecisionStatus;
      question_id?: string | null;
      task_id?: string | null;
      epic_id?: string | null;
    },
  ): Promise<Decision> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/decisions`,
      input,
    );
  }

  supersedeDecision(
    projectId: string,
    decisionId: string,
    newDecisionId: string,
  ): Promise<Decision> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/decisions/${encodeURIComponent(decisionId)}/supersede`,
      { new_decision_id: newDecisionId },
    );
  }

  // --- Artifacts (A#) ---

  listArtifacts(
    projectId: string,
    opts?: ListArtifactsOpts,
  ): Promise<Artifact[]> {
    const qs = new URLSearchParams();
    if (opts?.kind) qs.set("kind", opts.kind);
    if (opts?.status) qs.set("status", opts.status);
    if (opts?.entity_kind) qs.set("entity_kind", opts.entity_kind);
    if (opts?.entity_id) qs.set("entity_id", opts.entity_id);
    if (opts?.task) qs.set("task", opts.task);
    if (opts?.include_deleted) qs.set("include_deleted", "true");
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts${suffix}`,
      undefined,
      { cacheKey: `artifacts:${projectId}${suffix}` },
    );
  }

  getArtifact(projectId: string, artifactRef: string): Promise<ArtifactDetail> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts/${encodeURIComponent(artifactRef)}`,
      undefined,
      { cacheKey: `artifact:${projectId}:${artifactRef}` },
    );
  }

  createArtifact(
    projectId: string,
    input: CreateArtifactInput,
  ): Promise<Artifact> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts`,
      input,
    );
  }

  updateArtifact(
    projectId: string,
    artifactRef: string,
    patch: UpdateArtifactInput,
  ): Promise<Artifact> {
    return this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts/${encodeURIComponent(artifactRef)}`,
      patch,
    );
  }

  approveArtifact(
    projectId: string,
    artifactRef: string,
    input: ApproveArtifactInput,
  ): Promise<ApproveArtifactResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts/${encodeURIComponent(artifactRef)}/approve`,
      input,
    );
  }

  async deleteArtifact(projectId: string, artifactRef: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts/${encodeURIComponent(artifactRef)}`,
    );
  }

  listQuestions(projectId: string): Promise<Question[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/questions`,
      undefined,
      { cacheKey: `questions:${projectId}` },
    );
  }

  askQuestion(
    projectId: string,
    input: {
      title: string;
      why?: string;
      body?: string;
      task_id?: string | null;
      priority?: number;
      pick?: [string, number] | null;
    },
  ): Promise<Question> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/questions`,
      input,
    );
  }

  listPickHistory(
    projectId: string,
    questionId: string,
  ): Promise<PickHistoryEntry[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/questions/${encodeURIComponent(questionId)}/picks`,
    );
  }

  async proposePick(
    projectId: string,
    questionId: string,
    pickText: string,
    surePct: number,
    rationale?: string,
  ): Promise<Question> {
    const res = await this.request<{ question: Question }>(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/questions/${encodeURIComponent(questionId)}/pick`,
      { pick_text: pickText, sure_pct: surePct, rationale },
    );
    return res.question;
  }

  answerQuestion(
    projectId: string,
    questionId: string,
    summary: string,
  ): Promise<Question> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/questions/${encodeURIComponent(questionId)}/answer`,
      { summary },
      {
        queueOffline: true,
        idempotencyKey: `answer:${projectId}:${questionId}:${summary.slice(0, 32)}`,
      },
    );
  }

  listApprovals(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
  ): Promise<Approval[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/entities/${encodeURIComponent(entityKind)}/${encodeURIComponent(entityId)}/approvals`,
    );
  }

  recordApproval(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
    verdict: ApprovalVerdict,
    note?: string,
  ): Promise<Approval> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/entities/${encodeURIComponent(entityKind)}/${encodeURIComponent(entityId)}/approvals`,
      { verdict, note },
      {
        queueOffline: true,
        idempotencyKey: `approval:${projectId}:${entityKind}:${entityId}:${verdict}`,
      },
    );
  }

  // --- Calm Inbox ---

  getInbox(projectId?: string): Promise<CalmInboxResponse> {
    if (!this.activeServerId && this.servers.length > 1) {
      return this.getAggregatedInbox();
    }
    const qs = projectId ? `?project_id=${encodeURIComponent(projectId)}` : "";
    return this.request("GET", `/v1/inbox${qs}`, undefined, {
      cacheKey: `inbox:${projectId ?? "all"}`,
    });
  }

  async ackInboxItem(itemId: string, serverId?: string): Promise<void> {
    await this.request(
      "POST",
      `/v1/inbox/${encodeURIComponent(itemId)}/ack`,
      undefined,
      {
        serverId,
        queueOffline: true,
        idempotencyKey: `ack:${itemId}`,
      },
    );
  }

  async ackAllInbox(projectId?: string, tier?: InboxTier): Promise<void> {
    await this.request(
      "POST",
      "/v1/inbox/ack-all",
      { project_id: projectId, tier },
      {
        queueOffline: true,
        idempotencyKey: `ack-all:${projectId ?? "all"}:${tier ?? "all"}`,
      },
    );
  }

  // --- Rooms, Threads, Messages ---

  listRooms(projectId: string): Promise<Room[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/rooms`,
      undefined,
      { cacheKey: `rooms:${projectId}` },
    );
  }

  createRoom(
    projectId: string,
    input: {
      slug: string;
      name: string;
      description?: string;
      coordinator_watch?: boolean;
    },
  ): Promise<Room> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/rooms`,
      input,
    );
  }

  async archiveRoom(projectId: string, roomId: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/rooms/${encodeURIComponent(roomId)}`,
    );
  }

  async deleteThread(projectId: string, threadId: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}`,
    );
  }

  listThreads(projectId: string, roomId?: string): Promise<Thread[]> {
    const qs = roomId ? `?room_id=${encodeURIComponent(roomId)}` : "";
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/threads${qs}`,
      undefined,
      { cacheKey: `threads:${projectId}:${roomId ?? "all"}` },
    );
  }

  createRoomThread(
    projectId: string,
    roomId: string,
    title: string,
  ): Promise<Thread> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/rooms/${encodeURIComponent(roomId)}/threads`,
      { title },
    );
  }

  ensureEntityThread(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
  ): Promise<Thread> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/entities/${encodeURIComponent(entityKind)}/${encodeURIComponent(entityId)}/thread`,
    );
  }

  listMessages(projectId: string, threadId: string): Promise<Message[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}/messages`,
      undefined,
      { cacheKey: `messages:${projectId}:${threadId}` },
    );
  }

  postMessage(
    projectId: string,
    threadId: string,
    body: string,
    replyToMessageId?: string,
  ): Promise<Message> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}/messages`,
      { body, reply_to_message_id: replyToMessageId },
      {
        queueOffline: true,
        idempotencyKey: `msg:${threadId}:${Date.now()}:${body.slice(0, 24)}`,
      },
    );
  }

  listThreadSubscriptions(
    projectId: string,
    threadId: string,
  ): Promise<ThreadSubscription[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}/subscriptions`,
    );
  }

  updateThreadSubscription(
    projectId: string,
    threadId: string,
    state: "subscribed" | "muted",
  ): Promise<ThreadSubscription> {
    return this.request(
      "PUT",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}/subscription`,
      { state },
    );
  }

  promoteMessage(
    projectId: string,
    messageId: string,
    targetKind: EntityKind,
    title: string,
  ): Promise<{ entity_kind: EntityKind; entity_id: string }> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/messages/${encodeURIComponent(messageId)}/promote`,
      { target_kind: targetKind, title },
    );
  }

  // --- Party, Telemetry & Coordinator ---

  listAgents(projectId: string): Promise<AgentRosterEntry[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/agents`,
      undefined,
      { cacheKey: `agents:${projectId}` },
    );
  }

  joinAgent(
    projectId: string,
    input: {
      slug: string;
      display_name?: string;
      tool?: string;
      role_profile?: AgentRoleProfile;
      pool_mode?: PoolMode;
      delivery_mode?: DeliveryMode;
      max_concurrent_tasks?: number;
      min_quota_pct?: number | null;
      capabilities?: string[];
    },
  ): Promise<JoinAgentResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/agents/join`,
      input,
    );
  }

  async leaveAgent(projectId: string, principalId: string): Promise<void> {
    await this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/agents/${encodeURIComponent(principalId)}/leave`,
    );
  }

  listTelemetry(projectId: string): Promise<AgentTelemetry[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/telemetry`,
    );
  }

  async updateAgentPool(
    projectId: string,
    principalId: string,
    poolMode: PoolMode,
    maxConcurrentTasks?: number,
  ): Promise<void> {
    await this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/agents/${encodeURIComponent(principalId)}/pool`,
      {
        pool_mode: poolMode,
        max_concurrent_tasks: maxConcurrentTasks,
      },
    );
  }

  async updateAgentRole(
    projectId: string,
    principalId: string,
    roleProfile: AgentRoleProfile,
  ): Promise<void> {
    await this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/agents/${encodeURIComponent(principalId)}/role`,
      {
        role_profile: roleProfile,
      },
    );
  }

  async reassignCoordinator(
    projectId: string,
    agentPrincipalId: string,
    handoffNote?: string,
  ): Promise<void> {
    await this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/coordinator`,
      {
        agent_principal_id: agentPrincipalId,
        handoff_note: handoffNote,
      },
    );
  }

  runPatrol(projectId: string): Promise<{ skipped: boolean }> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/patrol/run`,
      {},
    );
  }

  // --- Settings / Governance: Members, Invites, Credentials, Harnesses & Analyst ---

  listMembers(projectId: string): Promise<ProjectMembership[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/members`,
    );
  }

  upsertMember(
    projectId: string,
    principalId: string,
    role: ProjectRole,
  ): Promise<ProjectMembership> {
    return this.request(
      "PUT",
      `/v1/projects/${encodeURIComponent(projectId)}/members/${encodeURIComponent(principalId)}`,
      { role },
    );
  }

  removeMember(
    projectId: string,
    principalId: string,
  ): Promise<{ removed: boolean; closed_streams: number }> {
    return this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/members/${encodeURIComponent(principalId)}`,
    );
  }

  createInvite(input: {
    server_role?: ServerRole;
    project_id?: string;
    project_role?: ProjectRole;
    suggested_handle?: string;
  }): Promise<CreateInviteResponse> {
    return this.request("POST", "/v1/auth/invites", input);
  }

  listCredentials(): Promise<CredentialRecord[]> {
    return this.request("GET", "/v1/credentials");
  }

  listPasskeys(): Promise<PasskeySummary[]> {
    return this.request("GET", "/v1/auth/passkeys");
  }

  async deletePasskey(credentialIdB64: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/auth/passkeys/${encodeURIComponent(credentialIdB64)}`,
    );
  }

  mintAgentPat(input: {
    name: string;
    project_id?: string;
    subagent_ro?: boolean;
  }): Promise<MintAgentTokenResponse> {
    return this.request("POST", "/v1/credentials/agent-token", input);
  }

  revokeCredential(id: string): Promise<RevokeCredentialResponse> {
    return this.request(
      "DELETE",
      `/v1/credentials/${encodeURIComponent(id)}`,
    );
  }

  async listHarnessPresets(projectId?: string): Promise<HarnessPresetInfo[]> {
    const qs = projectId
      ? `?project_id=${encodeURIComponent(projectId)}`
      : "";
    const raw = await this.request<unknown>("GET", `/v1/harness/presets${qs}`);
    return normalizeHarnessPresets(raw);
  }

  getProjectHarness(projectId: string): Promise<ProjectHarnessResponse> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/harness`,
    );
  }

  putProjectHarness(
    projectId: string,
    layer: PolicyLayer,
    yaml: string,
  ): Promise<PutHarnessLayerResponse> {
    return this.request(
      "PUT",
      `/v1/projects/${encodeURIComponent(projectId)}/harness/${encodeURIComponent(layer)}`,
      { yaml },
    );
  }

  joinAnalyst(
    projectId: string,
    input: { slug: string; tool?: string },
  ): Promise<JoinAgentResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/analyst/join`,
      input,
    );
  }

  runAnalyst(
    projectId: string,
    trigger: "manual" | "scheduled" = "manual",
  ): Promise<RunAnalystResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/analyst/run`,
      { trigger },
    );
  }

  async listInsights(projectId: string): Promise<InsightReport[]> {
    try {
      const raw = await this.request<unknown>(
        "GET",
        `/v1/projects/${encodeURIComponent(projectId)}/insights`,
      );
      return normalizeInsightReports(raw);
    } catch {
      return [];
    }
  }

  promoteInsightRecommendation(
    projectId: string,
    recId: string,
  ): Promise<PromoteInsightRecommendationResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/insights/recommendations/${encodeURIComponent(recId)}/promote`,
      {},
    );
  }

  dismissInsightRecommendation(
    projectId: string,
    recId: string,
  ): Promise<{ recommendation: InsightReport["recommendations"][number] }> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/insights/recommendations/${encodeURIComponent(recId)}/dismiss`,
      {},
    );
  }

  // --- Linked External Identities & External Sync / Quarantine ---

  listMyIdentities(): Promise<ExternalIdentitiesResponse> {
    return this.request("GET", "/v1/auth/me/identities");
  }

  linkExternalIdentity(input: {
    provider: "github" | "linear";
    token?: string;
    external_user_id?: string;
    external_handle?: string;
    email?: string;
  }): Promise<ExternalIdentity> {
    return this.request("POST", "/v1/auth/me/identities/link", input);
  }

  linkGithubViaCli(): Promise<ExternalIdentity> {
    return this.request("POST", "/v1/auth/me/identities/link-gh-cli", {});
  }

  unlinkExternalIdentity(id: string): Promise<{ unlinked: boolean }> {
    return this.request(
      "DELETE",
      `/v1/auth/me/identities/${encodeURIComponent(id)}`,
    );
  }

  listSyncConnectors(projectId: string): Promise<ProjectConnector[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/connectors`,
    );
  }

  createSyncConnector(
    projectId: string,
    input: {
      provider: SyncProvider;
      name: string;
      repo?: string;
      team_key?: string;
      inbound_trust_policy?: InboundTrustPolicy;
      enabled?: boolean;
      token?: string;
    },
  ): Promise<ProjectConnector> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/connectors`,
      input,
    );
  }

  updateSyncConnectorPolicy(
    projectId: string,
    connectorId: string,
    input: {
      inbound_trust_policy: InboundTrustPolicy;
      enabled: boolean;
    },
  ): Promise<ProjectConnector> {
    return this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/connectors/${encodeURIComponent(connectorId)}`,
      input,
    );
  }

  deleteSyncConnector(
    projectId: string,
    connectorId: string,
  ): Promise<{ deleted: boolean }> {
    return this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/connectors/${encodeURIComponent(connectorId)}`,
    );
  }

  listSyncQuarantine(
    projectId: string,
    status?: "pending" | "promoted" | "dismissed",
  ): Promise<QuarantineItem[]> {
    const qs = status ? `?status=${encodeURIComponent(status)}` : "";
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/quarantine${qs}`,
    );
  }

  decideSyncQuarantine(
    projectId: string,
    itemId: string,
    decision: "promoted" | "dismissed",
  ): Promise<QuarantineItem> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/quarantine/${encodeURIComponent(itemId)}/decide`,
      { decision },
    );
  }

  // --- Bearer-authenticated SSE reader (native TLS bridge in Tauri or fetch fallback) ---

  subscribeEvents(
    projectId: string | undefined,
    onEvent: (ev: StreamEvent) => void,
  ): () => void {
    const active = this.servers.find((s) => s.id === this.activeServerId);
    if (!active) return () => {};

    const tauriInvoke = getTauriInvoke();
    if (tauriInvoke && active.tlsSha256) {
      const streamId = `sse_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
      let closed = false;
      let tauriUnlisten: (() => void) | null = null;

      const handleBridgePayload = (raw: V2SseEventPayload | null | undefined) => {
        if (closed || !raw) return;
        const incomingId = raw.streamId ?? raw.stream_id;
        if (incomingId && incomingId !== streamId) return;
        const evName = raw.event ?? raw.type ?? "";
        const parsedData =
          typeof raw.data === "string"
            ? (() => {
                try {
                  return JSON.parse(raw.data) as unknown;
                } catch {
                  return raw.data;
                }
              })()
            : raw.data;

        if (evName === "connected") {
          this.setConnectionState("connected");
          onEvent({ type: "connected", serverId: active.id });
          void this.flushOutbox();
        } else if (evName === "reconnecting") {
          this.setConnectionState("reconnecting");
          onEvent({ type: "reconnecting", serverId: active.id });
        } else if (evName === "inbox_item" && parsedData && typeof parsedData === "object") {
          const item = parsedData as InboxItem;
          onEvent({
            type: "inbox_item",
            item: {
              ...item,
              server_id: active.id,
              server_name: active.name,
            },
            serverId: active.id,
          });
        } else if (evName === "inbox_cleared") {
          const ids =
            parsedData &&
            typeof parsedData === "object" &&
            Array.isArray((parsedData as { ids?: unknown }).ids)
              ? ((parsedData as { ids: string[] }).ids)
              : [];
          onEvent({
            type: "inbox_cleared",
            clearedIds: ids,
            serverId: active.id,
          });
        } else if (evName === "revoked") {
          closed = true;
          onEvent({ type: "revoked", serverId: active.id });
        }
      };

      const onWindowEvent = (ev: Event) => {
        const detail = (ev as CustomEvent<V2SseEventPayload>).detail;
        handleBridgePayload(detail);
      };

      if (typeof window !== "undefined") {
        window.addEventListener("estado:v2_sse", onWindowEvent);
      }

      const listen = getTauriEventListen();
      if (listen) {
        void listen<V2SseEventPayload>("estado:v2_sse", (ev) => {
          handleBridgePayload(ev.payload);
        })
          .then((unlisten) => {
            if (closed) {
              unlisten();
            } else {
              tauriUnlisten = unlisten;
            }
          })
          .catch(() => {});
      }

      void tauriInvoke("v2_subscribe_sse", {
        streamId,
        url: active.baseUrl,
        tlsSha256: active.tlsSha256,
        token: active.token,
        projectId: projectId ?? null,
      }).catch(() => {
        if (!closed) {
          this.setConnectionState("reconnecting");
          onEvent({ type: "reconnecting", serverId: active.id });
        }
      });

      return () => {
        closed = true;
        if (typeof window !== "undefined") {
          window.removeEventListener("estado:v2_sse", onWindowEvent);
        }
        if (tauriUnlisten) {
          tauriUnlisten();
          tauriUnlisten = null;
        }
        void tauriInvoke("v2_unsubscribe_sse", { streamId }).catch(() => {});
      };
    }

    let cancelled = false;
    let controller = new AbortController();
    let backoffMs = 1_000;

    const pump = async () => {
      while (!cancelled) {
        controller = new AbortController();
        try {
          const qs = projectId
            ? `?project_id=${encodeURIComponent(projectId)}`
            : "";
          const res = await fetch(`${active.baseUrl}/v1/events/stream${qs}`, {
            headers: {
              Authorization: `Bearer ${active.token}`,
              Accept: "text/event-stream",
            },
            signal: controller.signal,
          });
          if (!res.ok || !res.body) {
            throw new Error(`SSE HTTP ${res.status}`);
          }

          backoffMs = 1_000;
          this.setConnectionState("connected");
          onEvent({ type: "connected", serverId: active.id });
          void this.flushOutbox();

          const reader = res.body.getReader();
          const decoder = new TextDecoder();
          let buf = "";
          let eventType = "message";

          while (!cancelled) {
            const { value, done } = await reader.read();
            if (done) break;
            buf += decoder.decode(value, { stream: true });
            const lines = buf.split("\n");
            buf = lines.pop() ?? "";
            for (const rawLine of lines) {
              const line = rawLine.trimEnd();
              if (line.startsWith("event:")) {
                eventType = line.slice(6).trim();
              } else if (line.startsWith("data:")) {
                const payload = line.slice(5).trim();
                if (eventType === "inbox_item") {
                  try {
                    const item = JSON.parse(payload) as InboxItem;
                    onEvent({
                      type: "inbox_item",
                      item: {
                        ...item,
                        server_id: active.id,
                        server_name: active.name,
                      },
                      serverId: active.id,
                    });
                  } catch {
                    // ignore
                  }
                } else if (eventType === "inbox_cleared") {
                  try {
                    const data = JSON.parse(payload) as { ids?: string[] };
                    onEvent({
                      type: "inbox_cleared",
                      clearedIds: Array.isArray(data?.ids) ? data.ids : [],
                      serverId: active.id,
                    });
                  } catch {
                    onEvent({
                      type: "inbox_cleared",
                      clearedIds: [],
                      serverId: active.id,
                    });
                  }
                } else if (eventType === "server_shutdown") {
                  void reader.cancel().catch(() => {});
                  throw new Error("Server restarting");
                } else if (eventType === "revoked") {
                  cancelled = true;
                  onEvent({ type: "revoked", serverId: active.id });
                  return;
                }
              } else if (line === "") {
                if (eventType === "server_shutdown") {
                  void reader.cancel().catch(() => {});
                  throw new Error("Server restarting");
                }
                eventType = "message";
              }
            }
          }
          if (!cancelled) {
            throw new Error("SSE stream ended");
          }
        } catch {
          if (cancelled) return;
          this.setConnectionState("reconnecting");
          onEvent({ type: "reconnecting", serverId: active.id });
          await new Promise((r) => setTimeout(r, backoffMs));
          backoffMs = Math.min(30_000, backoffMs * 2);
        }
      }
    };

    void pump();

    return () => {
      cancelled = true;
      controller.abort();
    };
  }
}

export function createPlatformTransport(): EstadoTransport {
  return new MobileTransport();
}
