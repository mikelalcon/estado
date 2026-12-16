import { useEffect, useRef } from "react";

interface BackEntry {
  id: number;
  handler: () => void;
}

let nextEntryId = 1;
const stack: BackEntry[] = [];

/**
 * Push a LIFO back-navigation handler (modal, drawer, sheet, sub-view).
 * Returns an idempotent cleanup function that removes this entry.
 */
export function pushBackHandler(fn: () => void): () => void {
  const id = nextEntryId;
  nextEntryId += 1;
  stack.push({ id, handler: fn });
  let removed = false;
  return () => {
    if (removed) return;
    removed = true;
    const idx = stack.findIndex((entry) => entry.id === id);
    if (idx >= 0) {
      stack.splice(idx, 1);
    }
  };
}

/**
 * Pop and invoke the topmost back handler.
 * Returns `true` if a handler was invoked, or `false` if the stack was empty
 * (allowing Android to minimize/exit only when nothing is open).
 */
export function handleAppBack(): boolean {
  const top = stack.pop();
  if (!top) return false;
  top.handler();
  return true;
}

export function getBackStackDepth(): number {
  return stack.length;
}

export function clearBackStack(): void {
  stack.length = 0;
}

/**
 * React hook registering `onClose` on the global LIFO back-stack while `active` is true.
 * Preserves stack order even if `onClose` changes identity across renders.
 */
export function useBackHandler(active: boolean, onClose: () => void): void {
  const closeRef = useRef(onClose);
  useEffect(() => {
    closeRef.current = onClose;
  }, [onClose]);

  useEffect(() => {
    if (!active) return;
    return pushBackHandler(() => {
      closeRef.current();
    });
  }, [active]);
}

// Expose global bridge for Android MainActivity.kt OnBackPressedCallback
if (typeof window !== "undefined") {
  (
    window as unknown as { __estadoHandleBack?: () => boolean }
  ).__estadoHandleBack = handleAppBack;
}
