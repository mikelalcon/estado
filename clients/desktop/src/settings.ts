export type FontScale = "sm" | "md" | "lg" | "xl";
export type ThemeMode = "dark" | "high-contrast" | "light";
export type DensityMode = "compact" | "comfy";
export type DrawerWidth = "normal" | "wide";
export type TaskSortOrder = "updated" | "number";
export type ProjectSortOrder = "questions" | "recent";
export type TaskFilter = "all" | "pending" | "active";
export type SideTab = "messages" | "decisions" | "recent";
export type TimeFormat = "relative" | "clock";
export type NotifyLevel = "off" | "p0" | "p0_p1" | "all";
export type SendShortcut = "enter" | "mod_enter";

export interface AppSettings {
  fontScale: FontScale;
  theme: ThemeMode;
  density: DensityMode;
  drawerWidth: DrawerWidth;
  defaultTaskOrder: TaskSortOrder;
  projectOrder: ProjectSortOrder;
  taskFilter: TaskFilter;
  defaultSideTab: SideTab;
  timeFormat: TimeFormat;
  notifyLevel: NotifyLevel;
  expectLongMult: number;
  expectOverdueMult: number;
  showNoAgentBanner: boolean;
  sendShortcut: SendShortcut;
}

export const FONT_SCALE_VALUES: Record<FontScale, number> = {
  sm: 0.9,
  md: 1.0,
  lg: 1.12,
  xl: 1.25,
};

export const FONT_SCALE_ORDER: FontScale[] = ["sm", "md", "lg", "xl"];

export const DEFAULT_SETTINGS: AppSettings = {
  fontScale: "md",
  theme: "dark",
  density: "compact",
  drawerWidth: "normal",
  defaultTaskOrder: "updated",
  projectOrder: "questions",
  taskFilter: "all",
  defaultSideTab: "messages",
  timeFormat: "relative",
  notifyLevel: "p0_p1",
  expectLongMult: 1.5,
  expectOverdueMult: 2.0,
  showNoAgentBanner: true,
  sendShortcut: "enter",
};

const STORAGE_KEY = "estado.settings.v1";

function isOneOf<T extends string>(v: unknown, list: readonly T[]): v is T {
  return typeof v === "string" && (list as readonly string[]).includes(v);
}

export function loadSettings(): AppSettings {
  const base: AppSettings = { ...DEFAULT_SETTINGS };

  // Migrate legacy single-key preferences if present
  const legacyDensity = localStorage.getItem("estado.density");
  if (legacyDensity === "comfy" || legacyDensity === "compact") {
    base.density = legacyDensity;
  }
  const legacyOrder = localStorage.getItem("estado.taskOrder");
  if (legacyOrder === "updated" || legacyOrder === "active") {
    base.defaultTaskOrder = "updated";
  } else if (
    legacyOrder === "number" ||
    legacyOrder === "newest" ||
    legacyOrder === "oldest" ||
    legacyOrder === "priority"
  ) {
    base.defaultTaskOrder = "number";
  }

  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return base;
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    if (!parsed || typeof parsed !== "object") return base;

    if (isOneOf(parsed.fontScale, FONT_SCALE_ORDER)) {
      base.fontScale = parsed.fontScale;
    }
    if (isOneOf(parsed.theme, ["dark", "high-contrast", "light"] as const)) {
      base.theme = parsed.theme;
    }
    if (isOneOf(parsed.density, ["compact", "comfy"] as const)) {
      base.density = parsed.density;
    }
    if (isOneOf(parsed.drawerWidth, ["normal", "wide"] as const)) {
      base.drawerWidth = parsed.drawerWidth;
    }
    if (isOneOf(parsed.defaultTaskOrder, ["updated", "number"] as const)) {
      base.defaultTaskOrder = parsed.defaultTaskOrder;
    } else if (parsed.defaultTaskOrder === "active") {
      base.defaultTaskOrder = "updated";
    } else if (
      isOneOf(parsed.defaultTaskOrder, ["priority", "newest", "oldest"] as const)
    ) {
      base.defaultTaskOrder = "number";
    }
    if (isOneOf(parsed.projectOrder, ["questions", "recent"] as const)) {
      base.projectOrder = parsed.projectOrder;
    }
    if (isOneOf(parsed.taskFilter, ["all", "pending", "active"] as const)) {
      base.taskFilter = parsed.taskFilter;
    } else if (typeof parsed.hideDoneByDefault === "boolean") {
      base.taskFilter = parsed.hideDoneByDefault ? "pending" : "all";
    }
    if (
      isOneOf(parsed.defaultSideTab, ["messages", "decisions", "recent"] as const)
    ) {
      base.defaultSideTab = parsed.defaultSideTab;
    }
    if (isOneOf(parsed.timeFormat, ["relative", "clock"] as const)) {
      base.timeFormat = parsed.timeFormat;
    }
    if (isOneOf(parsed.notifyLevel, ["off", "p0", "p0_p1", "all"] as const)) {
      base.notifyLevel = parsed.notifyLevel;
    }
    if (
      typeof parsed.expectLongMult === "number" &&
      parsed.expectLongMult >= 1.0 &&
      parsed.expectLongMult <= 5.0
    ) {
      base.expectLongMult = parsed.expectLongMult;
    }
    if (
      typeof parsed.expectOverdueMult === "number" &&
      parsed.expectOverdueMult >= 1.2 &&
      parsed.expectOverdueMult <= 10.0
    ) {
      base.expectOverdueMult = parsed.expectOverdueMult;
    }
    if (base.expectOverdueMult <= base.expectLongMult) {
      base.expectOverdueMult = Number((base.expectLongMult + 0.5).toFixed(2));
    }
    if (typeof parsed.showNoAgentBanner === "boolean") {
      base.showNoAgentBanner = parsed.showNoAgentBanner;
    }
    if (isOneOf(parsed.sendShortcut, ["enter", "mod_enter"] as const)) {
      base.sendShortcut = parsed.sendShortcut;
    }
  } catch {
    return base;
  }

  return base;
}

export function saveSettings(settings: AppSettings): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(settings));
    localStorage.setItem("estado.density", settings.density);
    localStorage.setItem("estado.taskOrder", settings.defaultTaskOrder);
  } catch {
    // Ignore storage quota errors
  }
}

export function applySettingsToDocument(settings: AppSettings): void {
  const root = document.documentElement;
  const scale = FONT_SCALE_VALUES[settings.fontScale] ?? 1.0;
  root.style.setProperty("--font-scale", String(scale));
  root.dataset.theme = settings.theme;
  root.style.colorScheme = settings.theme === "light" ? "light" : "dark";
}

export function shouldNotifyQuestion(
  priority: number | null,
  level: NotifyLevel
): boolean {
  switch (level) {
    case "off":
      return false;
    case "p0":
      return priority === 0;
    case "p0_p1":
      return priority !== null && priority <= 1;
    case "all":
      return true;
  }
}

export function isSendKey(
  e: { key: string; shiftKey: boolean; metaKey: boolean; ctrlKey: boolean },
  shortcut: SendShortcut
): boolean {
  if (e.key !== "Enter") return false;
  if (shortcut === "mod_enter") {
    return e.metaKey || e.ctrlKey;
  }
  return !e.shiftKey && !e.metaKey && !e.ctrlKey;
}
