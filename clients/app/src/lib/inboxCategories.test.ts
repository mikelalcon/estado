import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { CalmInboxResponse, InboxItem, InboxTier } from "../types/estado.ts";
import { categorizeInbox } from "./inboxCategories.ts";

function item(id: string, tier: InboxTier, kind: string, created_at_ms: number): InboxItem {
  return {
    id,
    project_id: "prj_1",
    recipient_principal_id: "pr_human",
    tier,
    kind,
    entity_kind: null,
    entity_id: null,
    thread_id: "thr_1",
    message_id: null,
    payload: {},
    dedupe_key: null,
    created_at_ms,
    delivered_at_ms: null,
    read_at_ms: null,
    acked_at_ms: null,
  };
}

function inbox(items: InboxItem[]): CalmInboxResponse {
  const pick = (t: InboxTier) => items.filter((i) => i.tier === t);
  return {
    blocking: pick("blocking"),
    ready_fyi: pick("ready_fyi"),
    background: pick("background"),
    counts: { blocking: 0, ready_fyi: 0, background: 0, total: items.length },
  };
}

describe("categorizeInbox (#147: @mentions get their own category)", () => {
  it("moves message.mention items out of every tier into mentions, newest first", () => {
    const cats = categorizeInbox(
      inbox([
        item("q1", "blocking", "question.asked", 10),
        item("m_old_blocking", "blocking", "message.mention", 20),
        item("r1", "ready_fyi", "thread.reply", 30),
        item("m_new", "ready_fyi", "message.mention", 40),
        item("b1", "background", "patrol_digest", 50),
      ]),
    );
    assert.deepEqual(
      cats.mentions.map((i) => i.id),
      ["m_new", "m_old_blocking"],
    );
    assert.deepEqual(cats.blocking.map((i) => i.id), ["q1"]);
    assert.deepEqual(cats.readyFyi.map((i) => i.id), ["r1"]);
    assert.deepEqual(cats.background.map((i) => i.id), ["b1"]);
  });

  it("returns empty categories for an empty inbox", () => {
    const cats = categorizeInbox(inbox([]));
    assert.equal(cats.mentions.length, 0);
    assert.equal(cats.blocking.length, 0);
    assert.equal(cats.readyFyi.length, 0);
    assert.equal(cats.background.length, 0);
  });
});
