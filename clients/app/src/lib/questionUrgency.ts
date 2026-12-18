// D47: question urgency comes from priority alone. Only P0 questions are
// "blocking" (they page the human: Needs You tier + push); P1-P3 wait quietly.
// The `blocking` field on questions is derived server-side and kept only for
// compatibility, so UI decisions use priority instead.

import type { Question } from "../types/estado.ts";

export const BLOCKING_QUESTION_PRIORITY = 0;
export const DEFAULT_QUESTION_PRIORITY = 2;

export const QUESTION_PRIORITY_OPTIONS: ReadonlyArray<{ value: number; label: string }> = [
  { value: 0, label: "P0 · pages the human" },
  { value: 1, label: "P1 · quiet" },
  { value: 2, label: "P2 · quiet" },
  { value: 3, label: "P3 · quiet" },
];

export function isBlockingQuestion(q: Pick<Question, "priority">): boolean {
  return q.priority === BLOCKING_QUESTION_PRIORITY;
}

/** Most urgent first (P0 first), newest first within the same priority. */
export function compareQuestionsByUrgency(
  a: Pick<Question, "priority" | "created_at_ms">,
  b: Pick<Question, "priority" | "created_at_ms">,
): number {
  return a.priority - b.priority || b.created_at_ms - a.created_at_ms;
}
