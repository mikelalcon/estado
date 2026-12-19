import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { InboxItem, Thread } from "../types/estado.ts";
import {
  ENTITY_THREADS_ROOM_ID,
  ENTITY_THREADS_ROOM_SLUG,
  isThreadNotFoundError,
  resolveInboxThreadRoomHint,
  resolveTargetThreadInProject,
} from "./inboxNav.ts";

function makeItem(overrides: Partial<InboxItem> = {}): InboxItem {
  return {
    id: "ibx_01",
    project_id: "prj_alpha",
    recipient_principal_id: "pr_human",
    tier: "blocking",
    kind: "message.mention",
    entity_kind: null,
    entity_id: null,
    thread_id: "thr_01",
    message_id: null,
    payload: {},
    dedupe_key: null,
    created_at_ms: 1000,
    delivered_at_ms: null,
    read_at_ms: null,
    acked_at_ms: null,
    ...overrides,
  };
}

function makeThread(overrides: Partial<Thread> = {}): Thread {
  return {
    id: "thr_01",
    project_id: "prj_alpha",
    scope_kind: "room",
    room_id: "rm_general",
    entity_kind: null,
    entity_id: null,
    title: "planning",
    root_message_id: null,
    promoted_entity_kind: null,
    promoted_entity_id: null,
    status: "open",
    next_msg_seq: 1,
    created_by: "pr_human",
    created_at_ms: 1000,
    updated_at_ms: 2000,
    last_message_at_ms: 2000,
    ...overrides,
  };
}

describe("resolveInboxThreadRoomHint (#174 cross-project inbox navigation)", () => {
  it("prefers room_slug over room_id", () => {
    const item = makeItem({
      payload: { room_slug: "design", room_id: "rm_design" },
    });
    assert.equal(resolveInboxThreadRoomHint(item), "design");
  });

  it("falls back to room_id when room_slug is missing", () => {
    const item = makeItem({
      payload: { room_id: "rm_design" },
    });
    assert.equal(resolveInboxThreadRoomHint(item), "rm_design");
  });

  it("returns entity room slug for entity-backed inbox items without room_id", () => {
    const item = makeItem({
      entity_kind: "task",
      entity_id: "tsk_01",
      payload: {},
    });
    assert.equal(resolveInboxThreadRoomHint(item), ENTITY_THREADS_ROOM_SLUG);
  });

  it("returns null when no room or entity hint is present", () => {
    assert.equal(resolveInboxThreadRoomHint(makeItem()), null);
  });
});

describe("isThreadNotFoundError", () => {
  it("matches backend thread not found errors", () => {
    assert.equal(
      isThreadNotFoundError("not found: thread thr_01M9ZE80GE1XHFW9NCSV6WP8Y7"),
      true,
    );
    assert.equal(
      isThreadNotFoundError("HTTP 404: Not Found: thread thr_123"),
      true,
    );
  });

  it("ignores unrelated errors", () => {
    assert.equal(isThreadNotFoundError("Failed to fetch"), false);
    assert.equal(isThreadNotFoundError("not found: project prj_123"), false);
  });
});

describe("resolveTargetThreadInProject (#174 stale/cross-project thread guard)", () => {
  const generalThread = makeThread({
    id: "thr_general",
    room_id: "rm_general",
  });
  const designThread = makeThread({
    id: "thr_design",
    room_id: "rm_design",
  });
  const taskThread = makeThread({
    id: "thr_task",
    scope_kind: "entity",
    room_id: null,
    entity_kind: "task",
    entity_id: "tsk_1",
  });

  it("finds a thread already in the current room", () => {
    assert.deepEqual(
      resolveTargetThreadInProject({
        initialThreadId: "thr_general",
        currentRoomThreads: [generalThread],
        allProjectThreads: [generalThread, designThread],
      }),
      { status: "found_in_room", threadId: "thr_general" },
    );
  });

  it("requests room switch when thread lives in another room of the same project", () => {
    assert.deepEqual(
      resolveTargetThreadInProject({
        initialThreadId: "thr_design",
        currentRoomThreads: [generalThread],
        allProjectThreads: [generalThread, designThread],
      }),
      {
        status: "switch_room",
        roomId: "rm_design",
        threadId: "thr_design",
      },
    );
  });

  it("requests entity room switch for entity threads", () => {
    assert.deepEqual(
      resolveTargetThreadInProject({
        initialThreadId: "thr_task",
        currentRoomThreads: [generalThread],
        allProjectThreads: [generalThread, taskThread],
      }),
      {
        status: "switch_room",
        roomId: ENTITY_THREADS_ROOM_ID,
        threadId: "thr_task",
      },
    );
  });

  it("returns missing with fallback when thread belongs to another project or was deleted", () => {
    assert.deepEqual(
      resolveTargetThreadInProject({
        initialThreadId: "thr_other_project",
        currentRoomThreads: [generalThread],
        allProjectThreads: [generalThread, designThread],
      }),
      {
        status: "missing",
        fallbackThreadId: "thr_general",
      },
    );
  });

  it("returns missing with null fallback when current room has no threads", () => {
    assert.deepEqual(
      resolveTargetThreadInProject({
        initialThreadId: "thr_other_project",
        currentRoomThreads: [],
        allProjectThreads: [],
      }),
      {
        status: "missing",
        fallbackThreadId: null,
      },
    );
  });
});
