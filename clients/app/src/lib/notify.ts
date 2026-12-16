import type { InboxItem } from "../types/estado.ts";

const notifiedIds = new Set<string>();
let hydrated = false;

interface TauriInternalsNotifyLike {
  invoke?: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
}

function getPayloadStr(item: InboxItem, key: string): string | null {
  const val = item.payload?.[key];
  return typeof val === "string" && val.trim().length > 0 ? val.trim() : null;
}

/**
 * Mark initial inbox hydration complete and seed existing blocking IDs
 * so historical backfill items on SSE connect do not trigger OS notifications.
 */
export function markInboxHydrated(
  existingBlockingIds: ReadonlyArray<string> = [],
): void {
  hydrated = true;
  for (const id of existingBlockingIds) {
    if (id) notifiedIds.add(id);
  }
}

export function resetNotificationState(): void {
  notifiedIds.clear();
  hydrated = false;
}

export function formatBlockingNotification(item: InboxItem): {
  title: string;
  body: string;
} {
  if (item.kind === "agent.awaiting_approval") {
    const agent = getPayloadStr(item, "agent_handle") ?? "agent";
    const summary =
      getPayloadStr(item, "summary") ??
      "Agent paused waiting for terminal or tool permission approval.";
    return {
      title: `Approval needed · @${agent}`,
      body: summary,
    };
  }

  if (
    item.kind === "question.asked" ||
    item.kind === "question.open" ||
    item.entity_kind === "question"
  ) {
    const code = getPayloadStr(item, "code") ?? "Q#";
    const titleText =
      getPayloadStr(item, "title") ?? "A blocking question needs your decision.";
    return {
      title: `Question ${code} needs your answer`,
      body: titleText,
    };
  }

  if (item.kind === "approval.requested") {
    const code = getPayloadStr(item, "code") ?? item.entity_id ?? "task";
    const titleText =
      getPayloadStr(item, "title") ?? "Human sign-off required to proceed.";
    return {
      title: `Approval required · #${code}`,
      body: titleText,
    };
  }

  if (item.kind === "message.mention") {
    const author = getPayloadStr(item, "author_handle") ?? "someone";
    const body =
      getPayloadStr(item, "body") ??
      getPayloadStr(item, "summary") ??
      "Mentioned you in a thread.";
    return {
      title: `@${author} mentioned you`,
      body,
    };
  }

  const fallbackBody =
    getPayloadStr(item, "body") ??
    getPayloadStr(item, "title") ??
    getPayloadStr(item, "summary") ??
    item.kind;
  return {
    title: "Estado · Needs You",
    body: fallbackBody,
  };
}

export function isTauriRuntime(): boolean {
  if (typeof window === "undefined") return false;
  const internals = (
    window as unknown as { __TAURI_INTERNALS__?: TauriInternalsNotifyLike }
  ).__TAURI_INTERNALS__;
  return typeof internals?.invoke === "function";
}

export function isBrowserNotificationPromptable(): boolean {
  if (isTauriRuntime()) return false;
  if (typeof Notification === "undefined") return false;
  return Notification.permission === "default";
}

export async function requestBrowserNotificationPermission(): Promise<string> {
  if (typeof Notification === "undefined") return "unsupported";
  try {
    return await Notification.requestPermission();
  } catch {
    return Notification.permission;
  }
}

/**
 * Fire a live OS / Android notification for a newly arriving Tier-1 blocking SSE alert.
 * Deduplicates by `item.id` and skips pre-hydration backfill items.
 */
export function notifyBlockingItem(item: InboxItem): boolean {
  if (!hydrated) return false;
  if (item.tier !== "blocking") return false;
  if (!item.id || notifiedIds.has(item.id)) return false;

  notifiedIds.add(item.id);
  const { title, body } = formatBlockingNotification(item);

  // 1. Native Tauri Desktop / Android runtime (zero static native imports)
  if (typeof window !== "undefined") {
    const internals = (
      window as unknown as { __TAURI_INTERNALS__?: TauriInternalsNotifyLike }
    ).__TAURI_INTERNALS__;
    if (typeof internals?.invoke === "function") {
      void internals.invoke("v2_notify", { title, body }).catch(() => {});
      return true;
    }
  }

  // 2. Web Browser Notification API (only when tab is hidden or unfocused)
  if (
    typeof Notification !== "undefined" &&
    Notification.permission === "granted"
  ) {
    const backgrounded =
      typeof document === "undefined" ||
      document.hidden ||
      (typeof document.hasFocus === "function" && !document.hasFocus());
    if (backgrounded) {
      try {
        new Notification(title, { body, tag: item.id });
        return true;
      } catch {
        return false;
      }
    }
  }

  return false;
}
