import assert from "node:assert/strict";
import { beforeEach, describe, it } from "node:test";
import {
  clearBackStack,
  getBackStackDepth,
  handleAppBack,
  pushBackHandler,
} from "./backStack.ts";

describe("LIFO backStack (#130 Android Back gesture + Escape)", () => {
  beforeEach(() => {
    clearBackStack();
  });

  it("returns false when stack is empty", () => {
    assert.equal(getBackStackDepth(), 0);
    assert.equal(handleAppBack(), false);
  });

  it("pops and invokes handlers in strict LIFO order", () => {
    const order: string[] = [];
    pushBackHandler(() => order.push("drawer"));
    pushBackHandler(() => order.push("modal"));
    pushBackHandler(() => order.push("confirm"));

    assert.equal(getBackStackDepth(), 3);
    assert.equal(handleAppBack(), true);
    assert.equal(handleAppBack(), true);
    assert.equal(handleAppBack(), true);
    assert.equal(handleAppBack(), false);
    assert.deepEqual(order, ["confirm", "modal", "drawer"]);
  });

  it("supports idempotent cleanup and out-of-order removal", () => {
    const order: string[] = [];
    const removeFirst = pushBackHandler(() => order.push("first"));
    const removeSecond = pushBackHandler(() => order.push("second"));
    pushBackHandler(() => order.push("third"));

    // Remove middle entry twice (idempotent)
    removeSecond();
    removeSecond();
    assert.equal(getBackStackDepth(), 2);

    assert.equal(handleAppBack(), true);
    removeFirst();
    assert.equal(handleAppBack(), false);
    assert.deepEqual(order, ["third"]);
  });
});
