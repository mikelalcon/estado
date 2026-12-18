import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_QUESTION_PRIORITY,
  QUESTION_PRIORITY_OPTIONS,
  compareQuestionsByUrgency,
  isBlockingQuestion,
} from "./questionUrgency.ts";

describe("question urgency (D47: priority alone)", () => {
  it("treats only P0 as blocking, ignoring the legacy stored flag", () => {
    assert.equal(isBlockingQuestion({ priority: 0 }), true);
    assert.equal(isBlockingQuestion({ priority: 1 }), false);
    assert.equal(isBlockingQuestion({ priority: 3 }), false);
  });

  it("offers P0-P3 with a quiet P2 default and P0 labelled as paging the human", () => {
    assert.deepEqual(
      QUESTION_PRIORITY_OPTIONS.map((o) => o.value),
      [0, 1, 2, 3],
    );
    assert.equal(DEFAULT_QUESTION_PRIORITY, 2);
    assert.match(QUESTION_PRIORITY_OPTIONS[0].label, /^P0 .*pages the human/);
  });

  it("sorts by priority, then newest first", () => {
    const qs = [
      { id: "p2_old", priority: 2, created_at_ms: 1 },
      { id: "p0", priority: 0, created_at_ms: 1 },
      { id: "p2_new", priority: 2, created_at_ms: 5 },
      { id: "p1", priority: 1, created_at_ms: 9 },
    ];
    assert.deepEqual(
      [...qs].sort(compareQuestionsByUrgency).map((q) => q.id),
      ["p0", "p1", "p2_new", "p2_old"],
    );
  });
});
