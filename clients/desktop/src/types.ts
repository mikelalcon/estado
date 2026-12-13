export type Presence = "listening" | "active" | "none";

export type TaskStatus =
  | "defined"
  | "in_progress"
  | "stalled"
  | "done"
  | "failed"
  | "cancelled";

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
  created: string;
  updated: string;
}

export interface QuestionReplyState {
  how: string;
  text: string;
}

export interface QuestionView {
  q: string;
  task: string | null;
  text: string;
  asked: string;
  pick: string | null;
  sure: number | null;
  options: string[];
  why: string | null;
  priority: number | null;
  recall_pending: boolean;
  reply: QuestionReplyState | null;
}

export interface DecisionView {
  d: string;
  q: string | null;
  task: string | null;
  text: string;
  at: string;
  alts: string[];
}

export interface MessageReply {
  at: string;
  text: string;
}

export interface MessageView {
  m: string;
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
  decisions: DecisionView[];
  messages: MessageView[];
  recent: RecentEvent[];
}

export interface ProjectChangedEvent {
  server: string;
  project_id: string;
}

export type DrawerSelection =
  | { kind: "task"; id: string }
  | { kind: "question"; q: string }
  | { kind: "decision"; d: string }
  | null;
