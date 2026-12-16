import assert from "node:assert/strict";
import { beforeEach, describe, it } from "node:test";
import type { InboxItem } from "../types/estado.ts";
import {
  formatBlockingNotification,
  markInboxHydrated,
  notifyBlockingItem,
  resetNotificationState,
} from "./notify.ts";

function mkInboxItem(overrides: Partial<InboxItem> & { id: string }): InboxItem {
  return {
    project_id: "prj_1",
    recipient_principal_id: "pr_human",
    tier: "blocking",
    kind: "message.mention",
    entity_kind: null,
    entity_id: null,
    thread_id: null,
    message_id: null,
    payload: {},
    dedupe_key: null,
    created_at_ms: 1_000,
    delivered_at_ms: null,
    read_at_ms: null,
    acked_at_ms: null,
    ...overrides,
  };
}

describe("live blocking notifications (#131)", () => {
  beforeEach(() => {
    resetNotificationState();
    delete (globalThis as Record<string, unknown>).window;
  });

  it("formats concise title/body for approval, question, and mention alerts", () => {
    assert.deepEqual(
      formatBlockingNotification(
        mkInboxItem({
          id: "ibx_1",
          kind: "agent.awaiting_approval",
          payload: {
            agent_handle: "mikel/agy-owl",
            summary: "Run cargo install --path crates/estado-cli",
          },
        }),
      ),
      {
        title: "Approval needed · @mikel/agy-owl",
        body: "Run cargo install --path crates/estado-cli",
      },
    );

    assert.deepEqual(
      formatBlockingNotification(
        mkInboxItem({
          id: "ibx_2",
          kind: "question.open",
          entity_kind: "question",
          payload: { code: "Q14", title: "Ship release APK or debug?" },
        }),
      ),
      {
        title: "Question Q14 needs your answer",
        body: "Ship release APK or debug?",
      },
    );

    assert.deepEqual(
      formatBlockingNotification(
        mkInboxItem({
          id: "ibx_3",
          kind: "message.mention",
          payload: { author_handle: "mikel/agy-owl", body: "Please claim #130" },
        }),
      ),
      {
        title: "@mikel/agy-owl mentioned you",
        body: "Please claim #130",
      },
    );
  });

  it("skips pre-hydration & non-blocking items, deduplicates by id, and invokes v2_notify in Tauri", () => {
    const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
    (globalThis as Record<string, unknown>).window = {
      __TAURI_INTERNALS__: {
        invoke: async (cmd: string, args?: Record<string, unknown>) => {
          calls.push({ cmd, args });
        },
      },
    };

    const liveItem = mkInboxItem({
      id: "ibx_live",
      kind: "message.mention",
      payload: { author_handle: "mikel/agy-owl", body: "Ping!" },
    });

    // Before hydration -> skipped
    assert.equal(notifyBlockingItem(liveItem), false);
    assert.equal(calls.length, 0);

    // Seed backfill item during hydration
    markInboxHydrated(["ibx_backfill"]);
    assert.equal(
      notifyBlockingItem(mkInboxItem({ id: "ibx_backfill" })),
      false,
    );

    // Non-blocking item -> skipped
    assert.equal(
      notifyBlockingItem(mkInboxItem({ id: "ibx_fyi", tier: "ready_fyi" })),
      false,
    );

    // First live blocking item -> fires v2_notify
    assert.equal(notifyBlockingItem(liveItem), true);
    assert.equal(calls.length, 1);
    assert.deepEqual(calls[0], {
      cmd: "v2_notify",
      args: { title: "@mikel/agy-owl mentioned you", body: "Ping!" },
    });

    // Duplicate ID -> suppressed
    assert.equal(notifyBlockingItem(liveItem), false);
    assert.equal(calls.length, 1);
  });
});
