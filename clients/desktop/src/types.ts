export type Presence = "listening" | "active" | "none";

export type TaskStatus =
  | "defined"
  | "in_progress"
  | "stalled"
  | "done"
  | "failed"
  | "cancelled";

export type QuestionState = "open" | "answered" | "retired";

export interface QuestionReplyState {
  how: string;
  text: string;
}

export interface QuestionReplyHistoryItem {
  at: string;
  how: string;
  text: string;
}

export interface QuestionView {
  q: string;
  task: string | null;
  text: string;
  state?: QuestionState;
  resolution?: string | null;
  resolved_at?: string | null;
  asked: string;
  pick: string | null;
  sure: number | null;
  options: string[];
  why: string | null;
  priority: number | null;
  recall_pending: boolean;
  reply: QuestionReplyState | null;
  reply_history?: QuestionReplyHistoryItem[];
}

export interface ProjectSummary {
  id: string;
  name: string;
  path: string;
  about: string | null;
  done: number;
  total: number;
  active: number;
  stalled: number;
  open_questions: number;
  questions?: QuestionView[];
  presence: Presence | null;
  last: string | null;
  missing: boolean;
}

export interface ServerSnapshot {
  name: string;
  is_local: boolean;
  online: boolean;
  addr: string | null;
  error: string | null;
  projects: ProjectSummary[];
}

export interface TaskStall {
  question?: string;
  reason?: string;
}

export interface TaskContextNote {
  at: string;
  text: string;
}

export interface TaskHistoryEvent {
  at: string | null;
  text: string;
  reconstructed: boolean;
}

export interface TaskView {
  id: string;
  parent: string | null;
  title: string;
  status: TaskStatus;
  pct: number | null;
  msg: string | null;
  slow: string | null;
  stall: TaskStall | null;
  ready_to_resume: boolean;
  commits: string[];
  no_commit: boolean;
  pushed: string | null;
  pr: string | null;
  description: string | null;
  context?: TaskContextNote[];
  history?: TaskHistoryEvent[];
  expect_secs?: number | null;
  priority?: number | null;
  active_since?: string | null;
  working_secs?: number;
  waiting_secs?: number;
  created: string;
  updated: string;
}

export interface DecisionView {
  d: string;
  q: string | null;
  task: string | null;
  text: string;
  body?: string | null;
  at: string;
  alts: string[];
}

export interface MessageReply {
  at: string;
  text: string;
}

export interface MessageView {
  m: string;
  target?: string | null;
  text: string;
  from: string | null;
  at: string;
  delivered: boolean;
  replies: MessageReply[];
}

export interface RecentEvent {
  at: string | null;
  task: string | null;
  text: string;
  reconstructed: boolean;
}

export interface SessionView {
  agent: string;
  id: string;
  folder: string | null;
  at: string;
  resume: string;
}

export interface ProjectView {
  id: string;
  name: string;
  about: string | null;
  presence: Presence;
  plan: {
    number: number;
    started: string | null;
  };
  log_lines: number;
  size: number;
  log_id: string;
  counts: {
    done: number;
    total: number;
  };
  tasks: TaskView[];
  questions: QuestionView[];
  resolved_questions?: QuestionView[];
  decisions: DecisionView[];
  messages: MessageView[];
  recent: RecentEvent[];
  sessions?: SessionView[];
}

export interface ProjectChangedEvent {
  server: string;
  project_id: string;
}

export interface InboxQuestionItem {
  server: string;
  projectId: string;
  projectName: string;
  presence: Presence | null;
  question: QuestionView;
}

export type DrawerSelection =
  | { kind: "task"; id: string }
  | { kind: "question"; q: string }
  | { kind: "decision"; d: string }
  | { kind: "inbox_question"; projectId: string; projectName: string; q: string }
  | null;

export const INBOX_PROJECT_ID = "__inbox__";
