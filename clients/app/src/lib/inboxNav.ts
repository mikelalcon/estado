import type { InboxItem, Thread } from "../types/estado";

export const ENTITY_THREADS_ROOM_ID = "__entities__";
export const ENTITY_THREADS_ROOM_SLUG = "_tasks";

function payloadString(item: InboxItem, key: string): string | null {
  const value = item.payload?.[key];
  return typeof value === "string" && value.trim().length > 0
    ? value.trim()
    : null;
}

/**
 * Extracts the best room slug or room ID hint for navigating to a thread from an
 * Inbox item so RoomsView opens the owning room directly instead of falling back
 * to the first room in the project.
 */
export function resolveInboxThreadRoomHint(item: InboxItem): string | null {
  const roomSlug = payloadString(item, "room_slug");
  if (roomSlug) return roomSlug;
  const roomId = payloadString(item, "room_id");
  if (roomId) return roomId;
  if (item.entity_kind) return ENTITY_THREADS_ROOM_SLUG;
  return null;
}

/**
 * Detects backend 404 errors caused by opening a deleted or foreign-project
 * thread ID.
 */
export function isThreadNotFoundError(message: string): boolean {
  return /not found:\s*thread\b/i.test(message);
}

export type ThreadRoomLookupResult =
  | { status: "found_in_room"; threadId: string }
  | { status: "switch_room"; roomId: string; threadId: string }
  | { status: "missing"; fallbackThreadId: string | null };

/**
 * Resolves where a target `initialThreadId` lives within a project so RoomsView
 * never requests messages for a thread belonging to a different project.
 */
export function resolveTargetThreadInProject(opts: {
  initialThreadId: string;
  currentRoomThreads: Thread[];
  allProjectThreads: Thread[];
}): ThreadRoomLookupResult {
  const { initialThreadId, currentRoomThreads, allProjectThreads } = opts;
  if (currentRoomThreads.some((t) => t.id === initialThreadId)) {
    return { status: "found_in_room", threadId: initialThreadId };
  }
  const match = allProjectThreads.find((t) => t.id === initialThreadId);
  if (match) {
    return {
      status: "switch_room",
      roomId: match.room_id ?? ENTITY_THREADS_ROOM_ID,
      threadId: match.id,
    };
  }
  return {
    status: "missing",
    fallbackThreadId: currentRoomThreads[0]?.id ?? null,
  };
}
