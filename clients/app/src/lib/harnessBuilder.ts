// Pure TypeScript Composable Visual Harness Builder & YAML Serializer (Task 87).
// Manipulates HarnessPolicySpec immutably and emits clean YAML 1.2 compatible with estado-core.

import type {
  CompiledHarness,
  HarnessGateKind,
  HarnessPolicySpec,
  HarnessPresetInfo,
  HarnessRule,
  ScopeMatcherSpec,
} from "../types/estado.ts";

export const SENSITIVE_PATH_RULE_ID = "sensitive-path-human-approval";
export const HIGH_PRIORITY_RULE_ID = "high-priority-human-approval";
export const TEST_INTEGRITY_RULE_ID = "test-integrity-guard";
export const DETERMINISTIC_TESTS_RULE_ID = "deterministic-tests";
export const SPECIALIST_PIPELINE_RULE_ID = "specialist-pipeline";

export const SENSITIVE_PATH_GLOBS: readonly string[] = [
  "**/auth/**",
  "**/migrations/**",
  "**/security/**",
  "**/*rbac*",
];

export const SPECIALIST_OPTIONS = [
  "security",
  "reliability",
  "architecture",
  "performance",
  "spec-compliance",
] as const;

export const TEST_INTEGRITY_COMMAND =
  "! git diff --unified=0 -- '*test*' '*spec*' | grep -Eq '^\\+.*(#\\[ignore\\]|\\.skip\\(|xit\\(|@pytest\\.mark\\.skip)'";

export interface PresetFallbackMeta {
  label: string;
  description: string;
  autonomous: boolean;
  recommended?: boolean;
}

export const PRESET_FALLBACK_META: Record<string, PresetFallbackMeta> = {
  minimal: {
    label: "Minimal (Tests Only)",
    description:
      "Fast deterministic test verification before task completion with zero human bottlenecks.",
    autonomous: true,
  },
  solo_subagent_review: {
    label: "Solo + Subagent Review",
    description:
      "Deterministic tests plus an independent distinct-session read-only subagent review.",
    autonomous: true,
  },
  cross_tool_adversarial: {
    label: "Cross-Tool Adversarial",
    description:
      "Deterministic tests plus an adversarial reviewer running in a distinct AI tool/provider.",
    autonomous: true,
  },
  autonomous_specialists: {
    label: "Autonomous Specialists",
    description:
      "Deterministic tests, test-integrity guard, and parallel security/reliability/architecture specialist fan-out — fully autonomous.",
    autonomous: true,
  },
  risk_tiered: {
    label: "Risk-Tiered",
    description:
      "Autonomous tests + specialist fan-out by default; escalates to human approval only on sensitive paths or P0/P1 changes.",
    autonomous: false,
    recommended: true,
  },
  team_peer_review: {
    label: "Team Peer Review",
    description:
      "CI checks, distinct-owner peer review, and small-PR merge gates for multi-engineer teams.",
    autonomous: false,
  },
  multi_specialist: {
    label: "Autonomous Specialists",
    description:
      "Deterministic tests and parallel security/reliability/architecture specialist fan-out.",
    autonomous: true,
  },
};

export function humanizePresetId(id: string): string {
  return id
    .split(/[_-]+/)
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
}

export function defaultTaskScope(
  overrides?: Partial<ScopeMatcherSpec>,
): ScopeMatcherSpec {
  return {
    entity_kinds: ["task", "subtask"],
    path_globs: [],
    area_tags: [],
    min_priority: null,
    min_size: null,
    ...overrides,
  };
}

function cloneGate(gate: HarnessGateKind): HarnessGateKind {
  switch (gate.kind) {
    case "deterministic_check":
      return {
        kind: "deterministic_check",
        commands: [...(gate.commands ?? [])],
        require_github_ci: Boolean(gate.require_github_ci),
      };
    case "independent_review":
      return {
        kind: "independent_review",
        independence: gate.independence ?? "distinct_session",
        require_subagent_ro: Boolean(gate.require_subagent_ro),
      };
    case "specialist_pipeline":
      return {
        kind: "specialist_pipeline",
        specialists: [...(gate.specialists ?? [])],
        spawn_fix_subtasks: gate.spawn_fix_subtasks ?? true,
      };
    case "human_approval":
      return {
        kind: "human_approval",
        min_approvals: gate.min_approvals ?? 1,
        require_project_admin: Boolean(gate.require_project_admin),
      };
    case "pr_merge":
      return {
        kind: "pr_merge",
        trigger: gate.trigger ?? "manual",
        require_small_pr: gate.require_small_pr ?? true,
      };
  }
}

export function cloneRule(rule: HarnessRule): HarnessRule {
  return {
    id: rule.id,
    name: rule.name,
    scope: {
      entity_kinds: [...(rule.scope?.entity_kinds ?? ["task", "subtask"])],
      path_globs: [...(rule.scope?.path_globs ?? [])],
      area_tags: [...(rule.scope?.area_tags ?? [])],
      min_priority: rule.scope?.min_priority ?? null,
      min_size: rule.scope?.min_size ?? null,
    },
    gate: cloneGate(rule.gate),
    required: rule.required ?? true,
    locked: Boolean(rule.locked),
  };
}

export function clonePolicySpec(spec: HarnessPolicySpec): HarnessPolicySpec {
  return {
    version: spec.version ?? 1,
    auto_complete_on_pass: spec.auto_complete_on_pass ?? true,
    max_gate_retries: clampRetries(spec.max_gate_retries ?? 3),
    rules: (spec.rules ?? []).map(cloneRule),
    ...(spec.disabled_rules && spec.disabled_rules.length > 0
      ? { disabled_rules: [...spec.disabled_rules] }
      : {}),
  };
}

export function specFromCompiled(compiled: CompiledHarness): HarnessPolicySpec {
  return clonePolicySpec({
    version: compiled.version ?? 1,
    auto_complete_on_pass: compiled.auto_complete_on_pass ?? true,
    max_gate_retries: compiled.max_gate_retries ?? 3,
    rules: compiled.rules ?? [],
  });
}

export function clampRetries(retries: number): number {
  if (!Number.isFinite(retries)) return 3;
  return Math.max(1, Math.min(5, Math.round(retries)));
}

// --- Rule predicates & state inspection ---

export function isTestIntegrityRule(rule: HarnessRule): boolean {
  const id = rule.id.toLowerCase();
  return (
    id === TEST_INTEGRITY_RULE_ID ||
    id.includes("test-integrity") ||
    id.includes("test_integrity")
  );
}

export function isSensitivePathHumanRule(rule: HarnessRule): boolean {
  if (rule.id === SENSITIVE_PATH_RULE_ID) return true;
  return (
    rule.gate.kind === "human_approval" &&
    (rule.scope?.path_globs?.length ?? 0) > 0
  );
}

export function isHighPriorityHumanRule(rule: HarnessRule): boolean {
  if (rule.id === HIGH_PRIORITY_RULE_ID) return true;
  return (
    rule.gate.kind === "human_approval" &&
    (rule.scope?.path_globs?.length ?? 0) === 0 &&
    rule.scope?.min_priority !== null &&
    rule.scope?.min_priority !== undefined &&
    rule.scope.min_priority <= 1
  );
}

export function hasSensitivePathHumanApproval(spec: HarnessPolicySpec): boolean {
  return spec.rules.some(isSensitivePathHumanRule);
}

export function hasHighPriorityHumanApproval(spec: HarnessPolicySpec): boolean {
  return spec.rules.some(isHighPriorityHumanRule);
}

export function hasTestIntegrityGuard(spec: HarnessPolicySpec): boolean {
  return spec.rules.some(isTestIntegrityRule);
}

export function hasAnyHumanApproval(spec: HarnessPolicySpec): boolean {
  return spec.rules.some((r) => r.gate.kind === "human_approval");
}

export function isSpecAutonomous(spec: HarnessPolicySpec): boolean {
  return (
    !hasAnyHumanApproval(spec) &&
    !spec.rules.some(
      (r) => r.gate.kind === "pr_merge" && r.gate.trigger === "manual",
    )
  );
}

export function getVerificationCommands(spec: HarnessPolicySpec): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const rule of spec.rules) {
    if (rule.gate.kind === "deterministic_check" && !isTestIntegrityRule(rule)) {
      for (const cmd of rule.gate.commands) {
        const trimmed = cmd.trim();
        if (trimmed && !seen.has(trimmed)) {
          seen.add(trimmed);
          out.push(trimmed);
        }
      }
    }
  }
  return out;
}

export function getActiveSpecialists(spec: HarnessPolicySpec): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const rule of spec.rules) {
    if (rule.gate.kind === "specialist_pipeline") {
      for (const s of rule.gate.specialists) {
        const norm = s.trim().toLowerCase();
        if (norm && !seen.has(norm)) {
          seen.add(norm);
          out.push(norm);
        }
      }
    }
  }
  return out;
}

export function parseCommandsInput(raw: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const part of raw.split(/[\n,]+/)) {
    const trimmed = part.trim();
    if (trimmed && !seen.has(trimmed)) {
      seen.add(trimmed);
      out.push(trimmed);
    }
  }
  return out;
}

// --- Pure immutable policy mutations ---

export function toggleSensitivePathHumanApproval(
  spec: HarnessPolicySpec,
  enabled: boolean,
): HarnessPolicySpec {
  const next = clonePolicySpec(spec);
  next.rules = next.rules.filter((r) => !isSensitivePathHumanRule(r));
  if (enabled) {
    next.rules.push({
      id: SENSITIVE_PATH_RULE_ID,
      name: "Human approval on sensitive paths",
      scope: defaultTaskScope({
        path_globs: [...SENSITIVE_PATH_GLOBS],
      }),
      gate: {
        kind: "human_approval",
        min_approvals: 1,
        require_project_admin: false,
      },
      required: true,
      locked: false,
    });
  }
  return next;
}

export function toggleHighPriorityHumanApproval(
  spec: HarnessPolicySpec,
  enabled: boolean,
): HarnessPolicySpec {
  const next = clonePolicySpec(spec);
  next.rules = next.rules.filter((r) => !isHighPriorityHumanRule(r));
  if (enabled) {
    next.rules.push({
      id: HIGH_PRIORITY_RULE_ID,
      name: "Human approval for P0/P1 work",
      scope: defaultTaskScope({
        min_priority: 1,
      }),
      gate: {
        kind: "human_approval",
        min_approvals: 1,
        require_project_admin: false,
      },
      required: true,
      locked: false,
    });
  }
  return next;
}

export function toggleTestIntegrityGuard(
  spec: HarnessPolicySpec,
  enabled: boolean,
): HarnessPolicySpec {
  const next = clonePolicySpec(spec);
  next.rules = next.rules.filter((r) => !isTestIntegrityRule(r));
  if (enabled) {
    const guardRule: HarnessRule = {
      id: TEST_INTEGRITY_RULE_ID,
      name: "Guard against deleted or skipped tests",
      scope: defaultTaskScope(),
      gate: {
        kind: "deterministic_check",
        commands: [TEST_INTEGRITY_COMMAND],
        require_github_ci: false,
      },
      required: true,
      locked: false,
    };
    const firstNonDetIdx = next.rules.findIndex(
      (r) => r.gate.kind !== "deterministic_check",
    );
    if (firstNonDetIdx === -1) {
      next.rules.push(guardRule);
    } else {
      next.rules.splice(firstNonDetIdx, 0, guardRule);
    }
  }
  return next;
}

export function setAutoCompleteOnPass(
  spec: HarnessPolicySpec,
  enabled: boolean,
): HarnessPolicySpec {
  const next = clonePolicySpec(spec);
  next.auto_complete_on_pass = enabled;
  return next;
}

export function setMaxGateRetries(
  spec: HarnessPolicySpec,
  retries: number,
): HarnessPolicySpec {
  const next = clonePolicySpec(spec);
  next.max_gate_retries = clampRetries(retries);
  return next;
}

export function setVerificationCommands(
  spec: HarnessPolicySpec,
  commands: string[],
): HarnessPolicySpec {
  const cleaned = commands
    .map((c) => c.trim())
    .filter((c, i, arr) => c.length > 0 && arr.indexOf(c) === i);
  const next = clonePolicySpec(spec);

  let updatedAny = false;
  for (const rule of next.rules) {
    if (rule.gate.kind === "deterministic_check" && !isTestIntegrityRule(rule)) {
      rule.gate.commands = [...cleaned];
      updatedAny = true;
    }
  }

  if (!updatedAny && cleaned.length > 0) {
    next.rules.unshift({
      id: DETERMINISTIC_TESTS_RULE_ID,
      name: "Run test suite",
      scope: defaultTaskScope(),
      gate: {
        kind: "deterministic_check",
        commands: [...cleaned],
        require_github_ci: false,
      },
      required: true,
      locked: false,
    });
  }

  return next;
}

export function setSpecialists(
  spec: HarnessPolicySpec,
  specialists: string[],
): HarnessPolicySpec {
  const cleaned = specialists
    .map((s) => s.trim().toLowerCase())
    .filter((s, i, arr) => s.length > 0 && arr.indexOf(s) === i);
  const next = clonePolicySpec(spec);
  const idx = next.rules.findIndex((r) => r.gate.kind === "specialist_pipeline");

  if (cleaned.length === 0) {
    if (idx !== -1) {
      next.rules = next.rules.filter((r) => r.gate.kind !== "specialist_pipeline");
    }
    return next;
  }

  if (idx !== -1) {
    const existing = next.rules[idx];
    if (existing.gate.kind === "specialist_pipeline") {
      existing.gate.specialists = cleaned;
    }
    return next;
  }

  const pipelineRule: HarnessRule = {
    id: SPECIALIST_PIPELINE_RULE_ID,
    name: "Parallel specialist review pipeline",
    scope: defaultTaskScope(),
    gate: {
      kind: "specialist_pipeline",
      specialists: cleaned,
      spawn_fix_subtasks: true,
    },
    required: true,
    locked: false,
  };

  const humanIdx = next.rules.findIndex((r) => r.gate.kind === "human_approval");
  if (humanIdx === -1) {
    next.rules.push(pipelineRule);
  } else {
    next.rules.splice(humanIdx, 0, pipelineRule);
  }
  return next;
}

export function toggleSpecialist(
  spec: HarnessPolicySpec,
  specialist: string,
): HarnessPolicySpec {
  const norm = specialist.trim().toLowerCase();
  const active = getActiveSpecialists(spec);
  if (active.includes(norm)) {
    return setSpecialists(
      spec,
      active.filter((s) => s !== norm),
    );
  }
  return setSpecialists(spec, [...active, norm]);
}

// --- YAML 1.2 Serialization ---

const YAML_RESERVED_WORDS = new Set([
  "true",
  "false",
  "yes",
  "no",
  "on",
  "off",
  "null",
  "~",
  ".nan",
  ".inf",
  "-.inf",
  "+.inf",
]);

export function formatYamlScalar(value: string): string {
  if (value.length === 0) return '""';
  const lower = value.toLowerCase();
  const needsQuote =
    YAML_RESERVED_WORDS.has(lower) ||
    /^[+-]?(\d+(\.\d+)?|0x[0-9a-f]+|0o[0-7]+)$/i.test(value) ||
    /^\s|\s$/.test(value) ||
    /^[-?:,[\]{}#&*!|>'"%@`]/.test(value) ||
    /[:#[\]{},*&!|>'"\n\r\t\\]/.test(value);

  return needsQuote ? JSON.stringify(value) : value;
}

function pushStringList(
  lines: string[],
  indent: string,
  key: string,
  values: string[],
): void {
  if (values.length === 0) {
    lines.push(`${indent}${key}: []`);
    return;
  }
  lines.push(`${indent}${key}:`);
  for (const v of values) {
    lines.push(`${indent}  - ${formatYamlScalar(v)}`);
  }
}

export function serializeHarnessYaml(spec: HarnessPolicySpec): string {
  const s = clonePolicySpec(spec);
  const lines: string[] = [
    `version: ${s.version}`,
    `auto_complete_on_pass: ${s.auto_complete_on_pass ? "true" : "false"}`,
    `max_gate_retries: ${s.max_gate_retries}`,
  ];

  if (s.rules.length === 0) {
    lines.push("rules: []");
  } else {
    lines.push("rules:");
    for (const rule of s.rules) {
      lines.push(`  - id: ${formatYamlScalar(rule.id)}`);
      lines.push(`    name: ${formatYamlScalar(rule.name)}`);
      lines.push("    scope:");
      const entityKinds =
        rule.scope.entity_kinds.length > 0
          ? rule.scope.entity_kinds
          : ["task", "subtask"];
      pushStringList(lines, "      ", "entity_kinds", entityKinds);
      if (rule.scope.path_globs.length > 0) {
        pushStringList(lines, "      ", "path_globs", rule.scope.path_globs);
      }
      if (rule.scope.area_tags.length > 0) {
        pushStringList(lines, "      ", "area_tags", rule.scope.area_tags);
      }
      if (rule.scope.min_priority !== null && rule.scope.min_priority !== undefined) {
        lines.push(`      min_priority: ${rule.scope.min_priority}`);
      }
      if (rule.scope.min_size) {
        lines.push(`      min_size: ${formatYamlScalar(rule.scope.min_size)}`);
      }

      lines.push("    gate:");
      lines.push(`      kind: ${rule.gate.kind}`);
      switch (rule.gate.kind) {
        case "deterministic_check":
          pushStringList(lines, "      ", "commands", rule.gate.commands);
          lines.push(
            `      require_github_ci: ${rule.gate.require_github_ci ? "true" : "false"}`,
          );
          break;
        case "independent_review":
          lines.push(`      independence: ${rule.gate.independence}`);
          lines.push(
            `      require_subagent_ro: ${rule.gate.require_subagent_ro ? "true" : "false"}`,
          );
          break;
        case "specialist_pipeline":
          pushStringList(lines, "      ", "specialists", rule.gate.specialists);
          lines.push(
            `      spawn_fix_subtasks: ${rule.gate.spawn_fix_subtasks ? "true" : "false"}`,
          );
          break;
        case "human_approval":
          lines.push(`      min_approvals: ${rule.gate.min_approvals}`);
          lines.push(
            `      require_project_admin: ${rule.gate.require_project_admin ? "true" : "false"}`,
          );
          break;
        case "pr_merge":
          lines.push(`      trigger: ${rule.gate.trigger}`);
          lines.push(
            `      require_small_pr: ${rule.gate.require_small_pr ? "true" : "false"}`,
          );
          break;
      }

      lines.push(`    required: ${rule.required ? "true" : "false"}`);
      lines.push(`    locked: ${rule.locked ? "true" : "false"}`);
    }
  }

  if (s.disabled_rules && s.disabled_rules.length > 0) {
    pushStringList(lines, "", "disabled_rules", s.disabled_rules);
  }

  return `${lines.join("\n")}\n`;
}

// --- Preset normalization & built-in 6-preset lineup ---

export function normalizeHarnessPreset(raw: unknown): HarnessPresetInfo {
  const obj = (raw ?? {}) as Record<string, unknown>;
  const presetId =
    typeof obj.preset === "string" && obj.preset.trim()
      ? obj.preset.trim()
      : typeof obj.id === "string" && obj.id.trim()
        ? obj.id.trim()
        : "minimal";

  const rawSpec = (obj.spec ?? obj.policy ?? obj.compiled) as
    | HarnessPolicySpec
    | undefined;
  const spec = rawSpec
    ? clonePolicySpec(rawSpec)
    : clonePolicySpec({
        version: 1,
        auto_complete_on_pass: true,
        max_gate_retries: 3,
        rules: [],
      });

  const fallback = PRESET_FALLBACK_META[presetId];
  const label =
    typeof obj.label === "string" && obj.label.trim()
      ? obj.label.trim()
      : fallback?.label ?? humanizePresetId(presetId);

  const description =
    typeof obj.description === "string" && obj.description.trim()
      ? obj.description.trim()
      : fallback?.description ?? "";

  const autonomous =
    typeof obj.autonomous === "boolean"
      ? obj.autonomous
      : fallback
        ? fallback.autonomous
        : isSpecAutonomous(spec);

  const recommended =
    typeof obj.recommended === "boolean"
      ? obj.recommended
      : Boolean(fallback?.recommended);

  const yaml =
    typeof obj.yaml === "string" && obj.yaml.trim()
      ? obj.yaml
      : serializeHarnessYaml(spec);

  return {
    preset: presetId,
    id: presetId,
    label,
    description,
    autonomous,
    recommended,
    spec,
    yaml,
    policy: spec,
    compiled: obj.compiled as CompiledHarness | undefined,
  };
}

export function normalizeHarnessPresets(raw: unknown): HarnessPresetInfo[] {
  const list = Array.isArray(raw)
    ? raw
    : raw &&
        typeof raw === "object" &&
        Array.isArray((raw as { presets?: unknown[] }).presets)
      ? (raw as { presets: unknown[] }).presets
      : [];
  return list.map(normalizeHarnessPreset);
}

export function buildDefaultHarnessPresets(
  detectedCommands: string[] = ["cargo test"],
): HarnessPresetInfo[] {
  const cmds =
    detectedCommands.length > 0 ? [...detectedCommands] : ["cargo test"];

  const detTestRule = (requireCi = false): HarnessRule => ({
    id: requireCi ? "deterministic-ci" : DETERMINISTIC_TESTS_RULE_ID,
    name: requireCi ? "CI deterministic check" : "Run test suite",
    scope: defaultTaskScope(),
    gate: {
      kind: "deterministic_check",
      commands: [...cmds],
      require_github_ci: requireCi,
    },
    required: true,
    locked: false,
  });

  const mkPreset = (
    preset: string,
    spec: HarnessPolicySpec,
    overrides?: Partial<PresetFallbackMeta>,
  ): HarnessPresetInfo => {
    const meta = PRESET_FALLBACK_META[preset];
    const cloned = clonePolicySpec(spec);
    const yaml = serializeHarnessYaml(cloned);
    return {
      preset,
      id: preset,
      label: overrides?.label ?? meta.label,
      description: overrides?.description ?? meta.description,
      autonomous: overrides?.autonomous ?? meta.autonomous,
      recommended: overrides?.recommended ?? Boolean(meta.recommended),
      spec: cloned,
      policy: cloned,
      yaml,
      compiled: {
        version: cloned.version,
        auto_complete_on_pass: cloned.auto_complete_on_pass,
        max_gate_retries: cloned.max_gate_retries,
        rules: cloned.rules,
        locked_rule_ids: [],
        locked_max_gate_retries: null,
        applied_layers: ["server_preset"],
      },
    };
  };

  const minimalSpec: HarnessPolicySpec = {
    version: 1,
    auto_complete_on_pass: true,
    max_gate_retries: 3,
    rules: [detTestRule(false)],
  };

  const soloSubagentSpec: HarnessPolicySpec = {
    version: 1,
    auto_complete_on_pass: true,
    max_gate_retries: 3,
    rules: [
      detTestRule(false),
      {
        id: "subagent-review",
        name: "Independent subagent review",
        scope: defaultTaskScope(),
        gate: {
          kind: "independent_review",
          independence: "distinct_session",
          require_subagent_ro: true,
        },
        required: true,
        locked: false,
      },
    ],
  };

  const crossToolSpec: HarnessPolicySpec = {
    version: 1,
    auto_complete_on_pass: true,
    max_gate_retries: 3,
    rules: [
      detTestRule(false),
      {
        id: "cross-tool-review",
        name: "Cross-tool adversarial review",
        scope: defaultTaskScope(),
        gate: {
          kind: "independent_review",
          independence: "distinct_tool",
          require_subagent_ro: true,
        },
        required: true,
        locked: false,
      },
    ],
  };

  const autonomousSpecialistsSpec = setSpecialists(
    toggleTestIntegrityGuard(minimalSpec, true),
    ["security", "reliability", "architecture"],
  );

  const riskTieredSpec = toggleSensitivePathHumanApproval(
    autonomousSpecialistsSpec,
    true,
  );

  const teamPeerReviewSpec: HarnessPolicySpec = {
    version: 1,
    auto_complete_on_pass: true,
    max_gate_retries: 3,
    rules: [
      detTestRule(true),
      {
        id: "team-peer-review",
        name: "Distinct-owner peer review",
        scope: defaultTaskScope(),
        gate: {
          kind: "independent_review",
          independence: "distinct_owner",
          require_subagent_ro: false,
        },
        required: true,
        locked: false,
      },
      {
        id: "small-pr-merge",
        name: "Small PR merge",
        scope: defaultTaskScope(),
        gate: {
          kind: "pr_merge",
          trigger: "manual",
          require_small_pr: true,
        },
        required: true,
        locked: false,
      },
    ],
  };

  return [
    mkPreset("minimal", minimalSpec),
    mkPreset("solo_subagent_review", soloSubagentSpec),
    mkPreset("cross_tool_adversarial", crossToolSpec),
    mkPreset("autonomous_specialists", autonomousSpecialistsSpec),
    mkPreset("risk_tiered", riskTieredSpec),
    mkPreset("team_peer_review", teamPeerReviewSpec),
  ];
}
