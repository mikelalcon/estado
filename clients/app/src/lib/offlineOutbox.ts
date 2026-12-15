// Offline read-snapshot cache & FIFO idempotent mutation outbox (78.3 & 78.4).
// Works in both browser (localStorage) and Node unit tests (MemoryStorage).

export interface KeyValueStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export class MemoryStorage implements KeyValueStorage {
  private map = new Map<string, string>();
  getItem(key: string): string | null {
    return this.map.get(key) ?? null;
  }
  setItem(key: string, value: string): void {
    this.map.set(key, value);
  }
  removeItem(key: string): void {
    this.map.delete(key);
  }
}

export function createBrowserStorage(): KeyValueStorage {
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage;
    }
  } catch {
    // Fallback when storage is restricted
  }
  return new MemoryStorage();
}

export interface OutboxMutation {
  id: string;
  idempotencyKey: string;
  serverId: string;
  method: "POST" | "PUT" | "PATCH" | "DELETE";
  path: string;
  body?: unknown;
  createdAtMs: number;
  attempts: number;
  lastError?: string;
}

export type OutboxExecutionResult =
  | { ok: true }
  | { ok: false; retryable: boolean; status?: number; error: string };

export type OutboxExecutor = (
  mutation: OutboxMutation,
) => Promise<OutboxExecutionResult>;

export interface FlushReport {
  flushed: number;
  droppedPermanent: number;
  remaining: number;
  stoppedOnNetworkError: boolean;
}

const DEFAULT_OUTBOX_KEY = "estado:v2:offline_outbox";
const DEFAULT_CACHE_PREFIX = "estado:v2:snapshot:";

export class OfflineOutbox {
  private storage: KeyValueStorage;
  private storageKey: string;
  private queue: OutboxMutation[] = [];
  private listeners = new Set<() => void>();
  private flushing = false;

  constructor(
    storage: KeyValueStorage = createBrowserStorage(),
    storageKey = DEFAULT_OUTBOX_KEY,
  ) {
    this.storage = storage;
    this.storageKey = storageKey;
    this.load();
  }

  private load(): void {
    try {
      const raw = this.storage.getItem(this.storageKey);
      if (!raw) {
        this.queue = [];
        return;
      }
      const parsed = JSON.parse(raw);
      this.queue = Array.isArray(parsed) ? parsed : [];
    } catch {
      this.queue = [];
    }
  }

  private persist(): void {
    try {
      this.storage.setItem(this.storageKey, JSON.stringify(this.queue));
    } catch {
      // Ignore quota errors
    }
    for (const fn of this.listeners) fn();
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  list(): ReadonlyArray<OutboxMutation> {
    return this.queue;
  }

  pendingCount(serverId?: string): number {
    if (!serverId) return this.queue.length;
    return this.queue.filter((m) => m.serverId === serverId).length;
  }

  /**
   * Enqueue a mutation in FIFO order, deduplicating strictly by `idempotencyKey`
   * so offline double-submits or reconnect retries never create duplicate writes.
   */
  enqueue(
    input: Omit<OutboxMutation, "id" | "createdAtMs" | "attempts"> & {
      createdAtMs?: number;
    },
  ): OutboxMutation {
    const existing = this.queue.find(
      (m) =>
        m.idempotencyKey === input.idempotencyKey &&
        m.serverId === input.serverId,
    );
    if (existing) {
      return existing;
    }

    const createdAtMs = input.createdAtMs ?? Date.now();
    const mutation: OutboxMutation = {
      id: `out_${createdAtMs}_${Math.random().toString(36).slice(2, 8)}`,
      idempotencyKey: input.idempotencyKey,
      serverId: input.serverId,
      method: input.method,
      path: input.path,
      body: input.body,
      createdAtMs,
      attempts: 0,
    };
    this.queue.push(mutation);
    this.persist();
    return mutation;
  }

  clear(): void {
    this.queue = [];
    this.persist();
  }

  /**
   * Flush queued mutations strictly FIFO.
   * - On success (`ok: true`), removes the item and continues.
   * - On permanent client error (`retryable: false`, e.g. 400/404/409 already applied),
   *   drops the item so it doesn't head-of-line block later items.
   * - On transient/network failure (`retryable: true`), keeps the item at the front
   *   and stops immediately to preserve FIFO causality until reconnect.
   */
  async flush(
    executor: OutboxExecutor,
    serverId?: string,
  ): Promise<FlushReport> {
    if (this.flushing) {
      return {
        flushed: 0,
        droppedPermanent: 0,
        remaining: this.pendingCount(serverId),
        stoppedOnNetworkError: false,
      };
    }

    this.flushing = true;
    let flushed = 0;
    let droppedPermanent = 0;
    let stoppedOnNetworkError = false;

    try {
      let idx = 0;
      while (idx < this.queue.length) {
        const item = this.queue[idx];
        if (serverId && item.serverId !== serverId) {
          idx += 1;
          continue;
        }

        item.attempts += 1;
        let result: OutboxExecutionResult;
        try {
          result = await executor(item);
        } catch (err) {
          result = {
            ok: false,
            retryable: true,
            error: err instanceof Error ? err.message : String(err),
          };
        }

        if (result.ok) {
          this.queue.splice(idx, 1);
          flushed += 1;
          this.persist();
          continue;
        }

        if (!result.retryable) {
          this.queue.splice(idx, 1);
          droppedPermanent += 1;
          this.persist();
          continue;
        }

        item.lastError = result.error;
        stoppedOnNetworkError = true;
        this.persist();
        break;
      }
    } finally {
      this.flushing = false;
    }

    return {
      flushed,
      droppedPermanent,
      remaining: this.pendingCount(serverId),
      stoppedOnNetworkError,
    };
  }
}

export class SnapshotCache {
  private storage: KeyValueStorage;
  private prefix: string;

  constructor(
    storage: KeyValueStorage = createBrowserStorage(),
    prefix = DEFAULT_CACHE_PREFIX,
  ) {
    this.storage = storage;
    this.prefix = prefix;
  }

  private fullKey(serverId: string, key: string): string {
    return `${this.prefix}${serverId}:${key}`;
  }

  get<T>(serverId: string, key: string): { value: T; savedAtMs: number } | null {
    try {
      const raw = this.storage.getItem(this.fullKey(serverId, key));
      if (!raw) return null;
      return JSON.parse(raw) as { value: T; savedAtMs: number };
    } catch {
      return null;
    }
  }

  set<T>(serverId: string, key: string, value: T, savedAtMs = Date.now()): void {
    try {
      this.storage.setItem(
        this.fullKey(serverId, key),
        JSON.stringify({ value, savedAtMs }),
      );
    } catch {
      // Ignore storage quota errors
    }
  }
}
