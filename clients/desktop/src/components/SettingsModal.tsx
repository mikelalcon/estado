import { RotateCcw, Settings, X } from "lucide-react";
import type {
  AppSettings,
  DensityMode,
  DrawerWidth,
  FontScale,
  NotifyLevel,
  ProjectSortOrder,
  SendShortcut,
  SideTab,
  TaskFilter,
  TaskSortOrder,
  ThemeMode,
  TimeFormat,
} from "../settings";
import { DEFAULT_SETTINGS } from "../settings";

interface SettingsModalProps {
  open: boolean;
  settings: AppSettings;
  onChange: (patch: Partial<AppSettings>) => void;
  onReset: () => void;
  onClose: () => void;
}

function Segmented<T extends string | number>({
  value,
  options,
  onSelect,
}: {
  value: T;
  options: Array<{ value: T; label: string }>;
  onSelect: (v: T) => void;
}) {
  return (
    <div className="inline-flex flex-wrap gap-0.5 rounded-lg border border-zinc-800 bg-zinc-950 p-0.5">
      {options.map((opt) => {
        const active = opt.value === value;
        return (
          <button
            key={String(opt.value)}
            type="button"
            onClick={() => onSelect(opt.value)}
            className={`rounded-md px-2.5 py-1 text-[11px] font-medium transition ${
              active
                ? "bg-sky-500 text-zinc-950 shadow-xs"
                : "text-zinc-400 hover:bg-zinc-900 hover:text-zinc-100"
            }`}
          >
            {opt.label}
          </button>
        );
      })}
    </div>
  );
}

function Toggle({
  checked,
  onToggle,
}: {
  checked: boolean;
  onToggle: (next: boolean) => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      onClick={() => onToggle(!checked)}
      className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition ${
        checked
          ? "border-sky-500 bg-sky-500"
          : "border-zinc-700 bg-zinc-800"
      }`}
    >
      <span
        className={`inline-block h-3.5 w-3.5 rounded-full bg-white shadow transition-transform ${
          checked ? "translate-x-4" : "translate-x-0.5"
        }`}
      />
    </button>
  );
}

function SettingRow({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 py-2.5">
      <div className="min-w-0 flex-1">
        <div className="text-xs font-medium text-zinc-100">{label}</div>
        {hint && (
          <div className="mt-0.5 text-[11px] leading-snug text-zinc-500">
            {hint}
          </div>
        )}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

export function SettingsModal({
  open,
  settings,
  onChange,
  onReset,
  onClose,
}: SettingsModalProps) {
  if (!open) return null;

  const isDefault =
    JSON.stringify(settings) === JSON.stringify(DEFAULT_SETTINGS);

  const handleLongChange = (nextLong: number) => {
    const patch: Partial<AppSettings> = { expectLongMult: nextLong };
    if (settings.expectOverdueMult <= nextLong) {
      patch.expectOverdueMult = Number((nextLong + 0.5).toFixed(2));
    }
    onChange(patch);
  };

  const handleOverdueChange = (nextOverdue: number) => {
    const patch: Partial<AppSettings> = { expectOverdueMult: nextOverdue };
    if (settings.expectLongMult >= nextOverdue) {
      patch.expectLongMult = Math.max(
        1.1,
        Number((nextOverdue - 0.5).toFixed(2))
      );
    }
    onChange(patch);
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/65 p-4 backdrop-blur-[1px]"
      onClick={onClose}
    >
      <div
        className="flex max-h-[88vh] w-full max-w-xl flex-col overflow-hidden rounded-2xl border border-zinc-800 bg-zinc-900 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
          <div className="flex items-center gap-2">
            <Settings className="h-4 w-4 text-sky-400" />
            <h2 className="text-sm font-semibold text-zinc-100">Settings</h2>
            <span className="hidden rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400 sm:inline">
              ⌘,
            </span>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close settings"
            className="rounded-md p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Body */}
        <div className="flex-1 space-y-5 overflow-y-auto px-5 py-4">
          {/* 1. Appearance */}
          <section>
            <h3 className="mb-1 text-[10px] font-semibold tracking-wider text-zinc-500 uppercase">
              Appearance &amp; Readability
            </h3>
            <div className="divide-y divide-zinc-800/60 rounded-xl border border-zinc-800 bg-zinc-950/50 px-3.5">
              <SettingRow
                label="Font size"
                hint="Scales all text across boards, sidebar, and drawers (⌘+ / ⌘- / ⌘0)"
              >
                <Segmented<FontScale>
                  value={settings.fontScale}
                  options={[
                    { value: "sm", label: "90%" },
                    { value: "md", label: "100%" },
                    { value: "lg", label: "112%" },
                    { value: "xl", label: "125%" },
                  ]}
                  onSelect={(fontScale) => onChange({ fontScale })}
                />
              </SettingRow>

              <SettingRow label="Theme">
                <Segmented<ThemeMode>
                  value={settings.theme}
                  options={[
                    { value: "dark", label: "Dark" },
                    { value: "high-contrast", label: "High contrast" },
                    { value: "light", label: "Light" },
                  ]}
                  onSelect={(theme) => onChange({ theme })}
                />
              </SettingRow>

              <SettingRow
                label="Row density"
                hint="Compact packs more tasks per screen like the TUI"
              >
                <Segmented<DensityMode>
                  value={settings.density}
                  options={[
                    { value: "compact", label: "Compact" },
                    { value: "comfy", label: "Comfortable" },
                  ]}
                  onSelect={(density) => onChange({ density })}
                />
              </SettingRow>

              <SettingRow
                label="Detail drawer width"
                hint="Wide gives long task, question, and decision bodies more breathing room"
              >
                <Segmented<DrawerWidth>
                  value={settings.drawerWidth}
                  options={[
                    { value: "normal", label: "Normal" },
                    { value: "wide", label: "Wide" },
                  ]}
                  onSelect={(drawerWidth) => onChange({ drawerWidth })}
                />
              </SettingRow>
            </div>
          </section>

          {/* 2. Board & Lists */}
          <section>
            <h3 className="mb-1 text-[10px] font-semibold tracking-wider text-zinc-500 uppercase">
              Board &amp; Lists
            </h3>
            <div className="divide-y divide-zinc-800/60 rounded-xl border border-zinc-800 bg-zinc-950/50 px-3.5">
              <SettingRow label="Default task sort">
                <Segmented<TaskSortOrder>
                  value={settings.defaultTaskOrder}
                  options={[
                    { value: "updated", label: "Last updated" },
                    { value: "number", label: "Task #" },
                  ]}
                  onSelect={(defaultTaskOrder) =>
                    onChange({ defaultTaskOrder })
                  }
                />
              </SettingRow>

              <SettingRow label="Project list sort">
                <Segmented<ProjectSortOrder>
                  value={settings.projectOrder}
                  options={[
                    { value: "questions", label: "Questions first" },
                    { value: "recent", label: "Latest activity" },
                  ]}
                  onSelect={(projectOrder) => onChange({ projectOrder })}
                />
              </SettingRow>

              <SettingRow
                label="Visible tasks"
                hint="All tasks, Pending (hide done/cancelled), or Active only (in progress, stalled, failed) — cycle with h"
              >
                <Segmented<TaskFilter>
                  value={settings.taskFilter}
                  options={[
                    { value: "all", label: "All" },
                    { value: "pending", label: "Pending" },
                    { value: "active", label: "Active" },
                  ]}
                  onSelect={(taskFilter) => onChange({ taskFilter })}
                />
              </SettingRow>

              <SettingRow label="Default side panel tab">
                <Segmented<SideTab>
                  value={settings.defaultSideTab}
                  options={[
                    { value: "messages", label: "Messages" },
                    { value: "decisions", label: "Decisions" },
                    { value: "recent", label: "Recent" },
                  ]}
                  onSelect={(defaultSideTab) => onChange({ defaultSideTab })}
                />
              </SettingRow>

              <SettingRow
                label="Timestamps"
                hint="Relative ages (5m ago) or wall-clock times (11:15)"
              >
                <Segmented<TimeFormat>
                  value={settings.timeFormat}
                  options={[
                    { value: "relative", label: "Relative" },
                    { value: "clock", label: "Clock" },
                  ]}
                  onSelect={(timeFormat) => onChange({ timeFormat })}
                />
              </SettingRow>
            </div>
          </section>

          {/* 3. Notifications & Alerts */}
          <section>
            <h3 className="mb-1 text-[10px] font-semibold tracking-wider text-zinc-500 uppercase">
              Notifications &amp; Alerts
            </h3>
            <div className="divide-y divide-zinc-800/60 rounded-xl border border-zinc-800 bg-zinc-950/50 px-3.5">
              <SettingRow
                label="Question notifications"
                hint="Which new open questions raise an OS notification"
              >
                <Segmented<NotifyLevel>
                  value={settings.notifyLevel}
                  options={[
                    { value: "off", label: "Off" },
                    { value: "p0", label: "P0" },
                    { value: "p0_p1", label: "P0 + P1" },
                    { value: "all", label: "All" },
                  ]}
                  onSelect={(notifyLevel) => onChange({ notifyLevel })}
                />
              </SettingRow>

              <SettingRow
                label="Running-long badge threshold"
                hint="Warn when a task exceeds this multiple of --expect"
              >
                <Segmented<number>
                  value={settings.expectLongMult}
                  options={[
                    { value: 1.25, label: "1.25×" },
                    { value: 1.5, label: "1.5×" },
                    { value: 2.0, label: "2.0×" },
                  ]}
                  onSelect={handleLongChange}
                />
              </SettingRow>

              <SettingRow
                label="Overdue alert threshold"
                hint="Highlight red when a task exceeds this multiple of --expect"
              >
                <Segmented<number>
                  value={settings.expectOverdueMult}
                  options={[
                    { value: 1.5, label: "1.5×" },
                    { value: 2.0, label: "2.0×" },
                    { value: 3.0, label: "3.0×" },
                  ]}
                  onSelect={handleOverdueChange}
                />
              </SettingRow>

              <SettingRow
                label="Show 'No active agent' banner"
                hint="Remind when messages will be queued until the next agent session"
              >
                <Toggle
                  checked={settings.showNoAgentBanner}
                  onToggle={(showNoAgentBanner) =>
                    onChange({ showNoAgentBanner })
                  }
                />
              </SettingRow>
            </div>
          </section>

          {/* 4. Composer & Controls */}
          <section>
            <h3 className="mb-1 text-[10px] font-semibold tracking-wider text-zinc-500 uppercase">
              Composer &amp; Controls
            </h3>
            <div className="divide-y divide-zinc-800/60 rounded-xl border border-zinc-800 bg-zinc-950/50 px-3.5">
              <SettingRow
                label="Send message shortcut"
                hint="Applies to the board composer, task discussion, and custom question replies"
              >
                <Segmented<SendShortcut>
                  value={settings.sendShortcut}
                  options={[
                    { value: "enter", label: "Enter" },
                    { value: "mod_enter", label: "⌘/Ctrl+Enter" },
                  ]}
                  onSelect={(sendShortcut) => onChange({ sendShortcut })}
                />
              </SettingRow>
            </div>
          </section>
        </div>

        {/* Footer */}
        <div className="flex items-center justify-between border-t border-zinc-800 px-5 py-3">
          <button
            type="button"
            disabled={isDefault}
            onClick={onReset}
            className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs font-medium text-zinc-300 transition hover:bg-zinc-800 hover:text-zinc-100 disabled:cursor-not-allowed disabled:opacity-40"
          >
            <RotateCcw className="h-3.5 w-3.5" />
            <span>Reset to defaults</span>
          </button>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg bg-sky-500 px-4 py-1.5 text-xs font-semibold text-zinc-950 transition hover:bg-sky-400"
          >
            Done
          </button>
        </div>
      </div>
    </div>
  );
}
