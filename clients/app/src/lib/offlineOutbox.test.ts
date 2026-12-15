import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  MemoryStorage,
  OfflineOutbox,
  SnapshotCache,
} from "./offlineOutbox.ts";

describe("OfflineOutbox (FIFO idempotent queue)", () => {
  it("deduplicates mutations by idempotencyKey and persists across reloads", () => {
    const store = new MemoryStorage();
    const outbox = new OfflineOutbox(store);

    const a = outbox.enqueue({
      idempotencyKey: "ack:inb_1",
      serverId: "srv_local",
      method: "POST",
      path: "/v1/inbox/inb_1/ack",
    });
    const dup = outbox.enqueue({
      idempotencyKey: "ack:inb_1",
      serverId: "srv_local",
      method: "POST",
      path: "/v1/inbox/inb_1/ack",
    });
    outbox.enqueue({
      idempotencyKey: "answer:q_1",
      serverId: "srv_local",
      method: "POST",
      path: "/v1/projects/p1/questions/q_1/answer",
      body: { summary: "Use Axum" },
    });

    assert.equal(a.id, dup.id);
    assert.equal(outbox.pendingCount(), 2);

    // Reload from same storage
    const reloaded = new OfflineOutbox(store);
    assert.equal(reloaded.pendingCount(), 2);
    assert.equal(reloaded.list()[0].idempotencyKey, "ack:inb_1");
    assert.equal(reloaded.list()[1].idempotencyKey, "answer:q_1");
  });

  it("flushes strictly FIFO and halts on retryable network errors while preserving order", async () => {
    const store = new MemoryStorage();
    const outbox = new OfflineOutbox(store);

    outbox.enqueue({
      idempotencyKey: "m1",
      serverId: "srv_1",
      method: "POST",
      path: "/v1/inbox/1/ack",
    });
    outbox.enqueue({
      idempotencyKey: "m2",
      serverId: "srv_1",
      method: "POST",
      path: "/v1/inbox/2/ack",
    });
    outbox.enqueue({
      idempotencyKey: "m3",
      serverId: "srv_1",
      method: "POST",
      path: "/v1/inbox/3/ack",
    });

    const executed: string[] = [];
    const report1 = await outbox.flush(async (mut) => {
      executed.push(mut.idempotencyKey);
      if (mut.idempotencyKey === "m2") {
        return { ok: false, retryable: true, error: "offline" };
      }
      return { ok: true };
    });

    assert.deepEqual(executed, ["m1", "m2"]);
    assert.equal(report1.flushed, 1);
    assert.equal(report1.remaining, 2);
    assert.equal(report1.stoppedOnNetworkError, true);
    assert.deepEqual(
      outbox.list().map((m) => m.idempotencyKey),
      ["m2", "m3"],
    );

    // Reconnect: flush remaining items in order
    const executed2: string[] = [];
    const report2 = await outbox.flush(async (mut) => {
      executed2.push(mut.idempotencyKey);
      return { ok: true };
    });

    assert.deepEqual(executed2, ["m2", "m3"]);
    assert.equal(report2.flushed, 2);
    assert.equal(report2.remaining, 0);
    assert.equal(report2.stoppedOnNetworkError, false);
  });

  it("drops permanent 4xx errors without head-of-line blocking later queued mutations", async () => {
    const store = new MemoryStorage();
    const outbox = new OfflineOutbox(store);

    outbox.enqueue({
      idempotencyKey: "bad_409",
      serverId: "srv_1",
      method: "POST",
      path: "/v1/projects/p1/questions/q1/answer",
    });
    outbox.enqueue({
      idempotencyKey: "good_msg",
      serverId: "srv_1",
      method: "POST",
      path: "/v1/projects/p1/threads/th1/messages",
      body: { body: "hello" },
    });

    const report = await outbox.flush(async (mut) => {
      if (mut.idempotencyKey === "bad_409") {
        return { ok: false, retryable: false, status: 409, error: "already answered" };
      }
      return { ok: true };
    });

    assert.equal(report.droppedPermanent, 1);
    assert.equal(report.flushed, 1);
    assert.equal(report.remaining, 0);
  });
});

describe("SnapshotCache", () => {
  it("stores and retrieves per-server cached snapshots", () => {
    const store = new MemoryStorage();
    const cache = new SnapshotCache(store);
    cache.set("srv_a", "inbox", { total: 3 }, 12345);
    cache.set("srv_b", "inbox", { total: 7 }, 12346);

    assert.deepEqual(cache.get("srv_a", "inbox"), {
      value: { total: 3 },
      savedAtMs: 12345,
    });
    assert.deepEqual(cache.get("srv_b", "inbox"), {
      value: { total: 7 },
      savedAtMs: 12346,
    });
  });
});
